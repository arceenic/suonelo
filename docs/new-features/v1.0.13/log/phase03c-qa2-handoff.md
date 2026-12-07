# Phase03C coordinator QA2 — Complete

Current OS Windows x64. Exactly8Rust inputs changed against verified snapshot `.agent-backups/20261206T140314Z-full-source-v1.0.13-phase03-qa2.zip` (456files, SHA256 `f81731f824d0a554627b8f042ecd31ad14be985ba8e390ffd60efea9594f0723`). Source is frozen. No UI, Cargo, version or configuration changes, commits or pushes. No release build or foreign OS check/filter was run. Protected profiles/plans and earlier snapshots are preserved.

Retry now coalesces queued/running wake probes. RAII completion transitions the probe to Finished; explicit Retry can reset it after exhaustion. App.retry_connection and probe outcome mutations serialize under AppState; lifecycle state commits guard cycle/epoch, active ownership, fingerprint and existing approval atomically. Late success, network failure and invalid-token outcomes cannot override approved admission or a newer account/cycle. Canonical runtime account rejection moved to AppState so normal and guarded callers share it. A current invalid-token result still rejects the matching account. Cooldowns and global UI usability remain preserved.

An inactive/sessionless player output change now stores preferences and publishes the snapshot, preserving track/frame and keeping no output session. Ordinary pause with an active retained output still follows its existing replacement path. The real engine regression suspends after3heardframes, wakes, selects a new device/mode and proves openercount remains1/sessionNone/noPCM; explicitPlay then opens exactlyonce with the new selection, primesframe3 and compares actual firstPCM against a reference decoder.

Actual validation, command-scoped CARGO_INCREMENTAL=0, Windows target x86_64-pc-windows-msvc and src-tauri/Cargo.toml manifest explicit:

- Corrected full source/function/test threshold audit and scoped rustfmtPASS BEFORE builds. No new test-function threshold regression; pre-existing oversize debt remains explicit.
- `cargo test --locked --target ... --manifest-path ... lifecycle::revalidate::tests -- --nocapture`:6passed0failed0ignored0.08s (compile25.18s). New cases cover held probe/manualRetry coalescing, retry after bounded exhaustion, preserved cooldown/UI/account; held success/network/invalidtoken after external approval; legitimate current invalidtoken rejection.
- `cargo test --locked --target ... --manifest-path ... wake_output_preferences_keep_device_released_until_explicit_play_at_saved_frame -- --nocapture`:1passed0failed0ignored0.12s.
- `cargo check --locked --all-targets --target ... --manifest-path ...`:PASS11.54s, no compiler warnings.
- `cargo clippy --locked --all-targets --target ... --manifest-path ... --message-format=json`:PASS12.10s; exactly unchanged47message/file diagnostics, no additions/removals.
- `cargo test --locked --target ... --manifest-path ...`:286passed0failed13unchangedignored40.06s (profile3.40s), including ordinary active paused-output replacement coverage.
- `git diff --check`:PASS. Audited source hashes remain stable. No release build; coordinator owns final frozen-tree native release.

Files changed:

- `src-tauri/src/app/mod.rs`
- `src-tauri/src/app/state.rs`
- `src-tauri/src/lifecycle/mod.rs`
- `src-tauri/src/lifecycle/revalidate.rs`
- `src-tauri/src/lifecycle/revalidate_tests.rs`
- `src-tauri/src/lifecycle/service.rs`
- `src-tauri/src/player/engine_sleep_tests.rs`
- `src-tauri/src/player/transport/session.rs`

Evidence: `src-tauri/target/phase03c-qa2-audit.json` (snapshot delta/hashes/checks); `phase03c-source-audit.py` and `phase03c-source-audit.json` (repeatable full metrics); `phase03c-qa2-{wake-tests,player-test,check,clippy-status,full-tests,diff-check}.log` and structured `phase03c-qa2-clippy.jsonl`.

Not verified(other OS): macOS/Linux execution remains unchanged from the previous handoff. Physical battery/sleep/DAC qualification remains unclaimed. No new blocker remains for these QA2 software fixes.
