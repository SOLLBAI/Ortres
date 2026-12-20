#![allow(dead_code)]

//! Port of `apps/server/src/environment/ServerEnvironmentMachine.ts`.

use std::collections::HashMap;

use crate::process_runner::{ProcessRunInput, ProcessRunner};

const DMI_ROOT: &str = "/sys/class/dmi/id";
const KERNEL_RELEASE_PATH: &str = "/proc/sys/kernel/osrelease";

/// SMBIOS 3.x System Enclosure types (table 17).
fn dmi_chassis_kind(chassis_type: &str) -> Option<&'static str> {
    match chassis_type {
        "3" | "4" | "5" | "6" | "7" | "13" | "15" | "16" | "35" => Some("desktop"),
        "8" | "9" | "10" | "14" | "31" | "32" => Some("laptop"),
        "17" | "18" | "19" | "20" | "21" | "22" | "23" | "24" | "28" => Some("server"),
        _ => None,
    }
}

/// VMs read as cloud regardless of chassis. Match Hyper-V's product, since Surface shares its vendor.
const VIRTUALIZATION_MARKERS: [&str; 18] = [
    "qemu",
    "kvm",
    "bochs",
    "vmware",
    "virtualbox",
    "innotek",
    "xen",
    "parallels",
    "amazon ec2",
    "google compute engine",
    "digitalocean",
    "hetzner",
    "linode",
    "vultr",
    "scaleway",
    "openstack",
    "cloud",
    "virtual machine",
];

/// `normalize`.
pub fn normalize(value: Option<&str>) -> Option<String> {
    let trimmed = value?.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

/// `machineKindFromAppleProductName`. Returns the contract
/// `EnvironmentMachineKind` string values.
pub fn machine_kind_from_apple_product_name(name: &str) -> Option<&'static str> {
    let normalized: String = name
        .trim()
        .to_lowercase()
        .chars()
        .filter(|character| !character.is_whitespace())
        .collect();
    if normalized.starts_with("macmini") {
        return Some("mac-mini");
    }
    if normalized.starts_with("macstudio") {
        return Some("mac-studio");
    }
    if normalized.starts_with("macbook") {
        return Some("laptop");
    }
    if normalized.starts_with("imac") || normalized.starts_with("macpro") {
        return Some("desktop");
    }
    None
}

/// `machineKindFromDmi`.
pub fn machine_kind_from_dmi(
    chassis_type: Option<&str>,
    sys_vendor: Option<&str>,
    product_name: Option<&str>,
) -> Option<&'static str> {
    let product_name = product_name.unwrap_or("");
    let vendor_and_product =
        format!("{} {}", sys_vendor.unwrap_or(""), product_name).to_lowercase();
    if VIRTUALIZATION_MARKERS
        .iter()
        .any(|marker| vendor_and_product.contains(marker))
    {
        return Some("cloud");
    }
    if let Some(apple_kind) = machine_kind_from_apple_product_name(product_name) {
        return Some(apple_kind);
    }
    chassis_type.and_then(|chassis_type| dmi_chassis_kind(chassis_type.trim()))
}

/// `readOptionalFile`.
pub fn read_optional_file(
    path: &str,
    read_file: &dyn Fn(&str) -> Result<String, String>,
) -> Option<String> {
    read_file(path)
        .ok()
        .and_then(|contents| normalize(Some(&contents)))
}

/// `runProbe`.
pub async fn run_probe(
    process_runner: &ProcessRunner,
    command: &str,
    args: &[String],
) -> Option<String> {
    let input = ProcessRunInput {
        command: command.to_owned(),
        args: args.to_vec(),
        cwd: None,
        spawn_cwd: None,
        timeout: Some("5 seconds".to_owned()),
        env: None,
        stdin: None,
        on_stdout_chunk: None,
        on_spawn: None,
        max_output_bytes: None,
        output_mode: None,
        truncated_marker: None,
        timeout_behavior: Some("timedOutResult".to_owned()),
    };
    match process_runner.run(input).await {
        Ok(result) if result.code == Some(0) => normalize(Some(&result.stdout)),
        _ => None,
    }
}

fn parse_ioreg_product_name(output: &str) -> Option<String> {
    let key = "\"product-name\"";
    let key_index = output.find(key)?;
    let after_key = &output[key_index + key.len()..];
    let equals_index = after_key.find('=')?;
    let after_equals = after_key[equals_index + 1..].trim_start();
    let rest = after_equals.strip_prefix('<')?;
    let close = rest.find('>')?;
    let inside = rest[..close].trim();
    let value = inside.strip_prefix('"')?.strip_suffix('"')?;
    if value.is_empty() {
        None
    } else {
        Some(value.to_owned())
    }
}

