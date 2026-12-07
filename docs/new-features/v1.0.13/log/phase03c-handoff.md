# Phase03C backend handoff — Complete

Current OS: Windows x64. Source is frozen. No commits or pushes. Final release version remains1.0.12 intentionally; v1.0.13 synchronization is reserved for the coordinator's release phase.

## Latest coordinator QA return2 — Complete

Both wake-probe Retry coalescing/outcome guards and sessionless output preference fixes are complete. Windows focusedwake6+player1, full286passed0failed13unchangedignored40.06s, all-targetcheck11.54s, unchanged Clippy47messages12.10s, scoped formatting/audit/diffPASS. Exactly8Rust files changed, source frozen, no release/foreign execution. See `src-tauri/target/phase03c-qa2-handoff.md` and `phase03c-qa2-audit.json` for exact scope/hashes and reproducible evidence. Earlier release SHA/results below precede QA2; the coordinator performs the final native release build.

## Coordinator QA return1

The coordinator authorized this batch after verifying `.agent-backups/20261206T093037Z-full-source-v1.0.13-phase03-qa-fix.zip`:455files, SHA256 `831dc97cfb143c1e2b6fe9548fa93da8937f1f1dce8144865d85c098104bd0fa`. Earlier backups and protected profiles/user documents remain intact. The only existing project input changed against that snapshot is `src-tauri/src/media/audio/tests.rs`; `.gitignore` is newly created under the coordinator's explicit hygiene extension. It was absent in the live tree and archive. Its only rule is `/target/`; existing ignore sources are unchanged. No output or profile was moved/deleted.

Two formatting-induced test function threshold regressions are fixed through one shared retained-MP3 fixture: `token_preview_uses_distinct_path_receipt_and_reuse_without_changing_preferences`114->96lines (pre-C baseline48), `legacy_full_mp3_is_published_and_reused_only_with_full_duration`110->92lines (baseline39). Shared helper `retain_fixture_mp3`21lines. All12+6assertions are verbatim preserved; original test names, criteria and macOS guards remain. The helper also has the macOS guard. No macOS named-filter command was started. Their execution is **Not verified(other OS)**.

Actual QA-return checks, all Windows x64:

- `CARGO_INCREMENTAL=0 cargo check --locked --all-targets --target x86_64-pc-windows-msvc --manifest-path src-tauri/Cargo.toml`:PASS10.61s.
- Same scoped `cargo clippy ... --message-format=json`:PASS11.47s; identical47diagnostic message/file multiset, no added warnings.
- `CARGO_INCREMENTAL=0 cargo test --locked --target x86_64-pc-windows-msvc --manifest-path src-tauri/Cargo.toml media::audio::tests:: -- --nocapture`:4passed0failed0ignored0.16s (compile24.91s); portable/current-Windows cases only.
- `python src-tauri/target/phase03c-source-audit.py`:PASS; test-function threshold comparison now includes all new/changed test functions against the verified pre-C baseline, with no cfg(test) cutoff.
- Scoped `rustfmt --check --edition2024 --config skip_children=true` across every C-changed Rust file:PASS.
- `git check-ignore target/v1.0.13-phase03d-logs/frontend-tests.log`:PASS; root target output no longer appears untracked.
- `git diff --check`:PASS. No fullsuite or releasebuild repeated for this test-only/config hygiene QA return; coordinator formal final-tree checks follow.

Proof: `src-tauri/target/phase03c-qa-fix-preservation.json`; exact source diff against455snapshot: `src-tauri/target/phase03c-qa-fix.diff`. Logs: `phase03c-qa-fix-{check,clippy-status,audio-tests,diff-check}.log`, structured `phase03c-qa-fix-clippy.jsonl`.

## Completed production implementation

One canonical lifecycle coordinator closes admission before cancellation, guards monotonic cycle, handles duplicate sleep/wake events and separates visibility-only speculative admission from user audio/download work. Real Win32 suspend/resume registration/unregistration is host-tested; actual NSWorkspace and GIO logind subscriptions are isolated platform backends with graceful unavailable-service startup.

