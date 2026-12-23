#![allow(dead_code)]

//! Port of `packages/source-control-bitbucket/src/server/BitbucketApi.ts` lines 314–617: the
//! branching-model and user schemas, what the `BitbucketApi` methods take, and the pure helpers
//! around them. The service itself is the struct in `origin_of`.

use std::sync::LazyLock;

use ortres_shared::js_text::{is_js_space, js_trim};
use regex::Regex;
use serde::{Deserialize, Deserializer};
use serde_json::Value;
use unicode_normalization::UnicodeNormalization as _;

use super::{BitbucketApiEnvConfig, BitbucketApiError, RawBitbucketRepository, not_null};
use crate::forge::source_control_bitbucket::server_bitbucket_pull_requests::BitbucketRepositoryRef;
use crate::forge::source_control_core::server_discovery::{
    SourceControlProviderAuth, SourceControlProviderAuthStatus,
};
use crate::server_source_control_provider::{
    SourceControlProviderContext, SourceControlRefSelector, SourceControlRepositoryCloneUrls,
    SourceControlRepositoryVisibility, parse_source_control_owner_ref,
};
use crate::settings_secret_value::{SettingsSecretUnresolvedError, SettingsSecretValue};
use crate::vcs_status::local::userless_scp_host;

/// `Schema.optional(TrimmedNonEmptyString)`: the key may be missing but not `null`.
fn optional_trimmed_non_empty<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    super::trimmed_non_empty(deserializer).map(Some)
}

/// `RawBitbucketBranchingModelSchema`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RawBitbucketBranchingModel {
    #[serde(default, deserialize_with = "not_null")]
    pub development: Option<RawBitbucketBranchingModelDevelopment>,
}

/// The inline `development` struct of `RawBitbucketBranchingModelSchema`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RawBitbucketBranchingModelDevelopment {
    #[serde(default)]
    pub branch: Option<RawBitbucketBranchingModelBranch>,
    #[serde(default, deserialize_with = "not_null")]
    pub is_valid: Option<bool>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default, deserialize_with = "not_null")]
    pub use_mainbranch: Option<bool>,
}

/// The inline `development.branch` struct of `RawBitbucketBranchingModelSchema`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RawBitbucketBranchingModelBranch {
    #[serde(default, deserialize_with = "optional_trimmed_non_empty")]
    pub name: Option<String>,
}

/// `BitbucketUserSchema`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct BitbucketUser {
    #[serde(default, deserialize_with = "optional_trimmed_non_empty")]
    pub username: Option<String>,
    #[serde(default, deserialize_with = "optional_trimmed_non_empty")]
    pub display_name: Option<String>,
    #[serde(default, deserialize_with = "optional_trimmed_non_empty")]
    pub account_id: Option<String>,
}

/// `BitbucketRepositoryLocator`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BitbucketRepositoryLocator {
    pub workspace: String,
    pub repo_slug: String,
}

/// The methods `BitbucketApi.request` takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BitbucketApiMethod {
    Get,
    Post,
    Put,
    Delete,
}

/// The states `BitbucketApi.listPullRequests` takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BitbucketPullRequestStateFilter {
    Open,
    Closed,
    Merged,
    All,
}

/// `BitbucketApi.request` input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BitbucketApiRequestInput {
    pub method: BitbucketApiMethod,
    pub url: String,
    pub body: Option<String>,
    pub max_bytes: Option<usize>,
}

/// `BitbucketApi.request` result.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BitbucketApiRequestOutput {
    pub body: String,
    pub truncated: bool,
}

/// `BitbucketApi.listPullRequests` input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListPullRequestsInput {
    pub cwd: String,
    pub context: Option<SourceControlProviderContext>,
    pub head_selector: String,
    pub source: Option<SourceControlRefSelector>,
    pub state: BitbucketPullRequestStateFilter,
    pub limit: Option<usize>,
}

/// `BitbucketApi.getPullRequest` input.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GetPullRequestInput {
    pub cwd: String,
    pub context: Option<SourceControlProviderContext>,
    pub reference: String,
}

/// `BitbucketApi.getRepositoryCloneUrls` input.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GetRepositoryCloneUrlsInput {
    pub cwd: String,
    pub context: Option<SourceControlProviderContext>,
    pub repository: String,
}

