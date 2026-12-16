# suonelo changelog

## [1.0.14] - 2026-12-16

### Added

- [win/mac/linux] Added system-adaptive Light and Dark desktop app icons (plus native macOS Light, Dark, and Tinted asset catalog support) that automatically follow your operating system's appearance.

### Changed

- [win/mac/linux] Re-engineered the desktop backend for snappier responsiveness across the board—launching over 5x faster cold (and over 11x faster warm) while more than doubling catalog search and API throughput through lazy client initialization, version-gated SQLite startup, typed wire parsing, and precomputed search ranking keys.
- [win/mac/linux] Accelerated native SIMD FLAC encoding by nearly 3x and cut concurrent encoding memory usage nearly in half using pipelined parallel workers, recycled frame scratch buffers, and cached LPC windows while keeping lossless output size unchanged.
- [win/mac/linux] Nearly doubled Explore and embedded cover-art compression throughput via parallel variant ladders, cached color-profile transforms, cache-blocked orientation handling, and streaming in-place metadata rewrites.
- [win/mac/linux] Lowered runtime memory overhead and lock contention across queues, playback, and thumbnails with `O(1)`/`O(log N)` queue indexes, out-of-lock IPC batching, lock-free audio ring buffers, and bounded artwork caches.
- [win/mac/linux] Streamlined cross-platform build, verification, and packaging scripts for faster local rebuilds, unified release outputs and checksums, and fully native macOS compilation without Python wrapper dependencies.

### Fixed

- [mac] Hardened CoreAudio FFI callbacks and property reads against panics and uninitialized reads, and replaced per-period polling with native property listeners.
- [linux] Added ALSA underrun (`EPIPE`) recovery across playback operations and eliminated a 100% CPU `POLLOUT` busy-spin during buffered output waits.
- [win] Fixed Windows file-handle sharing violations during metadata rewrites, added RAII safety for WASAPI render buffers and DPAPI credential memory, prevented 64-bit audio clock overflow, and normalized forward-slash paths in sensitive system-folder checks.
- [win/mac/linux] Fixed sequential download queue deadlocks, playlist export edge cases on empty plans, lock-free transfer progress wake races, bounded FLAC residual buffer pooling, and clean session-lock release on exit.

### Note

- These are unsigned binaries, your system may try to block it from executing. When prompted on Windows, click **Run Anyway**. On macOS go to Settings > Privacy & Security then scroll down to find **suonelo** and click **Open anyway**.
- There is a known issue with Windows wherein RTSS may cause webview2 to crash, as a workaround open up RTSS profile editor, add the executable file and set the app detection level to *None*.
- Each release will come with corresponding packages for Windows, macOS and Linux builds. Cross-check with SHA256SUMS.txt to verify your downloads.


## [1.0.13] - 2026-12-07

### Added

- [win/mac/linux] Added adaptive display-sized Explore JPEG artwork (`jpegli` Butteraugli `-d 1.50`, baseline sequential, balanced effort) with automatic density selection across all Explore tabs and offline cache migration.
- [win/mac/linux] Added a **Pre-fetch Explore** toggle in **Settings → General** (off by default) to control background Explore pre-loading and save memory.

### Changed

- [win/mac/linux] Optimized CPU and memory usage across Explore and the desktop app by batching SQLite cache writes, indexing artwork lookups, unloading far off-screen cover bitmaps, clearing inactive Explore tabs while preserving the active tab's scroll spot, bounding player artwork cache memory, and isolating high-frequency UI updates.
- [win/mac/linux] Displayed accepted client and physical output formats separately, with clear converted, fallback, and unverified playback reasons.

### Fixed

- [mac] Fixed a crash when opening the Explore tab caused by dispatching artwork protocol and prefetch tasks outside the Tokio runtime.
- [win/mac/linux] Fixed blown-up cover art on Explore and Catalog Search track listing pages.
- [win/mac/linux] Fixed low-resolution, non-adaptive covers in Explore Playlists and upgraded legacy low-resolution cached Explore feeds to full-resolution sources.
- [win/mac/linux] Preserved the heard playback position on suspend, released audio ownership, restored playback paused on wake, and recovered unfinished transfers without discarding completed files or receipts while parking idle and hidden speculative work.
- [win/mac/linux] Fixed 16-bit PCM widening, stale seek/output changes, and processed volume handoff.

