//! The part of `apps/server/src/cloud/publicConfig.ts` that the server itself needs: where the
//! relay is, and where the sign-in of the `t3` commands is renewed.

use ortres_shared::connect_auth::DEFAULT_HOSTED_APP_URL;
use ortres_shared::js_text::js_trim;
use reqwest::Url;

use super::link_state::normalize_secure_relay_url;
use crate::auth_utils::base64_url_decode;
use crate::usage_instances::node_environment;

const RELAY_URL: &str = "ORTRES_RELAY_URL";
const CLERK_KEY: &str = "ORTRES_CLERK_PUBLISHABLE_KEY";
const CLERK_CLIENT_ID: &str = "ORTRES_CLERK_CLI_OAUTH_CLIENT_ID";
const HOSTED_APP_URL: &str = "ORTRES_HOSTED_APP_URL";
const NIGHTLY_HOSTED_APP_URL: &str = "https://nightly.app.t3.codes";

/// Node hands its variables on by their new names; without Node an old name may be all there is.
fn variable(name: &str) -> Option<String> {
    std::env::var(name).ok().or_else(|| {
        let mut variables = node_environment()?.into_iter();
        variables.find_map(|(key, value)| (key == name).then_some(value))
    })
}

/// The values that the build had, as `vite.config.ts` puts them into Node's bundle.
fn built_in(name: &str) -> Option<&'static str> {
    match name {
        RELAY_URL => option_env!("ORTRES_RELAY_URL"),
        CLERK_KEY => option_env!("ORTRES_CLERK_PUBLISHABLE_KEY"),
        CLERK_CLIENT_ID => option_env!("ORTRES_CLERK_CLI_OAUTH_CLIENT_ID"),
        _ => None,
    }
}

/// `CloudCliOAuthConfig`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CliOAuth {
    pub token_endpoint: String,
    pub client_id: String,
}

