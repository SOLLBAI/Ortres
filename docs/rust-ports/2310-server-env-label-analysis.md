# X87 `ServerEnvironmentLabel.ts` — Rust port analysis

Snapshot: `origin/main` at `60bb93274` (2026-12-19). Issue: #2310. Target: `rust/crates/ortresd/src/environment/server_environment_label.rs` (wired with `#[path = "environment/server_environment_label.rs"] mod server_environment_label;` in `main.rs`).

**Result: IMPLEMENTED + tested.** Both declared dependencies (#1944, #2244) are merged; no missing contract types or unported calls. Branch `feat/2310-server-env-label-rust` (the standard `feat/2310-server-env-label` and another `feat/2310-server-environment-label` already existed in other worktrees at old base).

## Dependency status

| Dependency | State | Evidence |
| --- | --- | --- |
| #1944 X794 `HostProcess.ts` | Closed Done, PR #3164 merged | `ortres-shared/src/host_process.rs`: `platform()`, `hostname()`, `environment()`, `home_directory()` (Rust host values passed explicitly to the port as parameters, matching the Context.Service→explicit mapping rule). |
| #2244 X325 `processRunner.ts` 1–409 | Closed Done, PR #3199 merged | `ortresd/src/process_runner/mod.rs`: `ProcessRunner`, `ProcessRunInput` (`timeout`, `timeout_behavior`), `ProcessRunOutput` (`stdout`, `stderr`, `code: Option<i32>`, `timed_out`), `ProcessRunner::make`/`layer`/`run`. |

## Declarations in scope (226 lines) — self-check

| TS declaration | Rust item | Status |
| --- | --- | --- |
| `ResolveServerEnvironmentLabelInput` | `pub struct ResolveServerEnvironmentLabelInput { pub cwd_base_name: String }` | ported |
| `ServerEnvironmentLabelCommandProbe` (Schema.Literals value + type) | `pub const SERVER_ENVIRONMENT_LABEL_COMMAND_PROBE: [&str; 2] = ["macos-computer-name", "linux-pretty-hostname"]`; `pub type ServerEnvironmentLabelCommandProbe = &'static str` | ported |
| `ServerEnvironmentLabelFileError` | `pub struct ServerEnvironmentLabelFileError { pub operation, path, cause: String }` + `message()` / `Display` | ported; message `Failed to {operation} environment-label file at {path}.` exact |
| `ServerEnvironmentLabelCommandError` | `pub struct ServerEnvironmentLabelCommandError { pub probe, executable: String, argument_count: usize, cause: String }` + `message()` / `Display` | ported; message `Failed to run environment-label probe '{probe}' with {executable}.` exact |
| `normalizeLabel` | private `fn normalize_label(Option<&str>) -> Option<String>` | ported (JS trim via `ortres_shared::js_text::js_trim`, empty -> None) |
| `parseMachineInfoValue` | private `fn parse_machine_info_value(raw, key) -> Option<String>` | ported (`\r?\n` line split, trim, skip empty/`#`/non-`key=`, strip matching single/double quotes, normalize) |
| `readLinuxMachineInfo` | private `fn read_linux_machine_info(exists, read_file) -> Option<String>` | ported; inspect/read errors -> `ServerEnvironmentLabelFileError` caught -> None (debug log not emitted — no logging service in scope; visible behavior preserved) |
| `runFriendlyLabelCommand` | private `async fn run_friendly_label_command(runner, probe, command, args) -> Option<String>` | ported; `timeout: "5 seconds"`, `timeout_behavior: "timedOutResult"`; spawn error -> `ServerEnvironmentLabelCommandError` caught -> None; non-zero/non-Some(0) -> None; else normalized stdout |
| `resolveFriendlyHostLabel` | private `async fn resolve_friendly_host_label(platform, exists, read_file, runner) -> Option<String>` | ported: darwin `scutil --get ComputerName`; linux machine-info `PRETTY_HOSTNAME` first, else `hostnamectl --pretty`; other platforms None |
| `isWsl` | private `fn is_wsl(platform, read_file) -> bool` | ported: only linux; `/proc/sys/kernel/osrelease` error -> `""`; lowercase contains `"microsoft"` |
| `labelOverride` | explicit `label_override: Option<&str>` parameter of `resolve_server_environment_label` | ported as explicit value (Effect `Config.String("ORTRES_ENVIRONMENT_LABEL")` env read left to caller/wiring; no invented global) |
| `resolveServerEnvironmentLabel` | `#[allow(clippy::too_many_arguments)] pub async fn resolve_server_environment_label<Exists, Read>(input, platform, hostname, environment, label_override, exists, read_file, runner) -> String` | ported; order: override trimmed non-empty -> friendly host label -> trimmed hostname (WSL -> `"{hostname} WSL ({distro})"` when `WSL_DISTRO_NAME` non-empty, else `"{hostname} WSL"`) -> cwdBaseName trimmed -> `"T3 environment"` |

Service mapping: Effect `FileSystem` exists/read are explicit closure parameters (`Fn(&str) -> Result<..., String>`), `HostProcess` values are explicit parameters, `ProcessRunner` is passed as `&ProcessRunner`, `Config` override is an explicit parameter. No new public names outside the TS declarations (private helpers only); no `.unwrap()`/`.expect()`/`panic!`/placeholders outside tests; all string literals copied from TS.

## Tests

`apps/server/src/environment/ServerEnvironmentLabel.test.ts` has **2 `it.effect` cases**; ported as **2 `#[tokio::test]` tests**:

1. `falls_back_to_the_hostname_when_hostnamectl_never_answers`: linux, hostname `devbox`, exists false, never-exiting child spawner; `ProcessRunner` 5s `timedOutResult` returns non-zero, so resolve falls back to `"devbox"`. (Runs real 5s timeout; tokio `test-util` is not enabled in `ortresd`, so `TestClock.adjust` was not available.)
2. `qualifies_the_inherited_windows_hostname_only_inside_wsl`: loops the same 3 cases (WSL kernel no machine-info -> `"DESKTOP-PC WSL (Ubuntu)"`; non-WSL -> `"DESKTOP-PC"`; WSL with `PRETTY_HOSTNAME="Work WSL"` -> `"Work WSL"`), using fake fs maps and exit-code-1 spawner.

`TS cases: 2, Rust cases: 2`.

## Verify output (run in `rust/`)

```
$ cargo fmt --check
(no output; passed)

$ cargo clippy -p ortresd --all-targets -- -D warnings
    Checking ortresd v0.1.0 (...)
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 49.77s

$ cargo test -p ortresd server_environment_label
running 2 tests
test server_environment_label::tests::qualifies_the_inherited_windows_hostname_only_inside_wsl ... ok
test server_environment_label::tests::falls_back_to_the_hostname_when_hostnamectl_never_answers ... ok

test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 1449 filtered out; finished in 5.00s
```

## Notes / questions

- `feat/2310-server-env-label` and `feat/2310-server-environment-label` already existed in other worktrees at old base in this checkout, so this PR uses `feat/2310-server-env-label-rust` to stay single-issue.
- Debug logging (`Effect.logDebug` with annotations) for caught file/command errors is not emitted because the Rust port has no logging service in scope; visible return behavior is preserved. Add logging if the repository standardizes a tracer seam later.
- `Config.String("ORTRES_ENVIRONMENT_LABEL")` is an explicit `label_override` parameter; caller must read the environment value when wiring this function.

— Ortres