### Note

- These are unsigned binaries, your system may try to block it from executing. When prompted on Windows, click **Run Anyway**. On macOS go to Settings > Privacy & Security then scroll down to find **suonelo** and click **Open anyway**.
- There is a known issue with Windows wherein RTSS may cause webview2 to crash, as a workaround open up RTSS profile editor, add the executable file and set the app detection level to *None*.
- Each release will come with corresponding packages for Windows, macOS and Linux builds. Cross-check with SHA256SUMS.txt to verify your downloads.


## [1.0.12] - 2026-12-01

### Added

- [win/mac/linux] Added a three-step first-launch setup wizard and configurable data folder location (`AppData` or custom/remote drive with offline recovery, `VACUUM INTO` relocation, and file/lease locking) accessible from the new **Settings → General** section.
- [win/mac/linux] Added an **Explore** library view backed by Qobuz featured feeds (**New Releases**, **Playlists**, **Essentials**, **Top Albums**, **Awards**) with multi-genre filtering, inline track/album detail views, cover-click downloading, and configurable default launch home (`Downloads` or `Explore`).
- [win/mac/linux] Added persistent **Recent searches** (up to 20 profile-scoped entries with individual/bulk clear) and cancellable live keyboard **Search suggestions** (`↑`/`↓`, `Tab`, `Enter`, `Escape`) inside catalog search.
- [win/mac/linux] Added a built-in **Audio player** bar and expandable full-screen view with real-time WebGL2 veil backdrop shaders, gapless release queue stepping, device selection, and bit-perfect exclusive mode (WASAPI Exclusive on Windows, CoreAudio hog mode on macOS, and ALSA hardware integer output on Linux).
- [win/mac/linux] Added merged track **Play** and **Lyrics** status/preview actions directly inside audio track rows with a built-in synchronized/plain lyrics modal (`Sync` auto-scroll toggle and click-to-seek when active).
- [win/mac/linux] Added a confirmation prompt when closing with active or queued downloads showing live counts and backed by a **Confirm before closing with unfinished downloads** toggle in **Settings → General**.

### Changed

- [win/mac/linux] Streamlined Qobuz account setup and **Settings → Account** into a unified token/OAuth sign-in form with clipboard token extraction, custom App ID/Secret toggle, live sign-in progress stages, and sign-in window focusing.
- [win/mac/linux] Replaced the sequential pure-Rust FLAC repair/encoder path with a pure-Rust, runtime SIMD-accelerated FLAC encoder (`AVX2`/`SSE4.2` on x86_64, `NEON` on ARM64) for downloaded audio.
- [win/mac/linux] Replaced oversized FLAC embedded artwork rejection with automatic JPEG recompression/downscaling via `jpegli-rs` and `image` to fit Vorbis metadata block limits while leaving separate cover images untouched.
- [win/mac/linux] Refined shared spring/reveal motion across dialogs, connection controls, library rows, settings, and search surfaces with `prefers-reduced-motion: reduce` support.

### Removed

- [win/mac/linux] Removed standalone external lyrics rows from Downloads file lists, consolidating lyrics pending, retry, unavailable, and preview states onto their parent audio track rows.

### Compatibility

- [linux] Native ALSA audio output adds a runtime dependency on `libasound2` (and `libasound2-dev` when building from source).

### Note

- These are unsigned binaries, your system may try to block it from executing. When prompted on Windows, click **Run Anyway**. On macOS go to Settings > Privacy & Security then scroll down to find **suonelo** and click **Open anyway**.
- There is a known issue with Windows wherein RTSS may cause webview2 to crash, as a workaround open up RTSS profile editor, add the executable file and set the app detection level to *None*.
- Each release will come with corresponding packages for Windows, macOS and Linux builds. Cross-check with SHA256SUMS.txt to verify your downloads.

## [1.0.11] - 2026-11-26

### Added

