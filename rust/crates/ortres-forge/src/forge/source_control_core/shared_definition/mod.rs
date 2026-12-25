#![allow(dead_code)]

//! Ported from `packages/source-control-core/src/shared/definition.ts` lines 1–405.
//! Part 1 holds shared types and mod lines for other parts.

pub mod http_url;
pub mod source_control_host_settings_schema;

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// The two strings are what `changeRequestHost` and the project's `repositoryIdentity` produce
/// from a git remote — lower case, no port, the full path below the host — because links are
/// matched against those. `authority` keeps the port for hosts whose identity includes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeRequestLink {
    pub host: String,
    pub repository: String,
    pub number: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub authority: Option<String>,
}

/// An issue as a URL names it: the host it is served from, the container the tracker addresses
/// it by, and its native key there. Written like a project's own binding, lower case, because
/// links are matched against those.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueLink {
    pub host: String,
    pub scope: String,
    #[serde(rename = "scopeAlias")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope_alias: Option<String>,
    pub key: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedChangeRequestUrl {
    pub host: String,
    pub repository: String,
    pub number: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub authority: Option<String>,
    #[serde(rename = "repositoryUrl")]
    pub repository_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitLink {
    pub host: String,
    pub repository: String,
    pub sha: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub authority: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitUrlInput {
    pub host: String,
    pub repository: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(rename = "remoteUrl")]
    pub remote_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(rename = "webUrl")]
    pub web_url: Option<String>,
    pub sha: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeRequestTerminology {
    #[serde(rename = "shortLabel")]
    pub short_label: String,
    #[serde(rename = "shortLabelWithArticle")]
    pub short_label_with_article: String,
    pub singular: String,
    pub plural: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeRequestUrlInput {
    pub host: String,
    pub repository: String,
    pub number: u64,
    #[serde(rename = "remoteUrl")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote_url: Option<String>,
    #[serde(rename = "webUrl")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub web_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeRequestProjectIdentity {
    #[serde(rename = "canonicalKey")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub canonical_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub locator: Option<ChangeRequestHostLocator>,
    #[serde(rename = "webUrl")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub web_url: Option<String>,
    #[serde(rename = "displayName")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeRequestHostLocator {
    #[serde(rename = "remoteUrl")]
    pub remote_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeRequestHostIdentity {
    #[serde(rename = "canonicalKey")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub canonical_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub locator: Option<ChangeRequestHostLocator>,
    #[serde(rename = "webUrl")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub web_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepositorySelectorIdentity {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(rename = "displayName")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueScopeIdentity {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(rename = "displayName")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(rename = "canonicalKey")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub canonical_key: Option<String>,
}

/// A git-host tracker a project's issues are read from and filed in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueBinding {
    pub tracker: String,
    pub host: String,
    pub scope: String,
}

/// A git remote's host, as `recognizeRemote` reads it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitRemoteHost {
    #[serde(rename = "remoteUrl")]
    pub remote_url: String,
    pub host: String,
    pub hostname: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeRequestCheckoutInput {
    pub number: u64,
    #[serde(rename = "headBranch")]
    pub head_branch: String,
    #[serde(rename = "headRepositoryNameWithOwner")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head_repository_name_with_owner: Option<String>,
    #[serde(rename = "repositoryUrl")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repository_url: Option<String>,
}

/// Media a host serves only to a request carrying a credential, as `mediaUrl` reads it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceControlMediaUrl {
    #[serde(rename = "fetchUrl")]
    pub fetch_url: String,
    #[serde(rename = "fileName")]
    pub file_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub immutable: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReferenceAutolink {
    pub index: usize,
    pub text: String,
    pub label: String,
    pub url: String,
    pub kind: String,
}

/// A host's mark as data, so web and mobile draw the same artwork without React in the host's package.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SourceControlIcon {
    #[serde(rename = "viewBox")]
    pub view_box: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gradients: Option<Vec<SourceControlIconGradient>>,
    pub paths: Vec<SourceControlIconPath>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SourceControlIconGradient {
    pub id: String,
    pub x1: f64,
    pub y1: f64,
    pub x2: f64,
    pub y2: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transform: Option<String>,
    pub stops: Vec<SourceControlIconGradientStop>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SourceControlIconGradientStop {
    pub offset: f64,
    pub color: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub opacity: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum SourceControlIconPaint {
    Color(String),
    Gradient { gradient: String },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SourceControlIconPath {
    pub d: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fill: Option<SourceControlIconPaint>,
    #[serde(rename = "fillRule")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fill_rule: Option<String>,
    #[serde(rename = "fillOpacity")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fill_opacity: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stroke: Option<String>,
    #[serde(rename = "strokeWidth")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stroke_width: Option<f64>,
}

/// Whether the mark is drawn in the text colour alone, so a client may tint it.
pub fn is_monochrome_source_control_icon(icon: &SourceControlIcon) -> bool {
    icon.paths.iter().all(|path| {
        (path.fill.is_none()
            || matches!(path.fill.as_ref(), Some(SourceControlIconPaint::Color(c)) if c == "currentColor"))
            && (path.stroke.is_none() || path.stroke.as_deref() == Some("currentColor"))
    })
}

/// For a host whose server signs in per hostname, with a saved token or one of a CLI's logins.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceControlHostCredentials {
    #[serde(rename = "cliName")]
    pub cli_name: String,
    #[serde(rename = "cliLabel")]
    pub cli_label: String,
    #[serde(rename = "loginCommand")]
    pub login_command: String,
    #[serde(rename = "tokenEnvVar")]
    pub token_env_var: String,
    #[serde(rename = "tokenAccess")]
    pub token_access: String,
    #[serde(rename = "newTokenUrl")]
    pub new_token_url: String,
    #[serde(rename = "appSignIn")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app_sign_in: Option<SourceControlAppSignIn>,
}

/// A forge app the server signs in to with a device code, on the hosts it is registered on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceControlAppSignIn {
    #[serde(rename = "appName")]
    pub app_name: String,
    pub hosts: Vec<String>,
    #[serde(rename = "installUrl")]
    pub install_url: String,
    #[serde(rename = "revokeUrl")]
    pub revoke_url: String,
}

pub type SourceControlHostName = String;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostAccountChoice {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostCredentialSettingsFields {
    pub hosts: HashMap<String, HostAccountChoice>,
    pub tokens: HashMap<String, String>,
    #[serde(rename = "signIns")]
    pub sign_ins: HashMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostCredentialSettings {
    pub hosts: HashMap<String, HostAccountChoice>,
    pub tokens: HashMap<String, String>,
    #[serde(rename = "signIns")]
    pub sign_ins: HashMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SourceControlDefinition {
    pub kind: String,
    pub label: String,
    #[serde(rename = "pickerLabel")]
    pub picker_label: String,
    pub icon: Option<SourceControlIcon>,
    #[serde(rename = "searchKeywords")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub search_keywords: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credentials: Option<SourceControlHostCredentials>,
    #[serde(rename = "changeRequest")]
    pub change_request: ChangeRequestTerminology,
    #[serde(rename = "repositoryPathHint")]
    pub repository_path_hint: String,
    #[serde(rename = "publicHost")]
    pub public_host: Option<String>,
    #[serde(rename = "publishDescription")]
    pub publish_description: String,
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn change_request_link_fields() {
        let link = ChangeRequestLink {
            host: "github.com".to_string(),
            repository: "owner/repo".to_string(),
            number: 123,
            authority: None,
        };
        assert_eq!(link.host, "github.com");
        assert_eq!(link.number, 123);
    }

    #[test]
    fn issue_link_with_alias() {
        let issue = IssueLink {
            host: "github.com".to_string(),
            scope: "owner/repo".to_string(),
            scope_alias: Some("owner/repo-alias".to_string()),
            key: "123".to_string(),
        };
        assert_eq!(issue.scope_alias, Some("owner/repo-alias".to_string()));
    }

    #[test]
    fn parsed_change_request_url_has_repo_url() {
        let parsed = ParsedChangeRequestUrl {
            host: "github.com".to_string(),
            repository: "owner/repo".to_string(),
            number: 1,
            authority: None,
            repository_url: "https://github.com/owner/repo".to_string(),
        };
        assert_eq!(parsed.repository_url, "https://github.com/owner/repo");
    }

    #[test]
    fn commit_link_fields() {
        let commit = CommitLink {
            host: "github.com".to_string(),
            repository: "owner/repo".to_string(),
            sha: "abc123".to_string(),
            authority: None,
        };
        assert_eq!(commit.sha, "abc123");
    }

    #[test]
    fn change_request_terminology_labels() {
        let term = ChangeRequestTerminology {
            short_label: "PR".to_string(),
            short_label_with_article: "a PR".to_string(),
            singular: "pull request".to_string(),
            plural: "pull requests".to_string(),
        };
        assert_eq!(term.short_label, "PR");
        assert_eq!(term.short_label_with_article, "a PR");
    }

    #[test]
    fn is_monochrome_icon_check() {
        let icon = SourceControlIcon {
            view_box: "0 0 24 24".to_string(),
            gradients: None,
            paths: vec![SourceControlIconPath {
                d: "M0 0".to_string(),
                fill: Some(SourceControlIconPaint::Color("currentColor".to_string())),
                fill_rule: None,
                fill_opacity: None,
                stroke: Some("currentColor".to_string()),
                stroke_width: None,
            }],
        };
        assert_eq!(is_monochrome_source_control_icon(&icon), true);

        let colored = SourceControlIcon {
            view_box: "0 0 24 24".to_string(),
            gradients: None,
            paths: vec![SourceControlIconPath {
                d: "M0 0".to_string(),
                fill: Some(SourceControlIconPaint::Color("#fff".to_string())),
                fill_rule: None,
                fill_opacity: None,
                stroke: None,
                stroke_width: None,
            }],
        };
        assert_eq!(is_monochrome_source_control_icon(&colored), false);
    }

    #[test]
    fn host_account_choice_default_enabled() {
        let choice = HostAccountChoice {
            account: Some("my-account".to_string()),
            enabled: default_true(),
        };
        assert_eq!(choice.enabled, true);
    }

    #[test]
    fn source_control_definition_fields() {
        let def = SourceControlDefinition {
            kind: "github".to_string(),
            label: "GitHub".to_string(),
            picker_label: "GitHub".to_string(),
            icon: None,
            search_keywords: Some(vec!["gh".to_string()]),
            credentials: None,
            change_request: ChangeRequestTerminology {
                short_label: "PR".to_string(),
                short_label_with_article: "a PR".to_string(),
                singular: "pull request".to_string(),
                plural: "pull requests".to_string(),
            },
            repository_path_hint: "owner/repo".to_string(),
            public_host: Some("github.com".to_string()),
            publish_description: "Publish to GitHub".to_string(),
        };
        assert_eq!(def.kind, "github");
        assert_eq!(def.repository_path_hint, "owner/repo");
    }

    #[test]
    fn git_remote_host_fields() {
        let remote = GitRemoteHost {
            remote_url: "git@github.com:owner/repo.git".to_string(),
            host: "github.com".to_string(),
            hostname: "github.com".to_string(),
        };
        assert_eq!(remote.hostname, "github.com");
    }

    #[test]
    fn media_url_fields() {
        let media = SourceControlMediaUrl {
            fetch_url: "https://example.com/media".to_string(),
            file_name: "image.png".to_string(),
            kind: Some("image".to_string()),
            immutable: Some(true),
        };
        assert_eq!(media.file_name, "image.png");
        assert_eq!(media.immutable, Some(true));
    }
}
