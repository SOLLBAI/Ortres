#![allow(dead_code)]

//! Port of `packages/source-control-github/src/server/gitHubPullRequestJson.ts` lines 93–121.
//!
//! Declarations: `ListItemFields`, `LabelFields`. Part 1
//! (`server_git_hub_pull_request_json.rs`, #2136), part 2 (`review_events.rs`,
//! #2203), and part 3 (`unset_timestamp.rs`, #2205) hold the surrounding
//! mappers; this slice carries only the two row interfaces, modelled with
//! exact JSON field names. The referenced `ActorFields`/`ReviewRequestFields`/
//! `LatestReviewFields`/`CheckFields` shapes are carried locally since their
//! own declarations sit outside this slice.

use serde::{Deserialize, Serialize};

fn deserialize_nullable<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

/// `ListItemFields` (lines 95–115).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ListItemFields {
    pub number: i64,
    pub title: String,
    pub url: String,
    #[serde(
        default,
        deserialize_with = "deserialize_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub author: Option<Option<ActorFields>>,
    #[serde(rename = "headRefName")]
    pub head_ref_name: String,
    #[serde(rename = "baseRefName")]
    pub base_ref_name: String,
    #[serde(
        default,
        deserialize_with = "deserialize_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub state: Option<Option<String>>,
    #[serde(
        rename = "isDraft",
        default,
        deserialize_with = "deserialize_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub is_draft: Option<Option<bool>>,
    #[serde(
        default,
        deserialize_with = "deserialize_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub mergeable: Option<Option<String>>,
    #[serde(
        rename = "reviewDecision",
        default,
        deserialize_with = "deserialize_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub review_decision: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "deserialize_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub additions: Option<Option<i64>>,
    #[serde(
        default,
        deserialize_with = "deserialize_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub deletions: Option<Option<i64>>,
    #[serde(rename = "createdAt")]
    pub created_at: String,
    #[serde(rename = "updatedAt")]
    pub updated_at: String,
    #[serde(
        rename = "mergedAt",
        default,
        deserialize_with = "deserialize_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub merged_at: Option<Option<String>>,
    #[serde(
        rename = "reviewRequests",
        default,
        deserialize_with = "deserialize_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub review_requests: Option<Option<Vec<ReviewRequestFields>>>,
    #[serde(
        rename = "latestReviews",
        default,
        deserialize_with = "deserialize_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub latest_reviews: Option<Option<Vec<LatestReviewFields>>>,
    #[serde(
        default,
        deserialize_with = "deserialize_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub labels: Option<Option<Vec<LabelFields>>>,
    #[serde(
        rename = "statusCheckRollup",
        default,
        deserialize_with = "deserialize_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub status_check_rollup: Option<Option<Vec<CheckFields>>>,
}

/// `LabelFields` (lines 117–121).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LabelFields {
    pub name: String,
    #[serde(
        default,
        deserialize_with = "deserialize_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub color: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "deserialize_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub description: Option<Option<String>>,
}

/// `ActorFields` (referenced by `ListItemFields.author`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ActorFields {
    #[serde(
        rename = "__typename",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub typename: Option<String>,
    #[serde(
        default,
        deserialize_with = "deserialize_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub login: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "deserialize_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub name: Option<Option<String>>,
    #[serde(
        rename = "avatarUrl",
        default,
        deserialize_with = "deserialize_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub avatar_url: Option<Option<String>>,
}

/// `ReviewRequestFields` (referenced by `ListItemFields.reviewRequests`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ReviewRequestFields {
    #[serde(
        default,
        deserialize_with = "deserialize_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub login: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "deserialize_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub slug: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "deserialize_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub name: Option<Option<String>>,
}

/// `LatestReviewFields` (referenced by `ListItemFields.latestReviews`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct LatestReviewFields {
    #[serde(
        default,
        deserialize_with = "deserialize_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub state: Option<Option<String>>,
    #[serde(
        rename = "isMinimized",
        default,
        deserialize_with = "deserialize_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub is_minimized: Option<Option<bool>>,
}

/// `CheckFields` (referenced by `ListItemFields.statusCheckRollup`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CheckFields {
    #[serde(
        default,
        deserialize_with = "deserialize_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub name: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "deserialize_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub context: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "deserialize_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub status: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "deserialize_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub conclusion: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "deserialize_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub state: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "deserialize_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub description: Option<Option<String>>,
    #[serde(
        rename = "detailsUrl",
        default,
        deserialize_with = "deserialize_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub details_url: Option<Option<String>>,
    #[serde(
        rename = "targetUrl",
        default,
        deserialize_with = "deserialize_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub target_url: Option<Option<String>>,
    #[serde(
        rename = "workflowName",
        default,
        deserialize_with = "deserialize_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub workflow_name: Option<Option<String>>,
    #[serde(
        rename = "workflowRun",
        default,
        deserialize_with = "deserialize_nullable"
    )]
    pub workflow_run: Option<Option<WorkflowRunFields>>,
    #[serde(
        rename = "startedAt",
        default,
        deserialize_with = "deserialize_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub started_at: Option<Option<String>>,
    #[serde(
        rename = "completedAt",
        default,
        deserialize_with = "deserialize_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub completed_at: Option<Option<String>>,
    #[serde(
        rename = "isRequired",
        default,
        deserialize_with = "deserialize_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub is_required: Option<Option<bool>>,
}