- [linux] Build suonelo as a native WebKitGTK desktop app and produce an x86-64 Debian package using the Ubuntu 22.04 baseline.
- [linux] Add a local build script that collects the Debian package, portable AppImage, and checksums in a versioned output folder.
- [linux] Save Qobuz credentials in the desktop Secret Service keyring and retain the verified account identity at sign-out for account-switch protection.
- [linux] Store profiles under XDG data directories, honor the configured Music directory, and open verified download folders and approved links through the desktop.
- [win/mac/linux] Added a looping marquee with edge fade and hover/focus pause for overflowing release subtitles in Downloads and Bookmarks, falling back to static ellipsis when reduced motion is enabled.

### Changed

- [win/mac/linux] Grouped tracks from the same release under a single album row in Downloads across Search, Add link, link imports, and Bookmarks, displaying the artist and partial track count (`{Artist} · Album · X of Y tracks`) with tracks sorted in album disc/track order.
- [win/mac/linux] Merged additional tracks from the same release into existing matching non-playlist release rows across all queue states and upgraded partial rows in place when the full release is queued, skipping already-included tracks as duplicates.

### Fixed

- [win/mac/linux] Fixed the Downloads panel shifting horizontally when expanding or collapsing rows toggles the vertical scrollbar by reserving a thin scrollbar gutter (`scrollbar-gutter: stable` and `scrollbar-width: thin`, with an `overflow-y: scroll` fallback for older macOS and Linux WebKit builds).

### Compatibility

- [linux] Credential storage needs a persistent default collection in GNOME Keyring or a compatible Secret Service provider. The Debian package is the initial distribution format.
- [linux] The local Ubuntu 22.04 WSL test suite covers credential records, profile isolation, and the credential lifecycle against a private GNOME Keyring.

### Note

- These are unsigned binaries, your system may try to block it from executing. When prompted on Windows, click **Run Anyway**. On macOS go to Settings > Privacy & Security then scroll down to find **suonelo** and click **Open anyway**.
- There is a known issue with Windows wherein RTSS may cause webview2 to crash, as a workaround open up RTSS profile editor, add the executable file and set the app detection level to *None*.
- Each release will come with corresponding packages for Windows, macOS and Linux builds. Cross-check with SHA256SUMS.txt to verify your downloads.

## [1.0.10] - 2026-11-20

### Changed

- [win/mac] Show one row per album for artist discographies and playlists. Row actions affect that album, and a playlist still exports one M3U in the original track order, including repeats.
- [win/mac] Show outlined Remove buttons and icon-only file actions with tooltips. Center the file controls vertically and give them 12 px of spacing.

### Fixed

- [win/mac] Enable Open folder as soon as the first track is saved so each downloading release opens its own folder directly.
- [win/mac] Let release-level Retry recover failed files of any type, including timed-out lyrics, while keeping successfully saved files and the release's original file-type settings.

## Note

- These are unsigned binaries, your system may try to block it from executing. When prompted on Windows, click **Run Anyway**, on macOS go to Settings > Privacy Security then scroll down to find **suonelo** and click **Open anyway**.
- There is a known issue with Windows wherein RTSS may cause webview2 to crash, as a workaround open up RTSS profile editor, add the executable file and set the app detection level to *None*.
- Windows x64 portable ZIP and unsigned macOS Intel/Apple Silicon DMG. SHA256SUMS.txt covers both downloads.

## [1.0.9] - 2026-11-19

### Changed

- [win/mac] Repair missing FLAC audio checksums automatically and verify the tagged file before saving it.
- [win/mac] Fixed spacing and styling issues
- [win/mac] Added tooltips to release row buttons

### Removed

- [win/mac] Removed optional FLAC re-encoding, external FLAC tool setup, and the FLAC settings tab. Checksum repair retains the original encoded audio frames.

## [1.0.8] - 2026-11-18

### Changed

- Combined the Windows and macOS apps in one React and Rust codebase while preserving each platform's native webview and credential storage.
- Packaged Windows x64 as a portable ZIP with the app's profile stored beside the executable.
- Targeted Intel Macs with an x86_64 DMG that requires Rosetta on supported Apple silicon Macs.
