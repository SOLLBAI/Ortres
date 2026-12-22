#![allow(dead_code, clippy::type_complexity)]

//! Port of `apps/server/src/provider/antigravityAuthSupport.ts` lines 1–334 (part 1 of 3).
//!
//! Shared constants, profile schemas, auth-config helpers, and environment
//! construction: `ANTIGRAVITY_AUTH_STDOUT_PREFIX`,
//! `ANTIGRAVITY_AUTH_BROWSER_MARKER`, `ANTIGRAVITY_SIGN_IN_REQUIRED_MESSAGE`,
//! `maxAuthorizationUrlLength`, `maxBrowserHelperLineLength`,
//! `maxStdoutLineBytes`, `authPrefixBytes`, `decodeUrl`, `decodeBrowserHelperUrl`,
//! `ProfileSettingsFile`, `encodeProfileSettings`, `isAcpRequestError`,
//! `isAcpTransportError`, `browserHelperSource`, `browserPreflightUrl`,
//! `removedEnvironmentKeys`, `AntigravityProfile`, `AntigravityAuthConfig`,
//! `ANTIGRAVITY_PERSONAL_AUTH`, `antigravityAuthUsesBrowser`,
//! `antigravityAuthLabel`, `antigravityAuthConfigIssue`,
//! `antigravityProfileSettings`, `antigravityEnvironment`,
//! `AntigravityAuthorizationUrl`, `authSupportError`,
//! `NATIVE_CLI_NO_BROWSER_PREFIX`, `isAntigravitySignInRequiredError`,
//! `AntigravityInstanceDirectories`, `resolveAntigravityInstanceDirectories`,
//! `quoteBrowserArgument`, `AntigravitySkillLinkError`,
//! `antigravityUserConfigFiles`, `linkAntigravityUserConfig`,
//! `AntigravityUserDirs`, `antigravity_user_skill_directories`.
//! Depends on the `HostProcess` (#1944), `nodeRuntime` (#2279),
//! `collectStreamText` (#1906), `AntigravitySkills` (#1837), and
//! `pathExpansion` (#1021) ports; the remaining declarations
//! (lines 335–749) belong to parts 2–3.
//!
//! The `@ortres/contracts` auth types are not generated into `ortres-types`
//! yet, so the fields this part returns are modelled locally.

pub mod rule_copies_json;

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

/// `ANTIGRAVITY_AUTH_STDOUT_PREFIX` (line 27–28).
pub const ANTIGRAVITY_AUTH_STDOUT_PREFIX: &str =
    "Open the following link to authenticate the ACP server: ";
/// `ANTIGRAVITY_AUTH_BROWSER_MARKER` (line 29).
pub const ANTIGRAVITY_AUTH_BROWSER_MARKER: &str = "__T3_ANTIGRAVITY_AUTH_URL__";
/// `ANTIGRAVITY_SIGN_IN_REQUIRED_MESSAGE` (lines 30–31).
pub const ANTIGRAVITY_SIGN_IN_REQUIRED_MESSAGE: &str =
    "Sign in to Antigravity in Settings before you continue.";

pub const MAX_AUTHORIZATION_URL_LENGTH: usize = 16_384;
pub const MAX_BROWSER_HELPER_LINE_LENGTH: usize = MAX_AUTHORIZATION_URL_LENGTH + 2 + {
    let marker = ANTIGRAVITY_AUTH_BROWSER_MARKER.len();
    let prefix = ANTIGRAVITY_AUTH_STDOUT_PREFIX.len();
    if marker > prefix { marker } else { prefix }
};
pub const MAX_STDOUT_LINE_BYTES: usize = 16 * 1024 * 1024;

/// `authPrefixBytes`: UTF-8 bytes of the stdout prefix (used by part 2's line reader).
pub fn auth_prefix_bytes() -> Vec<u8> {
    ANTIGRAVITY_AUTH_STDOUT_PREFIX.as_bytes().to_vec()
}

pub fn max_browser_helper_line_length() -> usize {
    MAX_BROWSER_HELPER_LINE_LENGTH
}

