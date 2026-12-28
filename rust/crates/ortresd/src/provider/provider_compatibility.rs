#![allow(dead_code)]
//! Port of `apps/server/src/provider/providerCompatibility.ts`.

use std::sync::LazyLock;

use ortres_provider::provider_core::server_compatibility::{
    BrokenVersionDetailInput, CompatibilityAdvisory as RatedVersion, broken_version_detail,
};
use ortres_provider::provider_core::server_provider_auth_flow::ProviderSetupError;
use ortres_shared::js_text::{is_js_space, js_trim};
use ortres_shared::semver::satisfies_semver_range;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RangeEntry {
    pub range: String,
    pub status: String,
}

/// `ProviderCompatibilityPolicy`; `is_valid_policy` holds its checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderCompatibilityPolicy {
    pub driver: String,
    pub t3_code_range: String,
    /// Matches a reported version that is not plain `X.Y.Z`; its first group is the version to rate.
    pub version_pattern: Option<String>,
    pub recommended_range: Option<String>,
    pub recommended_version: Option<String>,
    pub ranges: Vec<RangeEntry>,
}

/// `ServerProviderCompatibilityAdvisory`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompatibilityAdvisory {
    pub status: String,
    pub message: Option<String>,
    pub recommended_version: Option<String>,
    pub recommended_range: Option<String>,
    /// How the policy rates the latest version the provider could be updated to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_version_status: Option<String>,
}

static PACKAGE_VERSION: LazyLock<String> = LazyLock::new(|| {
    serde_json::from_str::<Value>(include_str!("../../../../../apps/server/package.json"))
        .ok()
        .and_then(|package| Some(package.get("version")?.as_str()?.to_owned()))
        .unwrap_or_default()
});

/// `packageJson.version`: the Ortres release policies are scoped to, not this crate's version.
pub fn package_version() -> &'static str {
    &PACKAGE_VERSION
}

fn is_digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())
}

/// `/^\d+\.\d+\.\d+$/`.
fn is_stable_version(value: &str) -> bool {
    value.split('.').count() == 3 && value.split('.').all(is_digits)
}

/// `VersionRange`'s filter.
fn is_version_range(value: &str) -> bool {
    // `/^(?:\^|>=|>|<=|<|=)?v?\d+(?:\.\d+){0,2}$/`
    let is_comparator = |token: &str| {
        let version = ["^", ">=", ">", "<=", "<", "="]
            .into_iter()
            .find_map(|operator| token.strip_prefix(operator))
            .unwrap_or(token);
        let version = version.strip_prefix('v').unwrap_or(version);
        version.split('.').count() <= 3 && version.split('.').all(is_digits)
    };
    value.split("||").all(|group| {
        let mut tokens = js_trim(group)
            .split(is_js_space)
            .filter(|token| !token.is_empty())
            .peekable();
        tokens.peek().is_some() && tokens.all(is_comparator)
    })
}

/// `compilePattern`. A pattern only JavaScript's engine supports, such as a lookahead, counts as
/// invalid.
pub fn compile_pattern(pattern: &str) -> Option<Regex> {
    Regex::new(pattern).ok()
}

fn first_status<'a>(policy: &'a ProviderCompatibilityPolicy, version: &str) -> Option<&'a str> {
    policy
        .ranges
        .iter()
        .find(|entry| satisfies_semver_range(version, &entry.range))
        .map(|entry| entry.status.as_str())
}

/// The checks of the `ProviderCompatibilityPolicy` schema.
pub fn is_valid_policy(policy: &ProviderCompatibilityPolicy) -> bool {
    is_version_range(&policy.t3_code_range)
        && policy
            .version_pattern
            .as_deref()
            .is_none_or(|pattern| compile_pattern(pattern).is_some())
        && policy
            .recommended_range
            .as_deref()
            .is_none_or(is_version_range)
        && policy
            .ranges
            .iter()
            .all(|entry| is_version_range(&entry.range))
        && policy.recommended_version.as_deref().is_none_or(|version| {
            is_stable_version(version)
                && policy
                    .recommended_range
                    .as_deref()
                    .is_none_or(|range| satisfies_semver_range(version, range))
                && first_status(policy, version) == Some("supported")
        })
}

