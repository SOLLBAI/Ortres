#![allow(dead_code)]

//! Port of `apps/server/src/provider/HarnessDiscovery.ts` lines 1-322
//! (part 1 of the split; `newestExtensions`/`compareVersions`/`make` and
//! the scan/discover logic at line 323+ are later parts).
//!
//! The `HarnessDiscovery` Effect service, its `discover` method, and the
//! contract types (`HarnessDiscoveryInput`, `HarnessDiscoveryResult`,
//! `DiscoveredHarness`, `HarnessInstall`, `ProviderDriverKind`) are not
//! generated into `ortres-types` yet, so this part keeps the `driver`
//! field as the exact wire strings the catalogue passes to
//! `ProviderDriverKind.make(...)` and does not invent contract copies.
//! `extensionRoots` takes `join` as a closure exactly like the TS
//! signature, so platform path joining stays with the caller.

pub mod newest_extensions;
pub mod scan_desktop_apps;

/// `HarnessDiscovery` service name (line 33).
pub const HARNESS_DISCOVERY_SERVICE_NAME: &str = "ortres/provider/HarnessDiscovery";

/// `HarnessCatalogueEntry` (lines 35-50). `driver` is the
/// `ProviderDriverKind.make(...)` literal, kept as a plain string until
/// the contract type is generated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarnessCatalogueEntry {
    pub id: &'static str,
    pub name: &'static str,
    pub vendor: Option<&'static str>,
    pub driver: Option<&'static str>,
    pub commands: &'static [&'static str],
    pub extension_ids: &'static [&'static str],
    pub bundled_binaries: &'static [&'static str],
    pub acp_args: Option<&'static [&'static str]>,
    pub config_homes: &'static [&'static str],
}