/// `detectDarwinMachineKind`.
pub async fn detect_darwin_machine_kind(process_runner: &ProcessRunner) -> Option<&'static str> {
    let ioreg = run_probe(
        process_runner,
        "ioreg",
        &["-rd1".to_owned(), "-n".to_owned(), "product".to_owned()],
    )
    .await;
    let product_name = ioreg.as_deref().and_then(parse_ioreg_product_name);
    let from_product_name = product_name
        .as_deref()
        .and_then(machine_kind_from_apple_product_name);
    if from_product_name.is_some() {
        return from_product_name;
    }
    // Apple silicon exposes IOKit's marketing name; Intel needs the hw.model fallback.
    let model = run_probe(
        process_runner,
        "sysctl",
        &["-n".to_owned(), "hw.model".to_owned()],
    )
    .await;
    model
        .as_deref()
        .and_then(machine_kind_from_apple_product_name)
}

/// `detectLinuxMachineKind`.
pub fn detect_linux_machine_kind(
    read_file: &dyn Fn(&str) -> Result<String, String>,
) -> Option<&'static str> {
    let kernel_release = read_optional_file(KERNEL_RELEASE_PATH, read_file);
    let chassis_type = read_optional_file(&format!("{DMI_ROOT}/chassis_type"), read_file);
    let sys_vendor = read_optional_file(&format!("{DMI_ROOT}/sys_vendor"), read_file);
    let product_name = read_optional_file(&format!("{DMI_ROOT}/product_name"), read_file);
    // Check WSL first; WSL 2 presents as a Hyper-V VM in DMI.
    if kernel_release
        .as_deref()
        .is_some_and(|kernel| kernel.to_lowercase().contains("microsoft"))
    {
        return Some("linux");
    }
    machine_kind_from_dmi(
        chassis_type.as_deref(),
        sys_vendor.as_deref(),
        product_name.as_deref(),
    )
}

const MACHINE_KINDS: [&str; 7] = [
    "server",
    "cloud",
    "linux",
    "desktop",
    "laptop",
    "mac-mini",
    "mac-studio",
];

/// `machineKindOverride`: `ORTRES_ENVIRONMENT_MACHINE_KIND` validated against
/// the contract values.
pub fn machine_kind_override(environment: &HashMap<String, String>) -> Option<String> {
    let value = environment.get("ORTRES_ENVIRONMENT_MACHINE_KIND")?.trim();
    if MACHINE_KINDS.contains(&value) {
        Some(value.to_owned())
    } else {
        None
    }
}

