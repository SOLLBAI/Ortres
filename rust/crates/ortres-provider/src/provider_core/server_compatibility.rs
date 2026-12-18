#![allow(dead_code)]

//! Ported from `packages/provider-core/src/server/compatibility.ts`.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompatibilityAdvisory {
    pub status: String,
    pub recommended_version: Option<String>,
    pub recommended_range: Option<String>,
}

pub type ProviderCompatibilityLookup =
    dyn Fn(&str, &str) -> Option<CompatibilityAdvisory> + Send + Sync;

pub fn no_compatibility_policy() -> Option<CompatibilityAdvisory> {
    None
}

pub fn broken_version_detail(input: BrokenVersionDetailInput) -> Option<String> {
    if input.advisory.as_ref().map(|a| a.status.as_str()) != Some("broken") {
        return None;
    }
    let advisory = input.advisory?;
    let target = advisory
        .recommended_version
        .or(advisory.recommended_range)
        .unwrap_or_else(|| "a newer version".to_string());
    let action = input
        .action
        .unwrap_or_else(|| format!("Update {}", input.name));
    Some(format!(
        "{} {} does not work with this Ortres release. {} to {}, then retry.",
        input.name, input.version, action, target
    ))
}

#[derive(Debug, Clone)]
pub struct BrokenVersionDetailInput {
    pub name: String,
    pub version: String,
    pub advisory: Option<CompatibilityAdvisory>,
    pub action: Option<String>,
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn no_policy_returns_none() {
        assert_eq!(no_compatibility_policy(), None);
    }

    #[test]
    fn broken_detail() {
        let input = BrokenVersionDetailInput {
            name: "my-driver".to_string(),
            version: "1.0.0".to_string(),
            advisory: Some(CompatibilityAdvisory {
                status: "broken".to_string(),
                recommended_version: Some("2.0.0".to_string()),
                recommended_range: None,
            }),
            action: None,
        };
        let detail = broken_version_detail(input).unwrap();
        assert!(detail.contains("does not work"));
        assert!(detail.contains("2.0.0"));

        let not_broken = BrokenVersionDetailInput {
            name: "x".to_string(),
            version: "1".to_string(),
            advisory: Some(CompatibilityAdvisory {
                status: "ok".to_string(),
                recommended_version: None,
                recommended_range: None,
            }),
            action: None,
        };
        assert!(broken_version_detail(not_broken).is_none());
    }
}