/// `WorkflowRunFields` (referenced by `CheckFields.workflowRun`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowRunFields {
    pub event: String,
    #[serde(rename = "runNumber")]
    pub run_number: i64,
    pub workflow: WorkflowRef,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowRef {
    pub id: String,
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn minimal() -> ListItemFields {
        ListItemFields {
            number: 42,
            title: "Ship it".to_string(),
            url: "https://github.com/acme/web/pull/42".to_string(),
            author: None,
            head_ref_name: "feat/x".to_string(),
            base_ref_name: "main".to_string(),
            state: None,
            is_draft: None,
            mergeable: None,
            review_decision: None,
            additions: None,
            deletions: None,
            created_at: "2026-01-01T00:00:00Z".to_string(),
            updated_at: "2026-01-02T00:00:00Z".to_string(),
            merged_at: None,
            review_requests: None,
            latest_reviews: None,
            labels: None,
            status_check_rollup: None,
        }
    }

    // TS field-shape cases (part slices): required core fields only
    #[test]
    fn decodes_required_core_fields() {
        let item: ListItemFields = serde_json::from_str(
            r#"{"number":42,"title":"Ship it","url":"https://github.com/acme/web/pull/42","headRefName":"feat/x","baseRefName":"main","createdAt":"2026-01-01T00:00:00Z","updatedAt":"2026-01-02T00:00:00Z"}"#,
        )
        .expect("decodes");
        assert_eq!(item.number, 42);
        assert_eq!(item.head_ref_name, "feat/x");
        assert_eq!(item.base_ref_name, "main");
        assert_eq!(item.author, None);
        assert_eq!(item.labels, None);
        assert_eq!(item.status_check_rollup, None);
    }

    #[test]
    fn decodes_optional_fields_and_nulls() {
        let item: ListItemFields = serde_json::from_str(
            r##"{"number":7,"title":"T","url":"u","author":{"__typename":"Bot","login":"octocat","name":null,"avatarUrl":"https://example.test/a.png"},"headRefName":"f","baseRefName":"main","state":"OPEN","isDraft":true,"mergeable":"MERGEABLE","reviewDecision":"APPROVED","additions":3,"deletions":1,"createdAt":"2026-01-01T00:00:00Z","updatedAt":"2026-01-02T00:00:00Z","mergedAt":null,"reviewRequests":[{"login":"octocat"},{"slug":"platform"}],"latestReviews":[{"state":"APPROVED","isMinimized":false}],"labels":[{"name":"bug","color":"#f00","description":null},{"name":"docs"}],"statusCheckRollup":[{"name":"ci","status":"COMPLETED","conclusion":"SUCCESS","workflowRun":{"event":"pull_request","runNumber":9,"workflow":{"id":"7"}}}]}"##,
        )
        .expect("decodes");
        assert_eq!(
            item.author
                .as_ref()
                .and_then(|a| a.as_ref())
                .and_then(|a| a.login.as_ref())
                .map(|l| l.as_deref()),
            Some(Some("octocat"))
        );
        assert_eq!(item.is_draft, Some(Some(true)));
        assert_eq!(item.additions, Some(Some(3)));
        assert_eq!(item.merged_at, Some(None));
        let labels = item
            .labels
            .as_ref()
            .and_then(|l| l.as_ref())
            .expect("labels");
        assert_eq!(labels.len(), 2);
        assert_eq!(labels[0].name, "bug");
        assert_eq!(labels[0].color, Some(Some("#f00".to_string())));
        assert_eq!(labels[1].color, None);
        let rollup = item
            .status_check_rollup
            .as_ref()
            .and_then(|r| r.as_ref())
            .expect("rollup");
        assert_eq!(rollup[0].name, Some(Some("ci".to_string())));
        assert_eq!(
            rollup[0]
                .workflow_run
                .as_ref()
                .and_then(|w| w.as_ref())
                .map(|w| w.run_number),
            Some(9)
        );
    }

    #[test]
    fn encodes_with_camel_case_field_names() {
        let json = serde_json::to_string(&minimal()).expect("encodes");
        assert!(json.contains(r#""number":42"#), "{json}");
        assert!(json.contains(r#""headRefName":"feat/x""#), "{json}");
        assert!(json.contains(r#""baseRefName":"main""#), "{json}");
        assert!(
            json.contains(r#""createdAt":"2026-01-01T00:00:00Z""#),
            "{json}"
        );
        assert!(
            json.contains(r#""updatedAt":"2026-01-02T00:00:00Z""#),
            "{json}"
        );
        assert!(!json.contains("optional-only"));
        let label = LabelFields {
            name: "bug".to_string(),
            color: Some(Some("#f00".to_string())),
            description: None,
        };
        assert_eq!(
            serde_json::to_string(&label).expect("label"),
            r##"{"name":"bug","color":"#f00"}"##
        );
    }

    #[test]
    fn missing_required_fields_fail_decode() {
        assert!(serde_json::from_str::<ListItemFields>(r#"{"number":1}"#).is_err());
        assert!(serde_json::from_str::<LabelFields>(r##"{"color":"#f00"}"##).is_err());
    }
}