Player suspend quiesces decoder/native owner, records heard source frames, closes output and superseded opens before ACK; wake stays Paused/sessionless until explicit Play negotiates/primes. Last valid same-track/generation frame survives Unknown final measurement, including frame3 and44.1kHz frame44/display0. Native Pause/Resume/Flush/Drain measurement is published before ACK. Output replacement quiesces before checkpoint/generation advance; deterministic barrier retains unchanged frame96003/first-content assertion. Existing common unavailable-device path preserves track/checkpoint/actionable output issue; real DAC removal remains hardware coverage.

Queue suspension differs from user cancel, preserves finished files/receipts/pinned settings/user pause, cancels current connections/work, and restarts only interrupted files from byte0. No unverified Range resume. Fully inspected retained-source policy remains. Already-admitted atomic publication may finish once and reconcile its receipt; account epoch/generation/cycle/file guards reject late work. Actual runner regressions ensure user cancel during sleep cleans retained source/releases running/admission/close state and old finalization cannot suspend a new active job.

Credential-free checkpoints serialize capture+transaction at normal structural/attempt boundaries. Same verified account, queue revision and epoch guard restore; clean exit joins writers then clears eligible verified session scopes even after logout, preserving unrelated account journals. Row IDs, playlist membership/order, completed track identities and user pause survive; credentials/signed queries/replacement tokens are excluded.

Wake makes global Awake/UI/account access available while queue waits for live authenticated user/get identity validation, matching epoch/fingerprint/account ID, and destination checks outside AppMutex. Validation uses bounded retries and preserves cooldown/credentials on transient disconnect; explicit existing connection retry remains available. Blocked work parks on Notify/real deadline, not admitted ownership; first-byte meter notification and decay remain, with aggregate wake counters. Scoped DropGuards retire cancellation linkers;1000completed-task regression proves bounded tracker lifetime.

Explore shares lifecycle/speculative admission, cancels pending/current fetches and ignores old cycles while preserving warm caches and request sequencing. Native queue/bookmark channels propagate failed initial send and have real ID-based unsubscribe. D owns frontend bounded recovery/visibility/snapshot reconciliation and final30-test/export implementation; generic player/account subscriptions remain compatible. Future Phase04 should reuse Lifecycle admission/speculative_admission/current/wait_awake/bind and scoped cancellation retirement, not another coordinator.

Real I/O proof: `media::transfer::tests::lifecycle_interrupts_real_response_chunks_and_restarts_only_the_unfinished_file` exercises actual reqwest Response.chunk consumption, real stage16bytes, lifecycle cancellation, fresh24byte truncation/restart and preserved completed receipt. This injects at response-body boundary, not live TLS/provider sockets. `media::output_store::tests::suspend_after_publish_admission_settles_the_atomic_file_and_receipt_once` blocks real SQLite writing after admission, cancels during publication, completes real file sync/rename/receipt once and verifies reuse/one receipt. Queue publication gating is tested separately; a boolean gate is not presented as end-to-end network proof.

## Phase03C validation before QA return

Windows-only, command-scoped CARGO_INCREMENTAL=0, locked target/manifest explicit throughout. Full functional suite282passed0failed13unchangedignored42.34s; this preceded only formatting/private helper extraction and storage test-module movement. Final affected queue sleep7passed, storage theme5passed, lyrics12passed. Final all-target checkPASS12.79s; ClippyPASS13.22s with22production+3test-only diagnostics (47messages including duplicates), no added warning. Baseline changes: stream_once too_many_arguments removed through ReadContext; tag_and_publish warning relocated pipeline->finalize; two bool assertions moved storage/tests->theme_tests with test names unchanged.

C independently ran `npm run typecheck` and all30 frontend Node tests successfully. D separately completed final win32 webpack export and its own native checks/build. Last C releasePASS54.38s, Product/FileVersion1.0.12 intentional, SHA256 `9CC3E3B180EFC37EF8147816603A08FDA165DE10CB66819589132F2480200356`. No new source assertions/ignored tests/lint suppressions/stub production paths were added. Dev-only reqwest stream enables real response-body tests; offline lock adds wasm-streams0.4.2 without foreign execution; unrelated os_pipe/tempfile lock edges were restored.

