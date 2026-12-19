#![allow(dead_code)]
//! Port of apps/server/src/environment/ServerEnvironmentMachine.ts 171 lines
//! Declarations: DMI_ROOT, KERNEL_RELEASE_PATH, DMI_CHASSIS_KINDS, VIRTUALIZATION_MARKERS, normalize, machineKindFromAppleProductName, machineKindFromDmi, readOptionalFile, runProbe, detectDarwinMachineKind, detectLinuxMachineKind, machineKindOverride, detectServerEnvironmentMachineKind

use std::collections::HashMap;
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnvironmentMachineKind {
    Desktop,
    Laptop,
    Server,
    Cloud,
    Linux,
    MacMini,
    MacStudio,
    Custom(String),
}

impl EnvironmentMachineKind {
    pub fn as_str(&self) -> &str {
        match self {
            Self::Desktop => "desktop",
            Self::Laptop => "laptop",
            Self::Server => "server",
            Self::Cloud => "cloud",
            Self::Linux => "linux",
            Self::MacMini => "mac-mini",
            Self::MacStudio => "mac-studio",
            Self::Custom(s) => s.as_str(),
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "desktop" => Some(Self::Desktop),
            "laptop" => Some(Self::Laptop),
            "server" => Some(Self::Server),
            "cloud" => Some(Self::Cloud),
            "linux" => Some(Self::Linux),
            "mac-mini" => Some(Self::MacMini),
            "mac-studio" => Some(Self::MacStudio),
            _ => None,
        }
    }
}

pub const DMI_ROOT: &str = "/sys/class/dmi/id";
pub const KERNEL_RELEASE_PATH: &str = "/proc/sys/kernel/osrelease";

pub fn dmi_chassis_kinds() -> HashMap<String, EnvironmentMachineKind> {
    let map = HashMap::from([
        ("3", EnvironmentMachineKind::Desktop),
        ("4", EnvironmentMachineKind::Desktop),
        ("5", EnvironmentMachineKind::Desktop),
        ("6", EnvironmentMachineKind::Desktop),
        ("7", EnvironmentMachineKind::Desktop),
        ("8", EnvironmentMachineKind::Laptop),
        ("9", EnvironmentMachineKind::Laptop),
        ("10", EnvironmentMachineKind::Laptop),
        ("13", EnvironmentMachineKind::Desktop),
        ("14", EnvironmentMachineKind::Laptop),
        ("15", EnvironmentMachineKind::Desktop),
        ("16", EnvironmentMachineKind::Desktop),
        ("17", EnvironmentMachineKind::Server),
        ("18", EnvironmentMachineKind::Server),
        ("19", EnvironmentMachineKind::Server),
        ("20", EnvironmentMachineKind::Server),
        ("21", EnvironmentMachineKind::Server),
        ("22", EnvironmentMachineKind::Server),
        ("23", EnvironmentMachineKind::Server),
        ("24", EnvironmentMachineKind::Server),
        ("28", EnvironmentMachineKind::Server),
        ("31", EnvironmentMachineKind::Laptop),
        ("32", EnvironmentMachineKind::Laptop),
        ("35", EnvironmentMachineKind::Desktop),
    ]);
    map.into_iter().map(|(k, v)| (k.to_string(), v)).collect()
}