impl CliOAuth {
    /// Both endpoints have the same address but for the last word.
    pub fn device_authorization_endpoint(&self) -> String {
        let api = self.token_endpoint.trim_end_matches("/token");
        format!("{api}/device_authorization")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublicConfig {
    /// `relayUrlConfig`.
    pub relay_url: Option<String>,
    pub cli_oauth: Option<CliOAuth>,
    /// `hasCloudPublicConfig`: whether the `t3` commands can ask for a link.
    pub is_complete: bool,
}

impl PublicConfig {
    pub fn of_server() -> Self {
        Self::read(variable, built_in)
    }

    fn read(
        env: impl Fn(&str) -> Option<String>,
        built_in: impl Fn(&str) -> Option<&'static str>,
    ) -> Self {
        // A variable that is set and empty is an error, and not a wish for the built-in value.
        let value = |name: &str| match env(name) {
            Some(value) => Some(value).filter(|value| !value.is_empty()),
            None => built_in(name)
                .map(js_trim)
                .filter(|value| !value.is_empty())
                .map(str::to_owned),
        };
        let built_relay_url = built_in(RELAY_URL).and_then(normalize_secure_relay_url);
        let relay_url = match env(RELAY_URL) {
            Some(url) => normalize_secure_relay_url(&url),
            None => built_relay_url.clone(),
        };
        let key = value(CLERK_KEY).and_then(|key| clerk_frontend_api_url(js_trim(&key)));
        let client_id = value(CLERK_CLIENT_ID).map(|id| js_trim(&id).to_owned());
        let is_known = |name: &str| {
            env(name).is_some_and(|value| !js_trim(&value).is_empty())
                || built_in(name).is_some_and(|value| !js_trim(value).is_empty())
        };
        Self {
            is_complete: (relay_url.is_some() || built_relay_url.is_some())
                && is_known(CLERK_KEY)
                && is_known(CLERK_CLIENT_ID),
            relay_url,
            cli_oauth: key.zip(client_id).map(|(api, client_id)| CliOAuth {
                token_endpoint: format!("{api}/oauth/token"),
                client_id,
            }),
        }
    }
}

/// The hosted web apps that sign-in names, with the defaults of OrtresdAuth.ts.
#[derive(Debug, PartialEq, Eq)]
pub struct HostedApps {
    /// `hostedAppUrlConfig`.
    pub app: String,
    /// `agentApprovalAppUrlConfig`.
    pub agent_approval: String,
}

impl HostedApps {
    /// `version` is that of `apps/server/package.json`.
    pub fn of_server(version: &str) -> Self {
        Self::read(variable(HOSTED_APP_URL).as_deref(), version)
    }

    fn read(given: Option<&str>, version: &str) -> Self {
        let app = given
            .and_then(|url| hosted_app_origin(js_trim(url)))
            .unwrap_or_else(|| DEFAULT_HOSTED_APP_URL.to_owned());
        let agent_approval = if given.is_none() && is_nightly(version) {
            NIGHTLY_HOSTED_APP_URL.to_owned()
        } else {
            app.clone()
        };
        Self {
            app,
            agent_approval,
        }
    }
}

/// `cliBuildChannel` of vite.config.ts.
pub fn is_nightly(version: &str) -> bool {
    version.split_once('-').is_some_and(|(release, channel)| {
        !release.is_empty()
            && !release.contains('+')
            && (channel.starts_with("nightly.") || channel.starts_with("preview."))
    })
}

/// `validateHostedAppUrl`.
fn hosted_app_origin(url: &str) -> Option<String> {
    let url = Url::parse(url).ok()?;
    let is_loopback = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    let is_empty = |part: Option<&str>| part.is_none_or(str::is_empty);
    let is_usable = (url.scheme() == "https" || (url.scheme() == "http" && is_loopback))
        && url.path() == "/"
        && is_empty(url.query())
        && is_empty(url.fragment());
    is_usable.then(|| url.origin().ascii_serialization())
}

/// `clerkFrontendApiUrlFromPublishableKey`.
fn clerk_frontend_api_url(publishable_key: &str) -> Option<String> {
    let encoded = publishable_key.splitn(3, '_').nth(2)?;
    let bytes = base64_url_decode(&encoded.replace('+', "-").replace('/', "_"))?;
    let decoded = String::from_utf8(bytes).ok()?;
    let api = decoded.strip_suffix('$').unwrap_or(&decoded);
    let url = format!("https://{api}");
    let is_usable = !api.is_empty() && !api.contains('/') && reqwest::Url::parse(&url).is_ok();
    is_usable.then_some(url)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    const KEY: &str = "pk_test_Y2xlcmsuZXhhbXBsZS50ZXN0JA==";

    fn read(env: &[(&str, &str)], built: &[(&'static str, &'static str)]) -> PublicConfig {
        PublicConfig::read(
            |name| {
                let found = env.iter().find(|(key, _)| *key == name);
                found.map(|(_, value)| (*value).to_owned())
            },
            |name| {
                let found = built.iter().find(|(key, _)| *key == name);
                found.map(|(_, value)| *value)
            },
        )
    }

    #[test]
    fn the_environment_goes_before_the_build() {
        let built = [
            (RELAY_URL, "https://built.example.test/"),
            (CLERK_KEY, KEY),
            (CLERK_CLIENT_ID, " built-client "),
        ];
        let config = read(&[], &built);
        assert_eq!(
            config,
            PublicConfig {
                relay_url: Some("https://built.example.test".to_owned()),
                cli_oauth: Some(CliOAuth {
                    token_endpoint: "https://clerk.example.test/oauth/token".to_owned(),
                    client_id: "built-client".to_owned(),
                }),
                is_complete: true,
            }
        );
        let config = read(&[(RELAY_URL, "https://relay.example.test")], &built);
        assert_eq!(
            config.relay_url.as_deref(),
            Some("https://relay.example.test")
        );
        // As in Node, one that is wrong leaves no relay to ask.
        let config = read(&[(RELAY_URL, "http://relay.example.test")], &built);
        assert_eq!(config.relay_url, None);
    }

    #[test]
    fn names_the_hosted_apps_as_node_does() {
        const NODE: &str =
            include_str!("../../../../fixtures/golden/sign_in_without_node/node.json");
        let node: serde_json::Value = serde_json::from_str(NODE).unwrap();
        let cases = node["hostedApps"].as_array().unwrap();
        assert!(cases.len() > 10);
        for case in cases {
            let apps = HostedApps::read(case["given"].as_str(), "0.0.1");
            assert_eq!(apps.app, case["app"], "{case}");
            assert_eq!(apps.agent_approval, case["agentApproval"], "{case}");
        }
    }

    #[test]
    fn only_a_nightly_build_has_agents_approved_in_the_nightly_app() {
        for version in ["1.2.3-nightly.4", "1.2.3-preview.20260101"] {
            let apps = HostedApps::read(None, version);
            assert_eq!(apps.app, DEFAULT_HOSTED_APP_URL);
            assert_eq!(apps.agent_approval, NIGHTLY_HOSTED_APP_URL);
            let given = HostedApps::read(Some("https://app.example.test"), version);
            assert_eq!(given.agent_approval, "https://app.example.test");
        }
        for version in [
            "1.2.3",
            "1.2.3-beta.1",
            "1.2.3+a-nightly.1",
            "1.2.3-nightly",
        ] {
            let apps = HostedApps::read(None, version);
            assert_eq!(apps.agent_approval, DEFAULT_HOSTED_APP_URL, "{version}");
        }
    }

    #[test]
    fn a_build_without_values_cannot_link() {
        let config = read(&[(RELAY_URL, "https://relay.example.test")], &[]);
        assert!(!config.is_complete);
        assert_eq!(config.cli_oauth, None);
        for key in ["", "pk_test_", "pk_test_YS9i", "nothing"] {
            assert_eq!(clerk_frontend_api_url(key), None, "{key}");
        }
    }
}