/// `catalogue` (lines 52-259).
pub const CATALOGUE: &[HarnessCatalogueEntry] = &[
    HarnessCatalogueEntry {
        id: "claude",
        name: "Claude Code",
        vendor: Some("Anthropic"),
        driver: Some("claudeAgent"),
        commands: &["claude"],
        extension_ids: &[],
        bundled_binaries: &["claude"],
        acp_args: None,
        config_homes: &[".claude"],
    },
    HarnessCatalogueEntry {
        id: "codex",
        name: "Codex",
        vendor: Some("OpenAI"),
        driver: Some("codex"),
        commands: &["codex"],
        extension_ids: &[],
        bundled_binaries: &["codex"],
        acp_args: None,
        config_homes: &[".codex"],
    },
    HarnessCatalogueEntry {
        id: "cursor",
        name: "Cursor Agent",
        vendor: Some("Anysphere"),
        driver: Some("cursor"),
        commands: &["cursor-agent"],
        extension_ids: &[],
        bundled_binaries: &[],
        acp_args: None,
        config_homes: &[".cursor"],
    },
    HarnessCatalogueEntry {
        id: "grok",
        name: "Grok",
        vendor: Some("xAI"),
        driver: Some("grok"),
        commands: &["grok"],
        extension_ids: &[],
        bundled_binaries: &[],
        acp_args: None,
        config_homes: &[".grok"],
    },
    HarnessCatalogueEntry {
        id: "opencode",
        name: "OpenCode",
        vendor: None,
        driver: Some("opencode"),
        commands: &["opencode"],
        extension_ids: &[],
        bundled_binaries: &["opencode"],
        acp_args: None,
        config_homes: &[".config/opencode"],
    },
    HarnessCatalogueEntry {
        id: "kiro",
        name: "Kiro",
        vendor: Some("AWS"),
        driver: Some("kiro"),
        commands: &["kiro-cli"],
        extension_ids: &[],
        bundled_binaries: &[],
        acp_args: None,
        config_homes: &[".kiro"],
    },
    HarnessCatalogueEntry {
        id: "pi",
        name: "Pi",
        vendor: Some("Parallel"),
        driver: Some("pi"),
        commands: &["pi"],
        extension_ids: &[],
        bundled_binaries: &[],
        acp_args: None,
        config_homes: &[".pi"],
    },
    HarnessCatalogueEntry {
        id: "omp",
        name: "OMP",
        vendor: None,
        driver: Some("omp"),
        commands: &["omp"],
        extension_ids: &[],
        bundled_binaries: &[],
        acp_args: None,
        config_homes: &[],
    },
    HarnessCatalogueEntry {
        id: "muse",
        name: "Muse Code",
        vendor: None,
        driver: Some("muse"),
        commands: &["muse"],
        extension_ids: &[],
        bundled_binaries: &[],
        acp_args: None,
        config_homes: &[],
    },
    HarnessCatalogueEntry {
        id: "cline",
        name: "Cline",
        vendor: Some("Cline"),
        driver: None,
        commands: &["cline"],
        extension_ids: &["saoudrizwan.claude-dev"],
        bundled_binaries: &["cline"],
        acp_args: Some(&["--acp"]),
        config_homes: &[".cline"],
    },
    HarnessCatalogueEntry {
        id: "kilo-code",
        name: "Kilo Code",
        vendor: Some("Kilo"),
        driver: None,
        commands: &["kilo"],
        extension_ids: &["kilocode.kilo-code"],
        bundled_binaries: &["kilo"],
        acp_args: Some(&["acp"]),
        config_homes: &[".kilo"],
    },
    HarnessCatalogueEntry {
        id: "command-code",
        name: "Command Code",
        vendor: Some("Command Code"),
        driver: None,
        commands: &["command-code", "commandcode"],
        extension_ids: &["commandcode.commandcode-vscode"],
        bundled_binaries: &["command-code", "commandcode"],
        acp_args: Some(&["acp"]),
        config_homes: &[".command-code"],
    },
    HarnessCatalogueEntry {
        id: "roo-code",
        name: "Roo Code",
        vendor: Some("Roo"),
        driver: None,
        commands: &["roo"],
        extension_ids: &["rooveterinaryinc.roo-cline"],
        bundled_binaries: &["roo"],
        acp_args: None,
        config_homes: &[],
    },
    HarnessCatalogueEntry {
        id: "continue",
        name: "Continue",
        vendor: Some("Continue"),
        driver: None,
        commands: &["cn"],
        extension_ids: &["continue.continue"],
        bundled_binaries: &["cn"],
        acp_args: None,
        config_homes: &[".continue"],
    },
    HarnessCatalogueEntry {
        id: "copilot",
        name: "GitHub Copilot",
        vendor: Some("GitHub"),
        driver: None,
        commands: &["copilot"],
        extension_ids: &["github.copilot-chat"],
        bundled_binaries: &[],
        acp_args: None,
        config_homes: &[],
    },
    HarnessCatalogueEntry {
        id: "gemini",
        name: "Gemini CLI",
        vendor: Some("Google"),
        driver: None,
        commands: &["gemini"],
        extension_ids: &[],
        bundled_binaries: &[],
        acp_args: None,
        config_homes: &[".gemini"],
    },
    HarnessCatalogueEntry {
        id: "aider",
        name: "Aider",
        vendor: None,
        driver: None,
        commands: &["aider"],
        extension_ids: &[],
        bundled_binaries: &[],
        acp_args: None,
        config_homes: &[".aider"],
    },
    HarnessCatalogueEntry {
        id: "goose",
        name: "Goose",
        vendor: Some("Block"),
        driver: None,
        commands: &["goose"],
        extension_ids: &[],
        bundled_binaries: &[],
        acp_args: None,
        config_homes: &[".config/goose"],
    },
    HarnessCatalogueEntry {
        id: "amp",
        name: "Amp",
        vendor: Some("Sourcegraph"),
        driver: None,
        commands: &["amp"],
        extension_ids: &[],
        bundled_binaries: &[],
        acp_args: None,
        config_homes: &[".config/amp"],
    },
    HarnessCatalogueEntry {
        id: "qwen",
        name: "Qwen Code",
        vendor: Some("Alibaba"),
        driver: None,
        commands: &["qwen"],
        extension_ids: &[],
        bundled_binaries: &[],
        acp_args: None,
        config_homes: &[".qwen"],
    },
    HarnessCatalogueEntry {
        id: "crush",
        name: "Crush",
        vendor: Some("Charm"),
        driver: None,
        commands: &["crush"],
        extension_ids: &[],
        bundled_binaries: &[],
        acp_args: None,
        config_homes: &[".config/crush"],
    },
    HarnessCatalogueEntry {
        id: "droid",
        name: "Droid",
        vendor: Some("Factory"),
        driver: None,
        commands: &["droid"],
        extension_ids: &[],
        bundled_binaries: &[],
        acp_args: None,
        config_homes: &[".factory"],
    },
];

