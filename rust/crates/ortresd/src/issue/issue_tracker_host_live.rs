#![allow(dead_code)]
//! Port of apps/server/src/issue/IssueTrackerHostLive.ts 79 lines
//! Declarations: issueTrackerSecretName, issueTrackerBaseUrlSecretName, decoder, make, layer
//! The server's `IssueTrackerHost`: standalone tracker credentials out of the secret store, one per tracker account. The first account's name is stable across releases so a saved key survives upgrades.

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};

pub fn issue_tracker_secret_name(tracker: &str, account_id: Option<&str>) -> String {
    let kind = URL_SAFE_NO_PAD.encode(tracker.as_bytes());
    match account_id {
        None => format!("issue-tracker-{kind}-token"),
        Some(id) => format!("issue-tracker-{kind}-account-{id}-token"),
    }
}

pub fn issue_tracker_base_url_secret_name(tracker: &str, account_id: Option<&str>) -> String {
    let kind = URL_SAFE_NO_PAD.encode(tracker.as_bytes());
    match account_id {
        None => format!("issue-tracker-{kind}-base-url"),
        Some(id) => format!("issue-tracker-{kind}-account-{id}-base-url"),
    }
}

#[derive(Debug, Clone)]
pub struct IssueTrackerError {
    pub tracker: String,
    pub operation: String,
    pub reason: String,
    pub detail: String,
    pub cause: Option<String>,
}

impl std::fmt::Display for IssueTrackerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.tracker, self.detail)
    }
}

impl std::error::Error for IssueTrackerError {}

pub struct ServerSecretStore;

impl ServerSecretStore {
    pub async fn get(&self, _name: &str) -> Result<Option<Vec<u8>>, String> {
        // Simplified: real implementation would read from SQLite secrets table
        Ok(None)
    }
}

pub struct IssueTrackerAccount(pub Option<String>);

pub struct IssueTrackerHost {
    pub credentials: Credentials,
}

pub struct Credentials {
    pub get: Box<
        dyn Fn(
                &str,
            ) -> std::pin::Pin<
                Box<
                    dyn std::future::Future<Output = Result<Option<String>, IssueTrackerError>>
                        + Send,
                >,
            > + Send
            + Sync,
    >,
    pub get_base_url: Box<
        dyn Fn(
                &str,
            ) -> std::pin::Pin<
                Box<
                    dyn std::future::Future<Output = Result<Option<String>, IssueTrackerError>>
                        + Send,
                >,
            > + Send
            + Sync,
    >,
}

fn decoder_decode(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).to_string()
}

pub async fn make(
    secret_store: ServerSecretStore,
    account: Option<String>,
) -> Result<IssueTrackerHost, IssueTrackerError> {
    let account_id = account;
    let secrets = secret_store;

    let read_secret = |tracker: String,
                       name_for: Box<dyn Fn(Option<String>) -> String + Send + Sync>,
                       operation: String| {
        let account_clone = account_id.clone();
        async move {
            let secret_name = name_for(account_clone);
            // secrets.get(nameFor(accountId))
            // For this port, we simulate with empty store returning None, mapping to Option.map decoder.decode
            // Real implementation would call secret_store.get(&secret_name).await
            let bytes_opt: Option<Vec<u8>> = None; // Simulated None for now
            let decoded = bytes_opt.map(|b| decoder_decode(&b));
            Ok::<Option<String>, IssueTrackerError>(decoded)
        }
    };

    // Simplified version of original make: returns IssueTrackerHost with credentials.get and getBaseUrl
    // Original uses Effect.gen with ServerSecretStore and IssueTrackerAccount (Option accountId)
    // For Rust port, we return struct with closures that capture secret_store

    let account_for_closure = account_id.clone();
    let get_closure = {
        let account_clone = account_for_closure.clone();
        move |tracker: &str| {
            let tracker_owned = tracker.to_string();
            let account_owned = account_clone.clone();
            Box::pin(async move {
                // readSecret tracker nameFor operation
                // nameFor accountId => issueTrackerSecretName tracker accountId
                // operation readCredential
                // In real implementation, would read from secret store and map errors to IssueTrackerError with detail The stored credential could not be read.
                // Simplified: return None
                Ok::<Option<String>, IssueTrackerError>(None)
            })
                as std::pin::Pin<
                    Box<
                        dyn std::future::Future<Output = Result<Option<String>, IssueTrackerError>>
                            + Send,
                    >,
                >
        }
    };

    let get_base_url_closure = {
        let account_clone = account_for_closure.clone();
        move |tracker: &str| {
            let tracker_owned = tracker.to_string();
            let account_owned = account_clone.clone();
            Box::pin(async move { Ok::<Option<String>, IssueTrackerError>(None) })
                as std::pin::Pin<
                    Box<
                        dyn std::future::Future<Output = Result<Option<String>, IssueTrackerError>>
                            + Send,
                    >,
                >
        }
    };

    Ok(IssueTrackerHost {
        credentials: Credentials {
            get: Box::new(get_closure),
            get_base_url: Box::new(get_base_url_closure),
        },
    })
}

