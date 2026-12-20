#![allow(dead_code)]
//! Port of packages/shared/src/remote.ts 293 lines
//! Declarations: PAIRING_TOKEN_PARAM, PAIRING_SERVER_KEY_PARAM, HOSTED_PAIRING_HOST_PARAM, HOSTED_PAIRING_LABEL_PARAM, PAIRING_APP_LINK_PARAM, APP_LINK_PROTOCOL, PAIRING_LINK_SCHEME, SUPPORTED_REMOTE_BACKEND_PROTOCOLS, readHashParams, RemoteBackendUrlMissingError, RemotePairingUrlInvalidError, RemoteBackendUrlInvalidError, RemotePairingTokenMissingError, RemotePairingCodeMissingError, RemotePairingTargetError, hasSupportedRemoteBackendProtocol, normalizeRemoteBaseUrl, toHttpBaseUrl, toWsBaseUrl, ResolvedRemotePairingTarget, HostedPairingRequest, getPairingTokenFromUrl, stripPairingTokenFromUrl, setPairingTokenOnUrl, getPairingServerKeyFromUrl, setPairingServerKeyOnUrl, readHostedPairingRequest, buildPairingAppLink, readPairingAppLink, resolveRemotePairingTarget

use std::collections::HashSet;

use regex::Regex;
use url::Url;

pub const PAIRING_TOKEN_PARAM: &str = "token";
pub const PAIRING_SERVER_KEY_PARAM: &str = "pk";
pub const HOSTED_PAIRING_HOST_PARAM: &str = "host";
pub const HOSTED_PAIRING_LABEL_PARAM: &str = "label";
pub const PAIRING_APP_LINK_PARAM: &str = "pairingUrl";
pub const PAIRING_LINK_SCHEME: &str = "t3code";

pub fn app_link_protocol_regex() -> Regex {
    static REGEX: std::sync::LazyLock<Regex> =
        std::sync::LazyLock::new(|| match Regex::new(r"^(?:ortres|t3code)(?:-[a-z]+)?:$") {
            Ok(regex) => regex,
            Err(_) => match Regex::new("$^") {
                Ok(regex) => regex,
                Err(_) => std::process::abort(),
            },
        });
    REGEX.clone()
}

fn has_url_scheme(value: &str) -> bool {
    let Some((scheme, _)) = value.split_once("://") else {
        return false;
    };
    let mut chars = scheme.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '-')
}

pub fn supported_remote_backend_protocols() -> HashSet<String> {
    ["http:", "https:", "ws:", "wss:"]
        .iter()
        .map(|s| s.to_string())
        .collect()
}

pub fn read_hash_params(url: &Url) -> url::form_urlencoded::Parse<'_> {
    let hash = url.fragment().unwrap_or("");
    url::form_urlencoded::parse(hash.as_bytes())
}

