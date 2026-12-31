//! The server's API key read from a secret provider, as `SecretSourceInput.tsx` offers it.

use serde_json::{Value, json};

/// The providers a key can be read from; empty when the server cannot read references.
pub fn sources(config: &Value) -> Vec<(String, String)> {
    if config["featureFlags"]["secretProviders"] != true || config["secretReferences"] != true {
        return Vec::new();
    }
    let providers = config["settings"]["secretProviders"].as_object();
    providers
        .into_iter()
        .flatten()
        .map(|(id, provider)| {
            let label = provider["label"].as_str().unwrap_or(id);
            (id.clone(), label.to_owned())
        })
        .collect()
}

/// The provider and reference a stored key points at.
pub fn stored(config: &Value, server_id: &str) -> Option<(String, String)> {
    let key = &config["settings"]["inferenceServers"][server_id]["apiKey"];
    Some((
        key["provider"].as_str()?.to_owned(),
        key["reference"].as_str()?.to_owned(),
    ))
}

/// The key to write over the typed one; `None` leaves what was typed, or what is stored.
pub fn key_override(
    provider: Option<&str>,
    reference: &str,
    typed: &str,
    had_reference: bool,
) -> Option<Value> {
    match provider {
        Some(provider) => Some(json!({ "provider": provider, "reference": reference.trim() })),
        None => (had_reference && typed.trim().is_empty()).then(|| json!("")),
    }
}
