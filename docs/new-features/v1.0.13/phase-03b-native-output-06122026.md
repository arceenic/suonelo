# Phase 03B: Native output and signal qualification

Current operating system: **Windows x64**. Implementation owner: **Phase 03B**, high effort. Intended application release: **1.0.13**; validation executables retain **1.0.12** until the coordinator synchronizes the release manifests. This is an independent implementation; no WaveFlow source was copied.

**Status: Complete for bounded native implementation and Windows software qualification.** Coordinator independent engine QA also passed after the final source freeze. Physical hardware and foreign-platform qualification remain explicitly open below. Native source and this handoff are frozen.

## Implemented boundary

Native clients are created, rendered, stopped and destroyed on Phase 03A's persistent output owner. The shared handoff uses source frames for block offsets and accepted write counts, and initialized client-stream frames for native measurements. Native measurements include submitted content, measured downstream queue, native clock when available, actual period, observed starvation/underrun counters, fill watermarks and conversion diagnostics. Failed clock/padding/delay queries remain unknown rather than becoming zero queued frames. The content timeline excludes underrun silence, EOF padding and synthetic discontinuity tails.

The initialized client stream, shared engine and physical device are distinct descriptors. Windows records its successful initialized client format and separately queries `GetMixFormat` for shared-engine format; physical format remains unknown. Core Audio source records physical stream readback separately from AudioUnit client readback. Direct `hw:` ALSA source records committed hardware parameters; plugin/client parameters do not become physical-device evidence. The common DTO/UI scope changes belong to Phase 03A.

Exclusive ranking prefers a matching speaker order and native rate without precision loss, including lossless widening. Otherwise it prefers an adequate-precision rate that retains nominal source bandwidth, the lowest such supported rate, then unnecessary extra precision and comparable rate-family ties. Thus 44.1 kHz/24-bit input prefers supported 48 kHz/24-bit over native 44.1 kHz/16-bit, and supported 48 kHz/32-bit over 192 kHz/24-bit. A native same-precision format wins before native widening. Exact status additionally requires proven decoder precision and known equal source/client speaker order; unknown layout cannot earn an exact badge. Unknown-layout unity exclusive output remains explicitly unverified. Lossy input and decoder precision above 24 bits cannot earn exact status.

Fallback stays on the selected endpoint and retains the first failed exclusive stage and shared failure. Missing pinned endpoints remain errors for transport checkpoint recovery. Successfully closing a session invalidates its descriptor through the common owner. Exact routes bypass software gain, ramps, resampling and dither. Canonical packing scales valid precision before container alignment, including distinct 16-valid-in-32 and 24-valid-in-32 MSB/LSB formats. Every WASAPI candidate is tested against its actual packer.

## Conversion and queue bounds

Converted rate output uses one pinned rubato 0.15.0 `SincFixedIn<f64>` stage: 256 taps, cubic interpolation, 256 interpolation phases, cutoff 0.95 and Blackman-Harris-squared window. Buffers are allocated at open. Partial accepted writes retain pending converted output; EOF emits exactly `floor(source_frames * output_rate / input_rate)` client frames. Repeated drain and flush do not duplicate the tail or retain old filter history. The canonical gain `Arc<AtomicU32>` is forwarded and retained for tails, rather than borrowing a write-call target or substituting unity at EOF. Processed final integer packing applies TPDF once; processing retains f64 until final target quantization where possible. A final review found and repaired a mute regression: after the coherent frame gain reaches exact zero, dither stops and output is exactly silent. Ordinary zero-valued audio at nonzero gain retains normal dither. A production regression covers the ramp endpoint and repeated muted periods.

An impulse regression found that rubato 0.15 initializes its interpolation cursor at `-sinc_len/2`: returned samples already correspond to the source origin. Trimming `output_delay()` discarded real source audio. The implementation keeps those samples. Processing latency is still present: accepted but buffered input/output contributes to downstream queue exactly once. `converter_delay_frames` is zero because the common clock must not subtract it again.

The converter input chunk is `ceil(native_period * input_rate / output_rate)`, bounded to 1..512 source frames. A 512-frame fallback is explicit only when native period is unknown. Phase 03A uses one source-period slot for rate conversion, two for native-rate transfer, and removes its previous 64-source-frame minimum. Native output targets one/two-period low/high watermarks; exclusive event output holds one native period. Converted application/native transfer therefore targets about four periods **plus source-frame rounding and intrinsic filter lookahead**, rather than claiming four periods includes the filter.

