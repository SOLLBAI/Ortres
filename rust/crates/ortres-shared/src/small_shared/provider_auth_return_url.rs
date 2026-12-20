#![allow(dead_code)]

//! Port of `packages/shared/src/providerAuthReturnUrl.ts`.

use url::Url;

use crate::preview::is_loopback_host;

fn agents_hash_regex() -> Option<&'static regex::Regex> {
    static HASH: std::sync::OnceLock<Option<regex::Regex>> = std::sync::OnceLock::new();
    HASH.get_or_init(|| regex::Regex::new(r"^agents:[A-Za-z0-9_-]+$").ok())
        .as_ref()
}

const ALLOWED_SETTINGS_QUERY_KEYS: [&str; 5] = [
    "machine",
    "project",
    "checkout",
    "environmentId",
    "instanceId",
];

/// `providerAuthReturnUrl`: only the app's Welcome/settings destinations survive sign-in.
pub fn provider_auth_return_url(value: Option<&str>) -> Option<String> {
    let value = value.filter(|value| !value.is_empty())?;
    let mut url = Url::parse(value).ok()?;
    let desktop =
        matches!(url.scheme(), "ortres" | "t3code" | "t3code-dev") && url.host_str() == Some("app");
    let web = matches!(url.scheme(), "http" | "https")
        && (url.host_str().is_some_and(is_loopback_host)
            || url.origin().ascii_serialization() == "https://app.t3.codes");
    let has_credentials =
        !url.username().is_empty() || url.password().is_some_and(|password| !password.is_empty());
    let path = url.path().to_owned();
    let allowed_path = path == "/welcome" || path == "/settings" || path.starts_with("/settings/");
    if has_credentials || (!desktop && !web) || !allowed_path {
        return None;
    }
    let pairs: Vec<(String, String)> = url
        .query_pairs()
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect();
    let kept: Vec<(String, String)> = pairs
        .into_iter()
        .filter(|(key, _)| {
            path != "/welcome" && ALLOWED_SETTINGS_QUERY_KEYS.contains(&key.as_str())
        })
        .collect();
    if kept.is_empty() {
        url.set_query(None);
    } else {
        url.query_pairs_mut().clear().extend_pairs(kept);
    }
    let hash = url.fragment().unwrap_or("");
    if path != "/welcome" || !agents_hash_regex().is_some_and(|regex| regex.is_match(hash)) {
        url.set_fragment(None);
    }
    Some(url.to_string())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn returns_to_welcome_and_the_selected_settings_instance() {
        for scheme in ["t3code", "t3code-dev"] {
            assert_eq!(
                provider_auth_return_url(Some(&format!(
                    "{scheme}://app/welcome?code=secret#agents:machine-id"
                ))),
                Some(format!("{scheme}://app/welcome#agents:machine-id"))
            );
            assert_eq!(
                provider_auth_return_url(Some(&format!(
                    "{scheme}://app/settings/providers?instanceId=work&code=secret"
                ))),
                Some(format!("{scheme}://app/settings/providers?instanceId=work"))
            );
        }
    }

    #[test]
    fn rejects_other_hosts_escape_paths_and_plain_https_attackers() {
        for url in [
            "t3code://attacker/welcome",
            "t3code://app/welcome/../evil",
            "https://attacker.example/welcome",
        ] {
            assert_eq!(provider_auth_return_url(Some(url)), None, "{url}");
        }
    }

    #[test]
    fn keeps_loopback_web_and_drops_credentials_and_bad_hash() {
        assert_eq!(
            provider_auth_return_url(Some(
                "http://localhost:5173/settings?instanceId=work&code=x#agents:ok"
            )),
            Some("http://localhost:5173/settings?instanceId=work".to_owned())
        );
        assert_eq!(
            provider_auth_return_url(Some("https://user:pass@app.t3.codes/welcome")),
            None
        );
        assert_eq!(
            provider_auth_return_url(Some("t3code://app/welcome#agents:not ok")),
            Some("t3code://app/welcome".to_owned())
        );
        assert_eq!(provider_auth_return_url(None), None);
        assert_eq!(provider_auth_return_url(Some("")), None);
        assert_eq!(provider_auth_return_url(Some("not a url")), None);
    }
}
