<!-- BEGIN:nextjs-agent-rules -->

## This is NOT the Next.js you know

This version has breaking changes — APIs, conventions, and file structure may all differ from your training data. Read the relevant guide in `node_modules/next/dist/docs/` (resolved from this file's directory; in monorepos the `next` package may not be visible from the repo root) before writing any code. Heed deprecation notices.

This block is written and re-added by `next dev` — verify at `node_modules/next/dist/server/lib/generate-agent-files.js`. Removing it from a diff only re-creates the uncommitted change; committing it with your work keeps the tree clean.

<!-- END:nextjs-agent-rules -->

## Standing instructions

When the user adds a standing instruction for this project, update this root `AGENTS.md` in the same task. Preserve existing instructions and follow applicable backup requirements.

## Codebase design and maintainability

Before writing, moving, or modifying any project source code, read **`docs/codebase-design.md`** and follow its architecture, layering, file/function size, cross-platform (`#[cfg]`), concurrency, CSS, and anti-duplication rules. Keep the codebase lean, intuitive, and strictly zero-regression.


## Local validation and GitHub publication

For each app source change, implement and validate locally.

1. Run the native build for the current host and tests appropriate to the changed behavior. On Windows, build and test Windows x64. Include focused checks for every affected feature and report the commands and results. If a required build or check fails or cannot run, keep the changes local and report the failure or missing prerequisite.
2. **Never push yourself. Only stage** files belonging to the requested change, and preserve unrelated working-tree changes. Do not commit or push unless explicitly requested by the user.
3. If the user explicitly requests a commit, use `arceenic` as both author and committer name and `361954788+arceenic@users.noreply.github.com` as both email addresses. Verify the resulting commit metadata. Use command-scoped Git configuration so the global identity is unaffected.
4. If the user explicitly requests pushing, verify `gh auth status` shows `arceenic` as the active GitHub account and verify Git's HTTPS credential used for the repository corresponds to that account. Resolve any mismatch before pushing.
5. When explicitly asked to commit, create commits through Git CLI with a concise subject and a short, informative body describing the change and relevant validation, and follow any more specific user instruction for the target branch or publication.

## Release versions and changelogs

- For every released build, increment the last released version's patch by exactly one: `X.Y.Z` → `X.Y.(Z+1)`. Read the latest released entry in `.\docs\CHANGELOG.md` to determine the next patch. Local checks and retries of an unreleased build retain its intended version.
- Before building a release, synchronize the application version in `package.json`, its application entries in `package-lock.json`, the package entry in `Cargo.toml` and `./Cargo.lock`, and `./tauri.conf.json`. Update versioned README references and artifact names. Dependency and toolchain versions are separate.
- Every delivered build must have a concise, informative, versioned entry in **`./docs\CHANGELOG.md`**. Before writing it, read **`./docs\changelog-guidelines.md`** and use its format. Record shipped changes and actual validation; retain earlier entries. Include the changelog with release deliverables.
- A release is ready to deliver when its executable/package version, manifests, changelog heading and artifact names agree, the entry describes that build, and the required checks have passed. Documentation/mockup-only work is recorded as such and becomes a shipped application feature only after production implementation.

Paths beginning `suonelo-staging\` above are relative to the wider parent workspace. From this project root, use `docs\CHANGELOG.md` and `docs\changelog-guidelines.md`; parent/sibling documentation is not authoritative.

## Mandatory full source backup

Before the first source/configuration/asset mutation of every coding task or independent change batch, create a NEW full project-source snapshot under `.\.agent-backups`, following **`.\docs\source-backup-guidelines.md`**. This includes file creation/deletion/renaming and generators, formatters or dependency commands that can change project inputs. Read-only investigation may precede capture.

Include all restorable source, configuration, lockfiles, scripts, required assets, documentation and agent instructions regardless of authorship. Exclude dependencies, generated output, release artifacts, previous backups, credentials/secrets and all personal profiles/data. Reopen and verify complete archive membership and SHA-256 hashes, extract into an isolated temporary directory and verify restoration, then recheck live inventory for concurrent changes BEFORE editing. Stop on any failure. Preserve earlier snapshots, report archive/hash and verification results, and never restore over the active tree automatically.

This supersedes the former affected-agent-generated-files-only rule. A snapshot is a prerequisite, not permission to edit. Documentation-only tasks need no full snapshot unless coupled to coding; backup-policy changes should themselves preserve the prior policy. Historical `#minimal-source-backups` links refer to this replacement rule.

## suonelo identity and workspace

The current app is lowercase **suonelo** and the canonical root is `~/Users/farouksusulan/my scripts/suonelo-staging`. Active docs, changelogs, templates, project-local dependencies and builds live under this root.