`converter_block_frames` reports the actual transfer granularity. Diagnostic `converter_lookahead_frames` reports the complete intrinsic bound, including rubato's cubic neighborhood: `ceil((128 + 1 + ceil(input_rate/output_rate)) * output_rate/input_rate)`. Both are already represented in downstream queue and are not additional clock deductions.

| Source → client | Native period | Converter block | Intrinsic lookahead bound | Measured maximum wrapper queue |
| --- | ---: | ---: | ---: | ---: |
| 44,100 → 192,000 | 32 | 35 | 566 | 600 |
| 44,100 → 384,000 | 8 | 9 | 1,132 | 1,140 |
| 192,000 → 44,100 | 16 | 17 | 31 | 46 |
| 48,000 → 44,100 | 480 | 471 | 121 | 590 |

All counts in that table are client frames. The deterministic test also verifies exact EOF length and impulse origin for these small-period/high-ratio cases. These are software bounds and measurements, not physical driver latency claims.

## Render gain and platform behavior

Processed render gain uses an approximately 5 ms monotonic ramp, coherent across a frame's channels. Direction reversals begin at instantaneous gain. Stream startup and discontinuities fade in. Ordered seek flush can fade out old processed content first; a newer control epoch interrupts the bounded fade, while Close/Shutdown do not wait for a seek fade. Synthetic tails do not count as source progress. Exact routes remain unchanged.

WASAPI session volume, when available, is the single user-gain owner. Its COM interface stays on the output owner and reads the canonical target before writes and resume; PCM user gain remains unity. Software envelopes only handle discontinuity boundaries. Software gain is used when session volume is unavailable. Device-event waits use `WaitForMultipleObjects` with a separate control event, control wins a tie, and stalls/errors become actionable errors. Pull-only clients use their negotiated period with interruptible control waits. Successful initialization supplies valid bits, container width, alignment and speaker mask. Native clock intervals exclude silence and partial final-buffer padding. Observed queue starvation is counted; this is not a claim of hardware underrun-free playback.

Core Audio source sets CurrentDevice at global scope/element 0, client format at input scope/element 0, and reads back endpoint/client/device-side settings after a validation start. Canonical gain/control are attached after the validation callback is stopped and before real playback. The callback reads an atomic gain target, renders from a bounded preallocated ring, advances content-only presentation intervals, signals a nonblocking readiness pipe and performs no allocation, mutex, settings or IPC work. Immutable original nominal rate and all relevant physical formats are captured under ownership before the first format/rate mutation. Supported stream candidates include valid depth/alignment changes at the same rate. Failed candidates restore and verify originals while holding hog ownership; final release follows restoration. Explicit close propagates restoration errors. If a driver cannot stop/dispose callbacks, the safety fallback retains context/lease rather than freeing live callback storage or restoring underneath it.

Final source inspection found and repaired the validation-open variant of that cleanup rule: the sink does not receive its HogGuard until validation succeeds. The outer attempt, guard and sink now share owner-only `Arc<AtomicBool>` stop evidence before validation begins. Every Start marks callbacks potentially live before the driver call, including a partial Start failure; successful Stop or Dispose confirms they stopped. Pause retries Stop when Start failed before setting `running`. Guard restoration/hog release refuse to mutate hardware without confirmed stop, and the outer attempt suppresses shared fallback in that unsafe state. First and current driver errors remain in rollback diagnostics. The render callback never accesses this evidence. This source invariant was reviewed and formatted; macOS compilation/runtime remain **Not verified (other OS)**.

ALSA source uses nonblocking PCM, committed rate/channel/format/period/buffer/channel-map readback, direct-hardware resampling disabled, and preallocated PCM/control poll descriptors. Shared integer targets receive processed gain. A pinned `hw:` fallback may use its corresponding `plughw:` endpoint, never an unrelated default. Unsupported hardware pause returns an error so the common transport can checkpoint/release and reopen at the heard position instead of silently dropping accepted audio. EOF, recovery, control wake and release paths remain bounded and report failures.

## Signal evidence

The final focused Windows suite includes packing/native-width permutations, candidate descriptor agreement, known/unknown layouts, source/device frame separation, partial writes, cancellation, exact-length EOF, idempotent flush/drain, retained gain at EOF, impulse origin/reset, coherent ramp/reversals, discontinuity-tail endpoints, TPDF statistics, clipping/extrema and channel-distinct signals. A real Windows event wait is interrupted without a device event and control wins simultaneous readiness; this tests the wait primitive, not audible latency.