/// `BitbucketApi.createRepository` input.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CreateRepositoryInput {
    pub cwd: String,
    pub repository: String,
    pub visibility: SourceControlRepositoryVisibility,
}

/// `BitbucketApi.createPullRequest` input.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CreatePullRequestInput {
    pub cwd: String,
    pub context: Option<SourceControlProviderContext>,
    pub base_branch: String,
    pub head_selector: String,
    pub source: Option<SourceControlRefSelector>,
    pub target: Option<SourceControlRefSelector>,
    pub title: String,
    pub body_file: String,
}

/// `BitbucketApi.getDefaultBranch` input.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GetDefaultBranchInput {
    pub cwd: String,
    pub context: Option<SourceControlProviderContext>,
}

/// `BitbucketApi.checkoutPullRequest` input.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CheckoutPullRequestInput {
    pub cwd: String,
    pub context: Option<SourceControlProviderContext>,
    pub reference: String,
    pub force: Option<bool>,
}

/// `nonEmpty`.
pub fn non_empty(value: Option<&str>) -> Option<String> {
    let trimmed = value.map(js_trim)?;
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// `urlMatch`'s pattern. JavaScript's `.` stops at line terminators.
static CHANGE_REQUEST_URL: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(
        r"(?i-u:pull-requests|pullrequests|pull-request|pull|pr)/([0-9]+)(?:[^0-9][^\n\r\u{2028}\u{2029}]*)?$",
    )
    .ok()
});

fn first_group<'a>(pattern: &LazyLock<Option<Regex>>, text: &'a str) -> Option<&'a str> {
    let captures = pattern.as_ref()?.captures(text)?;
    captures.get(1).map(|group| group.as_str())
}

/// `normalizeChangeRequestId`.
pub fn normalize_change_request_id(reference: &str) -> String {
    let trimmed = js_trim(reference);
    let trimmed = trimmed.strip_prefix('#').unwrap_or(trimmed);
    first_group(&CHANGE_REQUEST_URL, trimmed)
        .unwrap_or(trimmed)
        .to_string()
}

/// `sourceWorkspace`.
pub fn source_workspace(
    head_selector: &str,
    source: Option<&SourceControlRefSelector>,
) -> Option<String> {
    if let Some(owner) = source
        .and_then(|selector| selector.owner.as_deref())
        .filter(|owner| !owner.is_empty())
    {
        return Some(owner.to_string());
    }
    parse_source_control_owner_ref(head_selector).and_then(|selector| selector.owner)
}

/// `toBitbucketStates`.
pub fn to_bitbucket_states(state: BitbucketPullRequestStateFilter) -> &'static [&'static str] {
    match state {
        BitbucketPullRequestStateFilter::Open => &["OPEN"],
        BitbucketPullRequestStateFilter::Closed => &["DECLINED", "SUPERSEDED"],
        BitbucketPullRequestStateFilter::Merged => &["MERGED"],
        BitbucketPullRequestStateFilter::All => &["OPEN", "MERGED", "DECLINED", "SUPERSEDED"],
    }
}

/// `bitbucketQueryString`.
pub fn bitbucket_query_string(filters: &[String]) -> String {
    filters.join(" AND ")
}

/// `bitbucketStateFilter`.
pub fn bitbucket_state_filter(states: &[&str]) -> String {
    let filters: Vec<String> = states
        .iter()
        .map(|state| format!("state = \"{state}\""))
        .collect();
    match filters.as_slice() {
        [filter] => filter.clone(),
        filters => format!("({})", filters.join(" OR ")),
    }
}

/// `parseBitbucketRepositorySlug`.
pub fn parse_bitbucket_repository_slug(value: &str) -> Option<BitbucketRepositoryLocator> {
    let normalized = js_trim(value);
    let normalized = normalized.strip_suffix(".git").unwrap_or(normalized);
    let parts: Vec<&str> = normalized
        .split('/')
        .filter(|part| !part.is_empty())
        .collect();
    if parts.len() < 2 {
        return None;
    }
    Some(BitbucketRepositoryLocator {
        workspace: parts[parts.len() - 2].to_string(),
        repo_slug: parts[parts.len() - 1].to_string(),
    })
}

/// `requireRepositoryLocator`.
pub fn require_repository_locator(
    repository: &str,
) -> Result<BitbucketRepositoryLocator, BitbucketApiError> {
    match parse_bitbucket_repository_slug(repository) {
        Some(locator) => Ok(locator),
        None => Err(BitbucketApiError::BitbucketRepositoryLocatorError {
            repository: repository.to_string(),
        }),
    }
}