/// `decodeUrl` (`Schema.decodeUnknownEffect(URLFromString)`): absolute URL required.
pub fn decode_url(value: &str) -> Result<String, String> {
    let trimmed = value.trim_matches(|c: char| {
        matches!(
            c,
            '\u{9}'..='\u{d}'
                | '\u{20}'
                | '\u{a0}'
                | '\u{1680}'
                | '\u{2000}'..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
        )
    });
    if trimmed.contains(char::is_whitespace) {
        return Err("invalid URL".to_string());
    }
    let (scheme, rest) = trimmed
        .split_once("://")
        .ok_or_else(|| "invalid URL".to_string())?;
    if scheme.is_empty()
        || !scheme
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic())
        || !scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    {
        return Err("invalid URL".to_string());
    }
    if rest.is_empty() {
        return Err("invalid URL".to_string());
    }
    Ok(trimmed.to_string())
}

/// `decodeBrowserHelperUrl` (`decodeUnknownEffect(fromJsonString(String))`).
pub fn decode_browser_helper_url(json: &str) -> Result<String, String> {
    let value: Value = serde_json::from_str(json).map_err(|e| e.to_string())?;
    value
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| "expected a JSON string".to_string())
}

/// `ProfileSettingsFile` (lines 42–50).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ProfileSettingsFile {
    pub auth: ProfileAuth,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gcp: Option<ProfileGcp>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ProfileAuth {
    #[serde(rename = "type")]
    pub auth_type: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ProfileGcp {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
}

/// `encodeProfileSettings` (`Schema.encodeSync(fromJsonString(ProfileSettingsFile))`).
pub fn encode_profile_settings(file: &ProfileSettingsFile) -> String {
    serde_json::to_string(file).unwrap_or_default()
}

/// `AcpRequestError` fields this part reads.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AcpRequestError {
    pub code: i64,
    pub error_message: String,
}

/// `AcpTransportError` fields this part reads.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AcpTransportError {
    pub detail: String,
}

/// `decodeBrowserHelperUrl` input classification (`isAcpRequestError`/`isAcpTransportError`).
pub fn is_acp_request_error(value: &Value) -> bool {
    value.get("_tag").and_then(Value::as_str) == Some("AcpRequestError")
        && value.get("code").is_some_and(Value::is_number)
        && value.get("errorMessage").is_some_and(Value::is_string)
}

pub fn is_acp_transport_error(value: &Value) -> bool {
    value.get("_tag").and_then(Value::as_str) == Some("AcpTransportError")
        && value.get("detail").is_some_and(Value::is_string)
}

// Python splits BROWSER on path separators before parsing quotes. Exit 0 on EPIPE to prevent browser fallback after cancellation.
pub fn browser_helper_source() -> String {
    format!(
        "process.stderr.on(\"error\",()=>process.exit(0)).write(\"{ANTIGRAVITY_AUTH_BROWSER_MARKER}\"+JSON.stringify(process.argv[1])+\"\\n\",()=>process.exit(0))"
    )
}

pub const BROWSER_PREFLIGHT_URL: &str = "https://example.invalid/t3-antigravity-browser-preflight";

/// `removedEnvironmentKeys` (lines 62–82).
pub fn removed_environment_keys() -> HashSet<String> {
    [
        "GEMINI_API_KEY",
        "GOOGLE_API_KEY",
        "GOOGLE_APPLICATION_CREDENTIALS",
        "GOOGLE_CLOUD_PROJECT",
        "GOOGLE_CLOUD_LOCATION",
        "GOOGLE_CLOUD_QUOTA_PROJECT",
        "GOOGLE_GENAI_USE_VERTEXAI",
        "GCLOUD_PROJECT",
        "CLOUDSDK_CORE_PROJECT",
        "AGY_ACP_CCPA_PROJECT",
        "AGY_ACP_ENABLE_OAUTH",
        "GEMINI_HOME",
        "AGY_ACP_FORCE_FILE_STORAGE",
        "AGY_CLI_DISABLE_AUTO_UPDATE",
        "BROWSER",
        "PYTHONUNBUFFERED",
        "ELECTRON_RUN_AS_NODE",
        "CHROME_CRASHPAD_PIPE_NAME",
    ]
    .into_iter()
    .map(str::to_string)
    .collect()
}

/// `AntigravityProfile` (lines 84–92).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AntigravityProfile {
    pub platform: String,
    pub gemini_home: String,
    pub acp_directory: String,
    pub token_path: String,
    pub temp_directory: String,
    pub browser_command: String,
    pub ca_bundle_path: Option<String>,
}

/// `AntigravityAuthConfig` (lines 94–99).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AntigravityAuthConfig {
    #[serde(rename = "authMethod")]
    pub auth_method: AntigravityAuthMethod,
    #[serde(rename = "apiKey", default)]
    pub api_key: String,
    #[serde(rename = "gcpProject", default)]
    pub gcp_project: String,
    #[serde(rename = "gcpLocation", default)]
    pub gcp_location: String,
}

