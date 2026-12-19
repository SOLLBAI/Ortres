#![allow(dead_code)]
//! The issue-tracker port every tracker implements, ported from
//! `packages/source-control-core/src/server/IssueTracker.ts`.

use serde_json::Value;

/// `IssueTrackerError`.
#[derive(Debug, Clone, PartialEq)]
pub struct IssueTrackerError {
    pub tracker: String,
    pub operation: String,
    /// `"missing-tool"`, `"unauthenticated"`, `"rate-limited"`, `"not-found"` or `"failed"`.
    pub reason: String,
    pub detail: String,
    pub retry_at: Option<f64>,
    pub cause: Option<String>,
}

impl IssueTrackerError {
    pub fn message(&self) -> String {
        format!(
            "{} failed in {}: {}",
            self.tracker, self.operation, self.detail
        )
    }
}

impl std::fmt::Display for IssueTrackerError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for IssueTrackerError {}

/// `IssueScopeTarget`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueScopeTarget {
    pub cwd: String,
    pub host: String,
    pub scope: String,
}

/// `IssueTarget`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueTarget {
    pub cwd: String,
    pub host: String,
    pub scope: String,
    pub key: String,
}

/// `TrackerIssueSummary` (`Omit<IssueSummary, "tracker" | "host" | "scope">`).
/// The contract domain type is not generated in `ortres-types`, so it is kept as JSON.
pub type TrackerIssueSummary = Value;

/// `TrackerIssueDetail` (`TrackerIssueSummary` plus conversation and viewer fields).
pub type TrackerIssueDetail = Value;

/// `TrackerIssueLink`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackerIssueLink {
    pub title: String,
    pub url: String,
    pub display_key: String,
}

/// `TrackerIssuePage`.
#[derive(Debug, Clone, PartialEq)]
pub struct TrackerIssuePage {
    pub items: Vec<TrackerIssueSummary>,
    pub next_cursor: Option<String>,
}

/// `IssueInvolvementFilter`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueInvolvementFilter {
    pub involvement: String,
    pub viewer: Option<String>,
}

/// `StandaloneIssueTrackerDescriptor` is a contract type not generated in `ortres-types`.
pub type StandaloneIssueTrackerDescriptor = Value;

/// `IssueTrackerApi`. Optional TS methods return `None` by default; Effect becomes async.
#[allow(async_fn_in_trait)]
pub trait IssueTrackerApi: Send + Sync {
    fn kind(&self) -> String;
    fn capabilities(&self) -> Value;
    /// Present only on standalone trackers (TS `"standalone" in api`).
    fn standalone(&self) -> Option<StandaloneIssueTrackerDescriptor> {
        None
    }
    async fn get_viewer(&self, cwd: &str, host: &str) -> Result<String, IssueTrackerError>;
    async fn list_issues(&self, input: &Value) -> Result<TrackerIssuePage, IssueTrackerError>;
    async fn get_issue(&self, input: &IssueTarget)
    -> Result<TrackerIssueDetail, IssueTrackerError>;
    async fn get_issue_link(
        &self,
        input: &IssueTarget,
    ) -> Option<Result<TrackerIssueLink, IssueTrackerError>> {
        let _ = input;
        None
    }
    async fn get_comments(
        &self,
        input: &IssueTarget,
        cursor: &str,
    ) -> Result<Value, IssueTrackerError>;
    async fn create(&self, input: &Value) -> Option<Result<Value, IssueTrackerError>> {
        let _ = input;
        None
    }
    async fn comment(&self, input: &Value) -> Option<Result<(), IssueTrackerError>> {
        let _ = input;
        None
    }
    async fn update(&self, input: &Value) -> Option<Result<(), IssueTrackerError>> {
        let _ = input;
        None
    }
    async fn set_state(&self, input: &Value) -> Option<Result<(), IssueTrackerError>> {
        let _ = input;
        None
    }
    async fn set_reaction(&self, input: &Value) -> Option<Result<(), IssueTrackerError>> {
        let _ = input;
        None
    }
    async fn list_templates(
        &self,
        input: &IssueScopeTarget,
    ) -> Option<Result<Value, IssueTrackerError>> {
        let _ = input;
        None
    }
    async fn list_candidates(
        &self,
        input: &IssueScopeTarget,
    ) -> Option<Result<Value, IssueTrackerError>> {
        let _ = input;
        None
    }
}

/// `StandaloneIssueTrackerApi`.
#[allow(async_fn_in_trait)]
pub trait StandaloneIssueTrackerApi: IssueTrackerApi {
    async fn parse_issue_url(&self, url: &str, base_url: Option<&str>) -> Option<Value>;
    async fn resolve_host(&self) -> Option<Result<String, IssueTrackerError>> {
        None
    }
    async fn resolve_base_url(&self) -> Option<Result<Option<String>, IssueTrackerError>> {
        None
    }
    async fn probe_credential(
        &self,
        token: &str,
        base_url: Option<&str>,
    ) -> Result<Value, IssueTrackerError>;
}

