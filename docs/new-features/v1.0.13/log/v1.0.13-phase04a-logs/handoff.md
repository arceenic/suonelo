# Phase 04A: Complete — frozen Windows x64 software

Current OS: Microsoft Windows 10.0.26300, x64. No foreign-OS builds/tests were run. No commits, staging or pushes. Existing user plans, ignored check-ux scripts, backups and personal profiles were preserved.

Source freeze: 58 files, 32 added and 26 modified; no renamed/deleted files. Canonical per-file inventory SHA-256: `0308c7e2081d571394fcb9f531a4ba414c401ad6f27754ba4506d86e35b5eda4`. Exact paths, sizes and hashes are in `source-freeze.json`; every hash was rechecked after the final release build with zero changes. Rust files <=600 lines, Rust functions including new tests <=100 lines, components <=300 lines; source-size audit passes.

Pre-edit snapshot supplied and fully verified by coordinator: `.agent-backups/20261206T142228Z-full-source-v1.0.13-phase04a-artwork.zip`, 457 source files, SHA-256 `3428e196c35dd2e7f8977b5313022d9b493af40096c14392cb064be7b34f7a88`. Exact membership/all hashes/isolated restoration/live inventory were verified before this batch. No live restoration.

## Finished requirements

- Pinned fast_image_resize=6.2.0, default std/CPU dispatch, borrowed RGB24/U8x3 bilinear views, reusable resizer/scratch; no optional image bridge/Rayon/global AVX override. Existing image/jpegli reused. Both original bounded source classes remain:512KiB/1200 and8MiB/4096. One decode, orientation, ICC-to-sRGB (including actual CMYK ICC), first displayed GIF/WebP canvas, existing black matte, complete clamped/deduplicated album192/320/384/640 and playlist384/512/768/960 ladders. Q85/420/sequential/fixed Huffman. Shared16-row cancellable encoder preserves the independent embedded-cover preset and download policies.
- Pixelwise color/quantization/matte followed by exact sample permutation before resize is byte-equivalent to orientation-first. Eight EXIF orientations, square/non-square,8/16-bit and ICC+alpha equivalence tests pass. Cache-tiled/in-place orientation and allocation compaction avoid the original maximum-input timing failure; no acceptance limits/variants/quality were reduced.
- SQLite schema8 migration preserves legacy bytes. Account/item/role membership, real SHA-256 content revision+recipe, complete-set atomic publication, durable SQLite request tickets across restart, cancellation final-admission linearization without DB->AppState locking, prior-set retention on failed/cancelled storage, active+preceding revision serving, offline/prefetch migration, source-level concurrent dedup, and account/session isolation are implemented and tested. Exact public-source encoded sets can be reused offline into another account only after its own membership, never by donor URL/namespace.
- Five24-item initial root pages are provisionally pinned; validated geometry pin IPC is available for04B. Unpinned sets prune against48MiB. Protected-floor pressure cannot self-evict a foreground replacement or delete unreplaced legacy bytes. Foreground leases last60s, bound unpinned protection to32sets/16MiB (except the current oversized complete set); root pins are excluded from lease quota. Diagnostics expose total/pinned/leased/protected-overbudget bytes. At the measured high-entropy fixture maximum,96album+24playlist initial pins cost51,856,536bytes (~49.45MiB), so protected floor can exceed the soft48MiB target. Geometry-derived pins should refine this in04B.
- One tracked CPU runner retains ownership until actual blocking exit; shutdown joins it. Physical retired owners remain bounded across cancellation cycles. Background uses at most15of16owner slots and3of4source slots, reserving foreground admission; joining/promoting a flight wakes its pending reservation and promotes queued CPU work. Network, foreground DB I/O and encoded serving are separately bounded. No idle polling was added.
- Artwork IPC now returns only revision/width/height/encoded-byte/opaque-URL descriptors. Registered Tauri scheme, narrow image CSP, validated account/session/membership/cache lookup, JPEG MIME/nosniff, bounded reads and stale-account guards are tested at handler level. All shelf/detail consumers use the contract; actual slot ResizeObserver and density changes choose the smallest adequate width capped at2x, or largest existing variant. Crop/geometry is unchanged. Same-owner cover remains during replacement; account/item ownership invalidates it. Finite image retries share canonical visibility/system-sleep observation, and stale captured callbacks cannot affect resumed work.
- Root runtime notices/licenses added: FAST-IMAGE-RESIZE-MIT.txt, MOXCMS-BSD-3-CLAUSE.txt, ZUNE-MIT.txt. Phase05 must include these in Windows notices/packager payloads.

## Actual checks

All Cargo commands use `CARGO_INCREMENTAL=0`, `--locked --manifest-path src-tauri/Cargo.toml --target x86_64-pc-windows-msvc`.

