#![allow(dead_code)]

//! Cloud configuration helpers ported from `apps/server/src/cloud/config.ts`.

use serde_json::{Map, Value};

pub const CLOUD_MINT_PUBLIC_KEY: &str = "cloud-mint-ed25519-public-key";
pub const CLOUD_ENDPOINT_RUNTIME_CONFIG: &str = "cloud-endpoint-runtime-config";
pub const CLOUD_ENDPOINT_CONFIRMED_ORIGIN: &str = "cloud-endpoint-confirmed-origin";
pub const CLOUD_LINKED_USER_ID: &str = "cloud-linked-user-id";
pub const RELAY_URL_SECRET: &str = "cloud-relay-url";
pub const RELAY_ISSUER_SECRET: &str = "cloud-relay-issuer";
pub const RELAY_ENVIRONMENT_CREDENTIAL_SECRET: &str = "cloud-relay-environment-credential";
pub const PUBLISH_AGENT_ACTIVITY_SECRET: &str = "cloud-publish-agent-activity";
pub const HOLD_WEBHOOKS_WHILE_OFFLINE_SECRET: &str = "cloud-hold-webhooks-while-offline";
pub const CLOUD_LINK_REVOKED: &str = "cloud-link-revoked";

/// `ManagedEndpointConfirmedOrigin`: the decoded runtime config and local origin.
#[derive(Debug, Clone, PartialEq)]
pub struct ManagedEndpointConfirmedOrigin {
    pub config: Value,
    pub origin: Value,
}

