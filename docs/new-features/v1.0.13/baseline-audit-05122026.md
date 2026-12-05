# suonelo 1.0.13 baseline source audit

Date: 2026-12-05 (Asia/Dubai). Owner: **Phase 01A: Audit baseline evidence**. Intended effort: **high**.

**Status: Complete for the audit only. Physical baseline and release qualification remain pending.** This report records read-only source investigation and a temporary standalone packing probe. It does not record or claim the coordinator's application build, type-check, lint, or test results; those are recorded separately.

## Scope and preservation

- Read `agents.md`, `docs/codebase-design.md`, `docs/coordinator-instructions.md`, the 1.0.13 index, and all five indexed reports.
- Resolved the cited source ranges against suonelo revision `eb4d6d97d6bdab9f73b71d37151d228bfe4ce8eb` and WaveFlow revision `c6181f24ae13ef24fcb0465cfb194210f288825a`. Both local repository HEADs matched their recorded revisions.
- Used WaveFlow only as a reference for inspecting the documented architecture. **No WaveFlow code was imported or copied into suonelo.**
- Accessed no personal profile, credentials, or account data. Did not suspend the system, disconnect the network or devices, interrupt playback, or change the application.
- The audit changed no existing files. Its sole persistent deliverable is this new Markdown report. The standalone probe generated an executable in an isolated temporary directory and removed that directory afterward.
- No staging, commit, or push was performed by the audit subagent. The original untracked planning documents were preserved.

The coordinator supplied a verified pre-edit snapshot: `.agent-backups/20261205T132235Z-full-source-v1.0.13.zip`, containing 337 source files. Its SHA-256 is `0021109e8a86989486927f05ae673672f2d00ca5d7a7693b4593f739658fcf88`. Archive verification belongs to the coordinator; it was not repeated by this audit.

## Source references and complexity ratings

A Python script parsed Markdown source links and used `git show REVISION:PATH` to load the recorded versions. It checked that every cited file existed and each line range was valid. All **146 ranged-reference occurrences**, representing **140 unique ranges across 57 source files**, resolved. No file, anchor, revision, or range-bound failure was found.

| Document | Ranged-reference occurrences | Complexity ratings |
| --- | ---: | ---: |
| `01-explore-webview-memory.md` | 38 | 9 |
| `02-sleep-and-idle-power.md` | 13 | 14 |
| `03-seeking-and-volume.md` | 50 | 15 |
| `04-exclusive-output-and-bit-perfect-playback.md` | 31 | 21 |
| `05-adaptive-explore-artwork.md` | 14 | 16 |
| `index.md` | 0 | 3 |
| **Total** | **146** | **78** |

All five reports are indexed. Every actionable numbered list, bullet, and rated verification-table task has exactly one lowercase `low`, `medium`, or `high` rating. Requirements and descriptive evidence tables are not additional unrated implementation tasks.

This is a source-resolution check, not evidence that runtime or hardware acceptance criteria have passed. Inspection of the relevant code also confirms the following documented implementation issues at the baseline revision:

- `player/worker.rs:60-83` ignores the sink's accepted-frame count and publishes decoder progress. A short write can therefore lose the unaccepted tail and overstate audible position.
- `lib/use-explore.ts:186-204` compares two values captured by the same callback, then unconditionally removes the in-flight key. This does not protect a cleared cache from a stale account-generation completion.
- `explore/session.rs:72-93` returns the accumulated cached feed by cloning all items, rather than a bounded first-page slice.
- `queue/scheduler.rs:149-156` treats every unfinished job as a reason for a 200 ms periodic tick, including blocked work.
- `player/output/macos.rs:219-234` applies input scope to the current-device setter. The negotiation chain at lines 242-250 loses stage-specific errors.
- `player/output/macos.rs:102-118,163-179` retains a previous physical format only after mutation and does not capture the original nominal rate before the rate switch.
- `player/output/mod.rs:154-169` constructs displayed signal-path fields from requested source metadata rather than an accepted device descriptor.

All source paths in the preceding list are relative to `src-tauri/src/` except the explicit frontend `lib/` path.

## Reproduced low-aligned sample-packing defect

The audit extracted the exact production frame/target definitions, `write_pcm_bytes`, and its helper functions from `src-tauri/src/player/output/mod.rs`. It compiled them from standard input with `rustc --edition=2024` into a temporary executable. No production source was edited. The probe supplied signed 16-bit mono samples at unity gain and decoded the packed output independently.

| Source sample | Expected valid 24-bit value | Packed 24-bit result | Low-aligned 24-in-32 result |
| ---: | ---: | ---: | ---: |
| 1 | 256 | 256 | 1 |
| -1 | -256 | -256 | -1 |
| 32,767 | 8,388,352 | 8,388,352 | 32,767 |
| -32,768 | -8,388,608 | -8,388,608 | -32,768 |