/// `scpMatch`'s pattern.
static SCP_REMOTE_PATH: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^[a-zA-Z0-9._-]+@[^:/]+:([^\n\r\u{2028}\u{2029}]+)$").ok());

/// `parseBitbucketRemoteUrl`.
pub fn parse_bitbucket_remote_url(remote_url: &str) -> Option<BitbucketRepositoryLocator> {
    let trimmed = js_trim(remote_url);
    if let Some(capture) = first_group(&SCP_REMOTE_PATH, trimmed) {
        return parse_bitbucket_repository_slug(capture);
    }
    reqwest::Url::parse(trimmed)
        .ok()
        .and_then(|url| parse_bitbucket_repository_slug(url.path()))
}

/// `normalizeRepositoryCloneUrls`.
pub fn normalize_repository_clone_urls(
    raw: &RawBitbucketRepository,
) -> SourceControlRepositoryCloneUrls {
    let html_href = raw.links.html.as_ref().map(|link| link.href.as_str());
    let clone_href = |name: &str| {
        raw.links
            .clone
            .as_ref()
            .and_then(|entries| {
                entries
                    .iter()
                    .find(|entry| entry.name.to_lowercase() == name)
            })
            .map(|entry| entry.href.as_str())
    };
    let http_clone = clone_href("https").or(html_href);
    let ssh_clone = clone_href("ssh");
    SourceControlRepositoryCloneUrls {
        name_with_owner: raw.full_name.clone(),
        url: http_clone
            .or(html_href)
            .unwrap_or(raw.full_name.as_str())
            .to_string(),
        ssh_url: ssh_clone
            .or(http_clone)
            .unwrap_or(raw.full_name.as_str())
            .to_string(),
    }
}

/// `defaultChangeRequestTargetBranch`.
pub fn default_change_request_target_branch(
    repository: &RawBitbucketRepository,
    branching_model: Option<&RawBitbucketBranchingModel>,
) -> Option<String> {
    let repository_main_branch = repository
        .mainbranch
        .as_ref()
        .map(|mainbranch| mainbranch.name.clone());
    let development = branching_model.and_then(|model| model.development.as_ref());
    let Some(development) = development else {
        return repository_main_branch;
    };
    if development.use_mainbranch == Some(true) || development.is_valid == Some(false) {
        return repository_main_branch;
    }
    let development_branch = development
        .branch
        .as_ref()
        .and_then(|branch| branch.name.as_deref())
        .map(js_trim)
        .or_else(|| development.name.as_deref().map(js_trim))
        .unwrap_or("");
    if development_branch.is_empty() || development_branch == "null" {
        return repository_main_branch;
    }
    Some(development_branch.to_string())
}

/// `SCP_SSH_REMOTE_PATTERN` of `packages/shared/src/sourceControl.ts`.
static SCP_SSH_REMOTE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^[a-zA-Z0-9._-]+@([^:/]+):").ok());

/// `isSshRemoteUrl` of `packages/shared/src/sourceControl.ts`.
fn is_ssh_remote_url(remote_url: &str) -> bool {
    let trimmed = js_trim(remote_url);
    first_group(&SCP_SSH_REMOTE, trimmed).is_some()
        || trimmed.to_lowercase().starts_with("ssh://")
        || userless_scp_host(trimmed).is_some()
}

/// `shouldPreferSshRemote`.
pub fn should_prefer_ssh_remote(origin_remote_url: Option<&str>) -> bool {
    origin_remote_url.is_some_and(is_ssh_remote_url)
}

/// `selectCloneUrl`.
pub fn select_clone_url(
    clone_urls: &SourceControlRepositoryCloneUrls,
    origin_remote_url: Option<&str>,
) -> String {
    if should_prefer_ssh_remote(origin_remote_url) {
        clone_urls.ssh_url.clone()
    } else {
        clone_urls.url.clone()
    }
}

