#![allow(dead_code)]

//! Port of `apps/server/src/issue/IssueTrackerHostLive.ts`.
//!
//! The server's `IssueTrackerHost`: standalone tracker credentials out of the secret store, one
//! per tracker account. The first account's name is stable across releases so a saved key
//! survives upgrades.

use std::sync::Arc;

use crate::auth_server_secret_store::ServerSecretStore;
use crate::auth_utils::base64_url_encode;
use crate::cloud::environment_keys::bytes_to_string;
use crate::forge::source_control_core::server_issue_tracker_host::{
    IssueTrackerHost, IssueTrackerHostCredentials, current_issue_tracker_account,
};
use crate::server_issue_tracker::{IssueTrackerError, IssueTrackerErrorReason, IssueTrackerKind};

pub fn issue_tracker_secret_name(tracker: &str, account_id: Option<&str>) -> String {
    let kind = base64_url_encode(tracker.as_bytes());
    match account_id {
        None => format!("issue-tracker-{kind}-token"),
        Some(account_id) => format!("issue-tracker-{kind}-account-{account_id}-token"),
    }
}

pub fn issue_tracker_base_url_secret_name(tracker: &str, account_id: Option<&str>) -> String {
    let kind = base64_url_encode(tracker.as_bytes());
    match account_id {
        None => format!("issue-tracker-{kind}-base-url"),
        Some(account_id) => format!("issue-tracker-{kind}-account-{account_id}-base-url"),
    }
}

/// Reads the secret of the account the current call is made as.
fn read_secret(
    secrets: &ServerSecretStore,
    tracker: &IssueTrackerKind,
    name_for: fn(&str, Option<&str>) -> String,
    operation: &str,
) -> Result<Option<String>, IssueTrackerError> {
    let account_id = current_issue_tracker_account();
    let name = name_for(
        tracker.as_str(),
        account_id.as_ref().map(|account_id| account_id.as_str()),
    );
    secrets
        .get(&name)
        .map(|bytes| bytes.map(|bytes| bytes_to_string(&bytes)))
        .map_err(|cause| IssueTrackerError {
            tracker: tracker.clone(),
            operation: operation.to_owned(),
            reason: IssueTrackerErrorReason::Failed,
            detail: "The stored credential could not be read.".to_owned(),
            retry_at: None,
            cause: Some(cause.message()),
        })
}

/// `layer`: the host over the server's secret store.
pub fn layer(secrets: Arc<ServerSecretStore>) -> IssueTrackerHost {
    let base_urls = Arc::clone(&secrets);
    IssueTrackerHost {
        credentials: IssueTrackerHostCredentials::new(move |tracker| {
            std::future::ready(read_secret(
                &secrets,
                tracker,
                issue_tracker_secret_name,
                "readCredential",
            ))
        })
        .with_base_url(move |tracker| {
            std::future::ready(read_secret(
                &base_urls,
                tracker,
                issue_tracker_base_url_secret_name,
                "readBaseUrl",
            ))
        }),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use futures::FutureExt as _;
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::forge::source_control_core::server_issue_tracker_host::{
        IssueTrackerAccountId, with_issue_tracker_account,
    };

    fn host() -> (tempfile::TempDir, Arc<ServerSecretStore>, IssueTrackerHost) {
        let root = tempfile::tempdir().unwrap();
        let store = Arc::new(ServerSecretStore::open(root.path().join("secrets")).unwrap());
        let host = layer(Arc::clone(&store));
        (root, store, host)
    }

    fn linear() -> IssueTrackerKind {
        IssueTrackerKind::new("linear").unwrap()
    }

    #[test]
    fn names_the_secrets_of_the_first_and_of_added_accounts() {
        assert_eq!(
            issue_tracker_secret_name("linear", None),
            "issue-tracker-bGluZWFy-token"
        );
        assert_eq!(
            issue_tracker_secret_name("linear", Some("work")),
            "issue-tracker-bGluZWFy-account-work-token"
        );
        assert_eq!(
            issue_tracker_base_url_secret_name("jira", None),
            "issue-tracker-amlyYQ-base-url"
        );
        assert_eq!(
            issue_tracker_base_url_secret_name("jira", Some("work")),
            "issue-tracker-amlyYQ-account-work-base-url"
        );
    }

    #[tokio::test]
    async fn reads_what_is_saved_and_reads_it_fresh_on_each_call() {
        let (_root, store, host) = host();
        assert_eq!(host.credentials.get(&linear()).await.unwrap(), None);
        assert_eq!(
            host.credentials.get_base_url(&linear()).await.unwrap(),
            None
        );

        store
            .set("issue-tracker-bGluZWFy-token", b"first-key")
            .unwrap();
        store
            .set("issue-tracker-bGluZWFy-base-url", b"https://tracker.test")
            .unwrap();
        assert_eq!(
            host.credentials.get(&linear()).await.unwrap().as_deref(),
            Some("first-key")
        );
        assert_eq!(
            host.credentials
                .get_base_url(&linear())
                .await
                .unwrap()
                .as_deref(),
            Some("https://tracker.test")
        );

        store
            .set("issue-tracker-bGluZWFy-token", b"second-key")
            .unwrap();
        assert_eq!(
            host.credentials.get(&linear()).await.unwrap().as_deref(),
            Some("second-key")
        );
        let other = IssueTrackerKind::new("vikunja").unwrap();
        assert_eq!(host.credentials.get(&other).await.unwrap(), None);
    }

    #[test]
    fn reads_the_secret_of_the_account_the_call_is_made_as() {
        let (_root, store, host) = host();
        store
            .set("issue-tracker-bGluZWFy-token", b"first-account")
            .unwrap();
        store
            .set("issue-tracker-bGluZWFy-account-work-token", b"work-account")
            .unwrap();
        store
            .set(
                "issue-tracker-bGluZWFy-account-work-base-url",
                b"https://work.test",
            )
            .unwrap();
        let read = |account: Option<&str>| {
            let account = account.map(|id| IssueTrackerAccountId::new(id).unwrap());
            with_issue_tracker_account(account, || {
                (
                    host.credentials
                        .get(&linear())
                        .now_or_never()
                        .unwrap()
                        .unwrap(),
                    host.credentials
                        .get_base_url(&linear())
                        .now_or_never()
                        .unwrap()
                        .unwrap(),
                )
            })
        };
        assert_eq!(read(None), (Some("first-account".to_owned()), None));
        assert_eq!(
            read(Some("work")),
            (
                Some("work-account".to_owned()),
                Some("https://work.test".to_owned())
            )
        );
        assert_eq!(read(Some("home")), (None, None));
    }

    #[tokio::test]
    async fn an_unreadable_secret_is_an_error_not_a_missing_credential() {
        let (_root, store, host) = host();
        for name in [
            "issue-tracker-bGluZWFy-token.bin",
            "issue-tracker-bGluZWFy-base-url.bin",
        ] {
            std::fs::create_dir(store.directory().join(name)).unwrap();
        }
        let credential = host.credentials.get(&linear()).await.unwrap_err();
        let base_url = host.credentials.get_base_url(&linear()).await.unwrap_err();
        for (error, operation) in [(credential, "readCredential"), (base_url, "readBaseUrl")] {
            assert_eq!(error.tracker, linear());
            assert_eq!(error.operation, operation);
            assert_eq!(error.reason, IssueTrackerErrorReason::Failed);
            assert_eq!(error.detail, "The stored credential could not be read.");
        }
    }
}
