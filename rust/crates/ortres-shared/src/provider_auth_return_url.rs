#![allow(dead_code)]
//! Port of `packages/shared/src/providerAuthReturnUrl.ts`.

use url::Url;

use crate::preview::is_loopback_host;

const ALLOWED_SETTINGS_QUERY_KEYS: [&str; 5] = [
    "machine",
    "project",
    "checkout",
    "environmentId",
    "instanceId",
];

fn is_valid_agents_hash(hash: &str) -> bool {
    let Some(rest) = hash.strip_prefix("#agents:") else {
        return false;
    };
    !rest.is_empty()
        && rest
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '_' | '-'))
}

/// `providerAuthReturnUrl`: only a provider sign-in return destination Ortres owns is allowed,
/// with secret query parameters removed and only an agents hash kept on `/welcome`.
pub fn provider_auth_return_url(value: Option<&str>) -> Option<String> {
    let value = value?;
    if value.is_empty() {
        return None;
    }
    let mut parsed = Url::parse(value).ok()?;
    let protocol = parsed.scheme();
    let desktop =
        matches!(protocol, "ortres" | "t3code" | "t3code-dev") && parsed.host_str() == Some("app");
    let host = parsed.host_str().unwrap_or("");
    let web = matches!(protocol, "http" | "https")
        && (is_loopback_host(host)
            || parsed.origin().ascii_serialization() == "https://app.t3.codes");
    let path = parsed.path().to_owned();
    let allowed_path = path == "/welcome" || path == "/settings" || path.starts_with("/settings/");
    if !parsed.username().is_empty()
        || parsed
            .password()
            .is_some_and(|password| !password.is_empty())
        || (!desktop && !web)
        || !allowed_path
    {
        return None;
    }
    let query: Vec<(String, String)> = parsed
        .query_pairs()
        .filter(|(key, _)| {
            path != "/welcome" && ALLOWED_SETTINGS_QUERY_KEYS.contains(&key.as_ref())
        })
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect();
    if query.is_empty() {
        parsed.set_query(None);
    } else {
        parsed.query_pairs_mut().clear().extend_pairs(query);
    }
    let hash = parsed
        .fragment()
        .map(|fragment| format!("#{fragment}"))
        .unwrap_or_default();
    if path != "/welcome" || !is_valid_agents_hash(&hash) {
        parsed.set_fragment(None);
    }
    Some(parsed.to_string())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn returns_to_scheme_welcome_and_selected_settings_instance() {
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
    fn rejects_foreign_hosts_and_paths() {
        for url in [
            "t3code://attacker/welcome",
            "t3code://app/welcome/../evil",
            "https://attacker.example/welcome",
        ] {
            assert_eq!(provider_auth_return_url(Some(url)), None, "url={url}");
        }
    }

    #[test]
    fn allows_loopback_web_and_ortres_scheme() {
        assert_eq!(
            provider_auth_return_url(Some("http://localhost:3000/settings?code=x&project=p")),
            Some("http://localhost:3000/settings?project=p".to_owned())
        );
        assert_eq!(
            provider_auth_return_url(Some("https://app.t3.codes/welcome?code=x#agents:a-b_1")),
            Some("https://app.t3.codes/welcome#agents:a-b_1".to_owned())
        );
        assert_eq!(
            provider_auth_return_url(Some("ortres://app/welcome?x=1")),
            Some("ortres://app/welcome".to_owned())
        );
        assert_eq!(provider_auth_return_url(None), None);
        assert_eq!(provider_auth_return_url(Some("")), None);
    }
}