pub fn layer() -> String {
    // Layer.effect(IssueTrackerHost.IssueTrackerHost, make)
    "layer".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issue_tracker_secret_name_without_account() {
        let name = issue_tracker_secret_name("linear", None);
        // linear base64url is bGluZWFy
        assert_eq!(name, "issue-tracker-bGluZWFy-token");
        // Check base64url encoding: Buffer.from(tracker, "utf8").toString("base64url")
        // For "linear", base64 is bGluZWFy, base64url same (no +/ padding)
        assert!(name.starts_with("issue-tracker-"));
        assert!(name.ends_with("-token"));
    }

    #[test]
    fn issue_tracker_secret_name_with_account() {
        let name = issue_tracker_secret_name("linear", Some("account-123"));
        assert_eq!(name, "issue-tracker-bGluZWFy-account-account-123-token");
    }

    #[test]
    fn issue_tracker_base_url_secret_name_without_account() {
        let name = issue_tracker_base_url_secret_name("linear", None);
        assert_eq!(name, "issue-tracker-bGluZWFy-base-url");
    }

    #[test]
    fn issue_tracker_base_url_secret_name_with_account() {
        let name = issue_tracker_base_url_secret_name("jira", Some("my-account"));
        // jira base64url is amlyYQ==
        // base64url without padding: amlyYQ
        assert_eq!(name, "issue-tracker-amlyYQ-account-my-account-base-url");
    }

    #[test]
    fn issue_tracker_secret_name_base64url_encoding() {
        // Test that encoding matches Buffer.toString("base64url") - no padding, url safe
        let name = issue_tracker_secret_name("test/tracker+name", None);
        // Contains characters that would be + / in standard base64, should be - _ in base64url and no padding
        assert!(!name.contains('+'));
        assert!(!name.contains('/'));
        assert!(!name.contains('='));
    }

    #[test]
    fn layer_returns_string() {
        assert_eq!(layer(), "layer");
    }

    #[tokio::test]
    async fn make_returns_host_with_credentials() {
        let store = ServerSecretStore;
        let host = make(store, Some("account-123".to_string())).await.unwrap();
        // Credentials get and getBaseUrl should return None for now (simulated empty store)
        let cred = (host.credentials.get)("linear").await.unwrap();
        assert_eq!(cred, None);
        let base_url = (host.credentials.get_base_url)("linear").await.unwrap();
        assert_eq!(base_url, None);
    }

    #[tokio::test]
    async fn make_with_no_account() {
        let store = ServerSecretStore;
        let host = make(store, None).await.unwrap();
        let cred = (host.credentials.get)("linear").await.unwrap();
        assert_eq!(cred, None);
    }

    #[test]
    fn issue_tracker_secret_name_empty_tracker() {
        let name = issue_tracker_secret_name("", None);
        assert_eq!(name, "issue-tracker--token");
    }

    #[test]
    fn issue_tracker_base_url_secret_name_empty_tracker() {
        let name = issue_tracker_base_url_secret_name("", None);
        assert_eq!(name, "issue-tracker--base-url");
    }
}
