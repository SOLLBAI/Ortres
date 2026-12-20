# X393 `HarnessDiscovery.ts` (lines 1–322) — Rust port analysis

Snapshot: `origin/main` at `60bb93274` (2026-12-19). Issue: #2253. Target: `rust/crates/ortresd/src/provider/harness_discovery/mod.rs` (the issue names `mod.rs`; the manager brief's `harness_discovery.rs` is superseded by the issue's Files section). The worktree started at `c7ff95224` and the branch `feat/2253-harness-discovery` was created from `origin/main`.

**Result: BLOCKED by declared dependency issues still open and by contract types that are not generated.** This branch is docs-only; no Rust code is drafted. Per the issue's step 1 and the manager's fallback rule, the blocker is documented here and on #2253.

## Dependency status

| Dependency                      | Issue state             | PR / code evidence on `origin/main`                                                                                                                                                                                                                                                                                     | Used by lines 1–322?                                                                    |
| ------------------------------- | ----------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------- |
| #1944 X794 `HostProcess.ts`     | **CLOSED** (2026-12-18) | `rust/crates/ortres-shared/src/host_process.rs` exists with `platform`, `architecture`, `home_directory`, `environment`, `is_windows`, etc.                                                                                                                                                                             | Import only (TS line 9); first use is line 410 (`HostProcess.Platform`), outside 1–322. |
| #2120 X847 `shell.ts` 1–304     | **CLOSED** (2026-12-18) | `rust/crates/ortres-shared/src/shell/mod.rs` exists with shared shell types/constants.                                                                                                                                                                                                                                  | Import only (TS line 10); uses are lines 415 and 501, outside 1–322.                    |
| #2188 X848 `shell.ts` 305–604   | **OPEN**                | PR #3181 merged 2026-12-18; `windows_environment_value_command.rs` exists on `origin/main`, but `shell/mod.rs` declares only `pub mod resolve_command_path;`, so this module is not wired/compiled.                                                                                                                     | No direct use in 1–322.                                                                 |
| #2189 X849 `shell.ts` 605–926   | **OPEN**                | PR #3186 was **CLOSED without merge** (2026-12-18). `command_resolution_cache_max_entries.rs` exists on `origin/main` but is not declared in `shell/mod.rs`.                                                                                                                                                            | No direct use in 1–322.                                                                 |
| #2190 X850 `shell.ts` 927–1236  | **CLOSED** (2026-12-18) | PR #3200 merged; `resolve_command_path.rs` exists and is declared in `shell/mod.rs`. It exports `prefer_git_for_windows_binary`, `git_for_windows_bash`, `npm_shim_executable`, `runs_git_without_console`; the issue's `resolveCommandPath` / `resolveCommandPaths` functions are not present as `pub fn` exports yet. | No direct use in 1–322.                                                                 |
| #2191 X851 `shell.ts` 1237–1390 | **OPEN**                | PR #3189 merged 2026-12-18; `is_command_available.rs` exists on `origin/main`, but `shell/mod.rs` declares only `pub mod resolve_command_path;`, not this module.                                                                                                                                                       | No direct use in 1–322.                                                                 |

