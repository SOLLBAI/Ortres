#![allow(dead_code, clippy::type_complexity, clippy::result_large_err)]
//! Port of `apps/server/src/issue/IssueTrackerHostLive.ts`.
//!
//! Standalone tracker credentials come from `ServerSecretStore`. That service
//! (#1134) is not ported yet, so its `get` operation is a small explicit trait
//! implemented by callers, matching how other ports pass unported services in.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use crate::forge::source_control_core::server_issue_tracker_host::{
    IssueTrackerAccountId, IssueTrackerError, IssueTrackerHost, IssueTrackerHostCredentials,
    IssueTrackerKind, current_issue_tracker_account,
};

/// The `get` operation of `ServerSecretStore` needed here. `Ok(None)` is a
/// missing secret; `Err` is a read failure.
pub trait ServerSecretStore: Send + Sync {
    fn get(
        &self,
        name: &str,
    ) -> Pin<Box<dyn Future<Output = Result<Option<Vec<u8>>, String>> + Send + 'static>>;
}

fn base64url(input: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut output = String::with_capacity((input.len() * 4).div_ceil(3));
    for chunk in input.chunks(3) {
        let first = chunk[0] as u32;
        let second = chunk.get(1).copied().unwrap_or(0) as u32;
        let third = chunk.get(2).copied().unwrap_or(0) as u32;
        let bits = (first << 16) | (second << 8) | third;
        output.push(ALPHABET[((bits >> 18) & 0x3f) as usize] as char);
        output.push(ALPHABET[((bits >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            output.push(ALPHABET[((bits >> 6) & 0x3f) as usize] as char);
        }
        if chunk.len() > 2 {
            output.push(ALPHABET[(bits & 0x3f) as usize] as char);
        }
    }
    output
}

/// `issueTrackerSecretName`.
pub fn issue_tracker_secret_name(
    tracker: &IssueTrackerKind,
    account_id: Option<&IssueTrackerAccountId>,
) -> String {
    let kind = base64url(tracker.as_str().as_bytes());
    match account_id {
        None => format!("issue-tracker-{kind}-token"),
        Some(account_id) => format!("issue-tracker-{kind}-account-{}-token", account_id.as_str()),
    }
}

/// `issueTrackerBaseUrlSecretName`.
pub fn issue_tracker_base_url_secret_name(
    tracker: &IssueTrackerKind,
    account_id: Option<&IssueTrackerAccountId>,
) -> String {
    let kind = base64url(tracker.as_str().as_bytes());
    match account_id {
        None => format!("issue-tracker-{kind}-base-url"),
        Some(account_id) => format!(
            "issue-tracker-{kind}-account-{}-base-url",
            account_id.as_str()
        ),
    }
}

/// `decoder`: `TextDecoder().decode(bytes)` (UTF-8 with replacement and BOM removal).
pub fn decoder(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    text.strip_prefix('\u{feff}').unwrap_or(&text).to_string()
}

fn credential_reader(
    secrets: Arc<dyn ServerSecretStore>,
    name_for: Arc<
        dyn Fn(&IssueTrackerKind, Option<&IssueTrackerAccountId>) -> String + Send + Sync,
    >,
    operation: &'static str,
) -> impl Fn(
    &IssueTrackerKind,
) -> Pin<Box<dyn Future<Output = Result<Option<String>, IssueTrackerError>> + Send>>
+ Send
+ Sync
+ 'static {
    move |tracker: &IssueTrackerKind| {
        let tracker = tracker.clone();
        let account_id = current_issue_tracker_account();
        let name = name_for(&tracker, account_id.as_ref());
        let secrets = Arc::clone(&secrets);
        Box::pin(async move {
            match secrets.get(&name).await {
                Ok(Some(bytes)) => Ok(Some(decoder(&bytes))),
                Ok(None) => Ok(None),
                Err(cause) => Err(IssueTrackerError {
                    tracker,
                    operation: operation.to_string(),
                    reason: "failed".to_string(),
                    detail: "The stored credential could not be read.".to_string(),
                    retry_at: None,
                    cause: Some(cause),
                }),
            }
        })
    }
}

/// `make`.
pub fn make(secrets: Arc<dyn ServerSecretStore>) -> IssueTrackerHost {
    let token_reader = credential_reader(
        Arc::clone(&secrets),
        Arc::new(issue_tracker_secret_name),
        "readCredential",
    );
    let base_url_reader = credential_reader(
        secrets,
        Arc::new(issue_tracker_base_url_secret_name),
        "readBaseUrl",
    );
    IssueTrackerHost {
        credentials: IssueTrackerHostCredentials::new(token_reader).with_base_url(base_url_reader),
    }
}

/// `layer`.
pub fn layer(secrets: Arc<dyn ServerSecretStore>) -> IssueTrackerHost {
    make(secrets)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use pretty_assertions::assert_eq;

    use super::*;
    use crate::forge::source_control_core::server_issue_tracker_host::with_issue_tracker_account;

    struct RecordingStore {
        values: HashMap<String, Result<Option<Vec<u8>>, String>>,
        requested: Arc<Mutex<Vec<String>>>,
    }

    impl ServerSecretStore for RecordingStore {
        fn get(
            &self,
            name: &str,
        ) -> Pin<Box<dyn Future<Output = Result<Option<Vec<u8>>, String>> + Send + 'static>>
        {
            let name = name.to_string();
            let value = self.values.get(&name).cloned();
            let requested = Arc::clone(&self.requested);
            Box::pin(async move {
                requested.lock().unwrap().push(name);
                value.unwrap_or(Ok(None))
            })
        }
    }

    fn recording_store(
        values: Vec<(&str, Result<Option<Vec<u8>>, String>)>,
    ) -> (Arc<RecordingStore>, Arc<Mutex<Vec<String>>>) {
        let requested = Arc::new(Mutex::new(Vec::new()));
        let store = Arc::new(RecordingStore {
            values: values
                .into_iter()
                .map(|(name, value)| (name.to_string(), value))
                .collect(),
            requested: Arc::clone(&requested),
        });
        (store, requested)
    }

    #[test]
    fn builds_stable_first_account_and_account_scoped_secret_names() {
        let linear = IssueTrackerKind::new("linear").unwrap();
        let github = IssueTrackerKind::new("github").unwrap();
        let account = IssueTrackerAccountId::new("work-1").unwrap();
        assert_eq!(
            issue_tracker_secret_name(&linear, None),
            "issue-tracker-bGluZWFy-token"
        );
        assert_eq!(
            issue_tracker_secret_name(&linear, Some(&account)),
            "issue-tracker-bGluZWFy-account-work-1-token"
        );
        assert_eq!(
            issue_tracker_base_url_secret_name(&linear, None),
            "issue-tracker-bGluZWFy-base-url"
        );
        assert_eq!(
            issue_tracker_base_url_secret_name(&linear, Some(&account)),
            "issue-tracker-bGluZWFy-account-work-1-base-url"
        );
        assert_eq!(
            issue_tracker_secret_name(&github, None),
            "issue-tracker-Z2l0aHVi-token"
        );
        assert_eq!(base64url(b"a"), "YQ");
        assert_eq!(base64url(b"ab"), "YWI");
        assert_eq!(base64url(b"abc"), "YWJj");
    }

    #[test]
    fn decodes_utf8_with_replacement_and_strips_bom() {
        assert_eq!(decoder(b"hello"), "hello");
        assert_eq!(decoder(b"\xef\xbb\xbfhello"), "hello");
        assert_eq!(decoder(&[0xff, b'a']), "\u{fffd}a");
        assert_eq!(decoder(b""), "");
    }

    #[tokio::test]
    async fn reads_token_and_base_url_for_the_current_account() {
        let linear = IssueTrackerKind::new("linear").unwrap();
        let account = IssueTrackerAccountId::new("work-1").unwrap();
        let (store, requested) = recording_store(vec![
            (
                "issue-tracker-bGluZWFy-token",
                Ok(Some(b"first-token".to_vec())),
            ),
            (
                "issue-tracker-bGluZWFy-base-url",
                Ok(Some(b"https://linear.app".to_vec())),
            ),
            (
                "issue-tracker-bGluZWFy-account-work-1-token",
                Ok(Some(b"work-token".to_vec())),
            ),
            (
                "issue-tracker-bGluZWFy-account-work-1-base-url",
                Ok(Some(b"https://work.linear.app".to_vec())),
            ),
            ("issue-tracker-bGluZWFy-missing", Ok(Some(Vec::new()))),
        ]);
        let host = make(store);
        assert_eq!(
            host.credentials.get(&linear).await.unwrap(),
            Some("first-token".to_string())
        );
        assert_eq!(
            host.credentials.get_base_url(&linear).await.unwrap(),
            Some("https://linear.app".to_string())
        );
        let account_token = with_issue_tracker_account(Some(account), || {
            futures::executor::block_on(host.credentials.get(&linear))
        });
        assert_eq!(account_token.unwrap(), Some("work-token".to_string()));
        let account_base =
            with_issue_tracker_account(Some(IssueTrackerAccountId::new("work-1").unwrap()), || {
                futures::executor::block_on(host.credentials.get_base_url(&linear))
            });
        assert_eq!(
            account_base.unwrap(),
            Some("https://work.linear.app".to_string())
        );
        assert_eq!(
            *requested.lock().unwrap(),
            vec![
                "issue-tracker-bGluZWFy-token".to_string(),
                "issue-tracker-bGluZWFy-base-url".to_string(),
                "issue-tracker-bGluZWFy-account-work-1-token".to_string(),
                "issue-tracker-bGluZWFy-account-work-1-base-url".to_string(),
            ]
        );
    }

    #[tokio::test]
    async fn returns_none_when_a_secret_is_missing() {
        let linear = IssueTrackerKind::new("linear").unwrap();
        let (store, _) = recording_store(vec![]);
        let host = layer(store);
        assert_eq!(host.credentials.get(&linear).await.unwrap(), None);
        assert_eq!(host.credentials.get_base_url(&linear).await.unwrap(), None);
    }

    #[tokio::test]
    async fn maps_store_failures_to_the_stored_credential_error() {
        let linear = IssueTrackerKind::new("linear").unwrap();
        let (store, _) = recording_store(vec![(
            "issue-tracker-bGluZWFy-token",
            Err("disk unavailable".to_string()),
        )]);
        let host = make(store);
        let error = host.credentials.get(&linear).await.unwrap_err();
        assert_eq!(error.tracker.as_str(), "linear");
        assert_eq!(error.operation, "readCredential");
        assert_eq!(error.reason, "failed");
        assert_eq!(error.detail, "The stored credential could not be read.");
        assert_eq!(error.cause.as_deref(), Some("disk unavailable"));
        assert_eq!(
            error.message(),
            "linear failed in readCredential: The stored credential could not be read."
        );

        let (store, _) = recording_store(vec![(
            "issue-tracker-bGluZWFy-base-url",
            Err("base url unreadable".to_string()),
        )]);
        let host = make(store);
        let error = host.credentials.get_base_url(&linear).await.unwrap_err();
        assert_eq!(error.operation, "readBaseUrl");
        assert_eq!(
            error.message(),
            "linear failed in readBaseUrl: The stored credential could not be read."
        );
        assert_eq!(error.cause.as_deref(), Some("base url unreadable"));
    }
}
