//! Port of `packages/issue-tracker-vikunja/src/server/driver.ts`.
#![allow(dead_code)]

use std::sync::Arc;

use crate::forge::issue_tracker_vikunja::server_vikunja_api::{
    VikunjaApiConfig, VikunjaApiLive, VikunjaHttp,
};
use crate::forge::issue_tracker_vikunja::server_vikunja_issue_tracker::{
    self, VikunjaIssueTracker,
};
use crate::forge::source_control_core::server_issue_tracker_host::IssueTrackerHost;

/// The Vikunja tracker over its REST API v1 client. Needs the platform HTTP client, and the
/// server's `IssueTrackerHost` for the server URL and API token saved in Settings.
pub fn make(
    host: IssueTrackerHost,
    config: VikunjaApiConfig,
    http: VikunjaHttp,
) -> VikunjaIssueTracker {
    server_vikunja_issue_tracker::make(Arc::new(VikunjaApiLive::new(host, config, http)))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use pretty_assertions::assert_eq;

    use super::*;
    use crate::forge::issue_tracker_vikunja::server_vikunja_api::VikunjaHttpResponse;
    use crate::forge::source_control_core::server_issue_tracker_host::IssueTrackerHostCredentials;

    #[tokio::test]
    async fn the_tracker_reads_the_saved_credentials_through_its_api() {
        let host = IssueTrackerHost {
            credentials: IssueTrackerHostCredentials::new(|_| async {
                Ok(Some("tk_saved".to_string()))
            })
            .with_base_url(|_| async { Ok(Some("https://vikunja.example.com/".to_string())) }),
        };
        let urls: Arc<Mutex<Vec<String>>> = Arc::default();
        let seen = Arc::clone(&urls);
        let http: VikunjaHttp = Arc::new(move |request| {
            seen.lock().unwrap().push(request.url);
            Box::pin(async {
                Ok(VikunjaHttpResponse {
                    status: 200,
                    headers: HashMap::new(),
                    text: Ok(r#"{"id":1,"username":"alice"}"#.to_string()),
                })
            })
        });
        let tracker = make(host, VikunjaApiConfig::default(), http);
        assert_eq!(tracker.get_viewer().await.unwrap(), "alice");
        assert_eq!(tracker.resolve_host().await.unwrap(), "vikunja.example.com");
        assert_eq!(
            *urls.lock().unwrap(),
            ["https://vikunja.example.com/api/v1/user"]
        );
    }
}
