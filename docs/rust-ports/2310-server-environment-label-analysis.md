# 2310 X87 ServerEnvironmentLabel analysis

Source: `apps/server/src/environment/ServerEnvironmentLabel.ts` (226 lines).
Target: `rust/crates/ortresd/src/environment/server_environment_label.rs`.

Selected because the preferred issues were already taken: #2286 (PR #3448), #2304 (PR #3450), #2305 and #2307 have branches (`feat/2305-pinned-runtime`, `feat/2307-device-toolchain`); #2308 also lacked a branch but depends on open/unchecked deps; #2310's only deps are merged and no branch/PR/comment existed.

## Dependency status

| Dependency | Status |
|---|---|
| #2244 X325 processRunner 1–409 | Done/merged (PR #3199) |
| #1944 X794 HostProcess | Done/merged |

Ready.

## Ported

`rust/crates/ortresd/src/environment/server_environment_label.rs` + `#[path] mod` line in `main.rs`:
- `ResolveServerEnvironmentLabelInput`, `ServerEnvironmentLabelCommandProbe` (`macos-computer-name`, `linux-pretty-hostname`), `ServerEnvironmentLabelFileError` (`Failed to {operation} environment-label file at {path}.`), `ServerEnvironmentLabelCommandError` (`Failed to run environment-label probe '{probe}' with {executable}.`).
- `normalize_label`, `parse_machine_info_value` (skip blanks/comments, `${key}=`, quote stripping, trim, null on empty).
- `read_linux_machine_info` (`/etc/machine-info`, inspect/read errors debug-logged and swallowed), `run_friendly_label_command` (`ProcessRunner.run` with `timeout: "5 seconds"`, `timeoutBehavior: "timedOutResult"`, non-zero/no-code → None, error → debug log → None), `resolve_friendly_host_label` (darwin `scutil --get ComputerName`; linux machine-info `PRETTY_HOSTNAME` then `hostnamectl --pretty`; others None).
- `is_wsl` (linux only, `/proc/sys/kernel/osrelease` contains "microsoft" case-insensitive).
- `label_override` (`ORTRES_ENVIRONMENT_LABEL`, trimmed empty → None).
- `resolve_server_environment_label` (override → friendly host label → hostname with WSL qualification `"{host} WSL ({distro})"` / `"{host} WSL"` → `cwdBaseName` → `"T3 environment"`).

## Tests

- TS cases: 2 (`ServerEnvironmentLabel.test.ts`):
  - `falls_back_to_the_hostname_when_hostnamectl_never_answers` — real 5s timeout with pending fake spawner.
  - `qualifies_the_inherited_windows_hostname_only_inside_wsl` — 3 sub-cases (WSL2 + distro → `DESKTOP-PC WSL (Ubuntu)`, non-WSL kernel → `DESKTOP-PC`, `PRETTY_HOSTNAME="Work WSL"` → `Work WSL`).
- Rust cases: 3 (the two above + `normalizes_labels_and_parses_machine_info_values` from code branches). `cargo test -p ortresd server_environment_label` passes 3 tests (5.00s due to the real timeout).

## QUESTIONS / adaptations

- TS Effect services are passed explicitly: `platform`, `hostname`, `environment`, `file_exists`, `read_file`, `ProcessRunner`; `label_override` reads the provided environment map instead of the Effect ConfigProvider. The package has no file-exists/read service abstraction ported, so closures are used.
- `Effect.logDebug(error.message)` calls are omitted (no logger dependency in `ortresd`); error message construction remains.
- `HostProcess.Environment` and `HostProcess.Hostname` are provided by callers; the default server caller must wire real host values.

## Verify

```
cd rust
cargo fmt --check
cargo clippy -p ortresd --all-targets -- -D warnings
cargo test -p ortresd server_environment_label
```
