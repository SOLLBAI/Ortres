#![allow(dead_code)]
//! Antigravity CLI release parsing, ported from
//! `apps/server/src/provider/antigravityCliRelease.ts`.

use serde_json::{Value, json};

pub const ANTIGRAVITY_CLI_MANIFEST_BASE: &str =
    "https://antigravity-cli-auto-updater-974169037036.us-central1.run.app/manifests";

/// `Manifest`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    pub version: String,
    pub url: String,
    pub sha512: String,
}

fn is_manifest_version(value: &str) -> bool {
    let mut parts = value.split('.');
    let (Some(major), Some(minor), Some(patch)) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    if parts.next().is_some() {
        return false;
    }
    [major, minor, patch]
        .iter()
        .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
}

fn is_sha512(value: &str) -> bool {
    value.len() == 128 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// `decodeManifest`.
pub fn decode_manifest(value: &Value) -> Option<Manifest> {
    let object = value.as_object()?;
    let version = object.get("version")?.as_str()?;
    if !is_manifest_version(version) {
        return None;
    }
    let url = object.get("url")?.as_str()?;
    let sha512 = object.get("sha512")?.as_str()?;
    if !is_sha512(sha512) {
        return None;
    }
    Some(Manifest {
        version: version.to_owned(),
        url: url.to_owned(),
        sha512: sha512.to_owned(),
    })
}

/// `AntigravityCliReleaseAsset`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AntigravityCliReleaseAsset {
    pub version: String,
    pub url: String,
    pub sha512: String,
    /// `{"name": ...}`.
    pub executable: Value,
    pub format: String,
}

/// `antigravityCliTarget`.
pub fn antigravity_cli_target(platform: &str, arch: &str, musl: bool) -> Option<String> {
    if !matches!(platform, "darwin" | "linux" | "win32") || !matches!(arch, "x64" | "arm64") {
        return None;
    }
    let os = if platform == "win32" {
        "windows"
    } else {
        platform
    };
    let cpu = if arch == "x64" { "amd64" } else { arch };
    let musl_suffix = if platform == "linux" && musl {
        "_musl"
    } else {
        ""
    };
    Some(format!("{os}_{cpu}{musl_suffix}"))
}