pub const VIRTUALIZATION_MARKERS: &[&str] = &[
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

pub fn normalize(value: Option<&str>) -> Option<String> {
    value.and_then(|v| {
        let trimmed = v.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    })
}

pub fn machine_kind_from_apple_product_name(name: &str) -> Option<EnvironmentMachineKind> {
    let normalized = name
        .trim()
        .to_lowercase()
        .replace(|c: char| c.is_whitespace(), "");
    if normalized.starts_with("macmini") {
        return Some(EnvironmentMachineKind::MacMini);
    }
    if normalized.starts_with("macstudio") {
        return Some(EnvironmentMachineKind::MacStudio);
    }
    if normalized.starts_with("macbook") {
        return Some(EnvironmentMachineKind::Laptop);
    }
    if normalized.starts_with("imac") || normalized.starts_with("macpro") {
        return Some(EnvironmentMachineKind::Desktop);
    }
    None
}

pub struct DmiInput {
    pub chassis_type: Option<String>,
    pub sys_vendor: Option<String>,
    pub product_name: Option<String>,
}

pub fn machine_kind_from_dmi(input: &DmiInput) -> Option<EnvironmentMachineKind> {
    let product_name = input.product_name.as_deref().unwrap_or("");
    let vendor_and_product = format!(
        "{} {}",
        input.sys_vendor.as_deref().unwrap_or(""),
        product_name
    )
    .to_lowercase();
    if VIRTUALIZATION_MARKERS
        .iter()
        .any(|marker| vendor_and_product.contains(marker))
    {
        return Some(EnvironmentMachineKind::Cloud);
    }
    if let Some(apple_kind) = machine_kind_from_apple_product_name(product_name) {
        return Some(apple_kind);
    }
    if let Some(chassis) = &input.chassis_type {
        let kinds = dmi_chassis_kinds();
        return kinds.get(chassis).cloned();
    }
    None
}

pub async fn read_optional_file(path: &str) -> Option<String> {
    match tokio::fs::read_to_string(path).await {
        Ok(content) => normalize(Some(&content)),
        Err(_) => None,
    }
}

pub async fn run_probe(command: &str, args: &[String]) -> Option<String> {
    use tokio::process::Command;
    let output = Command::new(command).args(args).output().await.ok()?;
    if output.status.code() != Some(0) {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    normalize(Some(&stdout))
}

pub async fn detect_darwin_machine_kind() -> Option<EnvironmentMachineKind> {
    let ioreg = run_probe(
        "ioreg",
        &["-rd1".to_string(), "-n".to_string(), "product".to_string()],
    )
    .await;
    if let Some(ref ioreg_str) = ioreg {
        // Regex: "product-name"\s*=\s*<"([^"]+)">
        if let Some(caps) = regex::Regex::new(r#""product-name"\s*=\s*<"([^"]+)">"#)
            .ok()?
            .captures(ioreg_str)
        {
            if let Some(product_name) = caps.get(1).map(|m| m.as_str()) {
                if let Some(kind) = machine_kind_from_apple_product_name(product_name) {
                    return Some(kind);
                }
            }
        }
    }
    let model = run_probe("sysctl", &["-n".to_string(), "hw.model".to_string()]).await;
    model.and_then(|m| machine_kind_from_apple_product_name(&m))
}

pub async fn detect_linux_machine_kind() -> Option<EnvironmentMachineKind> {
    let kernel_release = read_optional_file(KERNEL_RELEASE_PATH).await;
    let chassis_type = read_optional_file(&format!("{DMI_ROOT}/chassis_type")).await;
    let sys_vendor = read_optional_file(&format!("{DMI_ROOT}/sys_vendor")).await;
    let product_name = read_optional_file(&format!("{DMI_ROOT}/product_name")).await;

    // Check WSL first; WSL 2 presents as a Hyper-V VM in DMI.
    if let Some(ref release) = kernel_release {
        if release.to_lowercase().contains("microsoft") {
            return Some(EnvironmentMachineKind::Linux);
        }
    }

    machine_kind_from_dmi(&DmiInput {
        chassis_type,
        sys_vendor,
        product_name,
    })
}

pub fn machine_kind_override_from_env(env_value: Option<&str>) -> Option<EnvironmentMachineKind> {
    // Config.schema EnvironmentMachineKind ORTRES_ENVIRONMENT_MACHINE_KIND option
    normalize(env_value).and_then(|v| EnvironmentMachineKind::from_str(&v))
}

pub async fn detect_server_environment_machine_kind(
    env_override: Option<&str>,
    platform: &str,
) -> Option<EnvironmentMachineKind> {
    if let Some(override_kind) = machine_kind_override_from_env(env_override) {
        return Some(override_kind);
    }
    match platform {
        "darwin" => detect_darwin_machine_kind().await,
        "linux" => detect_linux_machine_kind().await,
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_trims_and_none_for_empty() {
        assert_eq!(normalize(Some("  value  ")), Some("value".to_string()));
        assert_eq!(normalize(Some("   ")), None);
        assert_eq!(normalize(None), None);
    }

    #[test]
    fn machine_kind_from_apple_product_name_cases() {
        assert_eq!(
            machine_kind_from_apple_product_name("Macmini9,1"),
            Some(EnvironmentMachineKind::MacMini)
        );
        assert_eq!(
            machine_kind_from_apple_product_name("MacStudio"),
            Some(EnvironmentMachineKind::MacStudio)
        );
        assert_eq!(
            machine_kind_from_apple_product_name("MacBookPro18,1"),
            Some(EnvironmentMachineKind::Laptop)
        );
        assert_eq!(
            machine_kind_from_apple_product_name("iMac20,1"),
            Some(EnvironmentMachineKind::Desktop)
        );
        assert_eq!(
            machine_kind_from_apple_product_name("MacPro7,1"),
            Some(EnvironmentMachineKind::Desktop)
        );
        assert_eq!(machine_kind_from_apple_product_name("Unknown"), None);
        assert_eq!(
            machine_kind_from_apple_product_name("  Macmini  "),
            Some(EnvironmentMachineKind::MacMini)
        );
    }

    #[test]
    fn machine_kind_from_dmi_virtualization_markers() {
        let input = DmiInput {
            chassis_type: Some("3".to_string()),
            sys_vendor: Some("QEMU".to_string()),
            product_name: Some("Standard PC".to_string()),
        };
        assert_eq!(
            machine_kind_from_dmi(&input),
            Some(EnvironmentMachineKind::Cloud)
        );

        let input2 = DmiInput {
            chassis_type: Some("3".to_string()),
            sys_vendor: Some("VMware".to_string()),
            product_name: Some("VMware Virtual Platform".to_string()),
        };
        assert_eq!(
            machine_kind_from_dmi(&input2),
            Some(EnvironmentMachineKind::Cloud)
        );
    }

    #[test]
    fn machine_kind_from_dmi_chassis_kinds() {
        let kinds = dmi_chassis_kinds();
        assert_eq!(kinds.get("3"), Some(&EnvironmentMachineKind::Desktop));
        assert_eq!(kinds.get("8"), Some(&EnvironmentMachineKind::Laptop));
        assert_eq!(kinds.get("17"), Some(&EnvironmentMachineKind::Server));
        assert_eq!(kinds.get("99"), None);
    }

    #[test]
    fn machine_kind_from_dmi_apple_product() {
        let input = DmiInput {
            chassis_type: None,
            sys_vendor: Some("Apple Inc.".to_string()),
            product_name: Some("MacBookPro18,1".to_string()),
        };
        assert_eq!(
            machine_kind_from_dmi(&input),
            Some(EnvironmentMachineKind::Laptop)
        );
    }

    #[test]
    fn machine_kind_from_dmi_chassis_type_fallback() {
        let input = DmiInput {
            chassis_type: Some("8".to_string()),
            sys_vendor: None,
            product_name: None,
        };
        assert_eq!(
            machine_kind_from_dmi(&input),
            Some(EnvironmentMachineKind::Laptop)
        );
        let input2 = DmiInput {
            chassis_type: None,
            sys_vendor: None,
            product_name: None,
        };
        assert_eq!(machine_kind_from_dmi(&input2), None);
    }

    #[test]
    fn dmi_root_and_kernel_release_path_constants() {
        assert_eq!(DMI_ROOT, "/sys/class/dmi/id");
        assert_eq!(KERNEL_RELEASE_PATH, "/proc/sys/kernel/osrelease");
    }

    #[test]
    fn virtualization_markers_contains_expected() {
        assert!(VIRTUALIZATION_MARKERS.contains(&"qemu"));
        assert!(VIRTUALIZATION_MARKERS.contains(&"vmware"));
        assert!(VIRTUALIZATION_MARKERS.contains(&"amazon ec2"));
        assert!(VIRTUALIZATION_MARKERS.contains(&"virtual machine"));
    }

    #[test]
    fn machine_kind_override_from_env_cases() {
        assert_eq!(
            machine_kind_override_from_env(Some("  desktop  ")),
            Some(EnvironmentMachineKind::Desktop)
        );
        assert_eq!(
            machine_kind_override_from_env(Some("laptop")),
            Some(EnvironmentMachineKind::Laptop)
        );
        assert_eq!(machine_kind_override_from_env(Some("   ")), None);
        assert_eq!(machine_kind_override_from_env(None), None);
        assert_eq!(machine_kind_override_from_env(Some("invalid")), None);
    }

    #[tokio::test]
    async fn detect_server_environment_machine_kind_override_takes_precedence() {
        let result = detect_server_environment_machine_kind(Some("  server  "), "linux").await;
        assert_eq!(result, Some(EnvironmentMachineKind::Server));
    }

    #[tokio::test]
    async fn detect_server_environment_machine_kind_returns_none_for_unknown_platform() {
        let result = detect_server_environment_machine_kind(None, "win32").await;
        assert_eq!(result, None);
    }
}