| Command | Actual result / evidence |
|---|---|
| npm run typecheck | PASS; typecheck-final.log |
| node --test scripts/test-player-contracts.mjs scripts/test-activity-recovery.mjs scripts/test-frontend-lifecycle.mjs scripts/test-app-orchestration.mjs scripts/test-explore-artwork.mjs | PASS33,0skip; node-final.log |
| npm run build | PASS production static export; frontend-build-final.log. Reused after native-only priority changes, as coordinator requested. |
| cargo check ... --all-targets | PASS13.15s; cargo-check-final.log. Final source also built by full tests and release below. |
| cargo clippy ... --all-targets --message-format=json | PASS; baseline47 messages preserved; clippy-default-final.jsonl |
| cargo clippy ... --all-targets --features artwork-qualification --message-format=json | PASS on frozen source;47 messages exactly identical to baseline47,0added/removed; clippy-frozen.jsonl and clippy-comparison.json |
| cargo test ... | PASS309,0failed,13unchangedignored,43.16s; native-tests-frozen.log. Includes final reserved-priority test, busy/cancelled DB, shutdown join, restart, membership, offline reuse, budget/leases and exact orientation/color tests. |
| cargo build ... --release | PASS1m07s after the production frontend export; native-release-final.log |
| git diff --check | PASS; diff-check.log (line-ending notices only) |
| source/function/component audit | PASS; source-size-review.json, source-freeze.json |

Release-mode internal validation binary: `src-tauri/target/x86_64-pc-windows-msvc/release/suonelo.exe`,33,583,616bytes, SHA-256 `3a46016a5735fdd60cf9aabdd6428eeca5535bffcd9b51e0f7cb1e5f91badf32`, executable/manifests remain1.0.12 intentionally; Phase05 owns actual1.0.13 synchronization/release.

No JS lint script exists. Whole-project rustfmt had pre-existing baseline debt; no broad formatting was performed. New modules were rustfmt-formatted. No new warning suppressions, deleted/weakened/ignored tests or foreign-OS checks.

## Qualification evidence

Reproduction prerequisites: PowerShell7, ImageMagick, Windows sRGB profile; run `pwsh -NoProfile -File scripts/prepare-artwork-qualification.ps1`, then `cargo test --release ... --features artwork-qualification production_artwork_release_qualification -- --nocapture`. Missing fixtures fail explicitly. Ordinary tests require no downloaded fixtures. Public catalog inputs are ignored test artifacts, not checked in/shipped. Generator records pinned public URLs, SHA-256, actual host/compiler/power scheme/RUSTFLAGS and ImageMagick provenance in fixtures/manifest.json.

Passing strict production-code evidence: qualification-compact-rgb.log and qualification-compact-pass.json.32fixture/ladder cases x7cold runs (224complete sets), plus32x3actual-load runs (96complete sets). Maximum cold242.6599ms, maximum load241.2420ms;0results>250ms. Current host AMD Ryzen5 7600X, Balanced, default Avx2 dispatch, rustc1.99.1, no RUSTFLAGS/global AVX override. Includes maximum1200/512KiB and4096/8MiB inputs, high entropy, real photograph, text, alpha, orientation, P3, animated GIF/WebP, CMYK ICC, distinct derived playlist crops, and4096RGBA16+alpha+orientation+P3 (1,717,524bytes). All widths and decode/color/orientation/resize/encoder finish are timed; per-stage median/p95/max are in JSON. Current codec/TransformWorker behavior is unchanged from that pass; coordinator explicitly authorized reusing it rather than rerunning for unrelated scheduling/lease wiring.

Actual load uses Player transport+real30sFLAC decoder+outputowner+paced software sink, plus4production Media.consume_response streams with real reqwestResponse.chunk, Recovery permits and boundedStage writes.275software periods,131232packed frames,0period underruns, maximum software scheduling lateness0.612ms.48,496,640actual response bytes equals TransferMeter count. No physical endpoint/provider network was claimed. CMYK conversion mean absolute channel error0.564 versus independent LittleCMS reference.

636Q82/85/88 x420/444 JPEG artifacts are under quality/. Directly inspected real photo384, text960 at420/444 and darkgradient640: legible cover/text;444 has crisper colored edges. This is codec artifact inspection only, not an application-rendered pass. Earlier maximum-input failures and tuning logs/JSON remain preserved; nothing was hidden/relabelled as a pass.

The additional real-service queue/SQLite/offline-warm probe and cumulative runtime timing counters are implemented and compile/Clippy validated. Its new serviceIntegration output is NOT claimed as executed in the reused passing benchmark; coordinator will run the current opt-in benchmark at phase-end. It separates queue, source/network I/O and SQLite publication from codec time and does not claim browser paint.