pub fn read_hash_params_map(url: &Url) -> std::collections::HashMap<String, String> {
    let hash = url.fragment().unwrap_or("").trim_start_matches('#');
    url::form_urlencoded::parse(hash.as_bytes())
        .into_owned()
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteBackendUrlMissingError {
    pub message: String,
}

impl RemoteBackendUrlMissingError {
    pub fn new() -> Self {
        Self {
            message: "Enter a backend URL.".to_string(),
        }
    }
}

impl Default for RemoteBackendUrlMissingError {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Display for RemoteBackendUrlMissingError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for RemoteBackendUrlMissingError {}

#[derive(Debug, Clone)]
pub struct RemotePairingUrlInvalidError {
    pub message: String,
    pub cause: Option<String>,
    pub protocol: Option<String>,
}

impl RemotePairingUrlInvalidError {
    pub fn new(cause: Option<String>, protocol: Option<String>) -> Self {
        Self {
            message: "Pairing URL is invalid.".to_string(),
            cause,
            protocol,
        }
    }
}

#[derive(Debug, Clone)]
pub struct RemoteBackendUrlInvalidError {
    pub message: String,
    pub source: String, // direct-host | hosted-pairing-host
    pub cause: Option<String>,
    pub protocol: Option<String>,
}

impl RemoteBackendUrlInvalidError {
    pub fn new(source: &str, cause: Option<String>, protocol: Option<String>) -> Self {
        Self {
            message: "Backend URL is invalid.".to_string(),
            source: source.to_string(),
            cause,
            protocol,
        }
    }
}

#[derive(Debug, Clone)]
pub struct RemotePairingTokenMissingError {
    pub message: String,
    pub host: String,
}

impl RemotePairingTokenMissingError {
    pub fn new(host: &str) -> Self {
        Self {
            message: "Pairing URL is missing its token.".to_string(),
            host: host.to_string(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct RemotePairingCodeMissingError {
    pub message: String,
    pub host: String,
}

impl RemotePairingCodeMissingError {
    pub fn new(host: &str) -> Self {
        Self {
            message: "Enter a pairing code.".to_string(),
            host: host.to_string(),
        }
    }
}

#[derive(Debug, Clone)]
pub enum RemotePairingTargetError {
    BackendUrlMissing(RemoteBackendUrlMissingError),
    PairingUrlInvalid(RemotePairingUrlInvalidError),
    BackendUrlInvalid(RemoteBackendUrlInvalidError),
    TokenMissing(RemotePairingTokenMissingError),
    CodeMissing(RemotePairingCodeMissingError),
}

fn has_supported_remote_backend_protocol(url: &Url) -> bool {
    supported_remote_backend_protocols().contains(
        url.scheme()
            .to_string()
            .as_str()
            .trim_end_matches(':')
            .to_string()
            .as_str(),
    ) || matches!(url.scheme(), "http" | "https" | "ws" | "wss")
}

fn has_supported_protocol_str(protocol: &str) -> bool {
    matches!(
        protocol,
        "http:" | "https:" | "ws:" | "wss:" | "http" | "https" | "ws" | "wss"
    )
}

pub fn normalize_remote_base_url(
    raw_value: &str,
    source: &str,
) -> Result<Url, RemotePairingTargetError> {
    let trimmed = raw_value.trim();
    if trimmed.is_empty() {
        return Err(RemotePairingTargetError::BackendUrlMissing(
            RemoteBackendUrlMissingError::new(),
        ));
    }
    let without_leading_slashes = trimmed.trim_start_matches('/').to_string();
    let normalized_input = if has_url_scheme(&without_leading_slashes) {
        without_leading_slashes
    } else {
        format!("https://{without_leading_slashes}")
    };
    let mut url = match Url::parse(&normalized_input) {
        Ok(u) => u,
        Err(e) => {
            return Err(RemotePairingTargetError::BackendUrlInvalid(
                RemoteBackendUrlInvalidError::new(source, Some(e.to_string()), None),
            ));
        }
    };
    if !has_supported_remote_backend_protocol(&url) && !has_supported_protocol_str(url.scheme()) {
        // Check scheme with colon
        let protocol = format!("{}:", url.scheme());
        if !supported_remote_backend_protocols().contains(&protocol)
            && !has_supported_protocol_str(&protocol)
        {
            return Err(RemotePairingTargetError::BackendUrlInvalid(
                RemoteBackendUrlInvalidError::new(source, None, Some(url.scheme().to_string())),
            ));
        }
    }
    url.set_path("/");
    url.set_query(None);
    url.set_fragment(None);
    Ok(url)
}

pub fn to_http_base_url(url: &Url) -> String {
    let mut next = url.clone();
    match next.scheme() {
        "ws" => {
            let _ = next.set_scheme("http");
        }
        "wss" => {
            let _ = next.set_scheme("https");
        }
        _ => {}
    }
    next.set_path("/");
    next.set_query(None);
    next.set_fragment(None);
    next.to_string()
}

pub fn to_ws_base_url(url: &Url) -> String {
    let mut next = url.clone();
    match next.scheme() {
        "http" => {
            let _ = next.set_scheme("ws");
        }
        "https" => {
            let _ = next.set_scheme("wss");
        }
        _ => {}
    }
    next.set_path("/");
    next.set_query(None);
    next.set_fragment(None);
    next.to_string()
}

#[derive(Debug, Clone)]
pub struct ResolvedRemotePairingTarget {
    pub credential: String,
    pub http_base_url: String,
    pub ws_base_url: String,
    pub server_identity_key: Option<String>,
}

#[derive(Debug, Clone)]
pub struct HostedPairingRequest {
    pub host: String,
    pub token: String,
    pub label: String,
}

pub fn get_pairing_token_from_url(url: &Url) -> Option<String> {
    let hash_map = read_hash_params_map(url);
    if let Some(token) = hash_map.get(PAIRING_TOKEN_PARAM) {
        let trimmed = token.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    if let Some(token) = url
        .query_pairs()
        .find(|(k, _)| k == PAIRING_TOKEN_PARAM)
        .map(|(_, v)| v.to_string())
    {
        let trimmed_owned = token.trim().to_string();
        if !trimmed_owned.is_empty() {
            return Some(trimmed_owned);
        }
    }
    None
}

pub fn strip_pairing_token_from_url(url: &Url) -> Url {
    let mut next = url.clone();
    let hash_map = read_hash_params_map(url);
    if hash_map.contains_key(PAIRING_TOKEN_PARAM) {
        let mut new_hash_map: std::collections::HashMap<String, String> = hash_map.clone();
        new_hash_map.remove(PAIRING_TOKEN_PARAM);
        let hash_string = new_hash_map
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("&");
        next.set_fragment(Some(&hash_string));
    }
    let query: Vec<(String, String)> = next
        .query_pairs()
        .filter(|(k, _)| k != PAIRING_TOKEN_PARAM)
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    next.set_query(None);
    if !query.is_empty() {
        let qs = query
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("&");
        next.set_query(Some(&qs));
    }
    next
}

pub fn set_pairing_token_on_url(url: &Url, credential: &str) -> Url {
    let mut next = url.clone();
    // delete search token
    let query: Vec<(String, String)> = next
        .query_pairs()
        .filter(|(k, _)| k != PAIRING_TOKEN_PARAM)
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    next.set_query(None);
    if !query.is_empty() {
        let qs = query
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("&");
        next.set_query(Some(&qs));
    }
    next.set_fragment(Some(&format!("{}={}", PAIRING_TOKEN_PARAM, credential)));
    next
}

pub fn get_pairing_server_key_from_url(url: &Url) -> Option<String> {
    let hash_map = read_hash_params_map(url);
    if let Some(key) = hash_map.get(PAIRING_SERVER_KEY_PARAM) {
        let trimmed = key.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    if let Some(key) = url
        .query_pairs()
        .find(|(k, _)| k == PAIRING_SERVER_KEY_PARAM)
        .map(|(_, v)| v.to_string())
    {
        let trimmed_owned = key.trim().to_string();
        if !trimmed_owned.is_empty() {
            return Some(trimmed_owned);
        }
    }
    None
}

pub fn set_pairing_server_key_on_url(url: &Url, server_key: &str) -> Url {
    let mut next = url.clone();
    // delete search pk
    let query: Vec<(String, String)> = next
        .query_pairs()
        .filter(|(k, _)| k != PAIRING_SERVER_KEY_PARAM)
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    next.set_query(None);
    if !query.is_empty() {
        let qs = query
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("&");
        next.set_query(Some(&qs));
    }
    let mut hash_map = read_hash_params_map(&next);
    hash_map.insert(PAIRING_SERVER_KEY_PARAM.to_string(), server_key.to_string());
    let hash_string = hash_map
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&");
    next.set_fragment(Some(&hash_string));
    next
}

pub fn read_hosted_pairing_request(url: &Url) -> Option<HostedPairingRequest> {
    let host = url
        .query_pairs()
        .find(|(k, _)| k == HOSTED_PAIRING_HOST_PARAM)
        .map(|(_, v)| v.trim().to_string())
        .unwrap_or_default();
    let token = get_pairing_token_from_url(url).unwrap_or_default();
    let label = url
        .query_pairs()
        .find(|(k, _)| k == HOSTED_PAIRING_LABEL_PARAM)
        .map(|(_, v)| v.trim().to_string())
        .unwrap_or_default();
    if host.is_empty() || token.is_empty() {
        return None;
    }
    Some(HostedPairingRequest { host, token, label })
}

pub fn build_pairing_app_link(pairing_url: &str) -> String {
    format!(
        "{}://pair?{}={}",
        PAIRING_LINK_SCHEME,
        PAIRING_APP_LINK_PARAM,
        url::form_urlencoded::byte_serialize(pairing_url.as_bytes()).collect::<String>()
    )
}

pub fn read_pairing_app_link(value: &str) -> Option<String> {
    let url = crate::url::parse_url(value, None)?;
    if !app_link_protocol_regex().is_match(&format!("{}:", url.scheme()))
        || url.host_str() != Some("pair")
    {
        return None;
    }
    if url.path() != "" && url.path() != "/" {
        return None;
    }
    url.query_pairs()
        .find(|(k, _)| k == PAIRING_APP_LINK_PARAM)
        .map(|(_, v)| v.trim().to_string())
        .filter(|s| !s.is_empty())
}

#[derive(Debug, Clone)]
pub struct ResolveInput {
    pub pairing_url: Option<String>,
    pub host: Option<String>,
    pub pairing_code: Option<String>,
}

pub fn resolve_remote_pairing_target(
    input: &ResolveInput,
) -> Result<ResolvedRemotePairingTarget, RemotePairingTargetError> {
    let pairing_url_str = input
        .pairing_url
        .as_deref()
        .unwrap_or("")
        .trim()
        .to_string();
    if !pairing_url_str.is_empty() {
        let url = match Url::parse(&pairing_url_str) {
            Ok(u) => u,
            Err(e) => {
                return Err(RemotePairingTargetError::PairingUrlInvalid(
                    RemotePairingUrlInvalidError::new(Some(e.to_string()), None),
                ));
            }
        };
        if !has_supported_remote_backend_protocol(&url) {
            let protocol = format!("{}:", url.scheme());
            if !has_supported_protocol_str(&protocol) && !has_supported_protocol_str(url.scheme()) {
                return Err(RemotePairingTargetError::PairingUrlInvalid(
                    RemotePairingUrlInvalidError::new(None, Some(url.scheme().to_string())),
                ));
            }
        }
        if let Some(hosted_req) = read_hosted_pairing_request(&url) {
            let hosted_backend_url =
                normalize_remote_base_url(&hosted_req.host, "hosted-pairing-host")?;
            return Ok(ResolvedRemotePairingTarget {
                credential: hosted_req.token,
                http_base_url: to_http_base_url(&hosted_backend_url),
                ws_base_url: to_ws_base_url(&hosted_backend_url),
                server_identity_key: get_pairing_server_key_from_url(&url),
            });
        }
        let credential = get_pairing_token_from_url(&url).unwrap_or_default();
        if credential.is_empty() {
            return Err(RemotePairingTargetError::TokenMissing(
                RemotePairingTokenMissingError::new(url.host_str().unwrap_or("")),
            ));
        }
        return Ok(ResolvedRemotePairingTarget {
            credential,
            http_base_url: to_http_base_url(&url),
            ws_base_url: to_ws_base_url(&url),
            server_identity_key: get_pairing_server_key_from_url(&url),
        });
    }

    let host_str = input.host.as_deref().unwrap_or("").trim().to_string();
    let pairing_code = input
        .pairing_code
        .as_deref()
        .unwrap_or("")
        .trim()
        .to_string();
    if host_str.is_empty() {
        return Err(RemotePairingTargetError::BackendUrlMissing(
            RemoteBackendUrlMissingError::new(),
        ));
    }
    let normalized_host = normalize_remote_base_url(&host_str, "direct-host")?;
    if pairing_code.is_empty() {
        return Err(RemotePairingTargetError::CodeMissing(
            RemotePairingCodeMissingError::new(normalized_host.host_str().unwrap_or("")),
        ));
    }
    Ok(ResolvedRemotePairingTarget {
        credential: pairing_code,
        http_base_url: to_http_base_url(&normalized_host),
        ws_base_url: to_ws_base_url(&normalized_host),
        server_identity_key: None,
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn derives_backend_urls_and_token_from_pairing_url() {
        let url = Url::parse("https://remote.example.com/pair#token=pairing-token").unwrap();
        let input = ResolveInput {
            pairing_url: Some(url.to_string()),
            host: None,
            pairing_code: None,
        };
        let result = resolve_remote_pairing_target(&input).unwrap();
        assert_eq!(result.credential, "pairing-token");
        assert_eq!(result.http_base_url, "https://remote.example.com/");
        assert_eq!(result.ws_base_url, "wss://remote.example.com/");
    }

    #[test]
    fn accepts_pairing_urls_using_query_token() {
        let input = ResolveInput {
            pairing_url: Some("https://remote.example.com/pair?token=pairing-token".to_string()),
            host: None,
            pairing_code: None,
        };
        let result = resolve_remote_pairing_target(&input).unwrap();
        assert_eq!(result.credential, "pairing-token");
    }

    #[test]
    fn derives_from_hosted_app_pairing_links() {
        let input = ResolveInput { pairing_url: Some("https://app.t3.codes/pair?host=https%3A%2F%2Fdesktop.tailnet.ts.net%3A44342%2F#token=pairing-token".to_string()), host: None, pairing_code: None };
        let result = resolve_remote_pairing_target(&input).unwrap();
        assert_eq!(
            result.http_base_url,
            "https://desktop.tailnet.ts.net:44342/"
        );
        assert_eq!(result.ws_base_url, "wss://desktop.tailnet.ts.net:44342/");
    }

    #[test]
    fn derives_from_host_and_code() {
        let input = ResolveInput {
            pairing_url: None,
            host: Some("https://remote.example.com".to_string()),
            pairing_code: Some("pairing-token".to_string()),
        };
        let result = resolve_remote_pairing_target(&input).unwrap();
        assert_eq!(result.http_base_url, "https://remote.example.com/");
    }

    #[test]
    fn protocol_relative_host_as_https() {
        let input = ResolveInput {
            pairing_url: None,
            host: Some("//remote.example.com".to_string()),
            pairing_code: Some("pairing-token".to_string()),
        };
        let result = resolve_remote_pairing_target(&input).unwrap();
        assert_eq!(result.http_base_url, "https://remote.example.com/");
    }

    #[test]
    fn collapses_extra_leading_slashes() {
        let input = ResolveInput {
            pairing_url: None,
            host: Some("///example.com".to_string()),
            pairing_code: Some("pairing-token".to_string()),
        };
        let result = resolve_remote_pairing_target(&input).unwrap();
        assert_eq!(result.http_base_url, "https://example.com/");
    }

    #[test]
    fn does_not_double_prepend_https_when_host_already_has_scheme() {
        let input = ResolveInput {
            pairing_url: None,
            host: Some("//https://example.com".to_string()),
            pairing_code: Some("pairing-token".to_string()),
        };
        let result = resolve_remote_pairing_target(&input).unwrap();
        assert_eq!(result.http_base_url, "https://example.com/");
    }

    #[test]
    fn build_and_read_pairing_app_link() {
        let link = build_pairing_app_link("https://remote.example.com/pair#token=abc");
        assert!(link.starts_with("t3code://pair?"));
        let read = read_pairing_app_link(&link).unwrap();
        assert_eq!(read, "https://remote.example.com/pair#token=abc");
    }
}
