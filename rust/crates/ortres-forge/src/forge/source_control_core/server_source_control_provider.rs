#![allow(dead_code)]
#![allow(clippy::result_large_err, clippy::type_complexity)]

//! Ported from `packages/source-control-core/src/server/SourceControlProvider.ts`.

use std::fmt;
use std::sync::{Arc, LazyLock};

use futures::future::BoxFuture;
use ortres_shared::js_text::{is_js_space, js_trim};
use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const MAX_ERROR_TRANSPORT_VALUE_LENGTH: usize = 256;

const OWNER_REF_PATTERN: &str = r"/^([^:/\s]+):(.+)$/u";
const SCHEME_PREFIX_PATTERN: &str = r"/^(?:ssh|https?|git):\/\//iu";
const REPOSITORY_PATH_PATTERN: &str = r#"/^(?:[^@/\s]+@[^:/\s]+:|[^@:/\\\s]{2,}:(?!:)|(?:ssh|https?|git):\/\/[^/]+\/)((?:[^/\s]+\/)+[^/\s]+?)(?:\.git)?\/?$/iu"#;

static OWNER_REF_REGEX: LazyLock<Option<Regex>> = LazyLock::new(|| js_regex(OWNER_REF_PATTERN));
static SCHEME_PREFIX_REGEX: LazyLock<Option<Regex>> =
    LazyLock::new(|| js_regex(SCHEME_PREFIX_PATTERN));
static REPOSITORY_PATH_REGEX: LazyLock<Option<Regex>> =
    LazyLock::new(|| js_regex(REPOSITORY_PATH_PATTERN));

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceControlLinkSubject {
    pub title: String,
    pub body: Option<String>,
}

