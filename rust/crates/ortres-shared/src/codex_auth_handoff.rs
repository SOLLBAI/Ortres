#![allow(dead_code)]

use serde::{Deserialize, Serialize};
use url::Url;

use crate::js_text::js_trim;
use crate::oauth_callback::oauth_callback_url;
use crate::provider_auth_return_url::provider_auth_return_url;

const INVALID_SIGN_IN_REQUEST: &str = "Invalid ChatGPT sign-in request.";
const INVALID_REDIRECT_URL: &str = "This redirect URL does not belong to the current sign-in.";
const INVALID_RETURN_ADDRESS: &str = "Invalid Ortres return address.";
const CODEX_FRAGMENT_PREFIX: &str = "#codex-auth=";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexAuthHandoff {
    pub authorization_url: String,
    pub return_url: String,
    pub environment_id: String,
    pub instance_id: String,
    pub flow_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Delivery {
    pub environment_id: String,
    pub instance_id: String,
    pub flow_id: String,
    pub callback_url: String,
    pub return_hash: String,
}

fn invalid_sign_in_request() -> String {
    INVALID_SIGN_IN_REQUEST.to_owned()
}

fn utf16_len(value: &str) -> usize {
    value.encode_utf16().count()
}

fn is_ascii_word_or_hyphen(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')
}

fn is_provider_instance_id(value: &str) -> bool {
    let mut bytes = value.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    first.is_ascii_alphabetic()
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn validate_environment_id(value: &str) -> Result<(), String> {
    if js_trim(value).is_empty() {
        return Err("environmentId".to_owned());
    }
    Ok(())
}

fn validate_instance_id(value: &str) -> Result<(), String> {
    if value.is_empty() || utf16_len(value) > 64 || !is_provider_instance_id(value) {
        return Err("instanceId".to_owned());
    }
    Ok(())
}

fn validate_flow_id(value: &str) -> Result<(), String> {
    if value.is_empty() || utf16_len(value) > 128 {
        return Err("flowId".to_owned());
    }
    Ok(())
}

fn validate_handoff(input: &CodexAuthHandoff) -> Result<(), String> {
    if utf16_len(&input.authorization_url) > 16_384 {
        return Err("authorizationUrl".to_owned());
    }
    if utf16_len(&input.return_url) > 4_096 {
        return Err("returnUrl".to_owned());
    }
    validate_environment_id(&input.environment_id)?;
    validate_instance_id(&input.instance_id)?;
    validate_flow_id(&input.flow_id)?;
    Ok(())
}

fn validate_delivery(input: &Delivery) -> Result<(), String> {
    validate_environment_id(&input.environment_id)?;
    validate_instance_id(&input.instance_id)?;
    validate_flow_id(&input.flow_id)?;
    if utf16_len(&input.callback_url) > 16_384 {
        return Err("callbackUrl".to_owned());
    }
    if utf16_len(&input.return_hash) > 128 {
        return Err("returnHash".to_owned());
    }
    Ok(())
}

fn normalize_handoff(input: &CodexAuthHandoff) -> Result<CodexAuthHandoff, String> {
    let normalized = CodexAuthHandoff {
        authorization_url: input.authorization_url.clone(),
        return_url: input.return_url.clone(),
        environment_id: js_trim(&input.environment_id).to_owned(),
        instance_id: js_trim(&input.instance_id).to_owned(),
        flow_id: input.flow_id.clone(),
    };
    validate_handoff(&normalized)?;
    Ok(normalized)
}

fn normalize_delivery(input: &Delivery) -> Result<Delivery, String> {
    let normalized = Delivery {
        environment_id: js_trim(&input.environment_id).to_owned(),
        instance_id: js_trim(&input.instance_id).to_owned(),
        flow_id: input.flow_id.clone(),
        callback_url: input.callback_url.clone(),
        return_hash: input.return_hash.clone(),
    };
    validate_delivery(&normalized)?;
    Ok(normalized)
}

pub fn encode_handoff(input: &CodexAuthHandoff) -> Result<String, String> {
    let normalized = normalize_handoff(input)?;
    serde_json::to_string(&normalized).map_err(|error| error.to_string())
}

pub fn decode_handoff(value: &str) -> Result<CodexAuthHandoff, String> {
    let parsed: CodexAuthHandoff =
        serde_json::from_str(value).map_err(|error| error.to_string())?;
    normalize_handoff(&parsed)
}

pub fn encode_delivery(input: &Delivery) -> Result<String, String> {
    let normalized = normalize_delivery(input)?;
    serde_json::to_string(&normalized).map_err(|error| error.to_string())
}

pub fn decode_delivery(value: &str) -> Result<Delivery, String> {
    let parsed: Delivery = serde_json::from_str(value).map_err(|error| error.to_string())?;
    normalize_delivery(&parsed)
}

fn single_query_param(url: &Url, key: &str) -> Option<String> {
    let mut values = url
        .query_pairs()
        .filter(|(name, _)| name == key)
        .map(|(_, value)| value.into_owned());
    let value = values.next()?;
    if values.next().is_some() {
        return None;
    }
    Some(value)
}

fn required_query_param(url: &Url, key: &str) -> Result<String, String> {
    let value = single_query_param(url, key).ok_or_else(invalid_sign_in_request)?;
    if value.is_empty() {
        return Err(invalid_sign_in_request());
    }
    Ok(value)
}

fn is_valid_redirect_uri(value: &str) -> bool {
    let Some(rest) = value.strip_prefix("http://127.0.0.1:") else {
        return false;
    };
    let Some((port, path)) = rest.split_once('/') else {
        return false;
    };
    if path != "auth/callback" {
        return false;
    }
    let bytes = port.as_bytes();
    if bytes.is_empty()
        || bytes.len() > 5
        || !matches!(bytes[0], b'1'..=b'9')
        || !bytes[1..].iter().all(u8::is_ascii_digit)
    {
        return false;
    }
    port.parse::<u32>().is_ok_and(|port| port <= 65_535)
}

fn is_valid_state(value: &str) -> bool {
    (16..=128).contains(&value.len()) && value.bytes().all(is_ascii_word_or_hyphen)
}

fn is_valid_code_challenge(value: &str) -> bool {
    value.len() == 43 && value.bytes().all(is_ascii_word_or_hyphen)
}

fn is_oaiapp_client_id(value: &str) -> bool {
    value
        .strip_prefix("oaiapp_")
        .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(is_ascii_word_or_hyphen))
}

fn is_valid_client_id(value: &str) -> bool {
    value == "dynamic_agent_client" || is_oaiapp_client_id(value)
}

fn url_hash(url: &Url) -> String {
    match url.fragment() {
        Some(fragment) if !fragment.is_empty() => format!("#{fragment}"),
        _ => String::new(),
    }
}

fn hex_digit(nibble: u8) -> char {
    let nibble = nibble & 0x0f;
    if nibble < 10 {
        char::from(b'0' + nibble)
    } else {
        char::from(b'A' + nibble - 10)
    }
}

fn encode_uri_component(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for &byte in value.as_bytes() {
        if byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
            )
        {
            encoded.push(char::from(byte));
        } else {
            encoded.push('%');
            encoded.push(hex_digit(byte >> 4));
            encoded.push(hex_digit(byte));
        }
    }
    encoded
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// `decodeURIComponent`; `None` where it throws.
pub(crate) fn decode_uri_component(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let high = hex_value(*bytes.get(index + 1)?)?;
            let low = hex_value(*bytes.get(index + 2)?)?;
            decoded.push((high << 4) | low);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded).ok()
}

