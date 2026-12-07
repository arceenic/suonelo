# Phase 03 engine integration validation

Current operating system: **Windows x64**. Intended release: **1.0.13**. This records the coordinator's independent validation of the Phase 03A–03B engine handoff on 2026-12-06, before Phase 03C lifecycle integration. It is not final release qualification or completion of Phase 03.

## Independent checks

Logs are retained locally in `docs/new-features/v1.0.13/log/v1.0.13-coordinator-engine-logs/`. Frontend export completed before native checks. Native commands used command-scoped `CARGO_INCREMENTAL=0`, `--target x86_64-pc-windows-msvc` and `--manifest-path src-tauri/Cargo.toml`. Frontend build used `NEXT_PUBLIC_SUONELO_PLATFORM=win32` and `NEXT_TELEMETRY_DISABLED=1`.

| Command | Actual result |
| --- | --- |
| `npm run build -- --webpack` | Passed; static frontend export generated. |
| `npm run typecheck` | Passed. |
| `node --test scripts/test-player-contracts.mjs` | 8 passed, 0 failed, 0 skipped. |
| `cargo check --locked --all-targets` with the Windows target and manifest arguments above | Passed. |
| `cargo clippy --locked --all-targets` with the same arguments | Passed with the existing baseline warnings: 23 production / 26 test warnings, including 23 duplicates. Comparing warning message/file multisets with `v1.0.13-coordinator-phase02-logs/clippy.log` found 26 diagnostics in each, zero additions and zero removals. |
| `cargo test --locked` with the same arguments | **252 passed, 13 ignored, 0 failed**, 43.03 seconds. Original baseline: 207 passed / 13 ignored; committed Phase 02: 214 passed / 13 ignored. |
| `cargo build --release --locked --bin suonelo` with the same arguments | Passed, 54.90 seconds. |
| Executable version readback | `FileVersion` and `ProductVersion` both **1.0.12**, intentionally retained for this smoke build. Version synchronization and the 1.0.13 release build remain Phase 05 work. |
| `git diff --check` | Passed. |

The repository has no configured JavaScript lint script. TypeScript, the focused Node tests and native Clippy were used as recorded above. Repository-wide formatting differences already failed the baseline; unrelated source was not reformatted. No new ignored tests, lint suppressions or weakened checks were introduced to obtain these results.

The final Core Audio cleanup change affects macOS-only source. Windows compiled inputs were unchanged by that final adjustment. The coordinator's full native suite and release smoke build completed against the integrated tree; macOS execution is not inferred from those results.

## Integration review

The coordinator read the transport/session/checkpoint ledger, output owner and command barriers, native format/packing/conversion/measurement paths, recovery UI changes and focused regression tests. Earlier integration findings were returned to their owners and corrected before this handoff:

- Native owners render from bounded typed frame slots; partially accepted tails are retained. Command cancellation interrupts native waits, and shutdown joins owners rather than leaving detached device opens.
- Clock projection separates source and client frame units, excludes synthetic silence and keeps failed measurements unknown. Unspecified source totals are represented separately from display-duration estimates, so the estimate cannot rewind or bound a measured checkpoint.
- Released playback now opens at an explicit initial source frame and intended playback state, primes before running and publishes only the resulting state. The prior command cancellation gate prevented a proven audible prefix race, but the temporary Playing-at-zero snapshot was real and was removed. Actual-content and event regressions cover frame 3 at a displayed 0 ms and a paused output replacement at frame 96,003.
- Output loss retains the track and checkpoint. Its actionable reason reaches both the paused-state notification and the actual signal-path component; repeated volume snapshots do not repeat the notification.
- Negotiated client, shared-engine and physical-device formats remain distinct evidence. Exact qualification requires proven decoder precision, a supported integer route and known matching speaker order. Processed routes use one gain owner, coherent ramps and final quantization; exact mute is silent after the ramp ends.
- Core Audio cleanup shares stop evidence before validation begins. A potentially live callback prevents hardware restoration, ownership release and shared fallback. This is a source review result; foreign execution remains unverified.

The native owner's [handoff report](phase-03b-native-output-06122026.md) records software signal measurements, detailed file ownership, platform behavior and its own validation separately.

## Lifecycle handoff and backup

Phase 03C receives the same checkpoint/release operations. `OpenTarget` carries `SourceOrigin::Frame` or a checkpoint-derived origin and the intended playing state. A real suspend transition must clear playback intent, park the producer, preserve the latest heard checkpoint, release the active session and await the output owner's `release_all` barrier, including superseded opens. Wake must retain the checkpoint while paused without reopening a native session; explicit Play performs the later open and prime.

Before Phase 03C edits, the coordinator captured `.agent-backups/20261206T033544Z-full-source-v1.0.13-phase03c.zip`: **394 files**, SHA-256 `507b24e467489606d33efebc2aaf897517e544ec7c61ebd99a792268b665f2cf`. Exact archive membership, unique safe paths, lengths, every file hash, isolated restoration and the final live inventory all passed. Earlier snapshots remain intact. Dependencies, generated output, release artifacts, secrets and all personal profiles were excluded. Protected `src-tauri/target/native-qa/data` was preserved. No backup was restored over the active tree.

## Remaining qualification

- Phase 03C sleep/wake, download admission, scheduler and UI subscription recovery are subsequent implementation work. Phase 03 has not yet been committed.
- Windows physical DAC ownership/release, transparent digital capture, sample equality, unplug/fault trials, synchronized gesture-to-output latency, listening checks and concurrent-load underruns remain open. Software tests do not establish physical fidelity or audible latency.
- Windows `powercfg /a` passed: S3, Hibernate and Fast Startup are available; Modern Standby is unavailable because firmware does not support it. `powercfg /requests` requires an administrator prompt and failed with that prerequisite both normally and through the escalated command runner. This was not an automatic approval-review rejection. No host suspend or hibernate was forced. Delivered sleep events, matched battery discharge/residency trials and wake-source attribution remain open.
- A subsequent read-only prerequisite check on 2026-12-06 reported `.NET RuntimeInformation.OSDescription = Microsoft Windows 10.0.26300` and architecture `X64`. The sandbox could not access CIM; the escalated `Win32_Battery` query succeeded and returned **zero entries**. This records the query result rather than inferring hardware absence. A battery-powered reference machine is still needed for the planned matched discharge trials.
- Rendered UI review remains open. A generated actual-component preview was repaired to embed shipping CSS/fonts after the user reported an unstyled local page; no visual pass was claimed. Browser local-file automation was rejected by policy, and no alternate route was used to bypass that rejection.
- macOS compilation, callbacks, ownership restoration, power registration and runtime/physical qualification: **Not verified (other OS)**.
- Linux compilation, ALSA behavior, power registration and runtime/physical qualification: **Not verified (other OS)**.

No foreign target, container, virtual machine or emulator was compiled or regression-tested. No commits or pushes were made for this handoff; the Phase 03 commit follows lifecycle implementation and whole-phase QA.