/// `parseAntigravityCliRelease`.
pub fn parse_antigravity_cli_release(
    value: &Value,
    platform: &str,
    arch: &str,
    musl: bool,
) -> Option<AntigravityCliReleaseAsset> {
    let manifest = decode_manifest(value)?;
    let _ = antigravity_cli_target(platform, arch, musl)?;
    let os = match platform {
        "darwin" => "mac",
        "win32" => "windows",
        _ => "linux",
    };
    let cpu = if arch == "x64" { "x64" } else { "arm64" };
    let suffix = if platform == "linux" && musl {
        "_musl"
    } else {
        ""
    };
    let extension = if platform == "win32" { "exe" } else { "tar.gz" };
    let folder_os = if platform == "win32" {
        "windows"
    } else {
        platform
    };
    let folder_cpu = if arch == "arm64" { "arm" } else { "x64" };
    let folder_suffix = if suffix.is_empty() { "" } else { "-musl" };
    let folder = format!("{folder_os}-{folder_cpu}{folder_suffix}");
    let prefix = format!(
        "https://storage.googleapis.com/antigravity-public/antigravity-cli/{}-",
        manifest.version
    );
    let rest = manifest.url.strip_prefix(&prefix).unwrap_or("");
    let bytes = rest.as_bytes();
    let digits_end = bytes
        .iter()
        .position(|byte| !byte.is_ascii_digit())
        .unwrap_or(bytes.len());
    if digits_end == 0 || bytes.get(digits_end) != Some(&b'/') {
        return None;
    }
    let remainder = rest.get(digits_end + 1..).unwrap_or("");
    let expected = format!("{folder}/cli_{os}_{cpu}{suffix}.{extension}");
    if remainder != expected {
        return None;
    }
    Some(AntigravityCliReleaseAsset {
        version: manifest.version,
        url: manifest.url,
        sha512: manifest.sha512.to_ascii_lowercase(),
        executable: json!({"name": if platform == "win32" { "agy.exe" } else { "antigravity" }}),
        format: if platform == "win32" {
            "executable".to_owned()
        } else {
            "tar.gz".to_owned()
        },
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn manifest() -> Value {
        json!({
            "version": "1.5.7",
            "url": "https://storage.googleapis.com/antigravity-public/antigravity-cli/1.5.7-123/darwin-arm/cli_mac_arm64.tar.gz",
            "sha512": "a".repeat(128),
        })
    }

    #[test]
    fn selects_googles_release_for_each_supported_target() {
        let cases = [
            (
                "darwin",
                "arm64",
                false,
                "darwin_arm64",
                "darwin-arm/cli_mac_arm64.tar.gz",
            ),
            (
                "darwin",
                "x64",
                false,
                "darwin_amd64",
                "darwin-x64/cli_mac_x64.tar.gz",
            ),
            (
                "linux",
                "arm64",
                false,
                "linux_arm64",
                "linux-arm/cli_linux_arm64.tar.gz",
            ),
            (
                "linux",
                "x64",
                false,
                "linux_amd64",
                "linux-x64/cli_linux_x64.tar.gz",
            ),
            (
                "linux",
                "arm64",
                true,
                "linux_arm64_musl",
                "linux-arm-musl/cli_linux_arm64_musl.tar.gz",
            ),
            (
                "linux",
                "x64",
                true,
                "linux_amd64_musl",
                "linux-x64-musl/cli_linux_x64_musl.tar.gz",
            ),
            (
                "win32",
                "arm64",
                false,
                "windows_arm64",
                "windows-arm/cli_windows_arm64.exe",
            ),
            (
                "win32",
                "x64",
                false,
                "windows_amd64",
                "windows-x64/cli_windows_x64.exe",
            ),
        ];
        for (platform, arch, musl, target, file) in cases {
            assert_eq!(
                antigravity_cli_target(platform, arch, musl).as_deref(),
                Some(target)
            );
            let value = json!({
                "version": "1.5.7",
                "url": format!("https://storage.googleapis.com/antigravity-public/antigravity-cli/1.5.7-123/{file}"),
                "sha512": "a".repeat(128),
            });
            let asset =
                parse_antigravity_cli_release(&value, platform, arch, musl).expect("release asset");
            assert_eq!(asset.version, "1.5.7");
            assert_eq!(
                asset.format,
                if platform == "win32" {
                    "executable"
                } else {
                    "tar.gz"
                }
            );
            assert_eq!(
                asset.executable["name"],
                json!(if platform == "win32" {
                    "agy.exe"
                } else {
                    "antigravity"
                })
            );
        }
    }

    #[test]
    fn rejects_invalid_or_mismatched_release_metadata() {
        let base = manifest();
        let base_url = base["url"].as_str().unwrap();
        let cases = [
            {
                let mut value = manifest();
                value["sha512"] = json!("invalid");
                value
            },
            {
                let mut value = manifest();
                value["url"] = json!(base_url.replace("https:", "http:"));
                value
            },
            {
                let mut value = manifest();
                value["url"] = json!(
                    base_url.replace("storage.googleapis.com", "storage.googleapis.com.evil.test")
                );
                value
            },
            {
                let mut value = manifest();
                value["url"] = json!(base_url.replace("antigravity-public", "another-bucket"));
                value
            },
            {
                let mut value = manifest();
                value["url"] = json!(base_url.replace("darwin-arm", "linux-arm"));
                value
            },
            {
                let mut value = manifest();
                value["url"] = json!(format!("{base_url}?redirect=elsewhere"));
                value
            },
            {
                let mut value = manifest();
                value["url"] = json!(base_url.replace("1.5.7-123", "1.5.6-123"));
                value
            },
        ];
        for value in cases {
            assert_eq!(
                parse_antigravity_cli_release(&value, "darwin", "arm64", false),
                None
            );
        }
    }
}
