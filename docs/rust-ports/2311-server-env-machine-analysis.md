# 2311 X88 ServerEnvironmentMachine analysis (refs #2311)

## Status
- #1944 X794 HostProcess CLOSED READY (Platform)
- #2244 X325 processRunner CLOSED READY (ProcessRunner)

All READY unblocked.

## Declarations in scope 171 lines environment/ServerEnvironmentMachine.ts
- DMI_ROOT /sys/class/dmi/id
- KERNEL_RELEASE_PATH /proc/sys/kernel/osrelease
- Comment SMBIOS 3.x System Enclosure types (table 17).
- DMI_CHASSIS_KINDS Readonly Record string EnvironmentMachineKind: 3 desktop 4 desktop 5 desktop 6 desktop 7 desktop 8 laptop 9 laptop 10 laptop 13 desktop 14 laptop 15 desktop 16 desktop 17 server 18 server 19 server 20 server 21 server 22 server 23 server 24 server 28 server 31 laptop 32 laptop 35 desktop
- Comment VMs read as cloud regardless of chassis. Match Hyper-V's product, since Surface shares its vendor.
- VIRTUALIZATION_MARKERS array qemu kvm bochs vmware virtualbox innotek xen parallels amazon ec2 google compute engine digitalocean hetzner linode vultr scaleway openstack cloud virtual machine
- normalize value string|null|undefined => string|null trimmed && length>0 ? trimmed : null
- machineKindFromAppleProductName name string => EnvironmentMachineKind|null normalized name trim toLowerCase replaceAll /\s+/g "" if startsWith macmini return mac-mini if startsWith macstudio return mac-studio if startsWith macbook return laptop if startsWith imac || startsWith macpro return desktop return null
- machineKindFromDmi input chassisType string|null sysVendor string|null productName string|null => EnvironmentMachineKind|null productName input.productName ?? "" vendorAndProduct `${sysVendor ?? ""} ${productName}`.toLowerCase() if VIRTUALIZATION_MARKERS.some marker => vendorAndProduct.includes marker return cloud appleKind machineKindFromAppleProductName productName if appleKind !== null return appleKind return chassisType === null ? null : DMI_CHASSIS_KINDS[chassisType] ?? null
- readOptionalFile Effect.fn readOptionalFile path string fs FileSystem FileSystem return readFileString path pipe map normalize orElseSucceed null
- runProbe Effect.fn runMachineProbe input command string args ReadonlyArray string processRunner ProcessRunner run command args timeout 5 seconds timeoutBehavior timedOutResult pipe map result code===0 ? normalize stdout : null orElseSucceed null
- Comment Apple silicon exposes IOKit's marketing name; Intel needs the hw.model fallback.
- detectDarwinMachineKind Effect.fn detectDarwinMachineKind ioreg runProbe command ioreg args [-rd1 -n product] productName ioreg?.match /"product-name"\s*=\s*<"([^"]+)">/?.[1] ?? null fromProductName productName === null ? null : machineKindFromAppleProductName productName if fromProductName !== null return fromProductName model runProbe command sysctl args [-n hw.model] return model === null ? null : machineKindFromAppleProductName model
- detectLinuxMachineKind Effect.fn detectLinuxMachineKind kernelRelease chassisType sysVendor productName Effect.all [readOptionalFile KERNEL_RELEASE_PATH readOptionalFile DMI_ROOT/chassis_type readOptionalFile DMI_ROOT/sys_vendor readOptionalFile DMI_ROOT/product_name] Check WSL first; WSL 2 presents as a Hyper-V VM in DMI. if kernelRelease?.toLowerCase().includes microsoft return linux return machineKindFromDmi chassisType sysVendor productName
- Comment Overrides detection, e.g. for staged demos on a VM that should read as a laptop.
- machineKindOverride Config.schema EnvironmentMachineKind ORTRES_ENVIRONMENT_MACHINE_KIND pipe Config.option
- detectServerEnvironmentMachineKind Effect.fn detectServerEnvironmentMachineKind override yield* machineKindOverride pipe orElseSucceed none if isSome override return override.value platform yield* HostProcess.Platform switch platform darwin return detectDarwinMachineKind linux return detectLinuxMachineKind default return null