/// `resolveProviderCompatibility`; `t3_code_version` defaults to `package_version()` in TypeScript.
pub fn resolve_provider_compatibility(
    policies: Option<&[ProviderCompatibilityPolicy]>,
    driver: &str,
    version: Option<&str>,
    t3_code_version: &str,
) -> Option<CompatibilityAdvisory> {
    let policy = policies?.iter().find(|entry| {
        entry.driver == driver && satisfies_semver_range(t3_code_version, &entry.t3_code_range)
    })?;
    let unprefixed = version.map(|version| version.strip_prefix('v').unwrap_or(version));
    // Without a pattern, build hashes, revisions and prereleases stay unknown.
    let pattern = policy.version_pattern.as_deref().and_then(compile_pattern);
    let stable = unprefixed.map(|version| {
        pattern
            .as_ref()
            .and_then(|pattern| pattern.captures(version)?.get(1))
            .map(|group| group.as_str())
            .filter(|group| !group.is_empty())
            .unwrap_or(version)
    });
    let status = stable
        .filter(|version| is_stable_version(version))
        .and_then(|version| first_status(policy, version))
        .unwrap_or("unknown");
    let message = match status {
        "broken" => {
            Some("This provider version is known to be incompatible with this Ortres release.")
        }
        "unsupported" => {
            Some("This provider version is outside the supported range for this Ortres release.")
        }
        "graceful" => {
            Some("This provider version has limited compatibility with this Ortres release.")
        }
        _ => None,
    };
    let recommendation = policy
        .recommended_version
        .as_ref()
        .or(policy.recommended_range.as_ref());
    Some(CompatibilityAdvisory {
        status: status.to_owned(),
        message: message.map(|message| match recommendation {
            Some(recommendation) => format!("{message} Use {recommendation}."),
            None => message.to_owned(),
        }),
        recommended_version: policy.recommended_version.clone(),
        recommended_range: policy.recommended_range.clone(),
        latest_version_status: None,
    })
}

/// `brokenRuntimeError`. The one refusal for a runtime the policy rates `broken`; `action` names how
/// this runtime is updated.
pub fn broken_runtime_error(
    instance_id: &str,
    name: &str,
    version: &str,
    advisory: Option<&CompatibilityAdvisory>,
    action: Option<&str>,
) -> Option<ProviderSetupError> {
    let detail = broken_version_detail(BrokenVersionDetailInput {
        name: name.to_owned(),
        version: version.to_owned(),
        advisory: advisory.map(|advisory| RatedVersion {
            status: advisory.status.clone(),
            recommended_version: advisory.recommended_version.clone(),
            recommended_range: advisory.recommended_range.clone(),
        }),
        action: action.map(str::to_owned),
    })?;
    Some(ProviderSetupError {
        instance_id: instance_id.to_owned(),
        operation: "runtime".to_owned(),
        detail,
        cause: None,
    })
}