/// `LATIN_FOLDS` of `packages/shared/src/path.ts`: letters NFKD leaves whole or splits with a
/// spacing mark.
const LATIN_FOLDS: [(char, &str); 27] = [
    ('Ŀ', "L"),
    ('ŀ', "l"),
    ('ŉ', "n"),
    ('Đ', "D"),
    ('đ', "d"),
    ('Ð', "D"),
    ('ð', "d"),
    ('ß', "ss"),
    ('ẞ', "SS"),
    ('Ł', "L"),
    ('ł', "l"),
    ('Ø', "O"),
    ('ø', "o"),
    ('Æ', "AE"),
    ('æ', "ae"),
    ('Œ', "OE"),
    ('œ', "oe"),
    ('Þ', "TH"),
    ('þ', "th"),
    ('Ħ', "H"),
    ('ħ', "h"),
    ('ı', "i"),
    ('ĸ', "q"),
    ('Ŋ', "N"),
    ('ŋ', "n"),
    ('Ŧ', "T"),
    ('ŧ', "t"),
];

fn fold_latin_diacritics(text: &str) -> String {
    let mut folded = String::with_capacity(text.len());
    for letter in text.chars() {
        match LATIN_FOLDS.iter().find(|(from, _)| *from == letter) {
            Some((_, to)) => folded.push_str(to),
            None => folded.push(letter),
        }
    }
    folded
        .nfkd()
        .filter(|letter| !('\u{300}'..='\u{36f}').contains(letter))
        .collect()
}

/// `sanitizeBranchFragment` of `packages/shared/src/git.ts`.
fn sanitize_branch_fragment(raw: &str) -> String {
    let is_edge = |letter: char| matches!(letter, '.' | '/' | '_' | '-');
    let folded = fold_latin_diacritics(raw);
    let normalized = js_trim(&folded)
        .to_lowercase()
        .replace(['\'', '"', '`'], "");
    let normalized = normalized.trim_matches(|letter| is_edge(letter) || is_js_space(letter));
    let mut fragment = String::with_capacity(normalized.len());
    for letter in normalized.chars() {
        let letter = match letter {
            'a'..='z' | '0'..='9' | '/' | '_' => letter,
            _ => '-',
        };
        // Runs of `/` and of `-` each become one.
        if !(matches!(letter, '/' | '-') && fragment.ends_with(letter)) {
            fragment.push(letter);
        }
    }
    let fragment: String = fragment.trim_matches(is_edge).chars().take(64).collect();
    let fragment = fragment.trim_end_matches(is_edge);
    if fragment.is_empty() {
        "update".to_string()
    } else {
        fragment.to_string()
    }
}

/// `checkoutBranchName`.
pub fn checkout_branch_name(
    pull_request_id: i64,
    head_branch: &str,
    is_cross_repository: bool,
) -> String {
    if !is_cross_repository {
        return head_branch.to_string();
    }
    format!(
        "ortres/pr-{pull_request_id}/{}",
        sanitize_branch_fragment(head_branch)
    )
}

/// `repositoryNameWithOwner`.
pub fn repository_name_with_owner(repository: Option<&BitbucketRepositoryRef>) -> Option<String> {
    let full_name = repository
        .and_then(|repository| repository.full_name.as_deref())
        .map(js_trim)
        .unwrap_or("");
    (!full_name.is_empty()).then(|| full_name.to_string())
}

/// `repositoryOwnerName`.
pub fn repository_owner_name(repository_name: &str) -> String {
    let first = repository_name.split('/').next().map(js_trim).unwrap_or("");
    if first.is_empty() {
        "bitbucket".to_string()
    } else {
        first.to_string()
    }
}

/// `BitbucketCredential`. No `Debug`: it holds tokens.
#[derive(Clone, PartialEq, Eq)]
pub enum BitbucketCredential {
    AccessToken { access_token: String },
    ApiToken { email: String, api_token: String },
}

/// `HEADER_SAFE`: invalid header values can throw errors containing credentials; treat them as
/// unset.
fn header_safe(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| (0x21..=0x7e).contains(&byte))
}

/// `credentialFrom`.
pub fn credential_from(
    access_token: &str,
    email: &str,
    api_token: &str,
) -> Option<BitbucketCredential> {
    if header_safe(access_token) {
        return Some(BitbucketCredential::AccessToken {
            access_token: access_token.to_string(),
        });
    }
    if header_safe(email) && header_safe(api_token) {
        return Some(BitbucketCredential::ApiToken {
            email: email.to_string(),
            api_token: api_token.to_string(),
        });
    }
    None
}