pub type ResolveSourceControlLink = dyn Fn(&str, &reqwest::Url) -> Option<Result<SourceControlLinkSubject, SourceControlProviderError>>
    + Send
    + Sync;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceControlProviderContext {
    pub provider: SourceControlProviderInfo,
    pub remote_name: String,
    pub remote_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requested_host: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceControlRefSelector {
    pub ref_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
}

pub type SourceControlProviderKind = String;
pub type ChangeRequestState = String;
pub type SourceControlRepositoryVisibility = String;

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceControlProviderInfo {
    pub kind: SourceControlProviderKind,
    pub name: String,
    pub base_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangeRequest {
    pub provider: SourceControlProviderKind,
    pub number: u64,
    pub title: String,
    pub url: String,
    pub base_ref_name: String,
    pub head_ref_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head_sha: Option<String>,
    pub state: ChangeRequestState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_draft: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub closed_at: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merged_at: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_cross_repository: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head_repository_name_with_owner: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head_repository_owner_login: Option<Option<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceControlRepositoryCloneUrls {
    pub name_with_owner: String,
    pub url: String,
    pub ssh_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepositoryIdentityLocator {
    pub source: String,
    pub remote_name: String,
    pub remote_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepositoryOrigin {
    pub canonical_key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepositoryIdentity {
    /// Empty for an identity stored before the key existed.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub canonical_key: String,
    pub locator: RepositoryIdentityLocator,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub web_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub root_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<SourceControlProviderKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin: Option<RepositoryOrigin>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceControlProviderError {
    pub provider: SourceControlProviderKind,
    pub operation: String,
    pub cwd: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
    pub detail: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cause: Option<String>,
}

impl SourceControlProviderError {
    pub fn tag(&self) -> &'static str {
        "SourceControlProviderError"
    }

    pub fn message(&self) -> String {
        format!(
            "Source control provider {} failed in {}: {}",
            self.provider, self.operation, self.detail
        )
    }
}

/// The `cause` of a [`SourceControlProviderError`]: an error as JSON text, `cause` being what it
/// was caused by, which may be such a text again.
pub fn error_cause(tag: &str, message: &str, cause: Option<&Value>) -> String {
    explained_error_cause(tag, message, cause, None)
}

/// [`error_cause`] with the text [`user_facing_source_control_detail`] reads back.
pub fn explained_error_cause(
    tag: &str,
    message: &str,
    cause: Option<&Value>,
    user_facing_detail: Option<&str>,
) -> String {
    let mut error = json!({ "_tag": tag, "message": message });
    if let Some(cause) = cause {
        error["cause"] = cause.clone();
    }
    if let Some(detail) = user_facing_detail {
        error["userFacingDetail"] = Value::from(detail);
    }
    error.to_string()
}

impl fmt::Display for SourceControlProviderError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for SourceControlProviderError {}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HeadBranchProbeInput {
    pub head_selectors: Vec<String>,
    pub state: String,
    pub owner_head_selector: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HeadBranchProbeResult {
    pub head_selectors: Vec<String>,
    pub limit: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ReadChangeRequestTemplateInput {
    pub cwd: String,
    pub treeish: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PrivateChangeRequestRemoteInput {
    pub cwd: String,
    pub context: Option<SourceControlProviderContext>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PrivateChangeRequestRemote {
    pub url: String,
    pub repository: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ListChangeRequestsInput {
    pub cwd: String,
    pub context: Option<SourceControlProviderContext>,
    pub source: Option<SourceControlRefSelector>,
    pub head_selector: String,
    pub state: String,
    pub limit: Option<usize>,
    pub repository: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GetChangeRequestInput {
    pub cwd: String,
    pub context: Option<SourceControlProviderContext>,
    pub reference: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CreateChangeRequestInput {
    pub cwd: String,
    pub context: Option<SourceControlProviderContext>,
    pub source: Option<SourceControlRefSelector>,
    pub target: Option<SourceControlRefSelector>,
    pub base_ref_name: String,
    pub head_selector: String,
    pub title: String,
    pub body_file: String,
    pub draft: Option<bool>,
    pub private: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GetRepositoryCloneUrlsInput {
    pub cwd: String,
    pub context: Option<SourceControlProviderContext>,
    pub repository: String,
    pub host: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CreateRepositoryInput {
    pub cwd: String,
    pub repository: String,
    pub visibility: SourceControlRepositoryVisibility,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GetDefaultBranchInput {
    pub cwd: String,
    pub context: Option<SourceControlProviderContext>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CheckoutChangeRequestInput {
    pub cwd: String,
    pub context: Option<SourceControlProviderContext>,
    pub reference: String,
    pub force: Option<bool>,
}

type ResolveContext = dyn Fn(
        &str,
        &SourceControlProviderContext,
    ) -> BoxFuture<
        'static,
        Result<Option<SourceControlProviderContext>, SourceControlProviderError>,
    > + Send
    + Sync;

pub trait SourceControlProvider: Send + Sync {
    fn kind(&self) -> &str;

    fn head_branch_probe(&self, _input: HeadBranchProbeInput) -> Option<HeadBranchProbeResult> {
        None
    }

    fn read_change_request_template(
        &self,
        _input: ReadChangeRequestTemplateInput,
    ) -> Option<BoxFuture<'static, Option<String>>> {
        None
    }

    fn repository_name_from_remote_url(&self, _url: &str) -> Option<Option<String>> {
        None
    }

    fn refine_repository_identity(
        &self,
        identity: RepositoryIdentity,
        _resolve_context: Arc<ResolveContext>,
    ) -> BoxFuture<'static, Result<RepositoryIdentity, SourceControlProviderError>> {
        Box::pin(async move { Ok(identity) })
    }

    fn resolve_remote_web_host(
        &self,
        _cwd: String,
        _context: SourceControlProviderContext,
        _resolve_context: Arc<ResolveContext>,
    ) -> BoxFuture<'static, Result<Option<String>, SourceControlProviderError>> {
        Box::pin(async { Ok(None) })
    }

    fn resolve_link(
        &self,
        _cwd: &str,
        _url: &reqwest::Url,
    ) -> Option<BoxFuture<'static, Result<SourceControlLinkSubject, SourceControlProviderError>>>
    {
        None
    }

    fn creates_change_requests_in(
        &self,
        _cwd: String,
        _context: SourceControlProviderContext,
        _repository: Option<String>,
    ) -> BoxFuture<'static, Result<bool, SourceControlProviderError>> {
        Box::pin(async { Ok(true) })
    }

    fn record_branch_base(
        &self,
        _cwd: String,
        _branch: String,
        _base_branch: String,
    ) -> BoxFuture<'static, Result<(), SourceControlProviderError>> {
        Box::pin(async { Ok(()) })
    }

    fn creates_draft_change_requests(&self) -> bool {
        false
    }

    fn private_change_request_remote(
        &self,
        _input: PrivateChangeRequestRemoteInput,
    ) -> Option<BoxFuture<'static, Result<PrivateChangeRequestRemote, SourceControlProviderError>>>
    {
        None
    }

    fn list_change_requests(
        &self,
        input: ListChangeRequestsInput,
    ) -> BoxFuture<'static, Result<Vec<ChangeRequest>, SourceControlProviderError>>;

    fn get_change_request(
        &self,
        input: GetChangeRequestInput,
    ) -> BoxFuture<'static, Result<ChangeRequest, SourceControlProviderError>>;

    fn create_change_request(
        &self,
        input: CreateChangeRequestInput,
    ) -> BoxFuture<'static, Result<(), SourceControlProviderError>>;

    fn get_repository_clone_urls(
        &self,
        input: GetRepositoryCloneUrlsInput,
    ) -> BoxFuture<'static, Result<SourceControlRepositoryCloneUrls, SourceControlProviderError>>;

    fn create_repository(
        &self,
        input: CreateRepositoryInput,
    ) -> BoxFuture<'static, Result<SourceControlRepositoryCloneUrls, SourceControlProviderError>>;

    fn get_default_branch(
        &self,
        input: GetDefaultBranchInput,
    ) -> BoxFuture<'static, Result<Option<String>, SourceControlProviderError>>;

    fn checkout_change_request(
        &self,
        input: CheckoutChangeRequestInput,
    ) -> BoxFuture<'static, Result<(), SourceControlProviderError>>;
}

fn js_regex(literal: &str) -> Option<Regex> {
    let body_and_flags = literal.strip_prefix('/')?;
    let slash = body_and_flags.rfind('/')?;
    let (body, flags_with_slash) = body_and_flags.split_at(slash);
    let flags = &flags_with_slash[1..];
    let body = body.replace("(?!:)", "");
    RegexBuilder::new(&body)
        .case_insensitive(flags.contains('i'))
        .build()
        .ok()
}

fn utf16_prefix(value: &str, max_units: usize) -> String {
    let mut units = 0usize;
    let mut end = 0usize;
    for (index, character) in value.char_indices() {
        let width = character.len_utf16();
        if units + width > max_units {
            break;
        }
        units += width;
        end = index + character.len_utf8();
    }
    value[..end].to_owned()
}

pub fn user_facing_source_control_detail(cause: &Value) -> Option<String> {
    cause
        .as_object()?
        .get("userFacingDetail")?
        .as_str()
        .map(str::to_owned)
}

pub fn repository_not_found_detail(repository: &str) -> String {
    format!(
        "Repository {} was not found. Check the owner and name and try again.",
        transport_safe_source_control_error_value(repository)
    )
}

pub fn transport_safe_source_control_error_value(value: &str) -> String {
    let mut printable = String::with_capacity(value.len());
    for character in value.chars() {
        let code_point = character as u32;
        if code_point < 32 || code_point == 127 {
            printable.push(' ');
        } else {
            printable.push(character);
        }
    }
    let trimmed = js_trim(&printable);
    let mut normalized = String::with_capacity(trimmed.len());
    let mut in_whitespace = false;
    for character in trimmed.chars() {
        if is_js_space(character) {
            if !in_whitespace {
                normalized.push(' ');
                in_whitespace = true;
            }
        } else {
            normalized.push(character);
            in_whitespace = false;
        }
    }

    let mut safe = normalized.clone();
    if let Ok(mut url) = reqwest::Url::parse(&normalized) {
        let _ = url.set_username("");
        let _ = url.set_password(None);
        url.set_query(None);
        url.set_fragment(None);
        safe = url.to_string();
    }
    utf16_prefix(&safe, MAX_ERROR_TRANSPORT_VALUE_LENGTH)
}

pub fn parse_source_control_owner_ref(head_selector: &str) -> Option<SourceControlRefSelector> {
    let regex = OWNER_REF_REGEX.as_ref()?;
    let captures = regex.captures(js_trim(head_selector))?;
    let owner = js_trim(captures.get(1)?.as_str());
    let ref_name = js_trim(captures.get(2)?.as_str());
    if owner.is_empty() || ref_name.is_empty() {
        return None;
    }
    Some(SourceControlRefSelector {
        ref_name: ref_name.to_owned(),
        owner: Some(owner.to_owned()),
        repository: None,
    })
}

fn normalize_source_branch(head_selector: &str) -> String {
    parse_source_control_owner_ref(head_selector)
        .map(|selector| selector.ref_name)
        .unwrap_or_else(|| js_trim(head_selector).to_owned())
}

pub fn source_branch(head_selector: &str, source: Option<&SourceControlRefSelector>) -> String {
    source
        .map(|source| source.ref_name.clone())
        .unwrap_or_else(|| normalize_source_branch(head_selector))
}

pub fn source_control_ref_from_input(
    head_selector: &str,
    source: Option<&SourceControlRefSelector>,
) -> Option<SourceControlRefSelector> {
    source
        .cloned()
        .or_else(|| parse_source_control_owner_ref(head_selector))
}

pub fn repository_path_from_remote_url(url: Option<&str>) -> Option<String> {
    let remote = url.map(js_trim).unwrap_or("");
    let trimmed = if SCHEME_PREFIX_REGEX
        .as_ref()
        .is_some_and(|pattern| pattern.is_match(remote))
    {
        remote.split(['?', '#']).next().unwrap_or(remote)
    } else {
        remote
    };
    if trimmed.is_empty() {
        return None;
    }
    let regex = REPOSITORY_PATH_REGEX.as_ref()?;
    let captures = regex.captures(trimmed)?;
    let capture = captures.get(1)?;
    let full = captures.get(0)?.as_str();
    let prefix = &full[..capture.start()];
    if capture.as_str().starts_with(':') && !prefix.contains('@') && !prefix.contains('/') {
        return None;
    }
    let path = js_trim(capture.as_str());
    if path.is_empty() {
        None
    } else {
        Some(path.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removes_url_credentials_query_parameters_and_fragments_from_error_transport_values() {
        assert_eq!(
            transport_safe_source_control_error_value(
                "https://user:secret@example.test/org/repo/pull/42?token=secret#discussion"
            ),
            "https://example.test/org/repo/pull/42"
        );
    }

    #[test]
    fn reads_the_repository_path_of_scp_style_git_remote() {
        assert_eq!(
            repository_path_from_remote_url(Some("git@github.com:T3Tools/t3code.git")),
            Some("T3Tools/t3code".to_owned())
        );
    }

    #[test]
    fn reads_the_repository_path_of_host_shorthand_remote() {
        assert_eq!(
            repository_path_from_remote_url(Some("github.com:T3Tools/t3code.git")),
            Some("T3Tools/t3code".to_owned())
        );
    }

    #[test]
    fn reads_the_repository_path_of_nested_gitlab_remote() {
        assert_eq!(
            repository_path_from_remote_url(Some("gitlab.com:T3Tools/platform/t3code")),
            Some("T3Tools/platform/t3code".to_owned())
        );
    }

    #[test]
    fn reads_the_repository_path_of_https_remote() {
        assert_eq!(
            repository_path_from_remote_url(Some("https://github.com/T3Tools/t3code.git")),
            Some("T3Tools/t3code".to_owned())
        );
    }

    #[test]
    fn reads_the_repository_path_of_https_remote_with_query() {
        assert_eq!(
            repository_path_from_remote_url(Some(
                "https://github.com/T3Tools/t3code.git?view=compact"
            )),
            Some("T3Tools/t3code".to_owned())
        );
    }

    #[test]
    fn reads_the_repository_path_of_https_remote_with_fragment() {
        assert_eq!(
            repository_path_from_remote_url(Some("https://github.com/T3Tools/t3code.git#section")),
            Some("T3Tools/t3code".to_owned())
        );
    }

    #[test]
    fn rejects_a_windows_drive_path_as_a_remote_url() {
        assert_eq!(
            repository_path_from_remote_url(Some("C:/repos/t3code")),
            None
        );
    }
}