Exact codec review artifacts: fixtures/cover-photo.jpg (original600px); quality/photo-album-q85-420-600.jpg (source-clamped largest;640is intentionally not upscaled), quality/photo-album-q85-420-384.jpg; quality/colored-text-playlist-q85-420-960.jpg and quality/colored-text-playlist-q85-444-960.jpg; quality/dark-gradient-album-q85-420-640.jpg.

## Explicit gaps / integration seam

- Not verified (other OS): macOS ARM64/WKWebView/NEON and Linux native checks. Current OS only was tested.
- Slowest supported/reference Windows hardware, lower SIMD paths, physical WASAPI/DAC/audible qualification, real provider network load and synchronized real download/audio capture remain unverified.
- No browser automation was attempted or substituted after the supplied denial. Live WebView2 visual/crop/DPI behavior, actual warm offline paint, renderer RSS/process memory and navigation timings remain rendered qualification gaps. Actual slot-selection/ownership/retry behavior is covered by production-hook Node tests and native handler tests.
- Tauri/CSS has no maximum window size. Fixed ladders cover the specified slots and choose largest available when a larger window/source clamp exceeds them; no unlimited-window2x guarantee is claimed. Geometry-derived root pins and renderer LRU/warm metadata/windowing remain04B.
- Source/DTO serving seam is stable: ExploreArtwork{revision,variants:[{width,height,encodedBytes,url}]}; hires=false card / true detail. Playlist compositions remain distinct. `desktop.explorePinArtwork(category,ids)` validates own root membership (max24). Diagnostics command exposes worker generation/operation/queue and byte/lease counters.04B may replace use-explore-artwork retention while preserving this contract.

## Exact source inventory

### Added

- FAST-IMAGE-RESIZE-MIT.txt
- MOXCMS-BSD-3-CLAUSE.txt
- ZUNE-MIT.txt
- components/explore-cover.tsx
- lib/artwork-image.ts
- lib/use-artwork-slot.ts
- scripts/prepare-artwork-qualification.ps1
- scripts/test-explore-artwork.mjs
- src-tauri/src/explore/artwork.rs
- src-tauri/src/explore/artwork/diagnostics.rs
- src-tauri/src/explore/artwork/pins.rs
- src-tauri/src/explore/artwork/qualification.rs
- src-tauri/src/explore/artwork/request.rs
- src-tauri/src/explore/artwork/request/priority_tests.rs
- src-tauri/src/explore/artwork/serving.rs
- src-tauri/src/explore/artwork/source.rs
- src-tauri/src/explore/artwork/tests.rs
- src-tauri/src/explore/artwork/tests/concurrency.rs
- src-tauri/src/explore/artwork/tests/persistence.rs
- src-tauri/src/explore/artwork_store.rs
- src-tauri/src/explore/artwork_worker.rs
- src-tauri/src/media/explore_artwork/cmyk.rs
- src-tauri/src/media/explore_artwork/decode.rs
- src-tauri/src/media/explore_artwork/mod.rs
- src-tauri/src/media/explore_artwork/orient.rs
- src-tauri/src/media/explore_artwork/qualification/fixtures.rs
- src-tauri/src/media/explore_artwork/qualification/load.rs
- src-tauri/src/media/explore_artwork/qualification/mod.rs
- src-tauri/src/media/explore_artwork/tests.rs
- src-tauri/src/media/jpeg_rows.rs
- src-tauri/src/media/transfer/qualification.rs
- src-tauri/src/player/artwork_qualification.rs

### Modified

- ASSET-NOTICES.md
- components/explore-detail.tsx
- components/explore.tsx
- lib/desktop.ts
- lib/ipc-types.ts
- lib/use-explore-artwork.ts
- src-tauri/Cargo.lock
- src-tauri/Cargo.toml
- src-tauri/src/app/mod.rs
- src-tauri/src/app/startup.rs
- src-tauri/src/commands/explore.rs
- src-tauri/src/commands/handler.rs
- src-tauri/src/explore/cache.rs
- src-tauri/src/explore/mod.rs
- src-tauri/src/explore/prefetch.rs
- src-tauri/src/explore/session.rs
- src-tauri/src/explore/tests.rs
- src-tauri/src/main.rs
- src-tauri/src/media/assets/vorbis_cover.rs
- src-tauri/src/media/mod.rs
- src-tauri/src/media/thumbnail.rs
- src-tauri/src/media/transfer.rs
- src-tauri/src/player/mod.rs
- src-tauri/src/qobuz/explore.rs
- src-tauri/src/storage/mod.rs
- src-tauri/tauri.conf.json

Renamed: none. Deleted: none.
