#![allow(dead_code)]

use sha2::{Digest, Sha256};

/// Clients only compare workspace ids, across environments too, so they get an unkeyed digest.
/// The ChatGPT account or Claude organization id itself goes only to its own provider.
pub fn provider_workspace_id_digest(id: &str) -> String {
    let input = format!("ortres-workspace\0{id}");
    let digest = Sha256::digest(input.as_bytes());
    format!("{digest:x}").chars().take(32).collect()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn hashes_the_workspace_prefix_and_id_to_thirty_two_hex_chars() {
        assert_eq!(
            provider_workspace_id_digest("account-a"),
            "2a3ce85523892eb51fbe92dd73123d7d"
        );
        assert_eq!(
            provider_workspace_id_digest("account-b"),
            "76ce4721d872cda95f2bfa5319151ed6"
        );
        assert_eq!(
            provider_workspace_id_digest(""),
            "247aba94dcd8814c96f31d2a264566c3"
        );
    }

    #[test]
    fn returns_a_deterministic_lowercase_hex_slice() {
        let digest = provider_workspace_id_digest("account-a");
        assert_eq!(digest.len(), 32);
        assert!(
            digest
                .chars()
                .all(|character| matches!(character, '0'..='9' | 'a'..='f'))
        );
        assert_eq!(digest, provider_workspace_id_digest("account-a"));
        assert_ne!(digest, provider_workspace_id_digest("account-b"));
    }
}