The corrected audit reports maximum **production** file589lines, production function100lines and inline cfg(test) module110lines. It does not claim all historical test functions meet100lines. Repeatable scanner `phase03c-source-audit.py`, full inventory/input hashes/per-function metrics `phase03c-source-audit.json`, adjusted baseline Clippy comparison `phase03c-clippy-audit.json`, under src-tauri/target. Full source backup prerequisites included Cpre394SHA507b24e467489606d33efebc2aaf897517e544ec7c61ebd99a792268b665f2cf and resume426SHAe619ecfb93b81ce8fc610597a77270814397fac76bddb891cfca803343ffce23; no automatic restore occurred.

## Existing oversized test functions, retained baseline debt

- `src-tauri/src/media/audio/tests.rs::encodes_flac_always_and_preserves_pcm_and_disabled_tags`: baseline415 -> current423lines.
- `src-tauri/src/media/audio/tests.rs::mid_download_tagging_writes_album_version_to_published_flac`: baseline131 -> current134lines.
- `src-tauri/src/queue/tests.rs::artwork_rows_follow_the_delivered_release_without_changing_audio_or_booklet_evidence`: baseline129 -> current131lines.
- `src-tauri/src/queue/tests.rs::release_progress_reserves_optional_slots_and_discards_partial_attempts`: baseline105 -> current105lines.
- `src-tauri/src/queue/tests.rs::queue_dtos_expose_album_version_for_albums_tracks_and_split_rows`: baseline233 -> current273lines.
- `src-tauri/src/queue/tests.rs::whole_release_upgrades_partial_row_and_settings_or_playlist_keep_rows_separate`: baseline122 -> current134lines.
- `src-tauri/src/queue/tests.rs::close_summary_tracks_active_queued_paused_terminal_and_playlist_exports`: baseline137 -> current137lines.
- `src-tauri/src/queue/tests.rs::merged_lyrics_projection_omits_standalone_rows_and_preserves_progress_across_modes`: baseline114 -> current137lines.
- `src-tauri/src/queue/tests.rs::retry_track_lyrics_succeeds_for_external_and_embed_and_reports_file_in_use`: baseline172 -> current176lines.
- `src-tauri/src/storage/theme_tests.rs::legacy_theme_conversion_is_revision_checked_and_preserves_other_settings`: baseline105 -> current105lines.

## Remaining coverage

Not verified(other OS): macOS/Linux compile/regression execution, actual event delivery/unregister/audio behavior, including the two guarded tests above. No foreign check/filter/container/VM/emulator command was attempted.

Unqualified hardware/manual evidence: actual host S3/hibernate sleep/wake; three matched battery-powered closed/open trials, residency/wake source/energy-hour; physical DAC availability to another player/removal, digital capture/driver timing/latency; live provider/TLS transfer interruption. Coordinator powercfg/a showed S3/Hibernate/FastStart available,S0unsupported; requests required unavailable administrator privilege; no battery entries. No actual host suspend or profile access was forced. No energy-discharge pass or battery-causation claim, and no GUI visual pass is claimed. These gaps do not represent a software/access blocker under the original brief. Coordinator full final-tree QA and reserved version/changelog synchronization remain separate.

## Exact C-owned project inventory versus pre-C snapshot

### Added(45)

