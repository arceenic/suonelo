# Suonelo Codebase Design & Maintainability Rules

> **Audience:** Every coding agent and developer working in `suonelo`.
> **Purpose:** Keep the backend and frontend intuitive, fast to navigate, and free of spaghetti, dead code, and cross-platform tangle over time.
>
> Read this document **before** writing, moving, or modifying source files.

---

## 1. Core Architectural Layers (Strict One-Way Dependencies)

Every dependency MUST flow strictly downward. Lower layers must **never** import from higher layers.

```text
Next.js UI (src/frontend/{app,components,lib,public}/)
   │  invoke / Channel / listen
   ▼
Thin Tauri IPC Layer (src/backend/commands/)
   │  validates IPC args, delegates immediately
   ▼
Application & Domain Services (app/, account/, explore/, lifecycle/, player/, queue/, search/, storage/, data_folder/, recovery/)
   │  owns business logic & state machines
   ▼
Media & External Providers (media/, qobuz/)
   │  binary codecs, tagging, HTTP APIs
   ▼
Platform, Vault & Diagnostics (platform/, vault/, diagnostics/)
   OS-specific FFI, Keychain/DPAPI/Secret Service, diagnostic shims
```

### Hard Rules
1. **No upward imports into `commands/`:** `app/`, `explore/`, `lifecycle/`, `player/`, `queue/`, `account/`, `media/`, `qobuz/`, `vault/`, and `storage/` MUST NEVER import types or functions from `crate::commands`. If a state type or helper is needed by both IPC and application startup/background tasks, it belongs in a domain module (e.g., `account/`, `queue/`), not `commands/`.
2. **Keep `commands/` thin:** A `#[tauri::command]` function should only extract state/args, run `blocking(...)` if needed, call a domain method, and return `Result<T>`. Never put multi-step business state machines, OS FFI (`ShellExecuteW`, `gio`, `/usr/bin/open`), or SQLite queries inside `commands/`.
3. **Keep `src/frontend/app/page.tsx` thin:** `page.tsx` composes layout and connects hooks to components. IPC subscriptions, polling, reducers, and multi-step workflows belong in `src/frontend/lib/use-*.ts` hooks.

---

## 2. File & Function Size Limits (Discoverability First)

A developer or agent should be able to locate any function in under 5 seconds from the directory tree alone.

| Scope | Target Size | Hard Split Trigger | What To Do When Triggered |
|---|---:|---:|---|
| Rust production file (excl. tests) | ≤ 350 lines | **600 lines** | Convert `foo.rs` into `foo/{mod, ...}.rs` along responsibility boundaries (DTOs, state/actions, scheduler, runner, validators). |
| Rust function | ≤ 60 lines | **100 lines** | Extract named helper functions with clear single responsibilities. |
| Inline `#[cfg(test)] mod tests` | ≤ 150 lines | **200 lines** | Move tests to a sibling `tests.rs` (`#[cfg(test)] mod tests;`) matching `src/backend/search/tests.rs`. |
| React component file | ≤ 200 lines | **300 lines** | Extract reusable primitives to `src/frontend/components/ui/`, stateful logic to `src/frontend/lib/use-*.ts`, and unrelated dialogs/panels to their own files. |
| CSS module (`src/frontend/app/styles/*.css`) | ≤ 350 lines | **500 lines** | Split by UI domain (`themes`, `shell`, `library`, `dialogs`, `search`, `settings`, `explore`, `player`). |

### Mandatory Placement Rules
- **Never put `#[cfg(test)]` in the middle of a file.** Tests go at the bottom of the file or in a sibling `tests.rs` so production code is never split in half.
- **One domain per file.** Do not dump unrelated dialogs, settings tabs, or IPC commands into a catch-all file.
- **Keep imports at the top of the file.** Never place `import` statements mid-file or at the bottom of a TypeScript/TSX file.
- **No wildcard `use super::*;` in submodule files.** Use explicit imports in non-test submodules so symbol provenance stays obvious.

---

## 3. Canonical Directory Map (Where New Code Goes)