/// `detectServerEnvironmentMachineKind`.
pub async fn detect_server_environment_machine_kind(
    platform: &str,
    environment: &HashMap<String, String>,
    process_runner: &ProcessRunner,
    read_file: &dyn Fn(&str) -> Result<String, String>,
) -> Option<String> {
    if let Some(override_kind) = machine_kind_override(environment) {
        return Some(override_kind);
    }
    match platform {
        "darwin" => detect_darwin_machine_kind(process_runner)
            .await
            .map(str::to_owned),
        "linux" => detect_linux_machine_kind(read_file).map(str::to_owned),
        _ => None,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    use futures::future::BoxFuture;
    use futures::stream::StreamExt;
    use serde_json::Value;
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    use crate::process_runner::{ChildProcessHandle, ChildProcessSpawner};

    struct ScriptedHandle {
        stdout: String,
        code: i32,
    }

    impl ChildProcessHandle for ScriptedHandle {
        fn stdout(&self) -> futures::stream::BoxStream<'static, Result<Vec<u8>, Value>> {
            futures::stream::iter(vec![Ok(self.stdout.clone().into_bytes())]).boxed()
        }
        fn stderr(&self) -> futures::stream::BoxStream<'static, Result<Vec<u8>, Value>> {
            futures::stream::empty().boxed()
        }
        fn write_stdin(&self, _input: Vec<u8>) -> BoxFuture<'static, Result<(), Value>> {
            Box::pin(async { Ok(()) })
        }
        fn exit_code(&self) -> BoxFuture<'static, Result<i32, Value>> {
            let code = self.code;
            Box::pin(async move { Ok(code) })
        }
    }

    struct ScriptedSpawner {
        outputs: Mutex<VecDeque<(String, i32)>>,
    }

    impl ChildProcessSpawner for ScriptedSpawner {
        fn spawn(
            &self,
            _command: String,
            _args: Vec<String>,
            _cwd: Option<String>,
            _env: Option<HashMap<String, String>>,
            _extend_env: bool,
            _shell: bool,
            _force_kill_after_ms: u64,
        ) -> BoxFuture<'static, Result<Arc<dyn ChildProcessHandle>, Value>> {
            let (stdout, code) = self
                .outputs
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| (String::new(), 1));
            Box::pin(async move {
                Ok(Arc::new(ScriptedHandle { stdout, code }) as Arc<dyn ChildProcessHandle>)
            })
        }
    }

    fn runner(outputs: Vec<(&str, i32)>) -> ProcessRunner {
        crate::process_runner::make(
            Arc::new(ScriptedSpawner {
                outputs: Mutex::new(
                    outputs
                        .into_iter()
                        .map(|(stdout, code)| (stdout.to_owned(), code))
                        .collect(),
                ),
            }),
            "darwin",
            HashMap::new(),
            None,
        )
    }

    fn no_files(_path: &str) -> Result<String, String> {
        Err("missing".to_owned())
    }

    #[test]
    fn maps_apple_product_names_and_dmi_values() {
        assert_eq!(machine_kind_from_apple_product_name("Mac16,1"), None);
        assert_eq!(
            machine_kind_from_apple_product_name("Macmini9,1"),
            Some("mac-mini")
        );
        assert_eq!(
            machine_kind_from_apple_product_name("Macmini"),
            Some("mac-mini")
        );
        assert_eq!(
            machine_kind_from_apple_product_name("Mac Studio"),
            Some("mac-studio")
        );
        assert_eq!(
            machine_kind_from_apple_product_name("MacBook Pro"),
            Some("laptop")
        );
        assert_eq!(
            machine_kind_from_apple_product_name("iMac20,1"),
            Some("desktop")
        );
        assert_eq!(
            machine_kind_from_apple_product_name("MacPro7,1"),
            Some("desktop")
        );
        assert_eq!(machine_kind_from_apple_product_name("Surface Laptop"), None);

        assert_eq!(
            machine_kind_from_dmi(Some("3"), Some("Dell Inc."), Some("OptiPlex")),
            Some("desktop")
        );
        assert_eq!(
            machine_kind_from_dmi(Some("10"), None, None),
            Some("laptop")
        );
        assert_eq!(
            machine_kind_from_dmi(Some("17"), None, None),
            Some("server")
        );
        assert_eq!(
            machine_kind_from_dmi(
                Some("3"),
                Some("Microsoft Corporation"),
                Some("Virtual Machine")
            ),
            Some("cloud")
        );
        assert_eq!(
            machine_kind_from_dmi(Some("3"), Some("Apple Inc."), Some("Macmini9,1")),
            Some("mac-mini")
        );
        assert_eq!(machine_kind_from_dmi(Some("999"), None, None), None);
    }

    #[test]
    fn detects_linux_kinds_and_wsl_first() {
        let linux = |files: Vec<(&'static str, &'static str)>| {
            let map: HashMap<String, String> = files
                .into_iter()
                .map(|(path, value)| (path.to_owned(), value.to_owned()))
                .collect();
            move |path: &str| map.get(path).cloned().ok_or_else(|| "missing".to_owned())
        };
        assert_eq!(
            detect_linux_machine_kind(&linux(vec![
                (KERNEL_RELEASE_PATH, "6.6.87.2-microsoft-standard-WSL2\n"),
                ("/sys/class/dmi/id/chassis_type", "3\n"),
            ])),
            Some("linux")
        );
        assert_eq!(
            detect_linux_machine_kind(&linux(vec![
                (KERNEL_RELEASE_PATH, "6.8.0-45-generic\n"),
                ("/sys/class/dmi/id/chassis_type", "10\n"),
            ])),
            Some("laptop")
        );
        assert_eq!(
            detect_linux_machine_kind(&linux(vec![("/sys/class/dmi/id/sys_vendor", "QEMU\n")])),
            Some("cloud")
        );
        assert_eq!(detect_linux_machine_kind(&no_files), None);
    }

    #[tokio::test]
    async fn detects_darwin_machine_kind_with_ioreg_and_sysctl_fallback() {
        let direct = runner(vec![("  \"product-name\" = <\"Mac Studio\">\n", 0)]);
        assert_eq!(
            detect_darwin_machine_kind(&direct).await,
            Some("mac-studio")
        );

        let fallback = runner(vec![
            ("ioreg output without key", 0),
            ("MacBookPro18,3\n", 0),
        ]);
        assert_eq!(detect_darwin_machine_kind(&fallback).await, Some("laptop"));

        let failing = runner(vec![("nope", 1), ("nope", 1)]);
        assert_eq!(detect_darwin_machine_kind(&failing).await, None);
    }

    #[tokio::test]
    async fn override_wins_and_unknown_platform_returns_none() {
        let process_runner = runner(vec![]);
        let mut environment = HashMap::new();
        environment.insert(
            "ORTRES_ENVIRONMENT_MACHINE_KIND".to_owned(),
            "laptop".to_owned(),
        );
        assert_eq!(
            detect_server_environment_machine_kind(
                "linux",
                &environment,
                &process_runner,
                &no_files,
            )
            .await,
            Some("laptop".to_owned())
        );
        let mut invalid = HashMap::new();
        invalid.insert(
            "ORTRES_ENVIRONMENT_MACHINE_KIND".to_owned(),
            "toaster".to_owned(),
        );
        assert_eq!(
            detect_server_environment_machine_kind("win32", &invalid, &process_runner, &no_files)
                .await,
            None
        );
        assert_eq!(
            detect_server_environment_machine_kind(
                "win32",
                &HashMap::new(),
                &process_runner,
                &no_files
            )
            .await,
            None
        );
    }
}
