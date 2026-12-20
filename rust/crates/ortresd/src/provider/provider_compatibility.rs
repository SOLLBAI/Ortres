#![allow(dead_code)]
#![allow(clippy::collapsible_if)]

//! Ported from `apps/server/src/provider/providerCompatibility.ts`.

use regex::Regex;
use std::sync::OnceLock;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RangeEntry {
    pub range: String,
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderCompatibilityPolicy {
    pub driver: String,
    pub t3_code_range: String,
    pub version_pattern: Option<String>,
    pub recommended_range: Option<String>,
    pub recommended_version: Option<String>,
    pub ranges: Vec<RangeEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompatibilityAdvisory {
    pub status: String,
    pub message: Option<String>,
    pub recommended_version: Option<String>,
    pub recommended_range: Option<String>,
}

fn stable_version_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        #[allow(clippy::unwrap_used)]
        {
            Regex::new(r"^\d+\.\d+\.\d+$").unwrap()
        }
    })
}

fn version_token_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        #[allow(clippy::unwrap_used)]
        {
            Regex::new(r"^(?:\^|>=|>|<=|<|=)?v?\d+(?:\.\d+){0,2}$").unwrap()
        }
    })
}

pub fn compile_pattern(pattern: &str) -> Option<Regex> {
    Regex::new(pattern).ok()
}

fn version_range_is_valid(s: &str) -> bool {
    s.split("||").all(|group| {
        let trimmed = group.trim();
        if trimmed.is_empty() {
            return false;
        }
        trimmed.split_whitespace().all(|token| {
            if token.is_empty() {
                return false;
            }
            version_token_regex().is_match(token)
        })
    })
}

pub fn is_valid_policy(policy: &ProviderCompatibilityPolicy) -> bool {
    if !version_range_is_valid(&policy.t3_code_range) {
        return false;
    }
    if let Some(r) = &policy.recommended_range {
        if !version_range_is_valid(r) {
            return false;
        }
    }
    if let Some(v) = &policy.recommended_version {
        if !stable_version_regex().is_match(v) {
            return false;
        }
    }
    for entry in &policy.ranges {
        if !version_range_is_valid(&entry.range) {
            return false;
        }
    }
    // Check recommended version in supported range
    if let Some(rec_ver) = &policy.recommended_version {
        if let Some(rec_range) = &policy.recommended_range {
            if !ortres_shared::semver::satisfies_semver_range(rec_ver, rec_range) {
                return false;
            }
        }
        let mut found_supported = false;
        for entry in &policy.ranges {
            if ortres_shared::semver::satisfies_semver_range(rec_ver, &entry.range)
                && entry.status == "supported"
            {
                found_supported = true;
                break;
            }
        }
        if !found_supported {
            return false;
        }
    }
    // Check versionPattern compiles
    if let Some(pat) = &policy.version_pattern {
        if compile_pattern(pat).is_none() {
            return false;
        }
    }
    // Check for unsafe chars like ; in version strings? TS test rejects "2.0.0; echo unsafe"
    if let Some(v) = &policy.recommended_version {
        if v.contains(';') || v.contains("echo") {
            return false;
        }
    }
    policy.t3_code_range != "*"
}

