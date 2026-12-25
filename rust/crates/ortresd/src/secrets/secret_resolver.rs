#![allow(dead_code)]

//! Port of `apps/server/src/secrets/SecretResolver.ts`, whose `layer` is
//! `server_secret_resolver::server_layer`.

use crate::settings_secret_value::SettingsSecretValue;
use serde_json::Value;

/// A decoded `SettingsSecretValue` field, whose decoding default is `""`.
pub(crate) fn settings_secret_value(value: Option<&Value>) -> SettingsSecretValue {
    match value.and_then(crate::settings_secret_value::is_secret_reference) {
        Some(reference) => SettingsSecretValue::Reference(reference),
        None => {
            let literal = value.and_then(Value::as_str).unwrap_or_default();
            SettingsSecretValue::Literal(literal.to_owned())
        }
    }
}