pub fn codex_authorization_request(value: &str) -> Result<(String, String, String), String> {
    let url = Url::parse(value).map_err(|_| invalid_sign_in_request())?;
    if utf16_len(value) > 16_384
        || url.origin().ascii_serialization() != "https://auth.openai.com"
        || url.path() != "/api/accounts/authorize"
        || !url.username().is_empty()
        || url.password().is_some_and(|password| !password.is_empty())
        || !url_hash(&url).is_empty()
    {
        return Err(invalid_sign_in_request());
    }
    let redirect_uri = required_query_param(&url, "redirect_uri")?;
    Url::parse(&redirect_uri).map_err(|_| invalid_sign_in_request())?;
    let state = required_query_param(&url, "state")?;
    if !is_valid_redirect_uri(&redirect_uri)
        || !is_valid_state(&state)
        || required_query_param(&url, "response_type")? != "code"
        || required_query_param(&url, "code_challenge_method")? != "S256"
        || !is_valid_code_challenge(&required_query_param(&url, "code_challenge")?)
        || !is_valid_client_id(&required_query_param(&url, "client_id")?)
    {
        return Err(invalid_sign_in_request());
    }
    Ok((url.to_string(), redirect_uri, state))
}

pub fn codex_callback_url(value: &str, redirect_uri: &str, state: &str) -> Result<Url, String> {
    let callback = oauth_callback_url(value, redirect_uri, state)?;
    let clients: Vec<String> = callback
        .query_pairs()
        .filter(|(key, _)| key == "client_id")
        .map(|(_, value)| value.into_owned())
        .collect();
    if clients.len() > 1 || (clients.len() == 1 && !is_oaiapp_client_id(&clients[0])) {
        return Err(INVALID_REDIRECT_URL.to_owned());
    }
    Ok(callback)
}