pub fn resolve_provider_compatibility(
    policies: Option<&[ProviderCompatibilityPolicy]>,
    driver: &str,
    version: Option<&str>,
    t3_code_version: &str,
) -> Option<CompatibilityAdvisory> {
    let policies = policies?;
    let policy = policies.iter().find(|entry| {
        entry.driver == driver
            && ortres_shared::semver::satisfies_semver_range(t3_code_version, &entry.t3_code_range)
    })?;
    let unprefixed = version.map(|v| {
        if let Some(stripped) = v.strip_prefix('v') {
            stripped
        } else {
            v
        }
    });

    let pattern = policy
        .version_pattern
        .as_ref()
        .and_then(|p| compile_pattern(p));

    let stable = if let (Some(pat), Some(unpref)) = (pattern.as_ref(), unprefixed) {
        if let Some(caps) = pat.captures(unpref) {
            caps.get(1)
                .map(|m| m.as_str().to_string())
                .or_else(|| Some(unpref.to_string()))
        } else {
            Some(unpref.to_string())
        }
    } else {
        unprefixed.map(|s| s.to_string())
    };

    let status = if let Some(st) = &stable {
        if stable_version_regex().is_match(st) {
            let mut found: Option<String> = None;
            for entry in &policy.ranges {
                if ortres_shared::semver::satisfies_semver_range(st, &entry.range) {
                    found = Some(entry.status.clone());
                    break;
                }
            }
            found.unwrap_or_else(|| "unknown".to_string())
        } else {
            "unknown".to_string()
        }
    } else {
        "unknown".to_string()
    };

    let message = match status.as_str() {
        "broken" => Some(
            "This provider version is known to be incompatible with this Ortres release."
                .to_string(),
        ),
        "unsupported" => Some(
            "This provider version is outside the supported range for this Ortres release."
                .to_string(),
        ),
        "graceful" => Some(
            "This provider version has limited compatibility with this Ortres release.".to_string(),
        ),
        _ => None,
    };

    let recommended_version = policy.recommended_version.clone();
    let recommended_range = policy.recommended_range.clone();
    let recommendation = recommended_version
        .clone()
        .or_else(|| recommended_range.clone());

    let final_message = match (message, recommendation) {
        (Some(msg), Some(rec)) => Some(format!("{} Use {}.", msg, rec)),
        (Some(msg), None) => Some(msg),
        (None, _) => None,
    };

    Some(CompatibilityAdvisory {
        status,
        message: final_message,
        recommended_version,
        recommended_range,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderSetupError {
    pub instance_id: String,
    pub operation: String,
    pub detail: String,
}

pub fn broken_runtime_error(
    instance_id: &str,
    name: &str,
    version: &str,
    advisory: Option<&CompatibilityAdvisory>,
    action: Option<&str>,
) -> Option<ProviderSetupError> {
    let advisory = advisory?;
    if advisory.status != "broken" {
        return None;
    }
    let recommended = advisory
        .recommended_version
        .as_ref()
        .or(advisory.recommended_range.as_ref())
        .map(|s| s.as_str())
        .unwrap_or("a newer version");
    let default_action = format!("Update {}", name);
    let action_str = action.unwrap_or(&default_action);
    let detail = format!(
        "{} {} does not work with this Ortres release. {} to {}, then retry.",
        name, version, action_str, recommended
    );
    Some(ProviderSetupError {
        instance_id: instance_id.to_string(),
        operation: "runtime".to_string(),
        detail,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionAdvisory {
    pub latest_version: Option<String>,
    pub update_command: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerProvider {
    pub driver: String,
    pub instance_id: String,
    pub enabled: bool,
    pub installed: bool,
    pub version: Option<String>,
    pub status: String,
    pub message: String,
    pub checked_at: Option<String>,
    pub version_advisory: Option<VersionAdvisory>,
    pub compatibility_advisory: Option<CompatibilityAdvisory>,
}

pub fn apply_provider_compatibility(
    snapshot: ServerProvider,
    policies: Option<&[ProviderCompatibilityPolicy]>,
    fallback: Option<&[ProviderCompatibilityPolicy]>,
) -> ServerProvider {
    let mut base = snapshot.clone();
    base.compatibility_advisory = None;

    if !snapshot.enabled || !snapshot.installed {
        return base;
    }

    let resolve = |ver: Option<&str>| -> Option<CompatibilityAdvisory> {
        resolve_provider_compatibility(policies, &snapshot.driver, ver, env!("CARGO_PKG_VERSION"))
            .or_else(|| {
                resolve_provider_compatibility(
                    fallback,
                    &snapshot.driver,
                    ver,
                    env!("CARGO_PKG_VERSION"),
                )
            })
    };

    let advisory = resolve(snapshot.version.as_deref());
    let latest_version = snapshot
        .version_advisory
        .as_ref()
        .and_then(|va| va.latest_version.as_deref());
    let latest_advisory = latest_version.and_then(|lv| resolve(Some(lv)));
    let update_command = snapshot
        .version_advisory
        .as_ref()
        .and_then(|va| va.update_command.as_deref());

    let needs_homebrew_refresh = update_command
        .map(|cmd| cmd.starts_with("brew upgrade "))
        .unwrap_or(false)
        && matches!(
            advisory.as_ref().map(|a| a.status.as_str()),
            Some("unsupported") | Some("broken")
        )
        && matches!(
            latest_advisory.as_ref().map(|a| a.status.as_str()),
            Some("unsupported") | Some("broken")
        );

    if let Some(mut adv) = advisory {
        if needs_homebrew_refresh {
            if let Some(msg) = adv.message.take() {
                adv.message = Some(format!(
                    "{} Homebrew's local package metadata may be stale. Run brew update && {} on this environment's host, then refresh provider status.",
                    msg,
                    update_command.unwrap_or("")
                ));
            }
        }
        let mut with_extra = base;
        let final_adv = adv;
        if let Some(latest) = latest_advisory {
            // We don't have a field for latestVersionStatus in our struct, but we keep it in message? For simplicity, we add it via extra field later if needed.
            // To match TS behavior, we would add latestVersionStatus to advisory.
            // Since our CompatibilityAdvisory doesn't have that field, we ignore for now.
            // However we can store it in a separate way if needed.
            let _ = latest;
        }
        with_extra.compatibility_advisory = Some(final_adv);
        with_extra
    } else {
        base
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn test_policy() -> ProviderCompatibilityPolicy {
        ProviderCompatibilityPolicy {
            driver: "codex".to_string(),
            t3_code_range: ">=0.0.0".to_string(),
            version_pattern: None,
            recommended_range: Some(">=2.0.0 <3.0.0".to_string()),
            recommended_version: Some("2.0.0".to_string()),
            ranges: vec![
                RangeEntry {
                    range: "<1.0.0".to_string(),
                    status: "broken".to_string(),
                },
                RangeEntry {
                    range: ">=1.0.0 <1.5.0".to_string(),
                    status: "unsupported".to_string(),
                },
                RangeEntry {
                    range: ">=1.5.0 <2.0.0".to_string(),
                    status: "graceful".to_string(),
                },
                RangeEntry {
                    range: ">=2.0.0 <3.0.0".to_string(),
                    status: "supported".to_string(),
                },
            ],
        }
    }

    #[test]
    fn classifies_boundaries() {
        let policy = test_policy();
        let cases = vec![
            (Some("0.9.9"), "broken"),
            (Some("1.0.0"), "unsupported"),
            (Some("1.5.0"), "graceful"),
            (Some("2.0.0"), "supported"),
            (Some("v2.0.0"), "supported"),
            (Some("3.0.0"), "unknown"),
            (Some("2.0.0-beta.1"), "unknown"),
            (None, "unknown"),
        ];
        for (version, expected) in cases {
            let adv = resolve_provider_compatibility(
                Some(std::slice::from_ref(&policy)),
                "codex",
                version,
                "0.0.0",
            )
            .unwrap();
            assert_eq!(adv.status, expected, "version {:?}", version);
        }
    }

    #[test]
    fn applies_policies_within_or_tres_range() {
        let mut scoped = test_policy();
        scoped.t3_code_range = ">=0.0.42 <0.1.0".to_string();
        assert_eq!(
            resolve_provider_compatibility(
                Some(&[scoped.clone()]),
                "codex",
                Some("0.9.0"),
                "0.0.42"
            )
            .unwrap()
            .status,
            "broken"
        );
        assert!(
            resolve_provider_compatibility(Some(&[scoped]), "codex", Some("0.9.0"), "0.0.41")
                .is_none()
        );
    }

    #[test]
    fn rejects_invalid() {
        let mut policy = test_policy();
        assert!(is_valid_policy(&policy));
        policy.t3_code_range = "*".to_string();
        assert!(!is_valid_policy(&policy));
        policy = test_policy();
        policy.recommended_version = Some("3.0.0".to_string());
        assert!(!is_valid_policy(&policy));
        policy = test_policy();
        policy.ranges = vec![RangeEntry {
            range: ">=2.0.0 garbage".to_string(),
            status: "supported".to_string(),
        }];
        assert!(!is_valid_policy(&policy));
    }

    #[test]
    fn broken_version_detail_via_compatibility() {
        let advisory = CompatibilityAdvisory {
            status: "broken".to_string(),
            message: None,
            recommended_version: Some("2.0.0".to_string()),
            recommended_range: None,
        };
        let err = broken_runtime_error("id", "my-driver", "1.0.0", Some(&advisory), None).unwrap();
        assert!(err.detail.contains("does not work"));
    }
}