## Tests: No TS test, write branch tests from own branches per issue – test normalize, machineKindFromAppleProductName, machineKindFromDmi virtualization markers, chassis kinds, apple product, chassis type fallback, DMI_ROOT KERNEL_RELEASE_PATH constants, virtualization markers contains, machineKindOverride from env.

## Rust plan
- File rust/crates/ortresd/src/environment/server_environment_machine.rs
- DMI_ROOT /sys/class/dmi/id, KERNEL_RELEASE_PATH /proc/sys/kernel/osrelease
- DMI_CHASSIS_KINDS HashMap string EnvironmentMachineKind 3 desktop etc
- VIRTUALIZATION_MARKERS &[&str] qemu kvm bochs vmware virtualbox innotek xen parallels amazon ec2 google compute engine digitalocean hetzner linode vultr scaleway openstack cloud virtual machine
- normalize Option &str => Option String trim empty None else Some trimmed
- machineKindFromAppleProductName name &str => Option EnvironmentMachineKind normalized trim toLowerCase replace whitespace "" startsWith macmini mac-mini macstudio mac-studio macbook laptop imac or macpro desktop null
- DmiInput chassis_type Option String sys_vendor Option String product_name Option String
- machineKindFromDmi input &DmiInput => Option EnvironmentMachineKind product_name ?? "" vendorAndProduct sysVendor + product_name toLowerCase if VIRTUALIZATION_MARKERS any contains marker return cloud appleKind from Apple product name if Some return, chassisType None ? None : DMI_CHASSIS_KINDS get chassis return cloned
- readOptionalFile async path &str => Option String read_to_string map normalize orElse None
- runProbe async command &str args &[String] => Option String tokio process Command args output code !=0 None else stdout normalize
- detectDarwinMachineKind async ioreg runProbe ioreg -rd1 -n product productName regex "product-name"\s*=\s*<"([^"]+)"> captures Some productName -> machineKindFromAppleProductName if Some return, model sysctl -n hw.model machineKindFromAppleProductName
- detectLinuxMachineKind async readOptionalFile KERNEL_RELEASE_PATH chassis_type sys_vendor product_name Check WSL first WSL 2 presents as Hyper-V VM in DMI if kernelRelease toLowerCase contains microsoft return linux return machineKindFromDmi
- machineKindOverride FromEnv env_value Option &str => Option EnvironmentMachineKind normalize and from_str
- detectServerEnvironmentMachineKind async env_override Option &str platform &str override if Some return, match platform darwin => detectDarwin, linux => detectLinux, _ => None

## Files
- rust/crates/ortresd/src/environment/server_environment_machine.rs and mod line #[path = "environment/server_environment_machine.rs"] mod server_environment_machine;

## Self-check strings
- /sys/class/dmi/id exact DMI_ROOT
- /proc/sys/kernel/osrelease exact KERNEL_RELEASE_PATH
- 3 desktop etc mapping exact numbers: 3 desktop 8 laptop 17 server etc
- qemu kvm bochs vmware virtualbox innotek xen parallels amazon ec2 google compute engine digitalocean hetzner linode vultr scaleway openstack cloud virtual machine exact markers
- macmini mac-studio etc mapping: Macmini -> mac-mini, Macstudio -> mac-studio, MacBook -> laptop, iMac MacPro -> desktop exact logic
- Apple silicon exposes IOKit's marketing name; Intel needs the hw.model fallback. exact comment
- Check WSL first; WSL 2 presents as a Hyper-V VM in DMI. exact comment
- Overrides detection, e.g. for staged demos on a VM that should read as a laptop. exact comment
- SMBIOS 3.x System Enclosure types (table 17). exact comment
- VMs read as cloud regardless of chassis. Match Hyper-V's product, since Surface shares its vendor. exact comment
- ORTRES_ENVIRONMENT_MACHINE_KIND exact

## Verification
cd rust
cargo fmt --check
cargo clippy --workspace -- -D warnings
cargo test -p ortresd

## Branch per rules
feat/2311-server-env-machine single issue only