fn is_js_trim_char(value: char) -> bool {
    matches!(
        value,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

fn js_trim(value: &str) -> &str {
    value.trim_matches(is_js_trim_char)
}

fn trimmed_non_empty_string(value: Option<&Value>) -> Option<String> {
    let Value::String(text) = value? else {
        return None;
    };
    let trimmed = js_trim(text);
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

fn normalize_runtime_config(value: &Value) -> Option<Value> {
    let object = value.as_object()?;
    let provider_kind = object.get("providerKind")?.as_str()?;
    if !matches!(provider_kind, "manual" | "cloudflare_tunnel" | "t3_relay") {
        return None;
    }
    let mut normalized = Map::new();
    normalized.insert(
        "providerKind".to_owned(),
        Value::String(provider_kind.to_owned()),
    );
    normalized.insert(
        "connectorToken".to_owned(),
        Value::String(trimmed_non_empty_string(object.get("connectorToken"))?),
    );
    for field in ["tunnelId", "tunnelName"] {
        if let Some(value) = object.get(field) {
            normalized.insert(
                field.to_owned(),
                Value::String(trimmed_non_empty_string(Some(value))?),
            );
        }
    }
    Some(Value::Object(normalized))
}

fn normalize_origin(value: &Value) -> Option<Value> {
    let object = value.as_object()?;
    let host = trimmed_non_empty_string(object.get("localHttpHost"))?;
    let port = match object.get("localHttpPort")? {
        Value::Number(number) => {
            let value = number.as_f64()?;
            if !value.is_finite() || value.fract() != 0.0 || !(1.0..=65535.0).contains(&value) {
                return None;
            }
            value as u64
        }
        _ => return None,
    };
    let mut normalized = Map::new();
    normalized.insert("localHttpHost".to_owned(), Value::String(host));
    normalized.insert("localHttpPort".to_owned(), Value::from(port));
    Some(Value::Object(normalized))
}

/// `encodeEndpointRuntimeConfigJson`: encoded JSON for a runtime config.
pub fn encode_endpoint_runtime_config_json(config: &Value) -> Option<String> {
    let normalized = normalize_runtime_config(config)?;
    serde_json::to_string(&normalized).ok()
}

/// `decodeRuntimeConfig`: decoded runtime config, `None` when it does not decode.
pub fn decode_runtime_config(json: &str) -> Option<Value> {
    let parsed: Value = serde_json::from_str(json).ok()?;
    normalize_runtime_config(&parsed)
}

/// `encodeConfirmedOriginJson`: encoded JSON for a confirmed origin.
pub fn encode_confirmed_origin_json(origin: &ManagedEndpointConfirmedOrigin) -> Option<String> {
    let config = normalize_runtime_config(&origin.config)?;
    let origin = normalize_origin(&origin.origin)?;
    let mut confirmed = Map::new();
    confirmed.insert("config".to_owned(), config);
    confirmed.insert("origin".to_owned(), origin);
    serde_json::to_string(&Value::Object(confirmed)).ok()
}

/// `decodeConfirmedOrigin`: decoded confirmed origin, `None` when it does not decode.
pub fn decode_confirmed_origin(json: &str) -> Option<ManagedEndpointConfirmedOrigin> {
    let parsed: Value = serde_json::from_str(json).ok()?;
    let object = parsed.as_object()?;
    let config = normalize_runtime_config(object.get("config")?)?;
    let origin = normalize_origin(object.get("origin")?)?;
    Some(ManagedEndpointConfirmedOrigin { config, origin })
}

/// `isAgentActivityPublishingEnabledValue`.
pub fn is_agent_activity_publishing_enabled_value(value: Option<&str>) -> bool {
    value == Some("true")
}

fn decode_text(bytes: &[u8]) -> String {
    let bytes = if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        &bytes[3..]
    } else {
        bytes
    };
    String::from_utf8_lossy(bytes).into_owned()
}

fn read_secret_string(
    read: &mut impl FnMut(&str) -> Option<Vec<u8>>,
    name: &str,
) -> Option<String> {
    let bytes = read(name)?;
    if bytes.is_empty() {
        return None;
    }
    Some(decode_text(&bytes))
}

/// `readAgentActivityPublishingActive`: publishing is active only when the flag is `"true"`
/// and both the relay URL and environment credential secrets are non-empty.
pub fn read_agent_activity_publishing_active(
    mut read: impl FnMut(&str) -> Option<Vec<u8>>,
) -> bool {
    let enabled = read(PUBLISH_AGENT_ACTIVITY_SECRET).map(|bytes| decode_text(&bytes));
    let url = read(RELAY_URL_SECRET).map(|bytes| decode_text(&bytes));
    let environment_credential =
        read(RELAY_ENVIRONMENT_CREDENTIAL_SECRET).map(|bytes| decode_text(&bytes));
    is_agent_activity_publishing_enabled_value(enabled.as_deref())
        && url.is_some_and(|value| !value.is_empty())
        && environment_credential.is_some_and(|value| !value.is_empty())
}

/// `readRelayConnection`: `{"url", "environmentCredential"}` when both secrets are configured.
pub fn read_relay_connection(mut read: impl FnMut(&str) -> Option<Vec<u8>>) -> Option<Value> {
    let url = read_secret_string(&mut read, RELAY_URL_SECRET);
    let environment_credential = read_secret_string(&mut read, RELAY_ENVIRONMENT_CREDENTIAL_SECRET);
    let (url, environment_credential) = (url?, environment_credential?);
    if url.is_empty() || environment_credential.is_empty() {
        return None;
    }
    let mut connection = Map::new();
    connection.insert("url".to_owned(), Value::String(url));
    connection.insert(
        "environmentCredential".to_owned(),
        Value::String(environment_credential),
    );
    Some(Value::Object(connection))
}

/// `readHoldWebhooksWhileOffline`: true only when the secret decodes to `"true"`.
pub fn read_hold_webhooks_while_offline(mut read: impl FnMut(&str) -> Option<Vec<u8>>) -> bool {
    read_secret_string(&mut read, HOLD_WEBHOOKS_WHILE_OFFLINE_SECRET).as_deref() == Some("true")
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    fn secret_store<'a>(
        entries: &'a [(&'a str, &'a [u8])],
    ) -> impl FnMut(&str) -> Option<Vec<u8>> + 'a {
        move |name| {
            entries
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| value.to_vec())
        }
    }

    fn runtime_config() -> Value {
        json!({
            "providerKind": "cloudflare_tunnel",
            "connectorToken": "token",
            "tunnelId": "tunnel-1",
            "tunnelName": "Tunnel One"
        })
    }

    fn origin() -> Value {
        json!({"localHttpHost": "127.0.0.1", "localHttpPort": 4317})
    }

    #[test]
    fn constants_match_the_secret_names() {
        assert_eq!(CLOUD_MINT_PUBLIC_KEY, "cloud-mint-ed25519-public-key");
        assert_eq!(
            CLOUD_ENDPOINT_RUNTIME_CONFIG,
            "cloud-endpoint-runtime-config"
        );
        assert_eq!(
            CLOUD_ENDPOINT_CONFIRMED_ORIGIN,
            "cloud-endpoint-confirmed-origin"
        );
        assert_eq!(CLOUD_LINKED_USER_ID, "cloud-linked-user-id");
        assert_eq!(RELAY_URL_SECRET, "cloud-relay-url");
        assert_eq!(RELAY_ISSUER_SECRET, "cloud-relay-issuer");
        assert_eq!(
            RELAY_ENVIRONMENT_CREDENTIAL_SECRET,
            "cloud-relay-environment-credential"
        );
        assert_eq!(
            PUBLISH_AGENT_ACTIVITY_SECRET,
            "cloud-publish-agent-activity"
        );
        assert_eq!(
            HOLD_WEBHOOKS_WHILE_OFFLINE_SECRET,
            "cloud-hold-webhooks-while-offline"
        );
        assert_eq!(CLOUD_LINK_REVOKED, "cloud-link-revoked");
    }

    #[test]
    fn runtime_config_round_trips_and_trims_strings() {
        let encoded = encode_endpoint_runtime_config_json(&json!({
            "providerKind": "t3_relay",
            "connectorToken": "  token  ",
            "tunnelId": " tunnel-1 ",
            "tunnelName": "  Tunnel One  ",
            "extra": 1
        }))
        .unwrap();
        assert_eq!(
            encoded,
            "{\"providerKind\":\"t3_relay\",\"connectorToken\":\"token\",\"tunnelId\":\"tunnel-1\",\"tunnelName\":\"Tunnel One\"}"
        );
        assert_eq!(
            decode_runtime_config(&encoded),
            Some(json!({
                "providerKind": "t3_relay",
                "connectorToken": "token",
                "tunnelId": "tunnel-1",
                "tunnelName": "Tunnel One"
            }))
        );
        assert_eq!(
            serde_json::to_string(&decode_runtime_config(&encoded).unwrap()).unwrap(),
            encoded
        );
    }

    #[test]
    fn runtime_config_accepts_every_provider_kind_and_optional_fields() {
        for kind in ["manual", "cloudflare_tunnel", "t3_relay"] {
            let config = json!({"providerKind": kind, "connectorToken": "token"});
            let encoded = encode_endpoint_runtime_config_json(&config).unwrap();
            assert_eq!(
                encoded,
                format!("{{\"providerKind\":\"{kind}\",\"connectorToken\":\"token\"}}")
            );
            assert_eq!(
                decode_runtime_config(&encoded),
                Some(json!({"providerKind": kind, "connectorToken": "token"}))
            );
        }
        assert_eq!(
            decode_runtime_config(
                r#"{"providerKind":"manual","connectorToken":"t","tunnelId":" ","tunnelName":"n"}"#
            ),
            None
        );
        assert_eq!(
            decode_runtime_config(
                r#"{"providerKind":"manual","connectorToken":"t","tunnelId":null}"#
            ),
            None
        );
    }

    #[test]
    fn runtime_config_rejects_invalid_values() {
        assert_eq!(decode_runtime_config("not json"), None);
        assert_eq!(decode_runtime_config("[]"), None);
        assert_eq!(decode_runtime_config(r#"{"connectorToken":"t"}"#), None);
        assert_eq!(
            decode_runtime_config(r#"{"providerKind":"other","connectorToken":"t"}"#),
            None
        );
        assert_eq!(
            decode_runtime_config(r#"{"providerKind":"manual","connectorToken":"  "}"#),
            None
        );
        assert_eq!(
            decode_runtime_config(r#"{"providerKind":"manual","connectorToken":5}"#),
            None
        );
        assert_eq!(
            encode_endpoint_runtime_config_json(&json!({
                "providerKind": "manual",
                "connectorToken": " "
            })),
            None
        );
        assert_eq!(
            encode_endpoint_runtime_config_json(&json!({
                "providerKind": "other",
                "connectorToken": "t"
            })),
            None
        );
        assert_eq!(encode_endpoint_runtime_config_json(&json!([])), None);
    }

    #[test]
    fn confirmed_origin_round_trips_and_trims_strings() {
        let encoded = encode_confirmed_origin_json(&ManagedEndpointConfirmedOrigin {
            config: json!({
                "providerKind": "manual",
                "connectorToken": " token ",
                "tunnelId": " t1 "
            }),
            origin: json!({"localHttpHost": " 127.0.0.1 ", "localHttpPort": 4317.0}),
        })
        .unwrap();
        assert_eq!(
            encoded,
            "{\"config\":{\"providerKind\":\"manual\",\"connectorToken\":\"token\",\"tunnelId\":\"t1\"},\"origin\":{\"localHttpHost\":\"127.0.0.1\",\"localHttpPort\":4317}}"
        );
        let decoded = decode_confirmed_origin(&encoded).unwrap();
        assert_eq!(
            decoded,
            ManagedEndpointConfirmedOrigin {
                config: json!({
                    "providerKind": "manual",
                    "connectorToken": "token",
                    "tunnelId": "t1"
                }),
                origin: origin()
            }
        );
        assert_eq!(encode_confirmed_origin_json(&decoded).unwrap(), encoded);
    }

    #[test]
    fn confirmed_origin_accepts_port_bounds_and_rejects_invalid() {
        for port in [1, 65535] {
            let json = format!(
                r#"{{"config":{{"providerKind":"manual","connectorToken":"t"}},"origin":{{"localHttpHost":"h","localHttpPort":{port}}}}}"#
            );
            assert!(decode_confirmed_origin(&json).is_some());
        }
        for port in ["0", "65536", "1.5"] {
            let json = format!(
                r#"{{"config":{{"providerKind":"manual","connectorToken":"t"}},"origin":{{"localHttpHost":"h","localHttpPort":{port}}}}}"#
            );
            assert_eq!(decode_confirmed_origin(&json), None);
        }
        assert_eq!(
            decode_confirmed_origin(
                r#"{"config":{"providerKind":"manual","connectorToken":"t"},"origin":{"localHttpHost":"h","localHttpPort":"80"}}"#
            ),
            None
        );
        assert_eq!(
            decode_confirmed_origin(
                r#"{"config":{"providerKind":"manual","connectorToken":"t"},"origin":{"localHttpHost":" ","localHttpPort":80}}"#
            ),
            None
        );
        assert_eq!(
            decode_confirmed_origin(r#"{"config":{"providerKind":"manual","connectorToken":"t"}}"#),
            None
        );
        assert_eq!(
            decode_confirmed_origin(
                r#"{"config":{"providerKind":"manual","connectorToken":"t"},"origin":{"localHttpHost":"h","localHttpPort":80},"extra":true}"#
            ),
            Some(ManagedEndpointConfirmedOrigin {
                config: json!({"providerKind": "manual", "connectorToken": "t"}),
                origin: json!({"localHttpHost": "h", "localHttpPort": 80})
            })
        );
        assert_eq!(decode_confirmed_origin("[]"), None);
        assert_eq!(
            encode_confirmed_origin_json(&ManagedEndpointConfirmedOrigin {
                config: runtime_config(),
                origin: json!({"localHttpHost": "h", "localHttpPort": 0})
            }),
            None
        );
    }

    #[test]
    fn publishing_enabled_value_is_exactly_true() {
        assert!(is_agent_activity_publishing_enabled_value(Some("true")));
        assert!(!is_agent_activity_publishing_enabled_value(Some("false")));
        assert!(!is_agent_activity_publishing_enabled_value(Some("")));
        assert!(!is_agent_activity_publishing_enabled_value(Some(" true ")));
        assert!(!is_agent_activity_publishing_enabled_value(Some("TRUE")));
        assert!(!is_agent_activity_publishing_enabled_value(None));
    }

    #[test]
    fn publishing_active_requires_flag_url_and_credential() {
        assert!(read_agent_activity_publishing_active(secret_store(&[
            (PUBLISH_AGENT_ACTIVITY_SECRET, b"true"),
            (RELAY_URL_SECRET, b"https://relay.example"),
            (RELAY_ENVIRONMENT_CREDENTIAL_SECRET, b"credential"),
        ])));
        assert!(read_agent_activity_publishing_active(secret_store(&[
            (PUBLISH_AGENT_ACTIVITY_SECRET, b"\xEF\xBB\xBFtrue"),
            (RELAY_URL_SECRET, b"https://relay.example"),
            (RELAY_ENVIRONMENT_CREDENTIAL_SECRET, b"credential"),
        ])));
        assert!(!read_agent_activity_publishing_active(secret_store(&[
            (PUBLISH_AGENT_ACTIVITY_SECRET, b"false"),
            (RELAY_URL_SECRET, b"https://relay.example"),
            (RELAY_ENVIRONMENT_CREDENTIAL_SECRET, b"credential"),
        ])));
        assert!(!read_agent_activity_publishing_active(secret_store(&[
            (PUBLISH_AGENT_ACTIVITY_SECRET, b"true"),
            (RELAY_ENVIRONMENT_CREDENTIAL_SECRET, b"credential"),
        ])));
        assert!(!read_agent_activity_publishing_active(secret_store(&[
            (PUBLISH_AGENT_ACTIVITY_SECRET, b"true"),
            (RELAY_URL_SECRET, b""),
            (RELAY_ENVIRONMENT_CREDENTIAL_SECRET, b"credential"),
        ])));
        assert!(!read_agent_activity_publishing_active(secret_store(&[
            (PUBLISH_AGENT_ACTIVITY_SECRET, b"true"),
            (RELAY_URL_SECRET, b"https://relay.example"),
            (RELAY_ENVIRONMENT_CREDENTIAL_SECRET, b""),
        ])));
        assert!(!read_agent_activity_publishing_active(secret_store(&[
            (PUBLISH_AGENT_ACTIVITY_SECRET, b"true"),
            (RELAY_URL_SECRET, b"https://relay.example"),
        ])));
        assert!(!read_agent_activity_publishing_active(secret_store(&[])));
    }

    #[test]
    fn relay_connection_requires_both_non_empty_secrets() {
        let connection = read_relay_connection(secret_store(&[
            (RELAY_URL_SECRET, b"\xEF\xBB\xBFhttps://relay.example"),
            (RELAY_ENVIRONMENT_CREDENTIAL_SECRET, b"credential"),
        ]))
        .unwrap();
        assert_eq!(
            serde_json::to_string(&connection).unwrap(),
            r#"{"url":"https://relay.example","environmentCredential":"credential"}"#
        );
        assert_eq!(
            read_relay_connection(secret_store(&[(
                RELAY_URL_SECRET,
                b"https://relay.example"
            )])),
            None
        );
        assert_eq!(
            read_relay_connection(secret_store(&[
                (RELAY_URL_SECRET, b"https://relay.example"),
                (RELAY_ENVIRONMENT_CREDENTIAL_SECRET, b""),
            ])),
            None
        );
        assert_eq!(
            read_relay_connection(secret_store(&[
                (RELAY_URL_SECRET, b""),
                (RELAY_ENVIRONMENT_CREDENTIAL_SECRET, b"credential"),
            ])),
            None
        );
    }

    #[test]
    fn hold_webhooks_while_offline_is_exactly_true() {
        assert!(read_hold_webhooks_while_offline(secret_store(&[(
            HOLD_WEBHOOKS_WHILE_OFFLINE_SECRET,
            b"true",
        )])));
        assert!(read_hold_webhooks_while_offline(secret_store(&[(
            HOLD_WEBHOOKS_WHILE_OFFLINE_SECRET,
            b"\xEF\xBB\xBFtrue",
        )])));
        assert!(!read_hold_webhooks_while_offline(secret_store(&[(
            HOLD_WEBHOOKS_WHILE_OFFLINE_SECRET,
            b"false",
        )])));
        assert!(!read_hold_webhooks_while_offline(secret_store(&[(
            HOLD_WEBHOOKS_WHILE_OFFLINE_SECRET,
            b"",
        )])));
        assert!(!read_hold_webhooks_while_offline(secret_store(&[])));
    }
}
