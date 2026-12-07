# v1.0.13 baseline validation

Baseline revision: `eb4d6d97d6bdab9f73b71d37151d228bfe4ce8eb` (application 1.0.12). Date: 2026-12-05, Asia/Dubai.

## Coordinator checks

| Command | Baseline result |
| --- | --- |
| `npm ci --no-audit --fetch-retries=1 --fetch-timeout=20000` | Passed outside the restricted sandbox; 71 locked packages installed. The initial sandboxed attempt stalled and was stopped. |
| `npm run build -- --webpack` | Passed; static export generated successfully with Next.js 16.4.5. |
| `npm run typecheck` | Passed. |
| `cargo check --locked --all-targets --target x86_64-pc-windows-msvc --manifest-path src-tauri/Cargo.toml` | Passed after generating the required frontend export. An earlier invocation without `out/` failed at `tauri::generate_context!()`; no source fix was required. |
| `cargo clippy --locked --all-targets --target x86_64-pc-windows-msvc --manifest-path src-tauri/Cargo.toml` | Exit 0; 23 existing production warnings and 26 test warnings including 23 duplicates. These are baseline findings, not silently fixed. |
| `cargo fmt --all --check --manifest-path src-tauri/Cargo.toml` | Exit 1; existing formatting differences throughout the repository. No formatter was applied. |
| `cargo test --locked --target x86_64-pc-windows-msvc --manifest-path src-tauri/Cargo.toml` | Passed: 207 passed, 13 ignored, 0 failed; test execution 41.92 seconds. |
| `cargo build --release --locked --target x86_64-pc-windows-msvc --manifest-path src-tauri/Cargo.toml --bin suonelo` | Passed; Windows x64 release executable built, 2 minutes 18 seconds. |
| `node scripts/check-ux.mjs` | Could not complete: both sandboxed and unsandboxed runs stalled without reporting any assertion result and were stopped. No browser baseline pass is claimed. |

There is no configured JavaScript lint script or frontend test runner in `package.json`. Clippy and TypeScript are the available configured/static checks; the existing browser harness is recorded separately above. Native check, lint, test and build logs are retained locally under `docs/new-features/v1.0.13/log/v1.0.13-baseline-logs/`.

## Starting state and backup

The starting working tree contained untracked `docs/coordinator-instructions.md` and `docs/new-features/`. Those supplied files are preserved and excluded from session commits. New audit and session documents created for this implementation are staged individually.

Before any project-input mutation, a full filesystem-based snapshot captured 337 source, configuration, lockfile, asset, documentation and instruction files, including ignored and untracked project inputs. Archive: `.agent-backups/20261205T132235Z-full-source-v1.0.13.zip`. SHA-256: `0021109e8a86989486927f05ae673672f2d00ca5d7a7693b4593f739658fcf88`.

Exact archive membership, unique safe paths, byte lengths, every SHA-256, isolated extraction/restoration, and a final live-tree inventory comparison passed. Dependencies, generated output, release artifacts, existing backups, secrets and user profiles/data were excluded. Existing backups and protected QA profiles were preserved. This immutable snapshot covers the single authorized 1.0.13 implementation batch and its normal iterations.

## Qualification boundary

See `baseline-audit-05122026.md` for the source-range audit, reproduced PCM defect, transition ownership, fixtures and physical measurement prerequisites. Compilation and automated baseline tests pass. Battery discharge, native renderer footprint/navigation, synchronized audible latency and independent digital sample equality remain unmeasured. Their absence does not prevent contract implementation, but must not be represented as a passed baseline or a qualified release. Conditional grid windowing and numerical renderer budgets require measured evidence.

Coordinator instructions take precedence over the feature plan's permission to overlap phases, so phases run sequentially. The existing Git identity already matches the required `arceenic` identity; command-scoped confirmation does not alter global configuration. The plan's MIT direction does not authorize changing existing application/dependency licensing or copying WaveFlow source.