### Repository Root & Shared Packaging
| Directory / File | Owns |
|---|---|
| `Cargo.toml`, `Cargo.lock` | Root Rust package manifest (`build = "src/build.rs"`, binaries in `src/backend/`) and locked dependency graph. |
| `tauri.conf.json`, `tauri.macos.conf.json`, `tauri.linux.conf.json` | Root Tauri application config & OS overlays (co-located beside `Cargo.toml` as required by `@tauri-apps/cli`). |
| `package.json`, `package-lock.json`, `tsconfig.json` | Root Node/TypeScript manifests invoking Next.js against `src/frontend` and Tauri against root `tauri.conf.json`. |
| `src/` | `backend/` (Rust), `frontend/` (Next.js), plus `build.rs`, `capabilities/`, `icons/`, `tests/`, and `deny*.toml`. |
| `scripts/` | Cross-platform build, packaging (`build-portable.ps1`, `package-portable.ps1`, `build-macos*.sh`, `build-linux.sh`), privacy checks, source backup (`backup-source.py`), cleanup, and frontend contract tests (`test-*.mjs`). |
| `licenses/` | All third-party license texts and `ASSET-NOTICES.md`. |
| `docs/` | Architecture rules, `CHANGELOG.md`, guidelines, and feature documentation. |

### Rust Backend (`src/backend/`)
| Directory / File | Owns | Must NOT Contain |
|---|---|---|
| `commands/{queue,bookmarks,settings,account,search,explore,player,system}.rs` | Thin `#[tauri::command]` wrappers only. | Business state machines, Win32/AppKit/GIO FFI, SQLite SQL. |
| `app/` | Application root `App`, `AppState`, startup/shutdown orchestration, bookmarks, and event emitters. | Direct Tauri command attributes. |
| `account/{mod,linux}.rs` | Account validation, confirmation, vault reset, activation lifecycle. | Tauri command attributes. |
| `explore/` | Explore feeds, session caching, adaptive artwork service/store/worker/protocol, and opt-in background prefetch. | Direct Tauri command attributes. |
| `lifecycle/` | Window visibility, OS suspend/resume power lifecycle, and speculative task admission. | UI/CSS concerns. |
| `player/` | Built-in audio decoder, gapless transport, exclusive/shared OS output backends (`windows`, `macos`, `linux`), and artwork/lyrics helpers. | Qobuz catalog HTTP code. |
| `queue/{mod,dto,telemetry,actions,playlists,scheduler,planning,runner,journal}.rs` | Queue DTOs, state transitions, playlist coordination, scheduling, planning, transfer execution, and crash-safe checkpoints. | Unrelated OS shell helpers or raw SQLite schema code. |
| `media/{mod,audio/,assets/,codec/,explore_artwork/,jpeg_rows,metadata,output_store,playlist,template,thumbnail}` | Audio/asset download, binary inspection/repair, FLAC/JPEG (`jpegli`) encoding, tagging, atomic staging, receipts, templates, thumbnails. | Qobuz auth/session flows. |
| `qobuz/{mod,auth/,stream/,explore,hosted,lyrics,resources,search,url}` | Qobuz API client, auth/bundle discovery, signing, stream negotiation, featured/catalog parsing, lyrics. | Direct UI/IPC types or OS shell launchers. |
| `search/{mod,activity,rank,recent,suggest,submit,tests}.rs` | Catalog search orchestration, ranking, activity scoring, recent queries, suggestions, submission. | Direct Tauri command attributes. |
| `storage/{mod,settings,...}` & `data_folder/` | SQLite initialization, WAL config, migrations, settings/bookmark persistence, and data-folder relocation/locking. | Per-call `Connection::open()` loops. |
| `vault/{mod,windows,macos,linux}.rs` | Credential storage & OS secret backends (DPAPI, Keychain, Secret Service). | Interleaved 3-OS `#[cfg]` spaghetti in one file. |
| `platform/{mod,shell,paths,power/,windows,macos,macos_webview}.rs` | All OS-specific shell openers, profile paths, power hooks, startup checks, Win32/ObjC/GIO FFI. | Domain business rules. |
| `diagnostics/{mod,preload,compat_guard}.rs` | Feature-gated diagnostic/prototype harnesses with zero-cost no-op shims for default builds. | Scattered `#[cfg(feature = ...)]` gates inside `main.rs` or `commands/`. |

