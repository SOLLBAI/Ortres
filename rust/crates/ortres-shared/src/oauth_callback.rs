#![allow(dead_code)]
//! Port of `packages/shared/src/oauthCallback.ts`.

use std::sync::LazyLock;

use regex::Regex;
use url::Url;

const REDIRECT_ERROR: &str = "This redirect URL does not belong to the current sign-in.";

fn has_explicit_scheme(value: &str) -> bool {
    static REGEX: LazyLock<Regex> =
        LazyLock::new(|| match Regex::new(r"(?i)^[a-z][a-z\d+.-]*://") {
            Ok(regex) => regex,
            Err(_) => match Regex::new("$^") {
                Ok(regex) => regex,
                Err(_) => std::process::abort(),
            },
        });
    REGEX.is_match(value)
}

/// A URL copied from an address bar, which can hide its `http://`. Fails if it isn't one.
pub fn pasted_url(value: &str, protocol: Option<&str>) -> Result<Url, url::ParseError> {
    let pasted = value.trim();
    let protocol = protocol.unwrap_or("http:");
    if has_explicit_scheme(pasted) {
        Url::parse(pasted)
    } else {
        Url::parse(&format!("{protocol}//{pasted}"))
    }
}

/// `oauthCallbackUrl`: the address an OAuth sign-in sent the browser back to, as the user
/// pasted it, if it answers this sign-in: the redirect's own address, its one state, and one
/// code or one error.
pub fn oauth_callback_url(value: &str, redirect_uri: &str, state: &str) -> Result<Url, String> {
    let expected = Url::parse(redirect_uri).map_err(|error| error.to_string())?;
    let expected_protocol = format!("{}:", expected.scheme());
    let callback =
        pasted_url(value, Some(&expected_protocol)).map_err(|error| error.to_string())?;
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
    let valid = value.encode_utf16().count() <= 16_384
        && callback.origin().ascii_serialization() == expected.origin().ascii_serialization()
        && callback.path() == expected.path()
        && callback.username().is_empty()
        && callback.password().is_none_or(str::is_empty)
        && callback.fragment().is_none_or(str::is_empty)
        && states.len() == 1
        && states[0] == state
        && ((codes.len() == 1 && !codes[0].is_empty() && errors.is_empty())
            || (errors.len() == 1 && !errors[0].is_empty() && codes.is_empty()));
    if !valid {
        return Err(REDIRECT_ERROR.to_owned());
    }
    Ok(callback)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn pasted_url_adds_default_protocol_unless_scheme_is_explicit() {
        assert_eq!(
            pasted_url("localhost:1234/cb?code=x", None)
                .unwrap()
                .as_str(),
            "http://localhost:1234/cb?code=x"
        );
        assert_eq!(
            pasted_url("https://example.test/cb", None)
                .unwrap()
                .as_str(),
            "https://example.test/cb"
        );
        assert_eq!(
            pasted_url("t3code://app/welcome", Some("http:"))
                .unwrap()
                .as_str(),
            "t3code://app/welcome"
        );
        assert!(pasted_url("", None).is_err());
    }

    #[test]
    fn accepts_only_the_redirect_with_matching_state_and_one_code_or_error() {
        let redirect = "http://localhost:1234/callback";
        assert!(
            oauth_callback_url(
                "http://localhost:1234/callback?state=s&code=c",
                redirect,
                "s"
            )
            .is_ok()
        );
        assert!(
            oauth_callback_url(
                " http://localhost:1234/callback?state=s&error=denied ",
                redirect,
                "s"
            )
            .is_ok()
        );
        for invalid in [
            "http://localhost:1234/callback?state=other&code=c",
            "http://localhost:1234/callback?state=s&code=c&code=d",
            "http://localhost:1234/callback?state=s&code=c&error=e",
            "http://localhost:1234/callback?state=s&code=",
            "http://localhost:1234/other?state=s&code=c",
            "http://user@localhost:1234/callback?state=s&code=c",
            "http://localhost:1234/callback?state=s&code=c#frag",
            "https://localhost:1234/callback?state=s&code=c",
        ] {
            assert_eq!(
                oauth_callback_url(invalid, redirect, "s"),
                Err(REDIRECT_ERROR.to_owned()),
                "input={invalid}"
            );
        }
        assert!(
            oauth_callback_url(
                &format!(
                    "http://localhost:1234/callback?state=s&code={}",
                    "x".repeat(16_384)
                ),
                redirect,
                "s"
            )
            .is_err()
        );
    }
}