/// `requireSettingsSecretLiteral` of `packages/contracts/src/settingsSecretValue.ts`.
/// `secret_providers` is `ServerSettings["secretProviders"]`.
fn require_settings_secret_literal(
    value: &SettingsSecretValue,
    secret_providers: &Value,
) -> Result<String, BitbucketApiError> {
    let reference = match value {
        SettingsSecretValue::Literal(literal) => return Ok(literal.clone()),
        SettingsSecretValue::Reference(reference) => reference,
    };
    let provider = secret_providers
        .get(&reference.provider)
        .and_then(|provider| provider.get("label")?.as_str())
        .map(js_trim)
        .filter(|label| !label.is_empty())
        .unwrap_or(&reference.provider);
    Err(BitbucketApiError::SettingsSecretUnresolvedError(
        SettingsSecretUnresolvedError {
            provider: provider.to_string(),
        },
    ))
}

/// `BitbucketSettings` with its tokens as saved. `shared_definition::BitbucketSettings` holds plain
/// strings, which cannot say that a secret reference was left unresolved. No `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub struct BitbucketCredentialSettings {
    pub access_token: SettingsSecretValue,
    pub email: String,
    pub api_token: SettingsSecretValue,
}

/// `resolveCredential`.
pub fn resolve_credential(
    settings: &BitbucketCredentialSettings,
    secret_providers: &Value,
    env: &BitbucketApiEnvConfig,
) -> Result<Option<BitbucketCredential>, BitbucketApiError> {
    let access_token = require_settings_secret_literal(&settings.access_token, secret_providers)?;
    let api_token = if header_safe(&access_token) {
        String::new()
    } else {
        require_settings_secret_literal(&settings.api_token, secret_providers)?
    };
    Ok(
        credential_from(&access_token, &settings.email, &api_token).or_else(|| {
            credential_from(
                env.access_token.as_deref().unwrap_or_default(),
                env.email.as_deref().unwrap_or_default(),
                env.api_token.as_deref().unwrap_or_default(),
            )
        }),
    )
}