- `.gitignore`
- `src-tauri/src/account/validation.rs`
- `src-tauri/src/app/bookmarks.rs`
- `src-tauri/src/app/mod.rs`
- `src-tauri/src/app/startup.rs`
- `src-tauri/src/app/state.rs`
- `src-tauri/src/app/submission_tests.rs`
- `src-tauri/src/commands/handler.rs`
- `src-tauri/src/lifecycle/mod.rs`
- `src-tauri/src/lifecycle/revalidate.rs`
- `src-tauri/src/lifecycle/revalidate_tests.rs`
- `src-tauri/src/lifecycle/service.rs`
- `src-tauri/src/lifecycle/tests.rs`
- `src-tauri/src/media/audio/finalize.rs`
- `src-tauri/src/media/audio/lyrics.rs`
- `src-tauri/src/media/transfer.rs`
- `src-tauri/src/media/transfer_tests.rs`
- `src-tauri/src/platform/power/linux.rs`
- `src-tauri/src/platform/power/macos.rs`
- `src-tauri/src/platform/power/mod.rs`
- `src-tauri/src/platform/power/windows.rs`
- `src-tauri/src/player/engine_control_ack_tests.rs`
- `src-tauri/src/player/engine_sleep_tests.rs`
- `src-tauri/src/player/transport/sleep.rs`
- `src-tauri/src/qobuz/api.rs`
- `src-tauri/src/qobuz/auth/hosted_validation.rs`
- `src-tauri/src/queue/actions/lyrics.rs`
- `src-tauri/src/queue/actions/mod.rs`
- `src-tauri/src/queue/actions/user.rs`
- `src-tauri/src/queue/deadline.rs`
- `src-tauri/src/queue/journal.rs`
- `src-tauri/src/queue/journal_tests.rs`
- `src-tauri/src/queue/runner/audio.rs`
- `src-tauri/src/queue/runner/extras.rs`
- `src-tauri/src/queue/runner/mod.rs`
- `src-tauri/src/queue/runner/release.rs`
- `src-tauri/src/queue/scheduler/admission.rs`
- `src-tauri/src/queue/scheduler/mod.rs`
- `src-tauri/src/queue/scheduler/resolve.rs`
- `src-tauri/src/queue/sleep_tests.rs`
- `src-tauri/src/queue/suspend.rs`
- `src-tauri/src/recovery/api.rs`
- `src-tauri/src/recovery/transfer.rs`
- `src-tauri/src/storage/settings.rs`
- `src-tauri/src/storage/theme_tests.rs`

### Modified(42)

- `src-tauri/Cargo.lock`
- `src-tauri/Cargo.toml`
- `src-tauri/src/account/mod.rs`
- `src-tauri/src/commands/account.rs`
- `src-tauri/src/commands/bookmarks.rs`
- `src-tauri/src/commands/mod.rs`
- `src-tauri/src/commands/player.rs`
- `src-tauri/src/commands/queue.rs`
- `src-tauri/src/commands/system.rs`
- `src-tauri/src/explore/mod.rs`
- `src-tauri/src/explore/prefetch.rs`
- `src-tauri/src/explore/session.rs`
- `src-tauri/src/main.rs`
- `src-tauri/src/media/audio/mod.rs`
- `src-tauri/src/media/audio/pipeline.rs`
- `src-tauri/src/media/audio/tests.rs`
- `src-tauri/src/media/mod.rs`
- `src-tauri/src/media/output_store/tests.rs`
- `src-tauri/src/platform/mod.rs`
- `src-tauri/src/player/controls.rs`
- `src-tauri/src/player/dto.rs`
- `src-tauri/src/player/engine_open_transition_tests.rs`
- `src-tauri/src/player/engine_tests.rs`
- `src-tauri/src/player/mod.rs`
- `src-tauri/src/player/output/owner/worker.rs`
- `src-tauri/src/player/transport.rs`
- `src-tauri/src/player/transport/actions.rs`
- `src-tauri/src/player/transport/session.rs`
- `src-tauri/src/player/transport/state.rs`
- `src-tauri/src/qobuz/auth/mod.rs`
- `src-tauri/src/qobuz/lyrics.rs`
- `src-tauri/src/qobuz/mod.rs`
- `src-tauri/src/queue/dto.rs`
- `src-tauri/src/queue/mod.rs`
- `src-tauri/src/queue/planning.rs`
- `src-tauri/src/queue/playlists.rs`
- `src-tauri/src/queue/releases/mod.rs`
- `src-tauri/src/queue/telemetry.rs`
- `src-tauri/src/queue/tests.rs`
- `src-tauri/src/recovery/mod.rs`
- `src-tauri/src/storage/mod.rs`
- `src-tauri/src/storage/tests.rs`

### Old split paths removed(4)

- `src-tauri/src/app.rs`
- `src-tauri/src/queue/actions.rs`
- `src-tauri/src/queue/runner.rs`
- `src-tauri/src/queue/scheduler.rs`