/// One VS Code-family extension root with its display host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtensionRoot {
    pub root: String,
    pub host: &'static str,
}

/// `extensionRoots` (lines 262-287). `platform` is the NodeJS platform
/// string (`"darwin"` adds the older macOS VS Code folder); `join` is the
/// caller's path joiner, exactly like the TS signature.
pub fn extension_roots<F: Fn(&[&str]) -> String>(
    home: &str,
    platform: &str,
    join: F,
) -> Vec<ExtensionRoot> {
    let relative: &[(&str, &str)] = &[
        (".vscode/extensions", "VS Code"),
        (".vscode-insiders/extensions", "VS Code Insiders"),
        (".vscode-oss/extensions", "VSCodium"),
        (".cursor/extensions", "Cursor"),
        (".windsurf/extensions", "Windsurf"),
        (".trae/extensions", "Trae"),
    ];
    let mut roots: Vec<ExtensionRoot> = relative
        .iter()
        .map(|(dir, host)| {
            let mut parts: Vec<&str> = vec![home];
            parts.extend(dir.split('/'));
            ExtensionRoot {
                root: join(&parts),
                host,
            }
        })
        .collect();
    // Older VS Code on macOS kept extensions outside the home folder.
    if platform == "darwin" {
        roots.push(ExtensionRoot {
            root: join(&[home, "Library", "Application Support", "Code", "Extensions"]),
            host: "VS Code",
        });
    }
    roots
}

/// `ExtensionManifest` (lines 289-293).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtensionManifest {
    pub id: String,
    pub name: String,
    pub version: Option<String>,
}