The issue rule says to stop and report `BLOCKED` if any declared dependency box is not merged. Three issues (#2188, #2189, #2191) remain open, #2189's PR was closed unmerged, and the corresponding Rust files are not wired into `shell/mod.rs`. Although lines 1–322 do not call those helpers directly, the declared dependency gate fails; #2190's required `resolve_command_path(s)` exports are also absent if later parts need them.

## Contract types not generated

`HarnessDiscovery` and `HarnessCatalogueEntry` reference contract types from `@ortres/contracts` (`harness.ts`, `providerInstance.ts`):

- `HarnessDiscoveryInput`, `HarnessDiscoveryResult`, `DiscoveredHarness`, `HarnessInstall`, `HarnessAcpSupport`
- `ProviderDriverKind` (branded slug), used by `HarnessCatalogueEntry.driver` via `ProviderDriverKind.make(...)`

`rust/crates/ortres-types/src` currently contains only `filesystem`, `lib`, `methods`, `orchestration`, `peer_links`, `preview`, `projects`, `pull_requests`, `server`, `vcs`. None of the harness types above are generated. `rust/crates/ortres-orchestration/src/provider_session_transition_policy.rs` has a hand-written enum named `ProviderDriverKind`, which is a different domain type and must not be substituted. The issue says to use generated contract types and list missing ones under QUESTIONS instead of writing a copy, so the service signature and catalogue `driver` field cannot be typed faithfully yet.

## Declarations in scope checklist

Source: `apps/server/src/provider/HarnessDiscovery.ts` lines 1–322 (declaration list from issue #2253).

- `HarnessDiscovery` (lines 28–33): Effect `Context.Service` with `discover(input: HarnessDiscoveryInput) => Effect<HarnessDiscoveryResult>`. Planned Rust: struct/service with methods passed explicitly; **NOT DONE (BLOCKED)** because the input/result contract types are missing from `ortres-types`, and the service state/implementation (`make`, `layer`, scan cache/semaphore) lives at lines 351–826, outside this part. Needs a decision on whether part 1 defines only the shared marker/struct and part 2 implements `discover`.
- `HarnessCatalogueEntry` (lines 35–50): fields `id: String`, `name: String`, `vendor: Option<String>`, `driver: Option<ProviderDriverKind>`, `commands: Vec<String>`, `extensionIds: Vec<String>`, `bundledBinaries: Vec<String>`, `acpArgs: Option<Vec<String>>`, `configHomes: Vec<String>`. `driver` blocked on the missing contract type.
- `catalogue` (lines 52–259): static catalogue of 22 entries, exact strings preserved (see table below). `driver` values are branded `ProviderDriverKind.make(...)` values: `claudeAgent`, `codex`, `cursor`, `grok`, `opencode`, `kiro`, `pi`, `omp`, `muse`; entries without `driver` omit it. `acpArgs`: `cline: ["--acp"]`, `kilo-code: ["acp"]`, `command-code: ["acp"]`.
- `extensionRoots(home, platform, join)` (lines 262–287): returns roots in order for `.vscode/extensions` (`VS Code`), `.vscode-insiders/extensions` (`VS Code Insiders`), `.vscode-oss/extensions` (`VSCodium`), `.cursor/extensions` (`Cursor`), `.windsurf/extensions` (`Windsurf`), `.trae/extensions` (`Trae`); when `platform === "darwin"` appends `Library/Application Support/Code/Extensions` (`VS Code`). Each `dir` is split on `/` and joined as `[home, ...segments]` through the callback. `NodeJS.Platform` maps to `&str` (only `"darwin"` is special).
- `relative` (lines 267–274): local list of `{dir, host}` pairs; maps to a Rust local array/const inside `extension_roots`.
- `roots` (lines 275–278): local mapped result + optional macOS push; maps to `Vec<ExtensionRoot>` (`{root: String, host: String}` fields; names map to TS fields).
- `ExtensionManifest` (lines 289–293): `{ id: String, name: String, version: Option<String> }`; `version` is absent (not `null`) when missing/blank in TS.
- `parseExtensionManifest(raw)` (lines 296–320): parse JSON; reject parse errors and non-object/null (`null`, strings, numbers, booleans); arrays are `typeof object` in TS but have no `publisher`/`name` and therefore return `null`. Trim `publisher` and `name` strings (non-string -> `""`); if either is empty return `null`. `version`: trimmed non-empty string, else `None`. `displayName`: trimmed non-empty string, else `name`. Output `id` = lowercase `${publisher}.${name}`, `name` = `displayName`, optional `version`.
- `parsed` (line 298): parsed `serde_json::Value`; non-object / `serde_json::Error` -> `None`.
- `manifest` (line 300): object map view.
- `publisher` (line 301): trimmed string field or empty.
- `name` (line 302): trimmed string field or empty.
- `version` (lines 304–307): trimmed non-empty string or `None`.
- `displayName` (lines 308–311): trimmed non-empty string or `name`.

### Catalogue entries (22)

| id             | name           | vendor       | driver        | commands                      | extensionIds                     | bundledBinaries               | acpArgs | configHomes        |
| -------------- | -------------- | ------------ | ------------- | ----------------------------- | -------------------------------- | ----------------------------- | ------- | ------------------ |
| `claude`       | Claude Code    | Anthropic    | `claudeAgent` | `claude`                      | —                                | `claude`                      | —       | `.claude`          |
| `codex`        | Codex          | OpenAI       | `codex`       | `codex`                       | —                                | `codex`                       | —       | `.codex`           |
| `cursor`       | Cursor Agent   | Anysphere    | `cursor`      | `cursor-agent`                | —                                | —                             | —       | `.cursor`          |
| `grok`         | Grok           | xAI          | `grok`        | `grok`                        | —                                | —                             | —       | `.grok`            |
| `opencode`     | OpenCode       | —            | `opencode`    | `opencode`                    | —                                | `opencode`                    | —       | `.config/opencode` |
| `kiro`         | Kiro           | AWS          | `kiro`        | `kiro-cli`                    | —                                | —                             | —       | `.kiro`            |
| `pi`           | Pi             | Parallel     | `pi`          | `pi`                          | —                                | —                             | —       | `.pi`              |
| `omp`          | OMP            | —            | `omp`         | `omp`                         | —                                | —                             | —       | —                  |
| `muse`         | Muse Code      | —            | `muse`        | `muse`                        | —                                | —                             | —       | —                  |
| `cline`        | Cline          | Cline        | —             | `cline`                       | `saoudrizwan.claude-dev`         | `cline`                       | `--acp` | `.cline`           |
| `kilo-code`    | Kilo Code      | Kilo         | —             | `kilo`                        | `kilocode.kilo-code`             | `kilo`                        | `acp`   | `.kilo`            |
| `command-code` | Command Code   | Command Code | —             | `command-code`, `commandcode` | `commandcode.commandcode-vscode` | `command-code`, `commandcode` | `acp`   | `.command-code`    |
| `roo-code`     | Roo Code       | Roo          | —             | `roo`                         | `rooveterinaryinc.roo-cline`     | `roo`                         | —       | —                  |
| `continue`     | Continue       | Continue     | —             | `cn`                          | `continue.continue`              | `cn`                          | —       | `.continue`        |
| `copilot`      | GitHub Copilot | GitHub       | —             | `copilot`                     | `github.copilot-chat`            | —                             | —       | —                  |
| `gemini`       | Gemini CLI     | Google       | —             | `gemini`                      | —                                | —                             | —       | `.gemini`          |
| `aider`        | Aider          | —            | —             | `aider`                       | —                                | —                             | —       | `.aider`           |
| `goose`        | Goose          | Block        | —             | `goose`                       | —                                | —                             | —       | `.config/goose`    |
| `amp`          | Amp            | Sourcegraph  | —             | `amp`                         | —                                | —                             | —       | `.config/amp`      |
| `qwen`         | Qwen Code      | Alibaba      | —             | `qwen`                        | —                                | —                             | —       | `.qwen`            |
| `crush`        | Crush          | Charm        | —             | `crush`                       | —                                | —                             | —       | `.config/crush`    |
| `droid`        | Droid          | Factory      | —             | `droid`                       | —                                | —                             | —       | `.factory`         |

## Tests (required)

`apps/server/src/provider/HarnessDiscovery.test.ts` has **11 `it` / `it.effect` cases**:

- In scope for lines 1–322: **4**
  - `parseExtensionManifest` (line 21): reads publisher, name, displayName, version -> `{ id: "kilocode.kilo-code", name: "Kilo Code", version: "7.8.32" }`.
  - `parseExtensionManifest` (line 34): keeps folder name when no displayName -> `{ id: "saoudrizwan.claude-dev", name: "claude-dev" }`.
  - `parseExtensionManifest` (line 40): ignores missing publisher/name, `"not json"`, `"null"` -> `null`.
  - `extensionRoots` (line 78): Windows join, expects host order `[VS Code, VS Code Insiders, VSCodium, Cursor, Windsurf, Trae]`, roots[0] `C:\Users\dev\.vscode\extensions`, roots[3] `C:\Users\dev\.cursor\extensions`.
- Out of scope for lines 1–322: **7**
  - `newestExtensions` (lines 48, 58): declarations start at line 323.
  - `compareVersions` (line 70): declaration starts at line 337.
  - `harness discovery scan coordination` (lines 100, 123): tests `make`/`discover` and TestClock cache, declarations lines 351–826.
  - `userBinCandidates` (lines 159, 174): declaration starts at line 523.

The issue's Tests section asks for every case from the whole TS test file (11) with matching counts, but 7 cases target declarations in later split parts and cannot exist in this part's Rust file without violating the "port only lines 1–322" rule. The future part 1 implementation can port the 4 in-scope cases now (using `serde_json::json!`, `pretty_assertions`), and the remaining 7 belong to their own part issues.

## Blockers and questions

1. **Declared dependencies not merged/closed:** #2188, #2189, #2191 are open; #2189's PR #3186 was closed unmerged; their files are not wired in `rust/crates/ortres-shared/src/shell/mod.rs` (only `resolve_command_path` is declared). The issue rule 1 stops here. #2190's declared `resolveCommandPath` / `resolveCommandPaths` exports are also not present yet; later parts that call them will need them merged/added.
2. **Missing generated contract types:** `HarnessDiscoveryInput`, `HarnessDiscoveryResult`, `DiscoveredHarness`, `HarnessInstall`, `HarnessAcpSupport`, and `ProviderDriverKind` are absent from `ortres-types`; the port must either wait for `rust/schema` generation or get approval to represent `driver` as a raw slug string in this file. The unrelated hand-written `ProviderDriverKind` enum in `ortres-orchestration` must not be imported.
3. **Service shape across split parts:** `HarnessDiscovery`'s `discover` implementation, scan cache, semaphore, and `layer` live after line 322. Part 1's `mod.rs` is supposed to hold shared types and `mod` lines; confirm whether `HarnessDiscovery` should be a placeholder-free trait/struct now or be declared by the part that implements `discover` (no stubs allowed).
4. **Test split:** 11 TS cases total, only 4 belong to declarations in lines 1–322. Confirm the required Rust test count for this part is 4 (with 7 tracked for later parts) or split the test requirement before coding.
5. **Target file and wiring when unblocked:** create only `rust/crates/ortresd/src/provider/harness_discovery/mod.rs` and add its declaration inside the inline `mod provider { ... }` block in `rust/crates/ortresd/src/main.rs` (`#[path = "provider/harness_discovery/mod.rs"] pub mod harness_discovery;`). No Rust file is added in this docs-only branch.
6. **Verify when implemented:** `cd rust && cargo fmt --check`, `cargo clippy --workspace -- -D warnings`, `cargo test -p ortresd`; exact string parity for all catalogue ids/names/vendors/commands/extensionIds/bundledBinaries/acpArgs/configHomes and host labels.

— Ortres