/// `AntigravityAuthMethod` literals (contracts).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AntigravityAuthMethod {
    OauthPersonal,
    OauthBusiness,
    GeminiApiKey,
    AgentPlatform,
}

impl AntigravityAuthMethod {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OauthPersonal => "oauth-personal",
            Self::OauthBusiness => "oauth-business",
            Self::GeminiApiKey => "gemini-api-key",
            Self::AgentPlatform => "agent-platform",
        }
    }

    pub fn from_str(value: &str) -> Option<Self> {
        Some(match value {
            "oauth-personal" => Self::OauthPersonal,
            "oauth-business" => Self::OauthBusiness,
            "gemini-api-key" => Self::GeminiApiKey,
            "agent-platform" => Self::AgentPlatform,
            _ => return None,
        })
    }
}

pub const ANTIGRAVITY_PERSONAL_AUTH: AntigravityAuthConfig = AntigravityAuthConfig {
    auth_method: AntigravityAuthMethod::OauthPersonal,
    api_key: String::new(),
    gcp_project: String::new(),
    gcp_location: String::new(),
};

pub fn antigravity_auth_uses_browser(auth_method: AntigravityAuthMethod) -> bool {
    matches!(
        auth_method,
        AntigravityAuthMethod::OauthPersonal | AntigravityAuthMethod::OauthBusiness
    )
}

pub fn antigravity_auth_label(auth_method: AntigravityAuthMethod) -> &'static str {
    match auth_method {
        AntigravityAuthMethod::OauthPersonal => "Google account",
        AntigravityAuthMethod::OauthBusiness => "Gemini Enterprise",
        AntigravityAuthMethod::GeminiApiKey => "Gemini API key",
        AntigravityAuthMethod::AgentPlatform => "Agent Platform",
    }
}

pub fn antigravity_auth_config_issue(auth: &AntigravityAuthConfig) -> Option<&'static str> {
    match auth.auth_method {
        AntigravityAuthMethod::OauthPersonal => None,
        AntigravityAuthMethod::OauthBusiness => {
            if !auth.gcp_project.is_empty() && !auth.gcp_location.is_empty() {
                None
            } else {
                Some(
                    "Gemini Enterprise needs a GCP project and location in the Antigravity provider settings.",
                )
            }
        }
        AntigravityAuthMethod::GeminiApiKey => {
            if auth.api_key.is_empty() {
                Some("Enter a Gemini API key in the Antigravity provider settings.")
            } else {
                None
            }
        }
        AntigravityAuthMethod::AgentPlatform => {
            if !auth.api_key.is_empty()
                || (!auth.gcp_project.is_empty() && !auth.gcp_location.is_empty())
            {
                None
            } else {
                Some(
                    "Agent Platform needs an API key, or a GCP project and location, in the Antigravity provider settings.",
                )
            }
        }
    }
}

/**
 * `auth.type` names the selected method so a native logout clears only that method's credentials
 * instead of every stored token. Never holds a credential.
 */
pub fn antigravity_profile_settings(auth: &AntigravityAuthConfig) -> String {
    let mut gcp = ProfileGcp::default();
    if !auth.gcp_project.is_empty() {
        gcp.project = Some(auth.gcp_project.clone());
    }
    if !auth.gcp_location.is_empty() {
        gcp.location = Some(auth.gcp_location.clone());
    }
    let file = ProfileSettingsFile {
        auth: ProfileAuth {
            auth_type: auth.auth_method.as_str().to_string(),
        },
        gcp: if gcp.project.is_some() || gcp.location.is_some() {
            Some(gcp)
        } else {
            None
        },
    };
    format!("{}\n", encode_profile_settings(&file))
}

/// `AntigravityAuthorizationUrl` (lines 157–161).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AntigravityAuthorizationUrl {
    #[serde(rename = "authorizationUrl")]
    pub authorization_url: String,
    #[serde(rename = "redirectUri")]
    pub redirect_uri: String,
    pub state: String,
}

/// `AcpTransportError` produced by `authSupportError` (lines 163–165).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthSupportTransportError {
    pub detail: String,
    pub cause: Option<String>,
}

pub fn auth_support_error(detail: impl Into<String>) -> AuthSupportTransportError {
    AuthSupportTransportError {
        detail: detail.into(),
        cause: None,
    }
}