| Software measurement | Actual result |
| --- | --- |
| 48 → 44.1 kHz, 0.5-amplitude tones at 100 Hz, 1 kHz, 10 kHz and 18 kHz | Least-squares fitted amplitudes 0.499999999, 0.499999995, 0.499999993, 0.499999994. The full Gram matrix avoids noninteger-cycle estimator bias. |
| 23 kHz tone during 48 → 44.1 kHz conversion | Fitted alias amplitude approximately 0.000000001 in the cropped steady region. |
| 100..16.1 kHz sweep against an independent 1,024-tap f64 windowed-sinc reference | RMS error approximately 0.000000009; maximum approximately 0.000000029, after measured fractional alignment of 0.084839 output frames. |
| 997 Hz, amplitude 0.00001: native 16-bit rounding versus 44.1 → 48 kHz conversion followed by actual production 24-bit TPDF quantization, independently decoded against the analytic reference | RMS errors 0.0000070711 versus 0.0000000594, approximately 119× lower error for the nearby full-precision route despite including its dither. An earlier rounding-only probe measured 206×; the final stronger test includes production dither. Physical capture is not implied. |
| Production final 16-bit TPDF quantization of a quarter-LSB DC input, 131,072 samples | Mean 0.2488785 LSB; total error variance 0.2510719 LSB², consistent with unbiased TPDF plus rounding. |

The tone/sweep region is the stated passband; no claim is made that the converter preserves arbitrary content at the Nyquist boundary. These results support the precision-versus-rate policy and qualify the tested software boundary only.

## Validation

Logs are local under `docs/new-features/v1.0.13/log/v1.0.13-phase03b-logs/`. Command-scoped `CARGO_INCREMENTAL=0` is used for native checks. All native commands target **x86_64-pc-windows-msvc** on the current Windows host.

The initial complete combined check set passed: `npm run typecheck`; `npm run build -- --webpack`; `node --test scripts/test-player-contracts.mjs` (6 passed); native `cargo check --locked --all-targets`, `cargo clippy --locked --all-targets`, `cargo test --locked` (247 passed, 13 ignored, 0 failed; 41.69 seconds), and `cargo build --release --locked --bin suonelo` (1 minute 10 seconds), each with the target/manifest arguments above. Focused output checks passed 21 tests. A constructor split's visibility/import error and the adaptive test's initially incomplete nominal-lookahead diagnostic were corrected before these passes; neither tests nor acceptance criteria were weakened.

Clippy has 23 production warnings and 26 test warnings including 23 duplicates, identical to Phase 02. Comparing warning message/file multisets against `v1.0.13-coordinator-phase02-logs/clippy.log` found zero additions/removals. Repository-wide pre-existing formatting differences were not reformatted. Owned source files are UTF-8, production files meet the 350-line target, functions remain below the 100-line split trigger, and `git diff --check` passes. Final combined reruns after the common supersession correction and the adequate-precision rate-order edge correction are recorded below before handoff.

| Check executed by Phase 03B | Result |
| --- | --- |
| `npm run typecheck` | Passed. |
| `npm run build -- --webpack` | Passed; latest frontend export includes the scoped descriptors and output-issue handling. |
| `node --test scripts/test-player-contracts.mjs` | Passed: 8 tests, no failures/skips. |
| `cargo test --locked --target x86_64-pc-windows-msvc --manifest-path src-tauri/Cargo.toml player::output -- --nocapture` | Passed: 23 output-focused tests, no failures/ignores; 1.87 seconds. Includes production dithered low-level comparison, overshoot saturation and exact integer mute. |
| `cargo check --locked --all-targets --target x86_64-pc-windows-msvc --manifest-path src-tauri/Cargo.toml` | Passed. |
| `cargo clippy --locked --all-targets --target x86_64-pc-windows-msvc --manifest-path src-tauri/Cargo.toml` | Passed after the final common nested-if cleanup: 23 production/26 test warnings, including 23 duplicates; diagnostic multiset unchanged from Phase 02. |
| `cargo test --locked --target x86_64-pc-windows-msvc --manifest-path src-tauri/Cargo.toml` | Passed: 250 passed, 13 ignored, 0 failed; 43.52 seconds. Phase 02 was 214/13/0. The increase includes both Phase 03A and Phase 03B tests. |
| `cargo build --release --locked --target x86_64-pc-windows-msvc --manifest-path src-tauri/Cargo.toml --bin suonelo` | Passed: 56.20 seconds, version 1.0.12 smoke build. |
| Owned `rustfmt --check --edition 2024`, UTF-8/function/file-size scan and `git diff --check` | Passed. No unrelated formatting was applied. |