/// `applyProviderCompatibility`; `snapshot` is the JSON of a `ServerProvider`.
pub fn apply_provider_compatibility(
    mut snapshot: Value,
    policies: Option<&[ProviderCompatibilityPolicy]>,
    fallback: Option<&[ProviderCompatibilityPolicy]>,
) -> Value {
    let Some(base) = snapshot.as_object_mut() else {
        return snapshot;
    };
    base.shift_remove("compatibilityAdvisory");
    let on = |key: &str| base.get(key) == Some(&Value::Bool(true));
    if !on("enabled") || !on("installed") {
        return snapshot;
    }
    let driver = base
        .get("driver")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let resolve = |version: Option<&str>| {
        [policies, fallback].into_iter().find_map(|policies| {
            resolve_provider_compatibility(policies, driver, version, package_version())
        })
    };
    let Some(mut advisory) = resolve(base.get("version").and_then(Value::as_str)) else {
        return snapshot;
    };
    let version_advisory = |key: &str| {
        base.get("versionAdvisory")
            .and_then(|advisory| advisory.get(key)?.as_str())
            .filter(|value| !value.is_empty())
    };
    let latest_status = version_advisory("latestVersion")
        .and_then(|version| resolve(Some(version)))
        .map(|latest| latest.status);
    let outdated = |status: &str| status == "unsupported" || status == "broken";
    // The maintenance resolver emits this command only for confirmed Homebrew installs.
    if let Some(update_command) = version_advisory("updateCommand")
        && update_command.starts_with("brew upgrade ")
        && outdated(&advisory.status)
        && latest_status.as_deref().is_some_and(outdated)
        && let Some(message) = &mut advisory.message
    {
        message.push_str(&format!(
            " Homebrew's local package metadata may be stale. Run brew update && {update_command} on this environment's host, then refresh provider status."
        ));
    }
    advisory.latest_version_status = latest_status;
    base.insert("compatibilityAdvisory".to_owned(), json!(advisory));
    snapshot
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::super::model_manifest::BUNDLED_MODEL_MANIFEST;
    use super::*;

    fn ranges(ranges: &[(&str, &str)]) -> Vec<RangeEntry> {
        ranges
            .iter()
            .map(|(range, status)| RangeEntry {
                range: (*range).to_owned(),
                status: (*status).to_owned(),
            })
            .collect()
    }

    fn policy() -> ProviderCompatibilityPolicy {
        ProviderCompatibilityPolicy {
            driver: "codex".to_owned(),
            t3_code_range: ">=0.0.0".to_owned(),
            version_pattern: None,
            recommended_version: Some("2.0.0".to_owned()),
            recommended_range: Some(">=2.0.0 <3.0.0".to_owned()),
            ranges: ranges(&[
                ("<1.0.0", "broken"),
                (">=1.0.0 <1.5.0", "unsupported"),
                (">=1.5.0 <2.0.0", "graceful"),
                (">=2.0.0 <3.0.0", "supported"),
            ]),
        }
    }

    fn with_ranges(entries: &[(&str, &str)]) -> ProviderCompatibilityPolicy {
        ProviderCompatibilityPolicy {
            ranges: ranges(entries),
            ..policy()
        }
    }

    fn provider() -> Value {
        json!({
            "driver": "codex", "instanceId": "codex-work", "enabled": true, "installed": true,
            "version": "0.9.0", "status": "error", "message": "Authentication failed",
            "checkedAt": "2026-09-22T00:00:00Z", "auth": { "status": "unauthenticated" },
            "models": [], "skills": [], "slashCommands": [],
        })
    }

    fn bundled() -> &'static [ProviderCompatibilityPolicy] {
        let manifest = BUNDLED_MODEL_MANIFEST.as_ref().unwrap();
        manifest.compatibility.as_deref().unwrap()
    }

    fn status(
        policies: &[ProviderCompatibilityPolicy],
        driver: &str,
        version: Option<&str>,
        t3_code_version: &str,
    ) -> Option<String> {
        resolve_provider_compatibility(Some(policies), driver, version, t3_code_version)
            .map(|advisory| advisory.status)
    }

    fn applied_status(snapshot: &Value) -> Option<&str> {
        snapshot.get("compatibilityAdvisory")?["status"].as_str()
    }

    #[test]
    fn keeps_releases_before_v2_on_the_opencode_1_policy_they_shipped_with() {
        // Older builds fetch main's manifest; their V1 orchestrator cannot drive OpenCode 2.
        for (version, expected) in [
            ("1.14.19", "supported"),
            ("2.0.18", "broken"),
            ("1.14.18", "broken"),
        ] {
            let advisory = resolve_provider_compatibility(
                Some(bundled()),
                "opencode",
                Some(version),
                "0.0.45",
            )
            .unwrap();
            assert_eq!(advisory.status, expected, "OpenCode {version} on 0.0.45");
            assert_eq!(advisory.recommended_version.as_deref(), Some("1.14.19"));
        }
        // The current policy rates a prerelease or build by its base version.
        for (version, expected) in [
            ("1.13.0-beta.1", "broken"),
            ("1.13.0+abc123", "broken"),
            ("2.1.0-rc.1", "supported"),
        ] {
            let rated = status(bundled(), "opencode", Some(version), package_version());
            assert_eq!(rated.as_deref(), Some(expected), "OpenCode {version}");
        }
        assert_eq!(status(bundled(), "pi", Some("1.0.0"), "0.0.45"), None);
    }

    #[test]
    fn compares_cursor_build_dates_without_treating_semver_prereleases_as_stable() {
        let cursor = ProviderCompatibilityPolicy {
            driver: "cursor".to_owned(),
            t3_code_range: policy().t3_code_range,
            version_pattern: Some(r"^(\d{4}\.\d{2}\.\d{2})-[a-f0-9]+$".to_owned()),
            recommended_range: None,
            recommended_version: None,
            ranges: ranges(&[
                ("<2026.05.09", "unsupported"),
                (">=2026.05.09", "supported"),
            ]),
        };
        for (version, expected) in [
            ("2026.05.08-a1b2c3d", "unsupported"),
            ("2026.05.09-a1b2c3d", "supported"),
            ("2026.09.22-f2b0fcd", "supported"),
            ("2026.05.09", "supported"),
            ("2026.05.09-beta.1", "unknown"),
        ] {
            let policies = std::slice::from_ref(&cursor);
            let rated = status(policies, "cursor", Some(version), package_version());
            assert_eq!(rated.as_deref(), Some(expected), "{version}");
        }
        let rated = status(
            &[policy()],
            "codex",
            Some("2.0.0-a1b2c3d"),
            package_version(),
        );
        assert_eq!(rated.as_deref(), Some("unknown"));
    }

    #[test]
    fn marks_antigravity_below_1_5_broken_and_recommends_1_5_12_in_the_bundled_manifest() {
        for version in [
            "1.1.1",
            "1.3.0",
            "1.4.1",
            "1.4.5",
            "1.4.9",
            "agy_acp_server_1.4.5",
            "1.4.5-beta",
        ] {
            let rated = status(bundled(), "antigravity", Some(version), package_version());
            assert_eq!(rated.as_deref(), Some("broken"), "{version}");
        }
        let supported = resolve_provider_compatibility(
            Some(bundled()),
            "antigravity",
            Some("1.5.11"),
            package_version(),
        )
        .unwrap();
        assert_eq!(supported.status, "supported");
        assert_eq!(supported.recommended_range.as_deref(), Some(">=1.5.12 <2"));
        // Stable releases before 0.1.10 cannot install the CLI, so they keep the policy they
        // shipped with.
        let rated = status(bundled(), "antigravity", Some("1.4.5"), "0.1.9");
        assert_eq!(rated.as_deref(), Some("supported"));
    }

    #[test]
    fn classifies_boundaries_and_treats_unlisted_versions_and_release_tags_as_unknown() {
        for (version, expected) in [
            (Some("0.9.9"), "broken"),
            (Some("1.0.0"), "unsupported"),
            (Some("1.5.0"), "graceful"),
            (Some("2.0.0"), "supported"),
            (Some("v2.0.0"), "supported"),
            (Some("3.0.0"), "unknown"),
            (Some("2.0.0-beta.1"), "unknown"),
            (None, "unknown"),
        ] {
            let rated = status(&[policy()], "codex", version, package_version());
            assert_eq!(rated.as_deref(), Some(expected), "{version:?}");
        }
    }

    #[test]
    fn applies_policies_only_within_their_ortres_version_range() {
        let scoped = [ProviderCompatibilityPolicy {
            t3_code_range: ">=0.0.42 <0.1.0".to_owned(),
            ..policy()
        }];
        for (version, expected) in [
            ("0.0.42", Some("broken")),
            ("0.0.45", Some("broken")),
            ("0.0.41", None),
            ("0.1.0", None),
        ] {
            let rated = status(&scoped, "codex", Some("0.9.0"), version);
            assert_eq!(rated.as_deref(), expected, "{version}");
        }
    }

    #[test]
    fn relaxes_remote_policy_without_losing_probe_errors_and_falls_back_when_a_policy_is_omitted() {
        let bundled = [policy()];
        let broken = apply_provider_compatibility(provider(), Some(&[]), Some(&bundled));
        assert_eq!(applied_status(&broken), Some("broken"));
        let relaxed = [with_ranges(&[(">=0.0.0", "supported")])];
        let supported =
            apply_provider_compatibility(broken.clone(), Some(&relaxed), Some(&bundled));
        assert_eq!(applied_status(&supported), Some("supported"));
        assert_eq!(supported["status"], "error");
        assert_eq!(supported["message"], "Authentication failed");
        let out_of_scope = [ProviderCompatibilityPolicy {
            t3_code_range: "<0.0.0".to_owned(),
            ..policy()
        }];
        let rated =
            apply_provider_compatibility(supported.clone(), Some(&out_of_scope), Some(&bundled));
        assert_eq!(applied_status(&rated), Some("broken"));
        let removed = apply_provider_compatibility(supported, Some(&[]), Some(&[]));
        assert_eq!(removed, provider());
        for key in ["enabled", "installed"] {
            let mut off = broken.clone();
            off[key] = json!(false);
            let off = apply_provider_compatibility(off, Some(&[]), Some(&bundled));
            assert_eq!(applied_status(&off), None);
        }
    }

    #[test]
    fn rejects_invalid_ranges_and_recommendations_outside_the_first_supported_match() {
        assert!(is_valid_policy(&policy()));
        let prefixed = ProviderCompatibilityPolicy {
            t3_code_range: ">=v0.0.42 <v0.1".to_owned(),
            recommended_range: Some("^v2".to_owned()),
            ..with_ranges(&[(">=v2.0 <v3", "supported")])
        };
        assert!(is_valid_policy(&prefixed));
        for (version, expected) in [("2.0.0", "supported"), ("3.0.0", "unknown")] {
            let policies = std::slice::from_ref(&prefixed);
            let rated = status(policies, "codex", Some(version), "0.0.45");
            assert_eq!(rated.as_deref(), Some(expected));
        }
        let mut shadowed = policy();
        shadowed
            .ranges
            .splice(0..0, ranges(&[(">=0.0.0", "broken")]));
        for invalid in [
            ProviderCompatibilityPolicy {
                t3_code_range: "*".to_owned(),
                ..policy()
            },
            ProviderCompatibilityPolicy {
                recommended_version: Some("3.0.0".to_owned()),
                ..policy()
            },
            with_ranges(&[(">=2.0.0 garbage", "supported")]),
            ProviderCompatibilityPolicy {
                recommended_version: Some("2.0.0; echo unsafe".to_owned()),
                ..policy()
            },
            shadowed,
            ProviderCompatibilityPolicy {
                version_pattern: Some("(".to_owned()),
                ..policy()
            },
            ProviderCompatibilityPolicy {
                t3_code_range: ">=1 ||".to_owned(),
                ..policy()
            },
        ] {
            assert!(!is_valid_policy(&invalid), "{invalid:?}");
        }
    }

    #[test]
    fn rates_the_latest_version_and_names_a_stale_homebrew() {
        let mut snapshot = provider();
        snapshot["versionAdvisory"] = json!({
            "latestVersion": "1.2.0", "updateCommand": "brew upgrade codex",
        });
        let policies = [policy()];
        let stale = apply_provider_compatibility(snapshot.clone(), Some(&policies), None);
        assert_eq!(
            stale["compatibilityAdvisory"],
            json!({
                "status": "broken",
                "message": "This provider version is known to be incompatible with this Ortres release. Use 2.0.0. Homebrew's local package metadata may be stale. Run brew update && brew upgrade codex on this environment's host, then refresh provider status.",
                "recommendedVersion": "2.0.0",
                "recommendedRange": ">=2.0.0 <3.0.0",
                "latestVersionStatus": "unsupported",
            })
        );
        snapshot["versionAdvisory"]["latestVersion"] = json!("2.1.0");
        let fresh = apply_provider_compatibility(snapshot, Some(&policies), None);
        assert_eq!(
            fresh["compatibilityAdvisory"]["latestVersionStatus"],
            "supported"
        );
        assert_eq!(
            fresh["compatibilityAdvisory"]["message"],
            "This provider version is known to be incompatible with this Ortres release. Use 2.0.0."
        );
    }

    #[test]
    fn refuses_only_a_broken_runtime() {
        let rate = |version| {
            resolve_provider_compatibility(
                Some(&[policy()]),
                "codex",
                Some(version),
                package_version(),
            )
        };
        let error = |version, action| {
            broken_runtime_error(
                "codex-work",
                "Codex",
                version,
                rate(version).as_ref(),
                action,
            )
        };
        assert_eq!(
            error("0.9.0", None),
            Some(ProviderSetupError {
                instance_id: "codex-work".to_owned(),
                operation: "runtime".to_owned(),
                detail: "Codex 0.9.0 does not work with this Ortres release. Update Codex to 2.0.0, then retry.".to_owned(),
                cause: None,
            })
        );
        assert!(
            error("0.9.0", Some("Reinstall it"))
                .unwrap()
                .detail
                .contains("release. Reinstall it to 2.0.0, then")
        );
        assert_eq!(error("1.0.0", None), None);
        assert_eq!(
            broken_runtime_error("codex-work", "Codex", "0.9.0", None, None),
            None
        );
    }
}