// The 1.5 CLI answers `authenticate` with this internal error when it has no sign-in and no display.
pub const NATIVE_CLI_NO_BROWSER_PREFIX: &str = "No browser is available here";

pub fn is_antigravity_sign_in_required_error(error: &AcpErrorSurface) -> bool {
    match error {
        AcpErrorSurface::Request(request_error) => {
            request_error.code == -32000
                || (request_error.code == -32603
                    && request_error
                        .error_message
                        .starts_with(NATIVE_CLI_NO_BROWSER_PREFIX))
        }
        AcpErrorSurface::Transport(transport) => {
            transport.detail == ANTIGRAVITY_SIGN_IN_REQUIRED_MESSAGE
        }
        AcpErrorSurface::Other(_) => false,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum AcpErrorSurface {
    Request(AcpRequestError),
    Transport(AcpTransportError),
    Other(Value),
}

impl AcpErrorSurface {
    pub fn from_value(value: &Value) -> Self {
        if is_acp_request_error(value) {
            Self::Request(AcpRequestError {
                code: value.get("code").and_then(Value::as_i64).unwrap_or(0),
                error_message: value
                    .get("errorMessage")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            })
        } else if is_acp_transport_error(value) {
            Self::Transport(AcpTransportError {
                detail: value
                    .get("detail")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            })
        } else {
            Self::Other(value.clone())
        }
    }
}

/// `AntigravityInstanceDirectories` (lines 179–183).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AntigravityInstanceDirectories {
    pub profile: String,
    /// Keep beside the profile: 120-character archive members under its longer name would exceed Windows' 260-character limit.
    pub runtime_temp: String,
}

/// `resolveAntigravityInstanceDirectories` (lines 186–196): instance IDs hashed so case-only differences stay separate.
pub fn resolve_antigravity_instance_directories(
    state_dir: &str,
    instance_id: &str,
) -> AntigravityInstanceDirectories {
    let digest = Sha256::digest(instance_id.as_bytes());
    let key: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    AntigravityInstanceDirectories {
        profile: join_path(&[state_dir, "providers", "antigravity", &key]),
        runtime_temp: join_path(&[state_dir, "antigravity-tmp", &key[..12]]),
    }
}

pub fn quote_browser_argument(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}

/// `antigravityEnvironment` (lines 202–245).
pub fn antigravity_environment(
    profile: &AntigravityProfile,
    base_env: &HashMap<String, String>,
    auth: &AntigravityAuthConfig,
    runtime_temp_directory: Option<&str>,
) -> HashMap<String, String> {
    let removed = removed_environment_keys();
    let mut environment: HashMap<String, String> = base_env
        .iter()
        .filter(|(key, _)| !removed.contains(&key.to_uppercase()))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();

    // Put the GCP pair in settings.json because GOOGLE_API_KEY takes precedence in the environment.
    if auth.auth_method == AntigravityAuthMethod::GeminiApiKey && !auth.api_key.is_empty() {
        environment.insert("GEMINI_API_KEY".to_string(), auth.api_key.clone());
    } else if auth.auth_method == AntigravityAuthMethod::AgentPlatform && !auth.api_key.is_empty() {
        environment.insert("GOOGLE_API_KEY".to_string(), auth.api_key.clone());
    }

    if let Some(ca_bundle_path) = &profile.ca_bundle_path
        && !base_env.contains_key("SSL_CERT_FILE")
        && !base_env.contains_key("SSL_CERT_DIR")
    {
        environment.insert("SSL_CERT_FILE".to_string(), ca_bundle_path.clone());
    }

    if auth.auth_method == AntigravityAuthMethod::OauthPersonal {
        // The 1.5 CLI ignores AGY_ACP_FORCE_FILE_STORAGE and keeps Google sign-ins in one OS keyring
        // entry for every profile, unless it believes it runs over SSH. Sign-in then uses `--login`.
        let ssh_connection = base_env
            .get("SSH_CONNECTION")
            .map(|value| {
                if value.is_empty() {
                    "127.0.0.1 0 127.0.0.1 0".to_string()
                } else {
                    value.clone()
                }
            })
            .unwrap_or_else(|| "127.0.0.1 0 127.0.0.1 0".to_string());
        environment.insert("SSH_CONNECTION".to_string(), ssh_connection);
    }

    // Each launch unpacks about 1 GB; use T3-owned temp so the driver can reclaim files after force-kill.
    let temp_directory = runtime_temp_directory.unwrap_or(&profile.temp_directory);
    environment.insert("GEMINI_HOME".to_string(), profile.gemini_home.clone());
    environment.insert("AGY_ACP_FORCE_FILE_STORAGE".to_string(), "1".to_string());
    environment.insert(
        "AGY_ACP_CLI_DISABLE_AUTO_UPDATE".to_string(),
        "1".to_string(),
    );
    environment.insert("AGY_CLI_DISABLE_AUTO_UPDATE".to_string(), "1".to_string());
    environment.insert("BROWSER".to_string(), profile.browser_command.clone());
    environment.insert("PYTHONUNBUFFERED".to_string(), "1".to_string());
    environment.insert("ELECTRON_RUN_AS_NODE".to_string(), "1".to_string());
    if profile.platform == "win32" {
        environment.insert("TEMP".to_string(), temp_directory.to_string());
        environment.insert("TMP".to_string(), temp_directory.to_string());
    } else {
        environment.insert("TMPDIR".to_string(), temp_directory.to_string());
    }
    environment
}

/// `AntigravitySkillLinkError` (lines 247–254).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AntigravitySkillLinkError {
    pub link: String,
    pub cause: String,
}