Those full native test/build runs include the ranking, adaptive conversion, integer mute and common unknown-length recovery corrections. Subsequent common initial-origin/publication ordering and Core Audio source-only cleanup corrections were checked again with Windows check/Clippy; the warning multiset returned to the exact baseline. No foreign compilation or execution was used.

The coordinator then independently reported a complete PASS **after the final Mac/source freeze**: frontend webpack export, typecheck, all 8 Node contracts, Windows native check, baseline-identical Clippy (26 distinct diagnostics; zero additions/removals), **252 native tests passed, 13 ignored, 0 failed**, Windows release build **54.90 seconds**, and `git diff --check`. These are coordinator-run results, distinct from this agent's recorded 250-test full run. The lifecycle phase remains subsequent work.

## Files and preservation

Modified existing owned source: `src-tauri/src/player/output/{windows.rs,macos.rs,linux.rs,packing.rs}`.

Added owned source/tests: `output/{conversion.rs,conversion_tests.rs,negotiation.rs,processing.rs,processing_tests.rs,measurement.rs}`; `output/windows/{formats.rs,formats_tests.rs,render.rs}` and `output/windows/render/{create.rs,write.rs,fade.rs,ready.rs}`; `output/macos/{callback.rs,formats.rs,layout.rs,lease.rs,render.rs,session.rs,unit.rs}`; `output/linux/{formats.rs,render.rs}`. Paths in this list are under `src-tauri/src/player/`. This report is also new. No owned files were renamed or deleted. Common owner/transport/decoder/DTO/UI/dependency/notice changes belong to Phase 03A.

Coordinator-verified snapshots supplied before work/resumes are preserved. Latest resume snapshot: `.agent-backups/20261206T031222Z-full-source-v1.0.13-resume-0712.zip`, 392 inputs, SHA-256 `33da8260937e9f4bdbac41ba6242cf0f7c46f1a606a094eb5f593520524d6eda`. Coordinator reports exact safe/unique membership, sizes, every hash, isolated restore and final live inventory verified. Earlier native handoff/resume snapshots remain intact, including the 389-input snapshot `20261205T221109Z-full-source-v1.0.13-resume-06122026.zip` (`b1c5646aed6e9ef47685157d80bcdde8347fbef86569eba8fd5ac1fef022d762`). This agent did not repeat or claim the coordinator's archive verification. No profiles/accounts/data were accessed or merged, including protected `target/native-qa/data`. Supplied untracked plans/coordinator instructions were preserved. No commits or pushes were made by this agent.

## Remaining runtime evidence

- **Windows physical qualification remains open:** selected wired DAC/driver initialization and ownership, competing-client access and release, transparent digital capture/bit-test receiver, full source-to-output sample equality, fixed-rate/reduced-precision captures, unplug/driver-failure trials, synchronized ≥30-gesture gain/seek capture, click listening, real underruns under download/artwork load and p95 50 ms/100 ms targets. No suitable synchronized capture setup was supplied or configured; no absence of attached audio hardware is inferred. Successful compilation/software tests do not establish these outcomes.
- **macOS compilation, Core Audio callback/device behavior, hog restoration/fault injection and physical qualification: Not verified (other OS).**
- **Linux compilation, ALSA device/poll/recovery/pause/fallback/release behavior and physical qualification: Not verified (other OS).**

No foreign target, container, virtual machine or emulator was compiled or executed. No browser automation was attempted around the earlier local-file policy rejection. Physical, power and rendered UI qualification remain separate from this native software handoff.

## Reference basis

Platform details were checked against the pinned local crate sources and authoritative API references: [WAVEFORMATEXTENSIBLE valid bits and speaker order](https://learn.microsoft.com/en-us/windows/win32/api/mmreg/ns-mmreg-waveformatextensible), [extensible sample alignment](https://learn.microsoft.com/en-us/windows-hardware/drivers/audio/extensible-wave-format-descriptors), [Apple HAL AudioUnit scope and format discussion](https://developer.apple.com/library/archive/technotes/tn2091/), [ALSA PCM and poll-descriptor semantics](https://alsa-project.org/alsa-doc/alsa-lib/group___p_c_m.html), and the local locked rubato 0.15.0/rtrb 0.3.5 sources. These references support API semantics; software and hardware pass claims above come only from the stated checks.
