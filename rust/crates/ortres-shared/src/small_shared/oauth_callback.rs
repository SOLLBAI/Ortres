#![allow(dead_code)]

//! Port of `packages/shared/src/oauthCallback.ts`.

use regex::Regex;
use std::sync::OnceLock;
use url::Url;

fn scheme_pattern() -> Option<&'static Regex> {
    static SCHEME: OnceLock<Option<Regex>> = OnceLock::new();
    SCHEME
        .get_or_init(|| Regex::new(r"(?i)^[a-z][a-z\d+.-]*://").ok())
        .as_ref()
}

fn utf16_len(value: &str) -> usize {
    value.encode_utf16().count()
}

/// A URL copied from an address bar, which can hide its `http://`.
pub fn pasted_url(value: &str, protocol: &str) -> Result<Url, String> {
    let pasted = value.trim();
    let has_scheme = scheme_pattern().is_some_and(|pattern| pattern.is_match(pasted));
    let input = if has_scheme {
        pasted.to_owned()
    } else {
        format!("{protocol}//{pasted}")
    };
    Url::parse(&input).map_err(|error| error.to_string())
}

const REDIRECT_MISMATCH: &str = "This redirect URL does not belong to the current sign-in.";

/// The address an OAuth sign-in sent the browser back to, if it answers this sign-in.
pub fn oauth_callback_url(value: &str, redirect_uri: &str, state: &str) -> Result<Url, String> {
    let expected = Url::parse(redirect_uri).map_err(|error| error.to_string())?;
    let protocol = format!("{}:", expected.scheme());
    let callback = pasted_url(value, &protocol)?;
    let states: Vec<String> = callback
        .query_pairs()
        .filter(|(key, _)| key == "state")
        .map(|(_, value)| value.into_owned())
        .collect();
    let codes: Vec<String> = callback
        .query_pairs()
        .filter(|(key, _)| key == "code")
        .map(|(_, value)| value.into_owned())
        .collect();
    let errors: Vec<String> = callback
        .query_pairs()
        .filter(|(key, _)| key == "error")
        .map(|(_, value)| value.into_owned())
        .collect();
    let same_origin = callback.scheme() == expected.scheme()
        && callback.host_str() == expected.host_str()
        && callback.port_or_known_default() == expected.port_or_known_default();
    let has_fragment = callback
        .fragment()
        .is_some_and(|fragment| !fragment.is_empty());
    let has_credentials = !callback.username().is_empty()
        || callback
            .password()
            .is_some_and(|password| !password.is_empty());
    let one_code = codes.len() == 1 && !codes[0].is_empty() && errors.is_empty();
    let one_error = errors.len() == 1 && !errors[0].is_empty() && codes.is_empty();
    if utf16_len(value) > 16_384
        || !same_origin
        || callback.path() != expected.path()
        || has_credentials
        || has_fragment
        || states.len() != 1
        || states[0] != state
        || !(one_code || one_error)
    {
        return Err(REDIRECT_MISMATCH.to_owned());
    }
    Ok(callback)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn accepts_a_redirect_with_one_state_and_one_code_or_error() {
        let url = oauth_callback_url(
            "http://127.0.0.1:1455/callback?code=abc&state=s1",
            "http://127.0.0.1:1455/callback",
            "s1",
        )
        .expect("callback");
        assert_eq!(
            url.as_str(),
            "http://127.0.0.1:1455/callback?code=abc&state=s1"
        );
        assert!(
            oauth_callback_url(
                "http://127.0.0.1:1455/callback?error=denied&state=s1",
                "http://127.0.0.1:1455/callback",
                "s1"
            )
            .is_ok()
        );
    }

    #[test]
    fn rejects_wrong_state_origin_path_or_both_code_and_error() {
        let redirect = "http://127.0.0.1:1455/callback";
        for value in [
            "http://127.0.0.1:1455/callback?code=abc&state=other",
            "http://localhost:1455/callback?code=abc&state=s1",
            "http://127.0.0.1:1455/other?code=abc&state=s1",
            "http://127.0.0.1:1455/callback?code=abc&error=x&state=s1",
            "http://127.0.0.1:1455/callback?code=&state=s1",
            "http://127.0.0.1:1455/callback?code=abc&state=s1#fragment",
        ] {
            assert_eq!(
                oauth_callback_url(value, redirect, "s1").unwrap_err(),
                REDIRECT_MISMATCH,
                "{value}"
            );
        }
    }

    #[test]
    fn adds_http_to_an_address_bar_paste_without_a_scheme() {
        let url = pasted_url("localhost:1455/cb?code=x", "http:").expect("pasted");
        assert_eq!(url.as_str(), "http://localhost:1455/cb?code=x");
        let custom = pasted_url("ortres://app/welcome", "http:").expect("custom");
        assert_eq!(custom.as_str(), "ortres://app/welcome");
    }
}
