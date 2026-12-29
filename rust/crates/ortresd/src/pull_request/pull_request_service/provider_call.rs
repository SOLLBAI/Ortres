//! What an adapter of a forge needs to read the wire JSON that the service hands to its provider,
//! and to answer in it.

#![allow(clippy::result_large_err)]

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use super::provider_api::ProviderMethod;
use crate::server_pull_request_provider::PullRequestProviderError;
use crate::server_pull_request_provider::provider_diff_file_contents::ProviderRepositoryRef;

/// One call of a provider method.
pub(super) struct ProviderCall {
    pub(super) kind: &'static str,
    pub(super) method: ProviderMethod,
    pub(super) input: Value,
}

impl ProviderCall {
    pub(super) fn failed(&self, detail: &str) -> PullRequestProviderError {
        PullRequestProviderError {
            provider: self.kind.to_owned(),
            operation: self.method.name().to_owned(),
            reason: "failed".to_owned(),
            detail: detail.to_owned(),
            retry_at: None,
            access_hint: None,
            cause: None,
        }
    }

    /// For a method that `supports` leaves out, which the service then never asks.
    pub(super) fn not_offered(&self) -> PullRequestProviderError {
        self.failed("This host does not offer this.")
    }

    /// The answer in JSON. A typed field that is skipped when empty is absent in it, where Node may
    /// send `null`; the service tells the two apart.
    pub(super) fn answer(&self, value: impl Serialize) -> Result<Value, PullRequestProviderError> {
        serde_json::to_value(value).map_err(|_| self.failed("The answer could not be encoded."))
    }

    /// An optional field, in the provider's own type.
    pub(super) fn given<T: DeserializeOwned>(
        &self,
        key: &str,
    ) -> Result<Option<T>, PullRequestProviderError> {
        match self.input.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(value) => serde_json::from_value(value.clone())
                .map(Some)
                .map_err(|_| self.failed(&format!("The request has no readable {key}."))),
        }
    }

    pub(super) fn required<T: DeserializeOwned>(
        &self,
        key: &str,
    ) -> Result<T, PullRequestProviderError> {
        self.given(key)?
            .ok_or_else(|| self.failed(&format!("The request has no {key}.")))
    }

    pub(super) fn optional_text(&self, key: &str) -> Option<&str> {
        self.input[key].as_str()
    }

    pub(super) fn text(&self, key: &str) -> &str {
        self.optional_text(key).unwrap_or_default()
    }

    pub(super) fn is_set(&self, key: &str) -> bool {
        self.input[key] == true
    }

    pub(super) fn number(&self) -> i64 {
        self.input["number"].as_i64().unwrap_or_default()
    }

    pub(super) fn reviewer_ids(&self) -> Vec<String> {
        (self.input["reviewers"].as_array().into_iter())
            .flatten()
            .filter_map(|reviewer| reviewer["id"].as_str())
            .map(str::to_owned)
            .collect()
    }

    pub(super) fn repository(&self) -> ProviderRepositoryRef {
        ProviderRepositoryRef {
            cwd: self.text("cwd").to_owned(),
            repository: self.text("repository").to_owned(),
            host: self.text("host").to_owned(),
        }
    }
}

/// Puts back the nulls that a typed answer leaves out and Node sends.
pub(super) fn with_nulls(value: &mut Value, keys: &[&str]) {
    if let Some(fields) = value.as_object_mut() {
        for key in keys {
            fields.entry(*key).or_insert(Value::Null);
        }
    }
}

pub(super) fn each(value: &mut Value, key: &str, change: impl Fn(&mut Value)) {
    if let Some(items) = value.get_mut(key).and_then(Value::as_array_mut) {
        items.iter_mut().for_each(change);
    }
}