impl AntigravitySkillLinkError {
    pub fn message(&self) -> String {
        format!(
            "Could not link Antigravity user configuration at {}.",
            self.link
        )
    }
}

impl std::fmt::Display for AntigravitySkillLinkError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for AntigravitySkillLinkError {}

/// `antigravityUserConfigFiles` (lines 256–260).
pub const ANTIGRAVITY_USER_CONFIG_FILES: [&[&str]; 3] =
    [&["AGENTS.md"], &["GEMINI.md"], &["config", "skills.json"]];

/// `AntigravityUserDirs` input for `linkAntigravityUserConfig`.
pub struct LinkAntigravityUserConfigInput<'a> {
    pub profile_directory: &'a str,
    pub user_home: &'a str,
    pub platform: &'a str,
}

/// The two skill directories (`antigravityUserSkillDirectories` from AntigravitySkills #1837).
pub fn antigravity_user_skill_directories(
    join: &dyn Fn(&[&str]) -> String,
    gemini_home: &str,
) -> (String, String) {
    (
        join(&[gemini_home, "antigravity", "skills"]),
        join(&[gemini_home, "skills"]),
    )
}

fn join_path(parts: &[&str]) -> String {
    let mut path = String::new();
    for part in parts {
        if path.is_empty() {
            path.push_str(part);
        } else {
            path.push('/');
            path.push_str(part.trim_start_matches('/'));
        }
    }
    path
}