### Next.js Frontend (`src/frontend/`)
| Directory / File | Owns |
|---|---|
| `src/frontend/next.config.ts`, `postcss.config.mjs`, `tsconfig.json` | Next.js static export (`src/frontend/out`), PostCSS/Tailwind, and frontend TypeScript config. |
| `src/frontend/app/layout.tsx`, `src/frontend/app/page.tsx` | Document root and thin top-level layout composition. |
| `src/frontend/app/styles/*.css` (imported by `src/frontend/app/globals.css`) | Ordered domain stylesheets (`themes`, `base`, `shell`, `library`, `dialogs`, `search`, `settings`, `explore`, `player`). |
| `src/frontend/components/*.tsx` | Feature-scoped UI panels and dialogs (one domain per file). |
| `src/frontend/components/ui/*.tsx` | Generic, domain-agnostic UI primitives and animation helpers. |
| `src/frontend/lib/ipc-types.ts` | All TypeScript DTOs mirroring Rust `#[serde]` wire contracts. |
| `src/frontend/lib/desktop.ts` | Domain-grouped Tauri `invoke` wrappers and error helpers (re-exporting types from `ipc-types.ts`). |
| `src/frontend/lib/use-*.ts` | Stateful React hooks (`use-app`, `use-queue`, `use-account`, `use-settings`, `use-explore`, `use-explore-artwork`, `use-artwork-slot`, `use-audio-player`, `use-catalog-search`, `use-link-import`). |
| `src/frontend/public/` | Static frontend assets. |

---

## 4. Cross-Platform (`#[cfg]`) Discipline

1. **Separate OS backends by file, not inline `#[cfg]` soup.** When a module has non-trivial Windows, macOS, and Linux implementations, put each OS in its own file (`windows.rs`, `macos.rs`, `linux.rs`) behind a clean platform-agnostic interface in `mod.rs`.
2. **No impossible or redundant `#[cfg]` attributes.** Never nest `#[cfg(target_os = "macos")]` inside a `#[cfg(windows)]` module, and never repeat an outer module's `#[cfg]` on every inner item.
3. **Expose no-op shims for feature-gated code.** When adding an optional Cargo feature (like `preload-prototype`), provide inline no-op shims in its own module when the feature is off so callers (`main.rs`, `commands/`) stay free of repetitive `#[cfg(feature = ...)]` blocks.
4. **Check CI-pinned paths before moving OS files or tests.** Before renaming/moving any file or test, check `.github/workflows/*.yml`, `scripts/check-windows-ci-artifact.py`, and self-exec test filters (such as `vault::linux::tests::isolated_provider_lifecycle` in `linux-ci.yml` and `profile_migration::crash_wal_tests::wal_fixture_child` in `profile_migration.rs`).

---

## 5. Single Source of Truth (Anti-Duplication Rules)

Before writing a helper, search the codebase for an existing one. The following concerns MUST have **exactly one** canonical implementation:

- **HTTPS & Qobuz URL validation:** Always call the shared URL validator (HTTPS-only, non-empty host, no embedded credentials, `qobuz.com` / `*.qobuz.com` check). Never write an inline `Url::parse` security check.
- **OS shell / folder / URL opening:** Always call `platform::shell`. Never write another `ShellExecuteW`, `/usr/bin/open`, or `gio::AppInfo` block.
- **Path lookup case-folding & symlink/reparse-point safety:** Always call the shared helpers in `platform::paths` and `media::output_store` (and preserve raw-byte `PathBuf` keys on Linux where non-UTF-8 paths must remain distinct). Never replace component-wise `safe_directory` checks with `fs::create_dir_all`.
- **Credential & ID validation:** Reuse `valid_app_id`, `valid_token`, and `verified_identity` unconditionally across all OSes.
- **HTTP `429 Retry-After` and secret zeroization:** Use shared helpers; always use `Zeroize` / `Zeroizing` when handling or overwriting tokens/secrets.
- **Frontend IPC errors:** Always use `errorCode()` / `errorMessage()` from `src/frontend/lib/desktop.ts` instead of hand-rolling `"code" in error`.

---

## 6. Concurrency, Locking & Performance Hygiene (Rust)

1. **Strict lock hierarchy (never invert):**
   `App::vault_operations` (async) → `App::state` (`std::sync::Mutex`) → `Recovery::state` (`std::sync::Mutex`) or `Media::fields` (`std::sync::Mutex`).
   Never acquire `App::state` from inside a callback while `Recovery::state` or `Media::fields` is locked.