/// `isStandaloneIssueTracker`: the TS guard checks for the readonly `standalone` property.
pub fn is_standalone_issue_tracker<A: IssueTrackerApi + ?Sized>(api: &A) -> bool {
    api.standalone().is_some()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn error_message_uses_tracker_operation_and_detail() {
        let error = IssueTrackerError {
            tracker: "github.com".to_owned(),
            operation: "getIssue".to_owned(),
            reason: "failed".to_owned(),
            detail: "missing-tool".to_owned(),
            retry_at: Some(1.0),
            cause: None,
        };
        assert_eq!(
            error.message(),
            "github.com failed in getIssue: missing-tool"
        );
        assert_eq!(error.to_string(), error.message());
    }

    struct PlainTracker;

    impl IssueTrackerApi for PlainTracker {
        fn kind(&self) -> String {
            "issue-tracker".to_owned()
        }
        fn capabilities(&self) -> Value {
            Value::Null
        }
        async fn get_viewer(&self, _cwd: &str, _host: &str) -> Result<String, IssueTrackerError> {
            Err(IssueTrackerError {
                tracker: "issue-tracker".to_owned(),
                operation: "getViewer".to_owned(),
                reason: "missing-tool".to_owned(),
                detail: "missing-tool".to_owned(),
                retry_at: None,
                cause: None,
            })
        }
        async fn list_issues(&self, _input: &Value) -> Result<TrackerIssuePage, IssueTrackerError> {
            Ok(TrackerIssuePage {
                items: Vec::new(),
                next_cursor: None,
            })
        }
        async fn get_issue(
            &self,
            _input: &IssueTarget,
        ) -> Result<TrackerIssueDetail, IssueTrackerError> {
            Ok(Value::Null)
        }
        async fn get_comments(
            &self,
            _input: &IssueTarget,
            _cursor: &str,
        ) -> Result<Value, IssueTrackerError> {
            Ok(Value::Null)
        }
    }

    struct StandaloneTracker;

    impl IssueTrackerApi for StandaloneTracker {
        fn kind(&self) -> String {
            "issue-tracker".to_owned()
        }
        fn capabilities(&self) -> Value {
            Value::Null
        }
        fn standalone(&self) -> Option<StandaloneIssueTrackerDescriptor> {
            Some(Value::Null)
        }
        async fn get_viewer(&self, _cwd: &str, _host: &str) -> Result<String, IssueTrackerError> {
            Ok("viewer".to_owned())
        }
        async fn list_issues(&self, _input: &Value) -> Result<TrackerIssuePage, IssueTrackerError> {
            Ok(TrackerIssuePage {
                items: Vec::new(),
                next_cursor: None,
            })
        }
        async fn get_issue(
            &self,
            _input: &IssueTarget,
        ) -> Result<TrackerIssueDetail, IssueTrackerError> {
            Ok(Value::Null)
        }
        async fn get_comments(
            &self,
            _input: &IssueTarget,
            _cursor: &str,
        ) -> Result<Value, IssueTrackerError> {
            Ok(Value::Null)
        }
    }

    impl StandaloneIssueTrackerApi for StandaloneTracker {
        async fn parse_issue_url(&self, _url: &str, _base_url: Option<&str>) -> Option<Value> {
            None
        }
        async fn probe_credential(
            &self,
            _token: &str,
            _base_url: Option<&str>,
        ) -> Result<Value, IssueTrackerError> {
            Ok(Value::Null)
        }
    }

    #[test]
    fn standalone_detection_follows_the_standalone_property() {
        assert!(!is_standalone_issue_tracker(&PlainTracker));
        assert!(is_standalone_issue_tracker(&StandaloneTracker));
    }

    #[test]
    fn optional_api_methods_default_to_absent() {
        let tracker = PlainTracker;
        let target = IssueTarget {
            cwd: "/w".to_owned(),
            host: "github.com".to_owned(),
            scope: "o/r".to_owned(),
            key: "123".to_owned(),
        };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("runtime");
        assert!(runtime.block_on(tracker.get_issue_link(&target)).is_none());
        assert!(runtime.block_on(tracker.create(&Value::Null)).is_none());
        assert!(runtime.block_on(tracker.comment(&Value::Null)).is_none());
        assert!(
            runtime
                .block_on(tracker.list_templates(&IssueScopeTarget {
                    cwd: "/w".to_owned(),
                    host: "github.com".to_owned(),
                    scope: "o/r".to_owned(),
                }))
                .is_none()
        );
    }
}