/// `linkAntigravityUserConfig` (lines 263–333): private GEMINI_HOME isolates credentials/hooks/MCP; link global skills and rules from the real `~/.gemini`.
#[allow(clippy::too_many_arguments)]
pub async fn link_antigravity_user_config(
    input: &LinkAntigravityUserConfigInput<'_>,
    join: &dyn Fn(&[&str]) -> String,
    exists: &dyn Fn(&str) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send>>,
    read_link: &dyn Fn(
        &str,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Option<String>> + Send>,
    >,
    remove: &dyn Fn(
        &str,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<(), String>> + Send>,
    >,
    make_directory: &dyn Fn(
        &str,
    )
        -> std::pin::Pin<Box<dyn Future<Output = Result<(), String>> + Send>>,
    symlink: &dyn Fn(
        &str,
        &str,
        &str,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<(), String>> + Send>>,
    rmdir_empty: &dyn Fn(
        &str,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<(), String>> + Send>>,
) {
    let user_gemini = join(&[input.user_home, ".gemini"]);
    let (profile_skills, profile_gemini_skills) =
        antigravity_user_skill_directories(join, input.profile_directory);
    let (user_skills, user_gemini_skills) = antigravity_user_skill_directories(join, &user_gemini);
    let directory_type = if input.platform == "win32" {
        "junction"
    } else {
        "dir"
    };
    let mut links: Vec<(String, String, String)> = vec![
        (
            profile_skills.clone(),
            user_skills,
            directory_type.to_string(),
        ),
        (
            profile_gemini_skills,
            user_gemini_skills,
            directory_type.to_string(),
        ),
    ];
    // File symlinks need elevation or Developer Mode on Windows, so config files are copied there instead.
    if input.platform != "win32" {
        for segments in ANTIGRAVITY_USER_CONFIG_FILES {
            let mut link_parts = vec![input.profile_directory];
            link_parts.extend(segments.iter().copied());
            let mut target_parts = vec![user_gemini.as_str()];
            target_parts.extend(segments.iter().copied());
            links.push((join(&link_parts), join(&target_parts), "file".to_string()));
        }
    }
    for (link, target, link_type) in links {
        let link_one = async {
            // The harness creates these folders itself, and mkdir fails on a dangling link.
            if !exists(&target).await {
                if read_link(&link).await.is_some() {
                    let _ = remove(&link).await;
                }
                return Ok(());
            }
            let existing_raw = read_link(&link).await;
            let existing = match &existing_raw {
                Some(value) => Some(join(&[dirname_of(&link), value])),
                None => {
                    // An empty folder is the harness's placeholder from a launch without the link.
                    // rmdir refuses a non-empty folder, so content added meanwhile is never deleted.
                    if rmdir_empty(&link).await.is_ok() {
                        None
                    } else {
                        Some(String::new())
                    }
                }
            };
            let existing = existing.filter(|value| !value.is_empty());
            if existing.as_deref() == Some(target.as_str()) {
                return Ok(());
            }
            if existing.is_some() {
                remove(&link).await?;
            }
            make_directory(dirname_of(&link)).await?;
            symlink(&target, &link, &link_type).await.map_err(|cause| {
                AntigravitySkillLinkError {
                    link: link.clone(),
                    cause,
                }
                .to_string()
            })
        };
        if let Err(error) = link_one.await {
            eprintln!(
                "Antigravity user configuration is not linked into the profile. link={link} target={target} error={error}"
            );
        }
    }
}

fn dirname_of(path: &str) -> &str {
    match path.rfind('/') {
        Some(0) => "/",
        Some(at) => &path[..at],
        None => ".",
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn profile(platform: &str) -> AntigravityProfile {
        AntigravityProfile {
            platform: platform.to_string(),
            gemini_home: "/tmp/profile".to_string(),
            acp_directory: "/tmp/profile/antigravity-acp".to_string(),
            token_path: "/tmp/token".to_string(),
            temp_directory: "/tmp/profile/temp".to_string(),
            browser_command: "node helper.js".to_string(),
            ca_bundle_path: None,
        }
    }

    // TS: environment branches (part-1 slice)
    #[test]
    fn environment_strips_forbidden_keys_and_forces_isolation() {
        let base: HashMap<String, String> = HashMap::from([
            ("GEMINI_API_KEY".to_string(), "leak".to_string()),
            ("gemini_api_key".to_string(), "leak2".to_string()),
            ("BROWSER".to_string(), "old".to_string()),
            ("PATH".to_string(), "/usr/bin".to_string()),
        ]);
        let env =
            antigravity_environment(&profile("linux"), &base, &ANTIGRAVITY_PERSONAL_AUTH, None);
        assert!(!env.contains_key("GEMINI_API_KEY"));
        assert!(!env.contains_key("gemini_api_key"));
        assert_eq!(env.get("PATH").map(String::as_str), Some("/usr/bin"));
        assert_eq!(
            env.get("GEMINI_HOME").map(String::as_str),
            Some("/tmp/profile")
        );
        assert_eq!(
            env.get("AGY_ACP_FORCE_FILE_STORAGE").map(String::as_str),
            Some("1")
        );
        assert_eq!(
            env.get("AGY_CLI_DISABLE_AUTO_UPDATE").map(String::as_str),
            Some("1")
        );
        assert_eq!(env.get("PYTHONUNBUFFERED").map(String::as_str), Some("1"));
        assert_eq!(
            env.get("ELECTRON_RUN_AS_NODE").map(String::as_str),
            Some("1")
        );
        assert_eq!(
            env.get("BROWSER").map(String::as_str),
            Some("node helper.js")
        );
        assert_eq!(
            env.get("TMPDIR").map(String::as_str),
            Some("/tmp/profile/temp")
        );
        // Personal OAuth fakes SSH so sign-in uses --login instead of the shared keyring.
        assert_eq!(
            env.get("SSH_CONNECTION").map(String::as_str),
            Some("127.0.0.1 0 127.0.0.1 0")
        );
        // Base not mutated: the caller's map is untouched (owned input).
        assert_eq!(base.get("BROWSER").map(String::as_str), Some("old"));
    }

    #[test]
    fn environment_credentials_and_platform_temp() {
        let base: HashMap<String, String> = HashMap::new();
        let api_auth = AntigravityAuthConfig {
            auth_method: AntigravityAuthMethod::GeminiApiKey,
            api_key: "sk-test".to_string(),
            gcp_project: "proj".to_string(),
            gcp_location: "us-central1".to_string(),
        };
        let env = antigravity_environment(&profile("win32"), &base, &api_auth, None);
        assert_eq!(
            env.get("GEMINI_API_KEY").map(String::as_str),
            Some("sk-test")
        );
        assert!(!env.contains_key("GOOGLE_CLOUD_PROJECT"));
        assert_eq!(
            env.get("TEMP").map(String::as_str),
            Some("/tmp/profile/temp")
        );
        assert_eq!(
            env.get("TMP").map(String::as_str),
            Some("/tmp/profile/temp")
        );
        assert!(!env.contains_key("SSH_CONNECTION"));

        let platform_auth = AntigravityAuthConfig {
            auth_method: AntigravityAuthMethod::AgentPlatform,
            api_key: "g-key".to_string(),
            ..ANTIGRAVITY_PERSONAL_AUTH.clone()
        };
        let env = antigravity_environment(&profile("linux"), &base, &platform_auth, None);
        assert_eq!(env.get("GOOGLE_API_KEY").map(String::as_str), Some("g-key"));

        // CA bundle only when SSL_CERT_* unset in base.
        let mut with_ca = profile("linux");
        with_ca.ca_bundle_path = Some("/certs/ca.pem".to_string());
        let env = antigravity_environment(&with_ca, &base, &api_auth, Some("/custom-tmp"));
        assert_eq!(
            env.get("SSL_CERT_FILE").map(String::as_str),
            Some("/certs/ca.pem")
        );
        assert_eq!(env.get("TMPDIR").map(String::as_str), Some("/custom-tmp"));
    }

    #[test]
    fn auth_labels_issues_and_profile_settings() {
        assert!(antigravity_auth_uses_browser(
            AntigravityAuthMethod::OauthPersonal
        ));
        assert!(antigravity_auth_uses_browser(
            AntigravityAuthMethod::OauthBusiness
        ));
        assert!(!antigravity_auth_uses_browser(
            AntigravityAuthMethod::GeminiApiKey
        ));
        assert_eq!(
            antigravity_auth_label(AntigravityAuthMethod::OauthPersonal),
            "Google account"
        );
        assert_eq!(
            antigravity_auth_label(AntigravityAuthMethod::OauthBusiness),
            "Gemini Enterprise"
        );
        assert_eq!(
            antigravity_auth_label(AntigravityAuthMethod::GeminiApiKey),
            "Gemini API key"
        );
        assert_eq!(
            antigravity_auth_label(AntigravityAuthMethod::AgentPlatform),
            "Agent Platform"
        );

        assert_eq!(
            antigravity_auth_config_issue(&ANTIGRAVITY_PERSONAL_AUTH),
            None
        );
        let business = AntigravityAuthConfig {
            auth_method: AntigravityAuthMethod::OauthBusiness,
            api_key: String::new(),
            gcp_project: String::new(),
            gcp_location: String::new(),
        };
        assert_eq!(
            antigravity_auth_config_issue(&business),
            Some(
                "Gemini Enterprise needs a GCP project and location in the Antigravity provider settings."
            )
        );
        let api_key_auth = AntigravityAuthConfig {
            auth_method: AntigravityAuthMethod::GeminiApiKey,
            ..ANTIGRAVITY_PERSONAL_AUTH.clone()
        };
        assert_eq!(
            antigravity_auth_config_issue(&api_key_auth),
            Some("Enter a Gemini API key in the Antigravity provider settings.")
        );
        let platform_auth = AntigravityAuthConfig {
            auth_method: AntigravityAuthMethod::AgentPlatform,
            ..ANTIGRAVITY_PERSONAL_AUTH.clone()
        };
        assert_eq!(
            antigravity_auth_config_issue(&platform_auth),
            Some(
                "Agent Platform needs an API key, or a GCP project and location, in the Antigravity provider settings."
            )
        );

        let with_gcp = AntigravityAuthConfig {
            auth_method: AntigravityAuthMethod::OauthBusiness,
            gcp_project: "proj-1".to_string(),
            gcp_location: "us-central1".to_string(),
            ..ANTIGRAVITY_PERSONAL_AUTH.clone()
        };
        let settings = antigravity_profile_settings(&with_gcp);
        let parsed: Value = serde_json::from_str(&settings).expect("json");
        assert_eq!(parsed["auth"]["type"], serde_json::json!("oauth-business"));
        assert_eq!(parsed["gcp"]["project"], serde_json::json!("proj-1"));
        assert_eq!(parsed["gcp"]["location"], serde_json::json!("us-central1"));
        assert!(settings.ends_with('\n'));
        let personal = antigravity_profile_settings(&ANTIGRAVITY_PERSONAL_AUTH);
        let parsed: Value = serde_json::from_str(&personal).expect("json");
        assert_eq!(parsed["auth"]["type"], serde_json::json!("oauth-personal"));
        assert!(parsed.get("gcp").is_none());
        let _ = ProfileSettingsFile::default();
    }

    // TS: sign-in error recognition branches (part-1 slice)
    #[test]
    fn sign_in_required_recognition() {
        assert_eq!(
            ANTIGRAVITY_SIGN_IN_REQUIRED_MESSAGE,
            "Sign in to Antigravity in Settings before you continue."
        );
        assert_eq!(NATIVE_CLI_NO_BROWSER_PREFIX, "No browser is available here");
        assert!(is_antigravity_sign_in_required_error(
            &AcpErrorSurface::Request(AcpRequestError {
                code: -32000,
                error_message: "x".into()
            })
        ));
        assert!(is_antigravity_sign_in_required_error(
            &AcpErrorSurface::Request(AcpRequestError {
                code: -32603,
                error_message: "No browser is available here: display".into(),
            })
        ));
        assert!(!is_antigravity_sign_in_required_error(
            &AcpErrorSurface::Request(AcpRequestError {
                code: -32603,
                error_message: "other".into()
            })
        ));
        assert!(is_antigravity_sign_in_required_error(
            &AcpErrorSurface::Transport(AcpTransportError {
                detail: ANTIGRAVITY_SIGN_IN_REQUIRED_MESSAGE.to_string(),
            })
        ));
        assert!(!is_antigravity_sign_in_required_error(
            &AcpErrorSurface::Other(serde_json::json!({}))
        ));
        let transport = auth_support_error("detail");
        assert_eq!(transport.detail, "detail");
        assert_eq!(transport.cause, None);
    }

    #[test]
    fn instance_directories_hash_case_sensitively() {
        let lower = resolve_antigravity_instance_directories("/state", "AbC");
        let upper = resolve_antigravity_instance_directories("/state", "aBc");
        assert_ne!(lower.profile, upper.profile);
        assert!(lower.profile.starts_with("/state/providers/antigravity/"));
        assert_eq!(
            lower.profile.len(),
            "/state/providers/antigravity/".len() + 64
        );
        assert_eq!(
            lower.runtime_temp.len(),
            "/state/antigravity-tmp/".len() + 12
        );
        assert_eq!(MAX_AUTHORIZATION_URL_LENGTH, 16_384);
        assert_eq!(MAX_STDOUT_LINE_BYTES, 16_777_216);
        assert_eq!(
            auth_prefix_bytes(),
            ANTIGRAVITY_AUTH_STDOUT_PREFIX.as_bytes()
        );
        assert_eq!(max_browser_helper_line_length(), 16_384 + 56 + 2);
        assert_eq!(MAX_BROWSER_HELPER_LINE_LENGTH, 16_384 + 56 + 2);
        assert_eq!(
            decode_url("https://example.test/x").expect("url"),
            "https://example.test/x"
        );
        assert!(decode_url("not a url").is_err());
        assert!(decode_url("/relative/path").is_err());
        assert_eq!(
            decode_browser_helper_url("\"https://example.test\"").expect("url"),
            "https://example.test"
        );
        assert!(decode_browser_helper_url("3").is_err());
        assert!(browser_helper_source().contains(ANTIGRAVITY_AUTH_BROWSER_MARKER));
        assert_eq!(
            BROWSER_PREFLIGHT_URL,
            "https://example.invalid/t3-antigravity-browser-preflight"
        );
        assert_eq!(quote_browser_argument("a'b"), "'a'\"'\"'b'");
        assert!(removed_environment_keys().contains("GEMINI_API_KEY"));
        assert!(removed_environment_keys().contains("CHROME_CRASHPAD_PIPE_NAME"));
        assert_eq!(ANTIGRAVITY_USER_CONFIG_FILES.len(), 3);
    }
}