pub fn codex_auth_handoff_url(
    input: &CodexAuthHandoff,
    development: bool,
) -> Result<String, String> {
    let scheme = if development { "t3code-dev" } else { "t3code" };
    let encoded = encode_handoff(input)?;
    let mut url =
        Url::parse(&format!("{scheme}://auth/codex")).map_err(|error| error.to_string())?;
    url.query_pairs_mut().append_pair("request", &encoded);
    Ok(url.to_string())
}

pub fn read_codex_auth_handoff(value: &str, development: bool) -> Option<CodexAuthHandoff> {
    let url = Url::parse(value).ok()?;
    let expected_scheme = if development { "t3code-dev" } else { "t3code" };
    if utf16_len(value) > 32_768
        || url.scheme() != expected_scheme
        || url.host_str() != Some("auth")
        || url.port().is_some()
        || url.path() != "/codex"
        || !url.username().is_empty()
        || url.password().is_some_and(|password| !password.is_empty())
        || !url_hash(&url).is_empty()
    {
        return None;
    }
    let request = single_query_param(&url, "request")?;
    let input = decode_handoff(&request).ok()?;
    codex_authorization_request(&input.authorization_url).ok()?;
    provider_auth_return_url(Some(&input.return_url))?;
    Some(input)
}

pub fn codex_auth_delivery_url(
    input: &CodexAuthHandoff,
    callback_url: &str,
) -> Result<String, String> {
    let (_, redirect_uri, state) = codex_authorization_request(&input.authorization_url)?;
    codex_callback_url(callback_url, &redirect_uri, &state)?;
    let destination = provider_auth_return_url(Some(&input.return_url))
        .ok_or_else(|| INVALID_RETURN_ADDRESS.to_owned())?;
    let mut url = Url::parse(&destination).map_err(|error| error.to_string())?;
    let delivery = Delivery {
        environment_id: input.environment_id.clone(),
        instance_id: input.instance_id.clone(),
        flow_id: input.flow_id.clone(),
        callback_url: callback_url.to_owned(),
        return_hash: url_hash(&url),
    };
    let encoded = encode_uri_component(&encode_delivery(&delivery)?);
    url.set_fragment(Some(&format!("codex-auth={encoded}")));
    Ok(url.to_string())
}

