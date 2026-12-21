#![allow(dead_code)]
//! Port of `packages/shared/src/connectAuth.ts`.

use url::Url;

use crate::remote::read_hash_params;

pub const CONNECT_AUTH_STATE_PARAM: &str = "state";
pub const CONNECT_AUTH_CHALLENGE_PARAM: &str = "challenge";
pub const CONNECT_AUTH_PORT_PARAM: &str = "port";
pub const CONNECT_LOOPBACK_CALLBACK_PATH: &str = "/callback";
pub const CONNECT_AUTHORIZE_PATH: &str = "/connect";
pub const DEFAULT_HOSTED_APP_URL: &str = "https://app.t3.codes";
pub const CONNECT_OAUTH_SCOPES: [&str; 4] = ["openid", "profile", "email", "offline_access"];

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectAuthorizeRequest {
    pub state: String,
    pub challenge: String,
    pub loopback_port: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildConnectAuthorizeRequestUrlInput {
    pub hosted_app_url: String,
    pub state: String,
    pub challenge: String,
    pub loopback_port: u16,
}

pub fn build_connect_authorize_request_url(
    input: &BuildConnectAuthorizeRequestUrlInput,
) -> Result<String, url::ParseError> {
    let mut url = Url::parse(&input.hosted_app_url)?.join(CONNECT_AUTHORIZE_PATH)?;
    let params = url::form_urlencoded::Serializer::new(String::new())
        .append_pair(CONNECT_AUTH_STATE_PARAM, &input.state)
        .append_pair(CONNECT_AUTH_CHALLENGE_PARAM, &input.challenge)
        .append_pair(CONNECT_AUTH_PORT_PARAM, &input.loopback_port.to_string())
        .finish();
    url.set_fragment(Some(&params));
    Ok(url.to_string())
}

pub fn read_connect_authorize_request(url: &Url) -> Option<ConnectAuthorizeRequest> {
    let state = read_hash_params(url)
        .find(|(key, _)| key.as_ref() == CONNECT_AUTH_STATE_PARAM)
        .map(|(_, value)| value.trim().to_owned())
        .unwrap_or_default();
    let challenge = read_hash_params(url)
        .find(|(key, _)| key.as_ref() == CONNECT_AUTH_CHALLENGE_PARAM)
        .map(|(_, value)| value.trim().to_owned())
        .unwrap_or_default();
    let port = read_hash_params(url)
        .find(|(key, _)| key.as_ref() == CONNECT_AUTH_PORT_PARAM)
        .map(|(_, value)| value.trim().to_owned())
        .unwrap_or_default();
    let loopback_port = parse_loopback_port(&port)?;
    if state.is_empty() || challenge.is_empty() {
        return None;
    }
    Some(ConnectAuthorizeRequest {
        state,
        challenge,
        loopback_port,
    })
}

fn parse_loopback_port(value: &str) -> Option<u16> {
    if value.is_empty() || value.len() > 5 || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let port: u32 = value.parse().ok()?;
    if (1..=65535).contains(&port) {
        u16::try_from(port).ok()
    } else {
        None
    }
}

pub fn connect_loopback_redirect_uri(port: u16) -> String {
    format!("http://127.0.0.1:{port}{CONNECT_LOOPBACK_CALLBACK_PATH}")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildConnectClerkAuthorizeUrlInput {
    pub authorization_endpoint: String,
    pub client_id: String,
    pub redirect_uri: String,
    pub scopes: Vec<String>,
    pub state: String,
    pub challenge: String,
}

fn set_search_param(url: &mut Url, key: &str, value: &str) {
    let mut pairs: Vec<(String, String)> = url
        .query_pairs()
        .map(|(existing_key, existing_value)| {
            (existing_key.into_owned(), existing_value.into_owned())
        })
        .collect();
    let mut replaced = false;
    pairs.retain_mut(|(existing_key, existing_value)| {
        if existing_key != key {
            return true;
        }
        if replaced {
            return false;
        }
        *existing_value = value.to_owned();
        replaced = true;
        true
    });
    if !replaced {
        pairs.push((key.to_owned(), value.to_owned()));
    }
    url.query_pairs_mut().clear().extend_pairs(pairs);
}

pub fn build_connect_clerk_authorize_url(
    input: &BuildConnectClerkAuthorizeUrlInput,
) -> Result<String, url::ParseError> {
    let mut url = Url::parse(&input.authorization_endpoint)?;
    set_search_param(&mut url, "client_id", &input.client_id);
    set_search_param(&mut url, "redirect_uri", &input.redirect_uri);
    set_search_param(&mut url, "response_type", "code");
    set_search_param(&mut url, "scope", &input.scopes.join(" "));
    set_search_param(&mut url, "state", &input.state);
    set_search_param(&mut url, "code_challenge", &input.challenge);
    set_search_param(&mut url, "code_challenge_method", "S256");
    Ok(url.to_string())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_state_challenge_and_loopback_port_through_the_authorize_url_fragment() {
        let url = build_connect_authorize_request_url(&BuildConnectAuthorizeRequestUrlInput {
            hosted_app_url: "https://app.t3.codes".to_owned(),
            state: "q7mK9xV2pL4nR8sT6wYzAQ".to_owned(),
            challenge: "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM".to_owned(),
            loopback_port: 34338,
        })
        .unwrap();
        let parsed = Url::parse(&url).unwrap();

        assert_eq!(
            parsed.origin().ascii_serialization(),
            "https://app.t3.codes"
        );
        assert_eq!(parsed.path(), "/connect");
        assert_eq!(parsed.query().unwrap_or(""), "");
        assert_eq!(
            read_connect_authorize_request(&parsed),
            Some(ConnectAuthorizeRequest {
                state: "q7mK9xV2pL4nR8sT6wYzAQ".to_owned(),
                challenge: "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM".to_owned(),
                loopback_port: 34338,
            })
        );
        assert_eq!(
            connect_loopback_redirect_uri(34338),
            "http://127.0.0.1:34338/callback"
        );
    }

    #[test]
    fn rejects_authorize_requests_missing_state_challenge_or_port() {
        assert_eq!(
            read_connect_authorize_request(&Url::parse("https://app.t3.codes/connect").unwrap()),
            None
        );
        assert_eq!(
            read_connect_authorize_request(
                &Url::parse("https://app.t3.codes/connect#state=abc&port=34338").unwrap()
            ),
            None
        );
        assert_eq!(
            read_connect_authorize_request(
                &Url::parse("https://app.t3.codes/connect#challenge=abc&port=34338").unwrap()
            ),
            None
        );
        assert_eq!(
            read_connect_authorize_request(
                &Url::parse("https://app.t3.codes/connect#state=abc&challenge=abc").unwrap()
            ),
            None
        );
    }

    #[test]
    fn rejects_authorize_requests_whose_loopback_port_is_corrupted() {
        for port in ["", "abc", "-1", "0", "65536", "34338x", "34 38"] {
            let url = Url::parse(&format!(
                "https://app.t3.codes/connect#state=state-1&challenge=challenge-1&port={}",
                urlencoding::encode(port)
            ))
            .unwrap();
            assert_eq!(read_connect_authorize_request(&url), None, "{port}");
        }
    }
}