Compilation and execution both returned exit code **0**. All four low-aligned outputs reproduced the documented 1/256-amplitude defect. This confirms production packing behavior up to this software boundary; it does not prove which format any physical DAC negotiated.

The existing `player/tests.rs:103-126` test covers packed 24-bit widening and unity gain on integer output, but does not cover low-aligned 16-to-24-bit widening.

## Transition ownership and acceptance

| Transition | Single coordinating owner | Dependencies and acceptance check |
| --- | --- | --- |
| Seek | Report 03 transport | The UI previews the target and commits once. Transport orders track, session, and seek generations; rejects superseded work; flushes stale PCM; seeks to the actual source frame; primes the matching generation; and keeps paused seeks silent. Test superseded and failed seeks, pause after a short write, output-switch races, target landing, and presentation timing. |
| Gain | Report 03 render/control path | Report 04's negotiated mode determines whether processing is allowed. Use a lightweight transient acknowledgement and one gain owner; preserve saved shared gain; verify a monotonic ramp, one final persisted value, no double attenuation, and unchanged exact-path samples. |
| Track boundary | Report 03 transport | Queue revision and track identity validate prepared work. Compatible frames meet at their presentation boundary; incompatible streams request Report 04 negotiation. Capture channel-distinct markers to prove no missing, repeated, or reordered frames. |
| Sleep/wake | Report 02 lifecycle service | One cycle generation closes admission, obtains Report 03's audible checkpoint, releases Report 04's session, and cancels Report 05 speculative work. Wake reconciles once and restores paused. Verify duplicate-event safety, preserved user pauses and receipts, released device access, and rejection of stale completions. |

Report 05 owns artwork production, cache publication, opaque serving, and width variants. Report 01 owns renderer retention and warm navigation. Neither should independently implement another sleep coordinator or transport clock.

## Retained fixture values and known coverage

The existing codec fixture provenance documents original synthetic PCM encoded with Xiph FLAC 1.5.0. Each codec fixture contains **217 sample frames**: 192 silent frames followed by signed extrema and channel-distinct low-level samples. For frame `i >= 192`, channel `c` selects `(i + c) % 4` from `[-2^(bits-1), 2^(bits-1)-1, -11-c, 17+3*c]`. Fixtures use 192-frame blocks and no seek table.

| Bit depth | Channels | Independent reference PCM MD5 |
| --- | --- | --- |
| 16 | 1 | `1fd770320c52f215e3ffe2d0e319e16c` |
| 16 | 2 | `b88837a2bd25079d0f84f1ccbedcc68a` |
| 24 | 1 | `6d64d638fe26069070fb465a4de2f3ae` |
| 24 | 2 | `5531b62ab748756b346ee02cbbf5d301` |

The audit calculated SHA-256 hashes of all 15 existing FLAC files without changing them. Representative identities for subsequent comparisons are:

| Fixture | Bytes | SHA-256 |
| --- | ---: | --- |
| `codec-16-44100-1.flac` | 155 | `3041d21b4ee284a47bcb81cb2034e0ef79d2998515b84dca225501b74b228363` |
| `codec-16-44100-2.flac` | 202 | `aa486080da1befd87fc106bc621ecd8e1f03ceaaa6bfc6a30db98357b23760e6` |
| `codec-24-192000-2.flac` | 259 | `409a9f389fdb4006c5318189c1de2079ea83ae1f09ef4c60a5e9c7c578518c1c` |
| `pipeline-pcm16-mono.flac` | 139 | `042cdd2a1b94388ef756521defabaab1ff5b9173b29b4dbdabeeb5732fc82de6` |

The test-source inspection established these existing cases; it does not claim those application tests were executed by this audit:

- Fixture FLAC seek targets: `0, 1, 109, 216` frames.
- Synthetic 32,768-frame stereo/24-bit/48 kHz multi-block FLAC targets: `0, 4096, 12345, 28999`.
- Synthetic 35,123-frame uneven-block FLAC targets: `0, 1500, 8192, 19999, 34500`.
- Synthetic MP3 targets: `0, 1152, 2500, 5760, 11000`. Its source is MPEG1 Layer III **CBR 128 kbps/44.1 kHz mono**, not the plan's additional long VBR MP3 qualification case.

Report 05's historical artwork probe used RGB PNG widths **512, 1200, 4096**, channels derived from `x/4`, `y/4`, and `(x+y)/7` modulo 256, the complete album width ladder, Q85/4:2:0, sequential scans, fixed Huffman tables, one worker, and three iterations. Its historical maximum complete-set times are **6.65, 12.09, and 86.53 ms**. These values were retained from the supplied report and were **not remeasured** by this audit. The probe omitted orientation, ICC conversion, alpha, cancellation strips, SQLite, playlist variants, real-cover fidelity, and other CPUs.

## Host inventory and commands

