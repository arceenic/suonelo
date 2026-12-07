# Phase 03 playback and sleep recovery validation

Current operating system: **Windows x64**, Microsoft Windows 10.0.26300. Intended release: **1.0.13**. Phase 03A–03D software implementation and coordinator QA are complete. Hardware and rendered qualification below remain open; this is not a release qualification claim.

The coordinator reviewed the integrated source and independently ran the final Windows checks after all four owners froze their files. Earlier engine evidence remains in [engine validation](phase-03-engine-validation-06122026.md) and [native output](phase-03b-native-output-06122026.md).

## Implemented behavior and review

- Transport, decoder and native output have separate owners. Typed bounded frame slots preserve partial tails, cancellation interrupts waits, and shutdown joins pending opens. Native measurement is published before command acknowledgements; output replacement quiesces before capturing the heard checkpoint. Source-frame origins remain exact across fractional-millisecond checkpoints.
- Native format negotiation, integer packing, conversion, gain ramps, final quantization and session evidence are explicit. Source, client, shared-engine and physical formats remain separate. Software signal tests do not establish physical bit-perfect output.
- OS lifecycle admission closes synchronously before suspension work. Suspension cancels unfinished transfers/speculation, checkpoints jobs, releases every player output and retains the heard position. Wake restores a paused, sessionless player. Changing output preferences after wake does not acquire a device; explicit Play primes the saved frame using the new choice.
- Queue recovery validates the selected account with a fresh authenticated identity response before reopening admission. Active wake probes coalesce manual Retry. Probe outcomes commit under account and lifecycle guards; stale success, network failure or invalid-token replies cannot overwrite newer approval. Explicit retry after bounded exhaustion remains available and cooldowns survive.
- Interrupted transfers restart the unfinished file at byte zero while retaining completed files and receipts. Atomic publication settles once. Journals contain credential-free recovery metadata, reject stale account/revision writes and preserve normal clean-close semantics. User cancellation still clears active ownership and discards retained unfinished source.
- Schedulers park when there is no actual byte/rate/cooldown work. Visibility gates speculative work without pausing intentional playback or downloads. Frontend lifecycle and queue/bookmark subscriptions dispose real registrations, recover only on failures, reject stale generations and refresh once for a new awake cycle. Explore keeps warm state through hide/sleep; player display ticks park while inactive.
- App, queue, recovery and media responsibilities were split at architecture boundaries. The page is nine lines; 17 extracted frontend source ranges were independently checked for preservation. No upward domain imports into IPC were introduced.

Two formal QA returns to Phase 03C were resolved: newly crossed test-function size limits (foreign source only, with original assertions and guards preserved), then overlapping wake retry outcomes and sessionless output preference acquisition. No test was skipped or weakened to obtain a pass.

## Independent validation

Final logs: `docs/new-features/v1.0.13/log/v1.0.13-coordinator-phase03-qa2-logs/`. Native commands used `CARGO_INCREMENTAL=0`, `--target x86_64-pc-windows-msvc`, `--manifest-path src-tauri/Cargo.toml` and `--locked`. The shipping Windows frontend export was built before native embedding; no frontend input changed during the final Rust-only QA return.

| Check | Actual result |
| --- | --- |
| `npm run build -- --webpack` with Windows platform and telemetry disabled | Passed on the frozen frontend, 21.89 s; retained export used for final native build. |
| `npm run typecheck` | Passed, 3.03 s. |
| `node --test scripts/test-player-contracts.mjs scripts/test-activity-recovery.mjs scripts/test-frontend-lifecycle.mjs scripts/test-app-orchestration.mjs` | 30 passed, zero failed/skipped, 0.52 s command time. |
| `cargo check --all-targets` with arguments above | Passed, 3.58 s. |
| `cargo clippy --all-targets --message-format=json` with arguments above | Passed, 3.56 s; 22 production / 25 test warnings including 22 duplicates, no new diagnostics. |
| `cargo test` with arguments above | **286 passed, zero failed, 13 unchanged ignored**, 39.96 s tests / 43.58 s command time. Original baseline: 207 passed / 13 ignored; Phase 02: 214 passed / 13 ignored. |
| `cargo build --release --bin suonelo` with arguments above | Passed, 53.52 s. |
| `git diff --check`, source hashes and hard size thresholds | Passed. Whole Rust/Cargo phase audit: 93 added, 42 modified, five deleted paths. Pre-existing oversized test debt is recorded separately; no newly crossed threshold remains. |

Clippy warning comparison accounts for removal of the old `Media::stream_once` argument-count warning after extraction, relocation of `tag_and_publish` to `finalize.rs`, and two existing boolean-assertion warnings moved to `storage/theme_tests.rs`. The final worker/coordinator JSON warning multisets match exactly (47 messages including repeated production diagnostics). Repository-wide formatting already failed the baseline; unrelated formatting was preserved. No JavaScript lint script is configured.

The internal smoke executable intentionally still reports **1.0.12** in both FileVersion and ProductVersion. Its SHA-256 is `d70cc22501195d9287b08abb40b7c73cacaea8be5f008cda4887d6d8d2f374b3`. Version synchronization and the delivered 1.0.13 package belong to Phase 05.

The final QA2 batch was preceded by verified snapshot `.agent-backups/20261206T140314Z-full-source-v1.0.13-phase03-qa2.zip`, 456 files, SHA-256 `f81731f824d0a554627b8f042ecd31ad14be985ba8e390ffd60efea9594f0723`. Exact safe membership, lengths, all hashes, isolated restoration and final live inventory passed. Earlier snapshots and protected profiles remain intact.

## Remaining qualification

- Windows actual host sleep/hibernate delivery, residency, matched battery discharge, wake attribution and competing-client device release remain unmeasured. S3/hibernate are available; Modern Standby is firmware unsupported. `powercfg /requests` needs an administrator prompt. A successful `Win32_Battery` query returned zero entries; this does not prove hardware absence. No host sleep was forced.
- Physical DAC negotiation/restoration, digital capture sample equality, synchronized gain/seek p95 measurements, listening and actual-device concurrent-load underruns remain open.
- Rendered player/Explore review remains open. The manually opened player fixture was repaired after the user reported missing styling; no subsequent visual pass is claimed. The local-file browser restriction was respected.
- macOS compilation, Core Audio runtime/ownership restoration, lifecycle delivery and physical/power checks: **Not verified (other OS)**.
- Linux compilation, ALSA runtime, lifecycle delivery and physical/power checks: **Not verified (other OS)**.

Phase 04 Explore artwork and caching and Phase 05 release work remain queued. All work and commits remain local; no push was performed.
