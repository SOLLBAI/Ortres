#![allow(dead_code)]

//! Managed update policy helpers, ported from `apps/server/src/policy/managedUpdates.ts`.
//!
//! `ManagedPolicyDocument` and `CliReleaseChannel` are not yet generated in `ortres-types`; the
//! structs below carry only the fields these two functions read.

use serde::Deserialize;

const MANAGED_UPDATES_SUFFIX: &str = " manages Ortres updates.";
const NIGHTLY_DENIED_SUFFIX: &str = " Only stable releases can be installed.";

/// `CliReleaseChannel` from `packages/shared/src/cliRelease.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CliReleaseChannel {
    Stable,
    Nightly,
    Preview,
}

/// The fields of `ManagedPolicyDocument` these helpers read.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ManagedPolicyDocument {
    pub organization: String,
    #[serde(default)]
    pub limits: Option<ManagedPolicyLimits>,
}

/// The fields of `ManagedPolicyLimits` these helpers read.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ManagedPolicyLimits {
    #[serde(default)]
    pub updates: Option<ManagedUpdatesPolicy>,
}

/// The fields of `ManagedUpdatesPolicy` these helpers read.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ManagedUpdatesPolicy {
    pub mode: String,
    #[serde(rename = "feedUrl", default)]
    pub feed_url: Option<String>,
    #[serde(rename = "allowNightly", default)]
    pub allow_nightly: Option<bool>,
}

/// The object `managedUpdateMirror` returns: the policy's organization and update feed URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedUpdateMirror {
    pub organization: String,
    pub feed_url: String,
}

fn managed_updates_message(organization: &str) -> String {
    format!("{organization}{MANAGED_UPDATES_SUFFIX}")
}

fn managed_nightly_denied_message(organization: &str) -> String {
    format!("{organization}{MANAGED_UPDATES_SUFFIX}{NIGHTLY_DENIED_SUFFIX}")
}

/// `managedUpdateMirror`.
pub fn managed_update_mirror(
    document: Option<&ManagedPolicyDocument>,
) -> Option<ManagedUpdateMirror> {
    let document = document?;
    let feed_url = document
        .limits
        .as_ref()?
        .updates
        .as_ref()?
        .feed_url
        .as_ref()?;
    Some(ManagedUpdateMirror {
        organization: document.organization.clone(),
        feed_url: feed_url.clone(),
    })
}

/// `managedUpdateRefusal`.
pub fn managed_update_refusal(
    document: Option<&ManagedPolicyDocument>,
    target_channel: Option<CliReleaseChannel>,
) -> Option<String> {
    let document = document?;
    let updates = document.limits.as_ref()?.updates.as_ref()?;
    if updates.mode == "off" {
        return Some(managed_updates_message(&document.organization));
    }
    if updates.allow_nightly == Some(false)
        && target_channel.is_some_and(|channel| channel != CliReleaseChannel::Stable)
    {
        return Some(managed_nightly_denied_message(&document.organization));
    }
    None
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn document(
        organization: &str,
        mode: &str,
        feed_url: Option<&str>,
        allow_nightly: Option<bool>,
    ) -> ManagedPolicyDocument {
        ManagedPolicyDocument {
            organization: organization.to_string(),
            limits: Some(ManagedPolicyLimits {
                updates: Some(ManagedUpdatesPolicy {
                    mode: mode.to_string(),
                    feed_url: feed_url.map(str::to_string),
                    allow_nightly,
                }),
            }),
        }
    }

    #[test]
    fn mirror_is_absent_without_a_document_feed_url() {
        assert_eq!(managed_update_mirror(None), None);
        let no_limits = ManagedPolicyDocument {
            organization: "Example Corp".to_string(),
            limits: None,
        };
        assert_eq!(managed_update_mirror(Some(&no_limits)), None);
        let without_feed = document("Example Corp", "auto", None, None);
        assert_eq!(managed_update_mirror(Some(&without_feed)), None);
    }

    #[test]
    fn mirror_returns_the_organization_and_feed_url() {
        let with_feed = document(
            "Example Corp",
            "auto",
            Some("https://updates.example/t3"),
            Some(false),
        );
        assert_eq!(
            managed_update_mirror(Some(&with_feed)),
            Some(ManagedUpdateMirror {
                organization: "Example Corp".to_string(),
                feed_url: "https://updates.example/t3".to_string(),
            })
        );
    }

    #[test]
    fn refusal_is_absent_without_a_document_or_updates_policy() {
        assert_eq!(managed_update_refusal(None, None), None);
        let no_limits = ManagedPolicyDocument {
            organization: "Example Corp".to_string(),
            limits: None,
        };
        assert_eq!(managed_update_refusal(Some(&no_limits), None), None);
        let no_updates = ManagedPolicyDocument {
            organization: "Example Corp".to_string(),
            limits: Some(ManagedPolicyLimits { updates: None }),
        };
        assert_eq!(managed_update_refusal(Some(&no_updates), None), None);
    }

    #[test]
    fn refusal_uses_the_managed_updates_message_when_updates_are_off() {
        let off = document("Example Corp", "off", None, None);
        assert_eq!(
            managed_update_refusal(Some(&off), None),
            Some("Example Corp manages Ortres updates.".to_string())
        );
    }

    #[test]
    fn refusal_denies_nightly_and_preview_when_allow_nightly_is_false() {
        let stable_only = document("Example Corp", "auto", None, Some(false));
        let expected = Some(
            "Example Corp manages Ortres updates. Only stable releases can be installed."
                .to_string(),
        );
        assert_eq!(
            managed_update_refusal(Some(&stable_only), Some(CliReleaseChannel::Nightly)),
            expected
        );
        assert_eq!(
            managed_update_refusal(Some(&stable_only), Some(CliReleaseChannel::Preview)),
            expected
        );
    }

    #[test]
    fn refusal_allows_stable_and_unset_targets_and_nightly_when_not_disallowed() {
        let stable_only = document("Example Corp", "auto", None, Some(false));
        assert_eq!(
            managed_update_refusal(Some(&stable_only), Some(CliReleaseChannel::Stable)),
            None
        );
        assert_eq!(managed_update_refusal(Some(&stable_only), None), None);
        let unrestricted = document("Example Corp", "auto", None, None);
        assert_eq!(
            managed_update_refusal(Some(&unrestricted), Some(CliReleaseChannel::Nightly)),
            None
        );
        let allowed = document("Example Corp", "auto", None, Some(true));
        assert_eq!(
            managed_update_refusal(Some(&allowed), Some(CliReleaseChannel::Nightly)),
            None
        );
    }

    #[test]
    fn policy_document_deserializes_the_camel_case_updates_fields() {
        let parsed: ManagedPolicyDocument = serde_json::from_str(
            r#"{"organization":"Example Corp","limits":{"updates":{"mode":"auto","feedUrl":"https://updates.example/t3","allowNightly":false}}}"#,
        )
        .expect("policy document");
        assert_eq!(
            parsed,
            document(
                "Example Corp",
                "auto",
                Some("https://updates.example/t3"),
                Some(false)
            )
        );
    }
}
