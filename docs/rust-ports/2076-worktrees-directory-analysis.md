# X547 `worktreesDirectory.ts` — Rust port analysis

Snapshot: `origin/main` `60bb93274` (2026-12-19). Issue: #2076. Target: `rust/crates/ortresd/src/worktrees_directory.rs`. Worktree started at `c7ff95224`; branch `feat/2076-worktrees-directory` created from `origin/main`.

**Result: BLOCKED by the open umbrella dependencies #1021 and #1134.** Per the issue's step 1, this branch is docs-only; no Rust code is drafted.

## Dependency status

| Dependency                               | State                   | Evidence on `origin/main`                                                                                                                                                                     | Impact                                             |
| ---------------------------------------- | ----------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------- |
| #1944 X794 `HostProcess.ts`              | **CLOSED** (2026-12-18) | `rust/crates/ortres-shared/src/host_process.rs` exports `home_directory()` / `environment()` etc.                                                                                             | Available.                                         |
| #1021 F7 `config.ts`                     | **OPEN**                | No generated `ServerConfig` in `ortresd`. `worktreesDirectory.ts` reads `serverConfig.worktreesDir`; TS config derives `worktreesDir: join(baseDir, "worktrees")`.                            | **Blocks `makeIsManagedWorktreePath`.**            |
| #1134 S30 `ServerSecretStore` / settings | **OPEN**                | `server_settings.rs` has `get_settings(path, managed_policy, client)` and plain settings decode (#1131 closed), but the TS import is marked "covered by #1134, #1131" and #1134 remains open. | **Blocks the settings-driven managed path check.** |

Imports marked already available in the issue are present: `ortres_paths::expand_home_path` in `rust/crates/ortres-paths/src/lib.rs` matches the TS `expandHomePath` (`~` and `~/`/`~\`, otherwise returned unchanged).

## Declarations in scope checklist

All declarations in `apps/server/src/worktreesDirectory.ts` (97 lines):

- `resolveWorktreesDirectory(setting, defaultDir, path, home): string | null` (lines 11-22) — **NOT DONE (BLOCKED by gate; pure function ready once unblocked)**:
  - `setting === ""` returns `defaultDir` (even if it is relative; no validation).
  - `expanded = expandHomePath(setting, home)`; if `!path.isAbsolute(expanded)` return `null`.
  - `resolved = path.resolve(expanded)`; return `null` when `isFilesystemRoot(resolved, path)` else `resolved`.
  - Rust mapping: `fn resolve_worktrees_directory(setting: &str, default_dir: &str, path: &impl PathApi, home: &str) -> Option<String>`; must preserve Node `path.resolve` normalization and platform-specific `dirname`/root rules. `path` is the Effect `Path.Path` service (platform-aware), not always the host platform in tests.
- `isFilesystemRoot(directory, path): boolean` (lines 25-27) — **NOT DONE (BLOCKED)**: `path.dirname(directory) === directory`. Comment notes callers re-check after resolving symlinks because a link can point at a root. `/` -> dirname `/` true; `C:\` on win32 -> `C:\` true; `/a` -> `/` false; relative `a` -> dirname `.` false.
- `managedWorktreesDirectories(settings, defaultDir, path, home): ReadonlyArray<string>` (lines 29-44) — **NOT DONE (BLOCKED)**: JS `Set` seeded with `defaultDir`, then iterates `[settings.worktreesDirectory, ...settings.previousWorktreesDirectories]`, adds each non-null resolved directory, and returns insertion-ordered unique entries. Deduplication is by exact resolved string.
- `makeIsManagedWorktreePath` (lines 47-97) — **NOT DONE (BLOCKED)**: Effect generator producing `isManagedWorktreePath(worktreePath)` with captured FileSystem, Path, ServerConfig, ServerSettings services.
  - `realLocation(target)`: recursively `fileSystem.realPath(target)`; on any failure compute `parent = path.dirname(target)`; if `parent === target` succeed with `target`; otherwise recurse on parent and join `real + basename(target)`. Rust needs a recursive real-path helper with injected filesystem operations; `std::fs::canonicalize` alone is not equivalent because it fails on missing leaf components and does not follow the exact nearest-existing-ancestor fallback.
  - Handler: reject non-absolute `worktreePath` (`false`); reject non-normalized paths where `path.resolve(worktreePath) !== worktreePath` (`false`); read settings via `serverSettings.getSettings`, falling back on failure to `{ worktreesDirectory: "", previousWorktreesDirectories: [] }`.
  - Compute `roots = Effect.forEach(managedWorktreesDirectories(settings, serverConfig.worktreesDir, path, await HostProcess.HomeDirectory), realLocation)` and `candidate = realLocation(worktreePath)`.
  - Match when any root: is not a filesystem root, `relative = path.relative(root, candidate)` is not absolute, `relative.split(path.sep)` has exactly 2 segments, and every segment is neither `""` nor `".."`. On Windows different drives make `path.relative` absolute, so the check returns `false`.
  - Note: `rust/crates/ortresd/src/git_worktree_run.rs` already has a private/local `resolveWorktreesDirectory`-like validation (`worktrees_directory`, `default_worktrees_dir`, `expand_home_path`) inside its own options; it is not the exported module and does not provide `makeIsManagedWorktreePath`.

## Tests

`worktreesDirectory.test.ts` does **not** exist (TS cases: 0, Rust cases: 0; no TS test to run). When unblocked, write branch-based Rust tests using values from the code:

- `resolveWorktreesDirectory`: `""` returns `defaultDir`; relative setting -> `None`; `~` and `~/x` expand against `home`; absolute path normalizes and resolves; filesystem root `/` or drive root -> `None`.
- `isFilesystemRoot`: root and non-root directories on posix/win32 path semantics.
- `managedWorktreesDirectories`: default seed, dedupes default/current/previous, skips invalid (relative/root) entries, preserves insertion order.
- `makeIsManagedWorktreePath`: rejects relative path; rejects unnormalized path (`/root/repo/../repo/branch`); accepts normalized `root/repo/branch` only for managed roots; rejects 1- or 3-segment relative paths; rejects `..` segments; real-path fallback through existing ancestor for a missing branch folder; symlink pointing to filesystem root rejected; settings read failure uses empty setting + default root; `ServerConfig.worktreesDir` absent/config injection blocked by #1021.

## Blockers and questions

1. **#1021 F7 `config.ts` is OPEN**: `ServerConfig.worktreesDir` (`join(baseDir, "worktrees")`) and the config service shape are not ported; do not invent a config struct.
2. **#1134 is OPEN**: `ServerSettingsService.getSettings` boundary and its failure fallback cannot be wired to the ported settings answer yet. `server_settings::get_settings` exists but is a lower-level file answer helper, not the service.
3. **Path service / FileSystem service injection**: the TS functions take Effect `Path.Path` and `FileSystem.FileSystem`. Follow existing Rust port conventions (native `std::path` helpers or injected closures) when the dependencies land; keep platform-aware behavior for tests that run win32/posix semantics on a host.
4. **No TS tests exist**, so only branch-derived Rust tests are required; no TS test count to match.
5. When unblocked, allowed files remain only `rust/crates/ortresd/src/worktrees_directory.rs` and the `mod worktrees_directory;` line in `rust/crates/ortresd/src/main.rs`. Verify with `cd rust && cargo fmt --check`, `cargo clippy --workspace -- -D warnings`, `cargo test -p ortresd`.

— Ortres
