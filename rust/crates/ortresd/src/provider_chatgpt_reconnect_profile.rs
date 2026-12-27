//! `provider.chatgpt.reconnect-profile` of `apps/server/src/ws.ts`, over
//! `ProviderAuthService.reconnectProfile`.
//!
//! It only reads the saved connection, so anything but its answer goes to Node, which words the
//! errors. The sign-in itself, and everything that writes the connection, stays with Node. The
//! reply holds an ID token and an email address: never log it.

use std::path::PathBuf;
use std::sync::Arc;

use ortres_protocol::Failure;
use ortres_provider::provider_core::server_adapter_driver::decode_config;
use serde_json::Value;

use crate::auth_server_secret_store::ServerSecretStore;
use crate::methods::{HandBack, hand_back_because};
use crate::provider::codex_chat_gpt_auth::address::{is_client_id, saved_reconnect_profile};
use crate::provider::codex_chat_gpt_auth::{ChatGptReconnectProfile, SIGN_IN_TEXT_MAX_LENGTH};
use crate::provider::codex_managed_token_broker::is_provider_instance_id;
use crate::provider::codex_provider::{CodexSettings, CodexSetupMode};
use crate::provider::provider_instance_registry_hydration::derive_provider_instance_config_map;
use crate::server_settings::{SettingsClient, get_settings};
use crate::settings_plain::utf16_len;

pub const PROVIDER_CHATGPT_RECONNECT_PROFILE: &str = "provider.chatgpt.reconnect-profile";

struct Input<'a> {
    instance_id: &'a str,
    method_id: &'a str,
}

fn decode_input(payload: &Value) -> Option<Input<'_>> {
    Some(Input {
        instance_id: payload
            .get("instanceId")?
            .as_str()
            .filter(|id| is_provider_instance_id(id))?,
        method_id: payload.get("methodId")?.as_str()?,
    })
}

pub fn is_valid_input(payload: &Value) -> bool {
    decode_input(payload).is_some()
}

/// Whether Node has a controller with `reconnectProfile` for the instance: only a Codex instance
/// set up as managed does.
fn is_managed_codex(settings: &Value, instance_id: &str) -> bool {
    let instances = derive_provider_instance_config_map(settings);
    let Some(entry) = instances.get(instance_id) else {
        return false;
    };
    let driver = entry.get("driver").and_then(Value::as_str);
    let config = entry.get("config").cloned();
    driver == Some("codex")
        && decode_config::<CodexSettings>(&config.unwrap_or_else(|| serde_json::json!({})))
            .is_ok_and(|config| config.setup_mode == Some(CodexSetupMode::Managed))
}

/// What Node's success schema accepts.
fn is_encodable(profile: &ChatGptReconnectProfile) -> bool {
    is_client_id(&profile.client_id)
        && profile
            .id_token_hint
            .as_deref()
            .is_none_or(|hint| utf16_len(hint) <= SIGN_IN_TEXT_MAX_LENGTH)
}

fn read(payload: &Value, settings_path: PathBuf, secrets_dir: PathBuf) -> Option<Value> {
    let input = decode_input(payload)?;
    let client = SettingsClient {
        secret_references: true,
        http_usage_limit_sources: true,
    };
    let settings = get_settings(&settings_path, false, client)?;
    if !is_managed_codex(&settings, input.instance_id) {
        return None;
    }
    let secrets = Arc::new(ServerSecretStore::open(secrets_dir).ok()?);
    // Reading the two records never waits, so this thread may.
    let profile = tokio::runtime::Handle::current()
        .block_on(saved_reconnect_profile(
            secrets,
            input.instance_id,
            input.method_id,
        ))
        .ok()?;
    if !profile.as_ref().is_none_or(is_encodable) {
        return None;
    }
    serde_json::to_value(profile).ok()
}