/// Reads only what identifies an extension; a broken manifest hides the folder.
pub fn parse_extension_manifest(raw: &str) -> Option<ExtensionManifest> {
    let parsed: serde_json::Value = serde_json::from_str(raw).ok()?;
    let manifest = parsed.as_object()?;
    let text = |key: &str| -> String {
        manifest
            .get(key)
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned()
    };
    let publisher = text("publisher");
    let name = text("name");
    if publisher.is_empty() || name.is_empty() {
        return None;
    }
    let version_raw = text("version");
    let version = (!version_raw.is_empty()).then_some(version_raw);
    let display_name = text("displayName");
    let display_name = if display_name.is_empty() {
        name.clone()
    } else {
        display_name
    };
    Some(ExtensionManifest {
        id: format!("{publisher}.{name}").to_lowercase(),
        name: display_name,
        version,
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use super::*;
    use pretty_assertions::assert_eq;

    fn manifest(parts: &[(&str, &str)]) -> String {
        let map: serde_json::Map<String, serde_json::Value> = parts
            .iter()
            .map(|(k, v)| ((*k).to_owned(), serde_json::json!(v)))
            .collect();
        serde_json::Value::Object(map).to_string()
    }

    // TS case: "reads the publisher, name, display name, and version"
    #[test]
    fn parse_extension_manifest_reads_identity_fields() {
        let parsed = parse_extension_manifest(&manifest(&[
            ("publisher", "kilocode"),
            ("name", "kilo-code"),
            ("displayName", "Kilo Code"),
            ("version", "7.8.32"),
        ]))
        .expect("manifest");
        assert_eq!(parsed.id, "kilocode.kilo-code");
        assert_eq!(parsed.name, "Kilo Code");
        assert_eq!(parsed.version.as_deref(), Some("7.8.32"));
    }

    // TS case: "keeps the folder name when the manifest has no display name"
    #[test]
    fn parse_extension_manifest_keeps_folder_name_without_display_name() {
        let parsed = parse_extension_manifest(&manifest(&[
            ("publisher", "saoudrizwan"),
            ("name", "claude-dev"),
        ]))
        .expect("manifest");
        assert_eq!(parsed.id, "saoudrizwan.claude-dev");
        assert_eq!(parsed.name, "claude-dev");
        assert!(parsed.version.is_none());
    }

    // TS case: "ignores a manifest without a publisher or name"
    #[test]
    fn parse_extension_manifest_ignores_missing_identity() {
        assert!(parse_extension_manifest(&manifest(&[("name", "claude-dev")])).is_none());
        assert!(parse_extension_manifest("not json").is_none());
        assert!(parse_extension_manifest("null").is_none());
        // Blank/whitespace identity and non-string fields hide the folder too.
        assert!(
            parse_extension_manifest(&manifest(&[("publisher", "  "), ("name", "x")])).is_none()
        );
        assert!(parse_extension_manifest(r#"{"publisher": 3, "name": "x"}"#).is_none());
        assert!(
            parse_extension_manifest(r#"{"publisher": "P", "name": "x", "version": "  "}"#)
                .expect("blank version is fine")
                .version
                .is_none()
        );
    }

    // TS case: "looks in the VS Code-family folders under the home directory"
    #[test]
    fn extension_roots_win32_layout() {
        let roots = extension_roots(r"C:\Users\dev", "win32", |parts| parts.join("\\"));
        let hosts: Vec<&str> = roots.iter().map(|r| r.host).collect();
        assert_eq!(
            hosts,
            [
                "VS Code",
                "VS Code Insiders",
                "VSCodium",
                "Cursor",
                "Windsurf",
                "Trae"
            ]
        );
        assert_eq!(roots[0].root, r"C:\Users\dev\.vscode\extensions");
        assert_eq!(roots[3].root, r"C:\Users\dev\.cursor\extensions");
    }

    #[test]
    fn extension_roots_darwin_adds_legacy_folder() {
        let roots = extension_roots("/Users/dev", "darwin", |parts| parts.join("/"));
        assert_eq!(roots.len(), 7);
        assert_eq!(roots[6].host, "VS Code");
        assert_eq!(
            roots[6].root,
            "/Users/dev/Library/Application Support/Code/Extensions"
        );
        assert_eq!(
            extension_roots("/Users/dev", "linux", |parts| parts.join("/")).len(),
            6
        );
    }

    #[test]
    fn catalogue_covers_part1_entries() {
        assert_eq!(CATALOGUE.len(), 22);
        let by_id = |id: &str| CATALOGUE.iter().find(|e| e.id == id).expect("entry");
        assert_eq!(by_id("claude").driver, Some("claudeAgent"));
        assert_eq!(by_id("cline").acp_args, Some(&["--acp"][..]));
        assert_eq!(
            by_id("kilo-code").extension_ids,
            &["kilocode.kilo-code"][..]
        );
        assert_eq!(
            by_id("command-code").commands,
            &["command-code", "commandcode"][..]
        );
        assert!(by_id("opencode").vendor.is_none());
        assert_eq!(
            HARNESS_DISCOVERY_SERVICE_NAME,
            "ortres/provider/HarnessDiscovery"
        );
    }
}