/// `authFromCredential`.
pub fn auth_from_credential(credential: Option<&BitbucketCredential>) -> SourceControlProviderAuth {
    match credential {
        Some(BitbucketCredential::AccessToken { .. }) => SourceControlProviderAuth {
            status: SourceControlProviderAuthStatus::Unknown,
            account: None,
            host: Some("bitbucket.org".to_string()),
            detail: Some("An access token is configured.".to_string()),
            avatar_url: None,
            accounts: None,
        },
        Some(BitbucketCredential::ApiToken { email, .. }) => SourceControlProviderAuth {
            status: SourceControlProviderAuthStatus::Unknown,
            account: Some(email.clone()),
            host: Some("bitbucket.org".to_string()),
            detail: Some("An API token is configured.".to_string()),
            avatar_url: None,
            accounts: None,
        },
        None => SourceControlProviderAuth {
            status: SourceControlProviderAuthStatus::Unauthenticated,
            account: None,
            host: Some("bitbucket.org".to_string()),
            detail: Some(
                "Add a Bitbucket token in Settings → Source control & issues, or set the ORTRES_BITBUCKET_* environment variables on the server."
                    .to_string(),
            ),
            avatar_url: None,
            accounts: None,
        },
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::settings_secret_value::SecretReference;
    use serde_json::json;

    fn repository() -> RawBitbucketRepository {
        RawBitbucketRepository::deserialize(json!({
            "full_name": "pingdotgg/t3code",
            "links": {
                "html": { "href": "https://bitbucket.org/pingdotgg/t3code" },
                "clone": [
                    { "name": "https", "href": "https://bitbucket.org/pingdotgg/t3code.git" },
                    { "name": "ssh", "href": "git@bitbucket.org:pingdotgg/t3code.git" },
                ],
            },
            "mainbranch": { "name": "main" },
        }))
        .unwrap()
    }

    fn env(email: Option<&str>, api_token: Option<&str>) -> BitbucketApiEnvConfig {
        BitbucketApiEnvConfig {
            base_url: "https://api.test.local/2.0".to_string(),
            access_token: None,
            email: email.map(str::to_string),
            api_token: api_token.map(str::to_string),
        }
    }

    // TS: "reads repository clone URLs and default branch"
    #[test]
    fn reads_clone_urls_from_repository_json() {
        let clone_urls = normalize_repository_clone_urls(&repository());
        assert_eq!(clone_urls.name_with_owner, "pingdotgg/t3code");
        assert_eq!(clone_urls.url, "https://bitbucket.org/pingdotgg/t3code.git");
        assert_eq!(clone_urls.ssh_url, "git@bitbucket.org:pingdotgg/t3code.git");
    }

    // TS: branching-model `use_mainbranch: true` in the same test.
    #[test]
    fn default_branch_prefers_mainbranch_when_model_uses_it() {
        let model: RawBitbucketBranchingModel = serde_json::from_value(json!({
            "development": {
                "branch": { "name": "main" },
                "name": "main",
                "use_mainbranch": true,
            },
        }))
        .unwrap();
        assert_eq!(
            default_change_request_target_branch(&repository(), Some(&model)),
            Some("main".to_string())
        );
    }

    // TS: "prefers the Bitbucket branching model development branch as the default PR target"
    #[test]
    fn default_branch_prefers_development_branch() {
        let model: RawBitbucketBranchingModel = serde_json::from_value(json!({
            "development": {
                "branch": { "name": "develop" },
                "name": "develop",
                "use_mainbranch": false,
            },
        }))
        .unwrap();
        assert_eq!(
            default_change_request_target_branch(&repository(), Some(&model)),
            Some("develop".to_string())
        );
    }

    // TS: "falls back to the repository main branch when the Bitbucket development branch is invalid"
    #[test]
    fn default_branch_falls_back_when_development_is_invalid() {
        let model: RawBitbucketBranchingModel = serde_json::from_value(json!({
            "development": {
                "name": "develop",
                "use_mainbranch": false,
                "is_valid": false,
            },
        }))
        .unwrap();
        assert_eq!(
            default_change_request_target_branch(&repository(), Some(&model)),
            Some("main".to_string())
        );
    }

    #[test]
    fn default_branch_falls_back_for_null_name_and_missing_model() {
        let model: RawBitbucketBranchingModel = serde_json::from_value(json!({
            "development": { "name": "null", "use_mainbranch": false },
        }))
        .unwrap();
        assert_eq!(
            default_change_request_target_branch(&repository(), Some(&model)),
            Some("main".to_string())
        );
        assert_eq!(
            default_change_request_target_branch(&repository(), None),
            Some("main".to_string())
        );
        let empty: RawBitbucketBranchingModel = serde_json::from_value(json!({})).unwrap();
        assert_eq!(
            default_change_request_target_branch(&repository(), Some(&empty)),
            Some("main".to_string())
        );
    }

    // TS: "rejects invalid explicit repositories before fallback" (repository values).
    #[test]
    fn require_locator_rejects_invalid_repositories() {
        for repository_input in ["t3code", "", " \t "] {
            let error = require_repository_locator(repository_input).unwrap_err();
            assert_eq!(
                error,
                BitbucketApiError::BitbucketRepositoryLocatorError {
                    repository: repository_input.to_string(),
                }
            );
        }
        let locator = require_repository_locator("pingdotgg/t3code").unwrap();
        assert_eq!(locator.workspace, "pingdotgg");
        assert_eq!(locator.repo_slug, "t3code");
    }

    #[test]
    fn parses_remote_urls() {
        for remote_url in [
            "git@bitbucket.org:pingdotgg/t3code.git",
            "https://bitbucket.org/pingdotgg/t3code.git",
            "https://bitbucket.org/another/context.git",
        ] {
            let locator = parse_bitbucket_remote_url(remote_url).unwrap();
            if remote_url.contains("another") {
                assert_eq!(locator.workspace, "another");
                assert_eq!(locator.repo_slug, "context");
            } else {
                assert_eq!(locator.workspace, "pingdotgg");
                assert_eq!(locator.repo_slug, "t3code");
            }
        }
        assert_eq!(parse_bitbucket_remote_url("not a url"), None);
    }

    #[test]
    fn normalizes_change_request_ids() {
        assert_eq!(normalize_change_request_id("#42"), "42");
        assert_eq!(normalize_change_request_id("42"), "42");
        assert_eq!(
            normalize_change_request_id("https://bitbucket.org/another/app/pull-requests/42"),
            "42"
        );
        assert_eq!(
            normalize_change_request_id("https://bitbucket.org/pingdotgg/t3code/pull-requests/42"),
            "42"
        );
        assert_eq!(normalize_change_request_id("x/PR/7?tab=a"), "7");
        assert_eq!(normalize_change_request_id("pr/x"), "pr/x");
    }

    // TS: "checks out fork pull requests through an ensured fork remote"
    #[test]
    fn names_a_checkout_branch() {
        assert_eq!(checkout_branch_name(42, "main", true), "ortres/pr-42/main");
        assert_eq!(checkout_branch_name(42, "Feature/X", false), "Feature/X");
        for (raw, expected) in [
            ("Tìm Łódź", "tim-lodz"),
            ("//feature//a -- b/", "feature/a-b"),
            ("feature/-a", "feature/-a"),
            ("ﬁx \u{27}it\u{27}", "fix-it"),
            ("...", "update"),
        ] {
            assert_eq!(sanitize_branch_fragment(raw), expected);
        }
        let long = format!("{}/b", "a".repeat(63));
        assert_eq!(sanitize_branch_fragment(&long), "a".repeat(63));
    }

    // TS: "lists pull requests with Bitbucket state and source branch query params"
    #[test]
    fn builds_state_filter_and_query() {
        let states = to_bitbucket_states(BitbucketPullRequestStateFilter::Merged);
        assert_eq!(states, ["MERGED"]);
        let filter = bitbucket_state_filter(states);
        assert_eq!(filter, "state = \"MERGED\"");
        let query = bitbucket_query_string(&[
            "source.branch.name = \"feature/merged\"".to_string(),
            filter,
        ]);
        assert_eq!(
            query,
            "source.branch.name = \"feature/merged\" AND state = \"MERGED\""
        );
        assert_eq!(
            bitbucket_state_filter(to_bitbucket_states(BitbucketPullRequestStateFilter::Closed)),
            "(state = \"DECLINED\" OR state = \"SUPERSEDED\")"
        );
    }

    #[test]
    fn source_workspace_reads_owner_refs() {
        let source = SourceControlRefSelector {
            ref_name: "feature/provider".to_string(),
            owner: Some("owner".to_string()),
            repository: None,
        };
        assert_eq!(
            source_workspace("owner:feature/provider", Some(&source)),
            Some("owner".to_string())
        );
        assert_eq!(
            source_workspace("owner:feature/provider", None),
            Some("owner".to_string())
        );
        assert_eq!(source_workspace("feature", None), None);
    }

    #[test]
    fn non_empty_trims() {
        assert_eq!(non_empty(Some(" x ")), Some("x".to_string()));
        assert_eq!(non_empty(Some(" \t ")), None);
        assert_eq!(non_empty(None), None);
    }

    // TS sourceControl.test.ts: `isSshRemoteUrl` cases (drives
    // "adds a fork remote with the protocol of the URL origin fetches from").
    #[test]
    fn reads_ssh_remotes() {
        for remote_url in [
            "git@github.com:owner/repo.git",
            "ssh://git@github.com/owner/repo.git",
            "github.com:owner/repo.git",
            "github-work:owner/repo.git",
            "gitserver:repo.git",
            "git@bitbucket.org:pingdotgg/t3code.git",
        ] {
            assert!(is_ssh_remote_url(remote_url), "{remote_url}");
        }
        for remote_url in [
            "https://github.com/owner/repo.git",
            "C:/repos/repo",
            "/srv/git/repo.git",
            "./team:group/repo",
            "file:///srv/git/repo.git",
            "hg::owner/repo",
            "C:repo.git",
            "https://bitbucket.org/pingdotgg/t3code.git",
        ] {
            assert!(!is_ssh_remote_url(remote_url), "{remote_url}");
        }
    }

    #[test]
    fn selects_clone_url_by_origin_protocol() {
        let clone_urls = normalize_repository_clone_urls(&repository());
        assert_eq!(
            select_clone_url(&clone_urls, Some("git@bitbucket.org:pingdotgg/t3code.git")),
            "git@bitbucket.org:pingdotgg/t3code.git"
        );
        assert_eq!(
            select_clone_url(
                &clone_urls,
                Some("https://bitbucket.org/pingdotgg/t3code.git")
            ),
            "https://bitbucket.org/pingdotgg/t3code.git"
        );
        assert_eq!(select_clone_url(&clone_urls, None), clone_urls.url);
    }

    #[test]
    fn repository_names_trim_and_fall_back() {
        let reference = BitbucketRepositoryRef {
            full_name: Some(" octocat/t3code ".to_string()),
            workspace: None,
        };
        assert_eq!(
            repository_name_with_owner(Some(&reference)),
            Some("octocat/t3code".to_string())
        );
        assert_eq!(repository_name_with_owner(None), None);
        assert_eq!(repository_owner_name("octocat/t3code"), "octocat");
        assert_eq!(repository_owner_name(""), "bitbucket");
        assert_eq!(repository_owner_name("/t3code"), "bitbucket");
    }

    // TS: "reports saved credentials as configured when Bitbucket cannot confirm them"
    #[test]
    fn auth_from_access_token_credential() {
        let auth = auth_from_credential(Some(&BitbucketCredential::AccessToken {
            access_token: "saved-access-token".to_string(),
        }));
        assert_eq!(auth.status, SourceControlProviderAuthStatus::Unknown);
        assert_eq!(auth.account, None);
        assert_eq!(auth.host, Some("bitbucket.org".to_string()));
        assert_eq!(
            auth.detail,
            Some("An access token is configured.".to_string())
        );
    }

    #[test]
    fn auth_from_no_credential() {
        let auth = auth_from_credential(None);
        assert_eq!(
            auth.status,
            SourceControlProviderAuthStatus::Unauthenticated
        );
        assert_eq!(auth.account, None);
        assert_eq!(auth.host, Some("bitbucket.org".to_string()));
        assert_eq!(
            auth.detail,
            Some(
                "Add a Bitbucket token in Settings → Source control & issues, or set the ORTRES_BITBUCKET_* environment variables on the server."
                    .to_string()
            )
        );
    }

    fn saved(access_token: SettingsSecretValue) -> BitbucketCredentialSettings {
        BitbucketCredentialSettings {
            access_token,
            email: String::new(),
            api_token: SettingsSecretValue::Literal(String::new()),
        }
    }

    fn vault() -> SettingsSecretValue {
        SettingsSecretValue::Reference(SecretReference {
            provider: "vault".to_string(),
            reference: "bb#token".to_string(),
        })
    }

    // TS: "never puts a saved token that is unsafe for an HTTP header on the wire"
    #[test]
    fn unsafe_saved_token_falls_back_to_env_credential() {
        let credential = resolve_credential(
            &saved(SettingsSecretValue::Literal("saved\ntoken".to_string())),
            &json!({}),
            &env(Some("user@example.com"), Some("token")),
        )
        .unwrap();
        let expected = BitbucketCredential::ApiToken {
            email: "user@example.com".to_string(),
            api_token: "token".to_string(),
        };
        assert!(credential == Some(expected));
    }

    // TS: "prefers credentials saved in settings over the environment"
    #[test]
    fn saved_access_token_leaves_the_api_token_unread() {
        let settings = BitbucketCredentialSettings {
            api_token: vault(),
            ..saved(SettingsSecretValue::Literal(
                "saved-access-token".to_string(),
            ))
        };
        let env = env(Some("user@example.com"), Some("token"));
        let credential = resolve_credential(&settings, &json!({}), &env).unwrap();
        let expected = BitbucketCredential::AccessToken {
            access_token: "saved-access-token".to_string(),
        };
        assert!(credential == Some(expected));
    }

    #[test]
    fn an_unresolved_reference_fails_with_its_providers_label() {
        for (providers, label) in [
            (json!({}), "vault"),
            (json!({ "vault": { "label": " " } }), "vault"),
            (json!({ "vault": { "label": " My vault " } }), "My vault"),
        ] {
            let error = resolve_credential(&saved(vault()), &providers, &env(None, None))
                .err()
                .unwrap();
            assert_eq!(error.tag(), "SettingsSecretUnresolvedError");
            assert!(error.message().contains(&format!("\"{label}\"")));
        }
    }

    // TS: "reports the account Bitbucket confirms for the configured credential"
    // decodes `{ "username": "bitbucket-user" }` with `BitbucketUserSchema`.
    #[test]
    fn reads_bitbucket_user() {
        let user: BitbucketUser =
            serde_json::from_value(json!({ "username": "bitbucket-user" })).unwrap();
        assert_eq!(user.username, Some("bitbucket-user".to_string()));
        assert!(serde_json::from_value::<BitbucketUser>(json!({ "username": "  " })).is_err());
        let invalid = json!({ "development": { "is_valid": null } });
        assert!(serde_json::from_value::<RawBitbucketBranchingModel>(invalid).is_err());
    }
}