pub async fn answer(
    payload: Value,
    settings_path: PathBuf,
    secrets_dir: PathBuf,
    managed_policy: bool,
) -> Result<Value, Failure> {
    let unsupported = || hand_back_because(HandBack::Unsupported);
    // An administrator's policy may leave the driver out; Node words that.
    if managed_policy {
        return Err(unsupported());
    }
    tokio::task::spawn_blocking(move || read(&payload, settings_path, secrets_dir))
        .await
        .ok()
        .flatten()
        .ok_or_else(unsupported)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;
    use crate::provider::provider_credential_store;

    const EMAIL: &str = "person@example.test";

    struct Home {
        directory: tempfile::TempDir,
    }

    impl Home {
        fn new(settings: &Value) -> Self {
            let directory = tempfile::tempdir().expect("tempdir");
            let mut settings = settings.clone();
            settings["projectSettingsFolded"] = json!(true);
            std::fs::write(directory.path().join("settings.json"), settings.to_string())
                .expect("settings");
            Self { directory }
        }

        fn save(&self, record: &str, value: &Value) {
            self.save_for("work", record, value);
        }

        fn save_for(&self, instance_id: &str, record: &str, value: &Value) {
            let secrets = ServerSecretStore::open(self.directory.path().join("secrets"))
                .expect("secret store");
            provider_credential_store::make(&secrets, record, instance_id)
                .set(value.to_string().as_bytes())
                .expect("saved");
        }

        /// One saved connection, signed in.
        fn connected(&self) {
            self.save(
                "codex-chatgpt-registration",
                &json!({
                    "clientId": "oaiapp_test",
                    "email": EMAIL,
                    "redirectUri": "http://127.0.0.1:50000/auth/callback",
                }),
            );
            self.save(
                "codex-chatgpt",
                &json!({
                    "clientId": "oaiapp_test",
                    "subject": "subject-1",
                    "email": EMAIL,
                    "accessToken": "access",
                    "refreshToken": "refresh",
                    "idToken": "identity",
                    "issuer": "https://auth.openai.com",
                    "scopes": ["chatgpt.tokens.use.direct"],
                    "expiresAt": 1,
                    "earliestRefreshAt": null,
                }),
            );
        }

        async fn ask(&self, method_id: &str, managed_policy: bool) -> Result<Value, Failure> {
            answer(
                json!({ "instanceId": "work", "methodId": method_id }),
                self.directory.path().join("settings.json"),
                self.directory.path().join("secrets"),
                managed_policy,
            )
            .await
        }
    }

    fn codex(setup_mode: &str) -> Value {
        json!({
            "providerInstances": {
                "work": { "driver": "codex", "config": { "setupMode": setup_mode } },
            },
        })
    }

    #[allow(clippy::panic)]
    fn handed_back(result: Result<Value, Failure>) {
        match result {
            Err(Failure::Die(defect)) => assert_eq!(defect["reason"], json!("unsupported")),
            _ => panic!("not handed back"),
        }
    }

    /// `rust/fixtures/golden/README.md`, "provider.chatgpt.reconnect-profile".
    const NODE: &str =
        include_str!("../../../fixtures/golden/provider.chatgpt.reconnect-profile/node.ndjson");

    #[tokio::test]
    async fn answers_like_node_in_the_recorded_cases() {
        let managed = json!({ "driver": "codex", "config": { "setupMode": "managed" } });
        let home = Home::new(&json!({
            "providerInstances": { "empty": managed, "work": managed },
        }));
        home.connected();
        let mut answered = 0;
        for line in NODE.lines() {
            let case: Value = serde_json::from_str(line).expect("case");
            let payload = case["payload"].clone();
            let ok = case["exit"].get("ok");
            if !is_valid_input(&payload) {
                assert!(ok.is_none(), "{}", case["name"]);
                continue;
            }
            let result = answer(
                payload,
                home.directory.path().join("settings.json"),
                home.directory.path().join("secrets"),
                false,
            )
            .await;
            match ok {
                Some(expected) => {
                    assert_eq!(result.ok().as_ref(), Some(expected), "{}", case["name"]);
                    answered += 1;
                }
                None => handed_back(result),
            }
        }
        assert_eq!(answered, 4);
    }

    #[tokio::test]
    async fn answers_null_when_nothing_is_saved() {
        let home = Home::new(&codex("managed"));
        assert_eq!(
            home.ask("chatgpt-browser", false).await.ok(),
            Some(Value::Null)
        );
    }

    #[tokio::test]
    async fn leaves_every_failure_to_node() {
        let home = Home::new(&codex("managed"));
        home.connected();
        handed_back(home.ask("chatgpt-profile:oaiapp_gone", false).await);
        handed_back(home.ask("chatgpt-browser", true).await);

        let own = Home::new(&codex("existing"));
        own.connected();
        handed_back(own.ask("chatgpt-browser", false).await);

        let other = Home::new(&json!({
            "providerInstances": { "work": { "driver": "claudeAgent" } },
        }));
        other.connected();
        handed_back(other.ask("chatgpt-browser", false).await);

        home.save("codex-chatgpt", &json!({ "clientId": 1 }));
        handed_back(home.ask("chatgpt-browser", false).await);
    }

    #[test]
    fn takes_only_an_instance_id_and_a_method_id() {
        assert!(is_valid_input(
            &json!({ "instanceId": "codex", "methodId": "chatgpt-browser" })
        ));
        assert!(!is_valid_input(&json!({ "instanceId": "codex" })));
        assert!(!is_valid_input(
            &json!({ "instanceId": "no spaces", "methodId": "chatgpt-browser" })
        ));
    }
}
