#![allow(dead_code)]

//! Port of `packages/issue-tracker-linear/src/server/driver.ts`.

use std::sync::Arc;

use crate::forge::issue_tracker_linear::server_linear_api::{
    LinearApiConfig, LinearApiLive, LinearHttp,
};
use crate::forge::issue_tracker_linear::server_linear_issue_tracker::involvement_filter::{
    self, LinearIssueTracker,
};
use crate::forge::source_control_core::server_issue_tracker_host::IssueTrackerHost;
use crate::server_issue_tracker::IssueTrackerError;

/// The Linear tracker over its own API client. Needs the platform HttpClient, and the server's
/// `IssueTrackerHost` for the API key saved in Settings.
pub fn make(
    host: IssueTrackerHost,
    http: LinearHttp,
) -> Result<LinearIssueTracker, IssueTrackerError> {
    let linear = LinearApiLive::new(LinearApiConfig::from_env(), host, http);
    involvement_filter::make(Arc::new(linear))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;
    use crate::forge::issue_tracker_linear::server_linear_api::{KIND, LinearHttpResponse};
    use crate::forge::source_control_core::server_issue_tracker_host::IssueTrackerHostCredentials;
    use crate::server_issue_tracker::{IssueTrackerApi, IssueTrackerErrorReason};

    /// The tracker, the URL and key of every request, and the trackers a key was read for.
    #[allow(clippy::type_complexity)]
    fn tracker(
        saved: Option<&'static str>,
    ) -> (
        LinearIssueTracker,
        Arc<Mutex<Vec<(String, String)>>>,
        Arc<Mutex<Vec<String>>>,
    ) {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let sent = Arc::clone(&requests);
        let http: LinearHttp = Arc::new(move |request| {
            sent.lock()
                .unwrap()
                .push((request.url, request.authorization));
            let user = json!({
                "id": "u1",
                "name": "Julius",
                "displayName": "julius",
                "email": "julius@example.com",
                "avatarUrl": null,
            });
            let body = json!({
                "data": {
                    "viewer": user,
                    "organization": { "urlKey": "acme" },
                    "teams": { "nodes": [] },
                },
            });
            Box::pin(async move {
                Ok(LinearHttpResponse {
                    status: 200,
                    headers: HashMap::from([(
                        "content-type".to_string(),
                        "application/json".to_string(),
                    )]),
                    body: body.to_string(),
                })
            })
        });
        let reads = Arc::new(Mutex::new(Vec::new()));
        let read = Arc::clone(&reads);
        let host = IssueTrackerHost {
            credentials: IssueTrackerHostCredentials::new(move |tracker| {
                read.lock().unwrap().push(tracker.0.clone());
                async move { Ok(saved.map(str::to_string)) }
            }),
        };
        (make(host, http).unwrap(), requests, reads)
    }

    #[tokio::test]
    async fn the_tracker_calls_linear_with_the_saved_key() {
        let (tracker, requests, reads) = tracker(Some("key"));
        assert_eq!(tracker.kind().0, KIND);
        assert!(requests.lock().unwrap().is_empty());
        assert!(tracker.get_viewer("/w", "linear.app").await.is_ok());
        let url = LinearApiConfig::from_env().api_url;
        assert_eq!(*requests.lock().unwrap(), [(url, "key".to_string())]);
        assert_eq!(*reads.lock().unwrap(), [KIND]);
    }

    #[tokio::test]
    async fn without_a_saved_key_nothing_is_sent() {
        let (tracker, requests, _) = tracker(None);
        let error = tracker.get_viewer("/w", "linear.app").await.unwrap_err();
        assert_eq!(error.reason, IssueTrackerErrorReason::Unauthenticated);
        assert!(requests.lock().unwrap().is_empty());
    }
}