2. **Never hold `std::sync::Mutex` across `.await`, network I/O, or slow FS checks.** Release `app.state()` before awaiting, calling `Path::is_dir()` on user/network paths, or running unrelated background work.
3. **Never lock global state on per-chunk hot paths.** Network stream read loops (`chunk()`) must use lock-free atomics (`AtomicU64`) or throttled updates — never acquire `app.state()` per 8–16 KB chunk.
4. **No unconditional idle polling.** Background schedulers must sleep on `tokio::sync::Notify` + cancellation when idle; only run periodic timers while work, speed decay, or cooldown timers are active.
5. **No per-query `Connection::open()` or per-call `Regex::new()`.** Reuse the persistent WAL SQLite connection with `prepare_cached`, and hoist every constant regex into `static ...: LazyLock<Regex>`.
6. **Avoid hot-path deep cloning.** Share large immutable strings/blobs (e.g., base64 thumbnails) via `Arc<str>`, check subscriber count before cloning broadcast events, and never clone full snapshots just to read keys or scalar counters.
7. **Always guard async completions with `generation` / `attempt` checks.** Any async task writing back to queue state must verify `job.generation == task.generation` and monotonic `attempt` numbers.

---

## 7. Frontend, React & CSS Hygiene

1. **Isolate high-frequency updates.** State that ticks multiple times per second (`bytesPerSecond`, per-file progress) must not trigger full-app re-renders. Memoize derived counts (`useMemo`), list row components (`React.memo`), and action handler props (`useCallback`).
2. **Do not run heavy hook work inside closed modals.** Guard or unmount modal internals when `open === false` so closed dialogs never run `Set`/`Map`/filter work on background ticks.
3. **Use precise `useEffect` dependencies.** Never attach global listeners or trigger IPC previews on broad changing objects (`settings`, `settings.revision`) when only specific fields are needed. Always add an in-flight guard to any `setInterval` polling loop.
4. **Edit CSS in place — never append "Round N" override blocks.** When changing a component's styling or theme tokens, update the existing rule inside the owning `src/frontend/app/styles/*.css` file. Keep exactly **one** block per `[data-theme=...]` in `themes.css` and consolidate `@media (prefers-reduced-motion: reduce)` rules.
5. **Respect runtime & test CSS contracts.** Never remove `@base-ui/react` / `@radix-ui/react-progress` `data-*` selectors or CSS variables, and never remove hook classes asserted by `scripts/check-ux.*.mjs` (`.genre-trigger`, `.search-sort`, `.sr-only`, `data-action`, `data-setting`, exact `.suonelo-logo` / `.top` dimensions).

---

## 8. Dead Code, Dependencies & Pre-Completion Checklist

Keep the codebase lean on every single PR — do not leave cleanup for "later."

- **No dead code:** Delete unused imports, props, CSS rules, IPC wrappers, and unreachable match arms immediately when replacing a feature. Narrow visibility (`pub(crate)` / `pub(super)` / private) so `rustc`'s `dead_code` lint stays effective.
- **No unused dependencies or Cargo features:** Before adding a package or Cargo feature, confirm it is genuinely needed; when removing a feature's last caller, remove the package/feature and commit the updated lockfile (`package-lock.json` / `Cargo.lock`).
- **Keep legacy compatibility intentional and documented:** Any shim kept for older profiles, SQLite migrations, or receipt compatibility MUST have a 1-line comment explaining what version/format it preserves and a unit test guarding it.

### Quick Pre-Handoff Checklist for Coding Agents
1. Did I place new code in the right layer and directory per Section 1 & Section 3 (no `app/` → `commands/` imports)?
2. Are all modified/created files and functions within Section 2 size guidelines, with no mid-file `#[cfg(test)]` blocks?
3. Did I avoid copy-pasting URL/path/shell/credential/CSS logic that already has a canonical helper?
4. Are all new `Regex` patterns in `LazyLock<Regex>`, with zero `Connection::open()` loops and zero global locks per chunk?
5. Are all `#[cfg]` attributes clean, non-redundant, and verified against Windows, macOS, and Linux CI invariants?
6. Did I edit existing CSS rules in place rather than appending override blocks?
7. Did I remove any imports, props, CSS selectors, or dependencies made obsolete by my change?
8. Do `npm run typecheck`, `npm run build`, `cargo check --locked --all-targets`, and `cargo test --locked` pass cleanly?