| Check | Actual result |
| --- | --- |
| `git rev-parse HEAD` in both repositories | Passed; matched the two recorded revisions. |
| Python Markdown/source-range and complexity audit using `git show` | Passed; counts and results above. |
| Python fixture size/SHA-256 inventory | Passed; 15 FLAC files read and hashed. |
| Standalone exact-production packing probe using `rustc --edition=2024` | Compilation and execution returned 0; reproduced the defect above. Temporary output removed. |
| `[Environment]::OSVersion.VersionString` | Reported `Microsoft Windows NT 10.0.26300.0`. |
| `[Environment]::Is64BitOperatingSystem` | Reported `True`. |
| Windows version registry reads | Reported DisplayVersion `26H2`, CurrentBuild `26300`, UBR `10075`; ProductName string `Windows 10 Home`. These are raw registry values rather than an inferred marketing edition. |
| Processor registry read | Reported `AMD Ryzen 5 7600X 6-Core Processor`. |
| CIM OS, CPU, battery, and sound-device queries | Could not run: access to a CIM resource was unavailable to this sandbox client. |
| `powercfg /a` | S3, Hibernate, and Fast Startup available. S0 Low Power Idle/Modern Standby unavailable. |
| `powercfg /requests` | Could not run: administrator privileges required. No elevation requested. |
| `git status --short` during the read-only audit | Only the original untracked coordinator instructions and planning directory were present. |

Battery presence and available DAC/capture capabilities were **not established**. A desktop-class CPU is not evidence that battery testing is impossible or that no external DAC exists. No active application's process was used as an attributed memory baseline.

## Open physical qualification gates

| Report | Evidence still required |
| --- | --- |
| 01: Explore footprint/navigation | Isolated seeded account/catalog and warm offline cache; at least three matched runs on WebView2 and WKWebView; attributed native/renderer/GPU memory; ten category circuits, long scrolling, detail/back, filtering, account switch, ten minutes hidden; 1x/2x visual quality and measured navigation p95. |
| 02: Sleep/idle power | Battery-powered Windows/macOS reference machines; matched app-closed/open repetitions; actual sleep residency and wake reasons; awake-idle counters; active-download/publication interruption; repeated duplicate-event recovery. This host uses traditional S3, so Modern Standby SleepStudy is not its appropriate primary trace. |
| 03: Seek/gain/clock | Synchronized output capture with device padding, accepted/rendered frames, audible timestamps, and underruns; long FLAC with/without seek tables and VBR MP3; at least 30 gestures per case; short/long queues and concurrent download/artwork load. The 50 ms gain and 100 ms seek p95 targets remain unmeasured. |
| 04: Output fidelity/ownership | Negotiated endpoint readback, competing-client access, independent transparent digital capture or bit-test receiver, native-rate and widening devices, fixed-rate/reduced-precision conversions, failure rollback, physical device loss, and macOS/ALSA execution. A fake sink cannot establish end-to-end digital equality. |
| 05: Artwork release gate | Candidate complete-set timing through orientation/color/alpha/encoding; both ladders and all required input classes; real-cover Q82/85/88 and chroma review; slowest supported Windows/macOS ARM64 reference machines and lower SIMD paths; concurrent audio/download load and the stated 250 ms maximum envelope. |

These gaps do not establish a source-code or contract-design blocker. They do prevent claiming the physical baseline, bit-perfect capture, power comparison, or release qualification has passed. Report 03 explicitly requests capture of its baseline **before replacing the worker**; source inspection and the packing probe do not waive that requirement. Required hardware evidence must stay open until measured or explicitly addressed by the project owner.

## Conflicts and assumptions

- **Git identity:** coordinator instructions preserve the existing identity, while `agents.md` requires `arceenic` and the specified noreply email. The coordinator's initial inventory showed that identity already matches. There is no effective identity change to resolve in this audit.
- **Phase scheduling:** the plan permits Explore integration alongside the engine rebuild; coordinator instructions require sequential phases. Following coordinator ordering changes scheduling, not specified product behavior.
- **Licensing wording:** Report 03 refers to an MIT direction, while current `ASSET-NOTICES.md` declares the application GPL-3.0-or-later and lists existing jpegli AGPL licensing. This audit makes no licensing change. Independent implementation avoids importing WaveFlow source; dependency and distribution licensing should retain the existing explicit notices unless separately changed.
- **Conditional windowing:** Report 01 makes grid windowing conditional on measured active-shelf growth. Static retention findings alone do not establish a renderer memory budget or justify claiming measured savings.
- **Remaining platform evidence:** this audit ran on Windows only. No macOS, ARM64, ALSA, battery, digital-capture, or visual-quality result is implied by successful source-resolution checks.

No requirement conflict was found that changes the agreed seek, gain, fallback, suspend/wake, or Explore behavior. Hardware prerequisites and unmeasured acceptance evidence are recorded as pending, not silently waived.