pub fn read_codex_auth_delivery(value: &str) -> Option<(Delivery, String)> {
    let url = Url::parse(value).ok()?;
    let hash = url_hash(&url);
    let payload = hash.strip_prefix(CODEX_FRAGMENT_PREFIX)?;
    if utf16_len(&hash) > 32_768 {
        return None;
    }
    let decoded = decode_uri_component(payload)?;
    let input = decode_delivery(&decoded).ok()?;
    let destination = provider_auth_return_url(Some(value))?;
    let mut return_url = Url::parse(&destination).ok()?;
    let fragment = input
        .return_hash
        .strip_prefix('#')
        .unwrap_or(&input.return_hash);
    if fragment.is_empty() {
        return_url.set_fragment(None);
    } else {
        return_url.set_fragment(Some(fragment));
    }
    let sanitized = provider_auth_return_url(Some(return_url.as_str()))?;
    Some((input, sanitized))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn authorization_url() -> String {
        let mut url = Url::parse("https://auth.openai.com/api/accounts/authorize").unwrap();
        url.query_pairs_mut()
            .append_pair("client_id", "dynamic_agent_client")
            .append_pair("response_type", "code")
            .append_pair("redirect_uri", "http://127.0.0.1:54213/auth/callback")
            .append_pair("state", &"a".repeat(43))
            .append_pair("code_challenge_method", "S256")
            .append_pair("code_challenge", &"b".repeat(43));
        url.to_string()
    }

    fn input() -> CodexAuthHandoff {
        CodexAuthHandoff {
            authorization_url: authorization_url(),
            return_url: "https://app.t3.codes/welcome#agents:remote-environment".to_owned(),
            environment_id: "remote-environment".to_owned(),
            instance_id: "work-codex".to_owned(),
            flow_id: "flow-one".to_owned(),
        }
    }

    fn callback_url() -> String {
        format!(
            "http://127.0.0.1:54213/auth/callback?state={}&code=one-time-code&client_id=oaiapp_test",
            "a".repeat(43)
        )
    }

    fn set_query_param(url: &mut Url, key: &str, value: &str) {
        let existing: Vec<(String, String)> = url
            .query_pairs()
            .filter(|(name, _)| name != key)
            .map(|(name, value)| (name.into_owned(), value.into_owned()))
            .collect();
        url.set_query(None);
        let mut pairs = url.query_pairs_mut();
        for (name, value) in existing {
            pairs.append_pair(&name, &value);
        }
        pairs.append_pair(key, value);
    }

    fn sign_in_request() -> (String, String) {
        let input = input();
        let (_, redirect_uri, state) =
            codex_authorization_request(&input.authorization_url).unwrap();
        (redirect_uri, state)
    }

    #[test]
    fn keeps_the_hosted_return_route_account_and_environment_with_the_code_in_a_fragment() {
        let input = input();
        let link = codex_auth_handoff_url(&input, false).unwrap();
        assert_eq!(read_codex_auth_handoff(&link, false), Some(input.clone()));
        let delivery_url = codex_auth_delivery_url(&input, &callback_url()).unwrap();
        let delivery = Url::parse(&delivery_url).unwrap();
        assert_eq!(delivery.query().unwrap_or(""), "");
        let (fields, return_url) = read_codex_auth_delivery(&delivery_url).unwrap();
        assert_eq!(
            fields,
            Delivery {
                environment_id: input.environment_id.clone(),
                instance_id: input.instance_id.clone(),
                flow_id: input.flow_id.clone(),
                callback_url: callback_url(),
                return_hash: "#agents:remote-environment".to_owned(),
            }
        );
        assert_eq!(return_url, input.return_url);
    }

    #[test]
    fn rejects_other_handlers_schemes_arbitrary_return_sites_and_non_openai_authorization() {
        let input = input();
        let link = codex_auth_handoff_url(&input, false).unwrap();
        assert_eq!(read_codex_auth_handoff(&link, true), None);
        assert_eq!(
            read_codex_auth_handoff(&link.replace("auth/codex", "auth/other"), false),
            None
        );
        let mut foreign_return = input.clone();
        foreign_return.return_url = "https://attacker.example/welcome".to_owned();
        let foreign_return_link = codex_auth_handoff_url(&foreign_return, false).unwrap();
        assert_eq!(read_codex_auth_handoff(&foreign_return_link, false), None);
        let mut foreign_authorization = input.clone();
        foreign_authorization.authorization_url = input
            .authorization_url
            .replace("auth.openai.com", "attacker.example");
        let foreign_authorization_link =
            codex_auth_handoff_url(&foreign_authorization, false).unwrap();
        assert_eq!(
            read_codex_auth_handoff(&foreign_authorization_link, false),
            None
        );
    }

    #[test]
    fn rejects_duplicated_authorization_parameters_and_non_loopback_callback_addresses() {
        let input = input();
        assert!(
            codex_authorization_request(&format!(
                "{}&redirect_uri=http://localhost:1/auth/callback",
                input.authorization_url
            ))
            .is_err()
        );
        let mut url = Url::parse(&input.authorization_url).unwrap();
        set_query_param(
            &mut url,
            "redirect_uri",
            "http://localhost:54213/auth/callback",
        );
        assert!(codex_authorization_request(url.as_str()).is_err());
        set_query_param(
            &mut url,
            "redirect_uri",
            "https://attacker.example/auth/callback",
        );
        assert!(codex_authorization_request(url.as_str()).is_err());
        assert!(
            codex_auth_delivery_url(&input, &format!("{}&state=another", callback_url())).is_err()
        );
    }

    #[test]
    fn accepts_a_callback_copied_without_its_scheme() {
        let (redirect_uri, state) = sign_in_request();
        let callback = callback_url();
        let copied = callback.strip_prefix("http://").unwrap();
        assert_eq!(
            codex_callback_url(copied, &redirect_uri, &state)
                .unwrap()
                .to_string(),
            callback
        );
    }

    #[test]
    fn accepts_leading_whitespace_with_or_without_a_scheme() {
        let (redirect_uri, state) = sign_in_request();
        let callback = callback_url();
        let copied = callback.strip_prefix("http://").unwrap();
        assert_eq!(
            codex_callback_url(&format!(" \t\n{callback}"), &redirect_uri, &state)
                .unwrap()
                .to_string(),
            callback
        );
        assert_eq!(
            codex_callback_url(&format!(" \t\n{copied}"), &redirect_uri, &state)
                .unwrap()
                .to_string(),
            callback
        );
    }

    #[test]
    fn still_rejects_a_scheme_less_callback_for_another_address_or_sign_in() {
        let (redirect_uri, state) = sign_in_request();
        let callback = callback_url();
        let copied = callback.strip_prefix("http://").unwrap();
        assert!(
            codex_callback_url(
                &copied.replace("127.0.0.1", "localhost"),
                &redirect_uri,
                &state
            )
            .is_err()
        );
        assert!(
            codex_callback_url(&copied.replace("54213", "54214"), &redirect_uri, &state).is_err()
        );
        assert!(
            codex_callback_url(&format!("{copied}&state=another"), &redirect_uri, &state).is_err()
        );
    }
}
