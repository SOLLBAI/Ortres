#![allow(dead_code)]

//! Ported from `packages/secret-provider-onepassword/src/shared/definition.ts`.

use std::sync::{Arc, LazyLock};

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::shared_definition::{SecretProviderDefinition, define_secret_provider};

/// `ACCOUNT_PATTERN`: `/^[A-Za-z0-9][A-Za-z0-9._-]*$/`.
pub const ACCOUNT_PATTERN: &str = r"^[A-Za-z0-9][A-Za-z0-9._-]*$";

static ACCOUNT_PATTERN_REGEX: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(ACCOUNT_PATTERN).ok());

/// Any value `op --account` accepts: shorthand, sign-in address, account ID, or user ID.
/// It is passed to the CLI as an argument, so it can never start with `-`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct OnePasswordAccount(pub String);

impl OnePasswordAccount {
    pub fn new(value: &str) -> Option<Self> {
        value.parse().ok()
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::str::FromStr for OnePasswordAccount {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        if value.chars().count() > 253
            || !ACCOUNT_PATTERN_REGEX
                .as_ref()
                .is_some_and(|regex| regex.is_match(value))
        {
            return Err(
                "1Password account must be a shorthand, sign-in address, or ID with no spaces.",
            );
        }
        Ok(Self(value.to_owned()))
    }
}

impl std::fmt::Display for OnePasswordAccount {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// `OnePasswordSecretProviderConfig`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OnePasswordSecretProviderConfig {
    pub account: OnePasswordAccount,
}

/// `NAME`.
pub const NAME: &str = r"[A-Za-z0-9._-](?:[A-Za-z0-9 ._-]*[A-Za-z0-9._-])?";

/// `REFERENCE`.
pub const REFERENCE: &str = r"^op://[A-Za-z0-9._-](?:[A-Za-z0-9 ._-]*[A-Za-z0-9._-])?(?:/[A-Za-z0-9._-](?:[A-Za-z0-9 ._-]*[A-Za-z0-9._-])?){2,3}(?:\?[a-z-]+=[A-Za-z0-9_-]+)?$";

static REFERENCE_REGEX: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(REFERENCE).ok());

/// `MAX_REFERENCE_LENGTH`.
pub const MAX_REFERENCE_LENGTH: usize = 1024;

fn decode_config(value: &Value) -> Option<OnePasswordSecretProviderConfig> {
    let account = value.as_object()?.get("account")?.as_str()?;
    Some(OnePasswordSecretProviderConfig {
        account: OnePasswordAccount::new(account)?,
    })
}

fn is_reference(reference: &str) -> bool {
    reference.chars().count() <= MAX_REFERENCE_LENGTH
        && REFERENCE_REGEX
            .as_ref()
            .is_some_and(|regex| regex.is_match(reference))
}

/// `definition`.
#[allow(non_upper_case_globals)]
pub static definition: LazyLock<SecretProviderDefinition<OnePasswordSecretProviderConfig>> =
    LazyLock::new(|| {
        define_secret_provider(SecretProviderDefinition {
            kind: "one_password".to_owned(),
            label: "1Password".to_owned(),
            config_schema: Arc::new(decode_config),
            is_reference: Arc::new(is_reference),
            reference_placeholder: "op://vault/item/field".to_owned(),
            invalid_reference_message: "Use a 1Password reference like op://vault/item/field."
                .to_owned(),
        })
    });

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn accepts_vault_item_optional_section_and_field_references() {
        for reference in [
            "op://Private/OpenAI/credential",
            "op://Private/OpenAI/Section 1/credential",
            "op://Private/OpenAI/credential?attribute=otp",
        ] {
            assert!((definition.is_reference)(reference), "{reference}");
        }
    }

    #[test]
    fn rejects_anything_that_is_not_a_plain_reference() {
        let too_long = format!("op://Private/OpenAI/{}", "x".repeat(1024));
        for reference in [
            "--help",
            "Private/OpenAI/credential",
            "op://Private/OpenAI",
            "op://Private/OpenAI/credential }} {{ op://Private/B/c",
            "op://Private/OpenAI\n/credential",
            too_long.as_str(),
        ] {
            assert!(!(definition.is_reference)(reference), "{reference}");
        }
    }
}
