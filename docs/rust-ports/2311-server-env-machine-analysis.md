# 2311 X88 ServerEnvironmentMachine analysis

Source: `apps/server/src/environment/ServerEnvironmentMachine.ts` (171 lines, no TS test).
Target: `rust/crates/ortresd/src/environment/server_environment_machine.rs`.

## Dependency status

| Dependency | Status |
|---|---|
| #1944 X794 HostProcess | Done/merged |
| #2244 X325 processRunner 1–409 | Done/merged (PR #3199) |

Ready.

## Ported

`rust/crates/ortresd/src/environment/server_environment_machine.rs` + `#[path] mod` line in `main.rs`:
- Constants: `DMI_ROOT` (`/sys/class/dmi/id`), `KERNEL_RELEASE_PATH` (`/proc/sys/kernel/osrelease`), `DMI_CHASSIS_KINDS` (SMBIOS 3.x table 17: 3/4/5/6/7/13/15/16/35 desktop, 8/9/10/14/31/32 laptop, 17-24/28 server), `VIRTUALIZATION_MARKERS` (18 markers incl. `virtual machine`, Hyper-V product match).
- `normalize` (trim, empty → null).
- `machineKindFromAppleProductName` (trim/lowercase/remove whitespace, prefix checks: macmini → mac-mini, macstudio → mac-studio, macbook → laptop, imac/macpro → desktop).
- `machineKindFromDmi` (virtualization marker in vendor+product → cloud, apple product kind, chassis type lookup).
- `readOptionalFile` (normalizes/read errors → null), `runProbe` (`ProcessRunner.run` 5s timeout `timedOutResult`, code 0 → normalize stdout, errors → null).
- `detectDarwinMachineKind` (ioreg `-rd1 -n product` → manual `"product-name" = <"…">` parser → apple kind; else sysctl `-n hw.model`).
- `detectLinuxMachineKind` (reads kernel/osrelease + chassis_type/sys_vendor/product_name; WSL `microsoft` first → `"linux"`, else DMI).
- `machineKindOverride` (`ORTRES_ENVIRONMENT_MACHINE_KIND` validated against contract values server/cloud/linux/desktop/laptop/mac-mini/mac-studio).
- `detectServerEnvironmentMachineKind` (override → platform darwin/linux → None default).

## Tests

No TS test. Branch tests written from code constants/messages — **TS cases: 0, Rust cases: 4**:
- `maps_apple_product_names_and_dmi_values` (apple prefixes, desktop/laptop/server/cloud/apple-DMI/unknown chassis).
- `detects_linux_kinds_and_wsl_first` (WSL kernel wins over Hyper-V chassis, laptop chassis, QEMU vendor → cloud, no files → None).
- `detects_darwin_machine_kind_with_ioreg_and_sysctl_fallback` (direct ioreg product-name, sysctl fallback, failing probes → None).
- `override_wins_and_unknown_platform_returns_none` (override beats platform, invalid override ignored, unknown platform None).

Verify: `cargo fmt --check`, `cargo clippy -p ortresd --all-targets -- -D warnings`, `cargo test -p ortresd server_environment_machine` (4 pass).

## QUESTIONS / adaptations

- `EnvironmentMachineKind` is not generated as a standalone type in `rust/crates/ortres-types` (the values appear inline in a settings enum). Return values use the contract strings (`Option<&'static str>` / `Option<String>`) rather than defining a copy.
- `machineKindFromDmi` takes its three fields as arguments instead of an inline Effect schema object; `Config.schema` override reads the provided environment map.
- `Form`/`fileSystem`/`HostProcess` services are explicit parameters (`platform`, environment, `ProcessRunner`, read-file closure).
