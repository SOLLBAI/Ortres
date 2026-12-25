#![allow(dead_code)]

//! Port of `packages/issue-tracker-vikunja/src/server/VikunjaApi.ts` lines 455–624 (part 2 of 2).
//!
//! Declarations: `listProjectUsers`, `listLabels`, `listTasks`, `getTask`,
//! `createTask`, `updateTask`, `listComments`, `createComment`, `setTaskLabels`,
//! `setTaskAssignees`, `addReaction`, `deleteReaction`, `layer`. Part 1
//! (`server_vikunja_api.rs`, #2078) holds the shared types/client and already
//! carries `listLabels`; this part adds the remaining service methods on top.

use serde_json::{Value, json};

use crate::forge::issue_tracker_vikunja::server_vikunja_api::{
    VikunjaApiClient, VikunjaLabel, VikunjaTask, VikunjaTaskComment, VikunjaUser, decode,
    parse_total_pages,
};
use crate::server_issue_tracker::{IssueTrackerError, IssueTrackerErrorReason};

/// `ListTasksInput`.
#[derive(Debug, Clone, PartialEq)]
pub struct ListTasksInput {
    pub project_id: f64,
    pub view_id: Option<f64>,
    pub page: u64,
    pub per_page: u64,
    pub sort_by: Option<String>,
    pub search: Option<String>,
    pub filter: Option<String>,
}

/// `ListTasks` result.
#[derive(Debug, Clone)]
pub struct ListTasksResult {
    pub tasks: Vec<VikunjaTask>,
    pub total_pages: usize,
}

/// `ListLabels` result.
#[derive(Debug, Clone)]
pub struct ListLabelsResult {
    pub labels: Vec<VikunjaLabel>,
    pub truncated: bool,
}

/// `CreateTaskInput`.
#[derive(Debug, Clone, PartialEq)]
pub struct CreateTaskInput {
    pub title: String,
    pub description: Option<String>,
}

fn query_pairs(pairs: Vec<(&str, Option<String>)>) -> Vec<(&str, String)> {
    pairs
        .into_iter()
        .filter_map(|(key, value)| value.map(|value| (key, value)))
        .collect()
}

/// The `Schema.NullOr(Schema.Array(..))` decoders; `null` is an empty list.
fn decode_array<T: serde::de::DeserializeOwned>(
    operation: &str,
    data: Value,
) -> Result<Vec<T>, IssueTrackerError> {
    decode::<Option<Vec<T>>>(operation, data).map(Option::unwrap_or_default)
}

impl VikunjaApiClient {
    pub async fn list_project_users(
        &self,
        project_id: f64,
    ) -> Result<Vec<VikunjaUser>, IssueTrackerError> {
        let (data, _, _) = self
            .request_json(
                "GET",
                &format!("/projects/{}/projectusers", format_number(project_id)),
                None,
                None,
            )
            .await?;
        decode_array("listProjectUsers", data)
    }

    pub async fn list_tasks(
        &self,
        input: &ListTasksInput,
    ) -> Result<ListTasksResult, IssueTrackerError> {
        let path = match input.view_id {
            Some(view_id) => format!(
                "/projects/{}/views/{}/tasks",
                format_number(input.project_id),
                format_number(view_id)
            ),
            None => "/tasks".to_string(),
        };
        let query = query_pairs(vec![
            ("page", Some(input.page.to_string())),
            ("per_page", Some(input.per_page.to_string())),
            ("sort_by", input.sort_by.clone()),
            ("order_by", Some("desc".to_string())),
            ("s", input.search.clone()),
            ("filter", input.filter.clone()),
            ("expand", Some("comment_count".to_string())),
        ]);
        let (data, headers, _) = self.request_json("GET", &path, Some(&query), None).await?;
        Ok(ListTasksResult {
            tasks: decode_array("listTasks", data)?,
            total_pages: parse_total_pages(&headers),
        })
    }

    pub async fn get_task(&self, task_id: f64) -> Result<Option<VikunjaTask>, IssueTrackerError> {
        let query = [("expand", "comment_count".to_string())];
        let result = self
            .request_json(
                "GET",
                &format!("/tasks/{}", format_number(task_id)),
                Some(
                    &query
                        .iter()
                        .map(|(k, v)| (*k, v.clone()))
                        .collect::<Vec<_>>(),
                ),
                None,
            )
            .await;
        match result {
            Ok((data, _, _)) => decode("getTask", data).map(Some),
            Err(error) if error.reason == IssueTrackerErrorReason::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub async fn create_task(
        &self,
        project_id: f64,
        input: &CreateTaskInput,
    ) -> Result<Option<VikunjaTask>, IssueTrackerError> {
        let body = json!({
            "title": input.title,
            "description": input.description,
        });
        let (data, _, _) = self
            .request_json(
                "PUT",
                &format!("/projects/{}/tasks", format_number(project_id)),
                None,
                Some(body),
            )
            .await?;
        decode("createTask", data).map(Some)
    }

    pub async fn update_task(
        &self,
        task_id: f64,
        task: Value,
    ) -> Result<Option<VikunjaTask>, IssueTrackerError> {
        let (data, _, _) = self
            .request_json(
                "POST",
                &format!("/tasks/{}", format_number(task_id)),
                None,
                Some(task),
            )
            .await?;
        decode("updateTask", data).map(Some)
    }

    pub async fn list_comments(
        &self,
        task_id: f64,
    ) -> Result<Vec<VikunjaTaskComment>, IssueTrackerError> {
        let (data, _, _) = self
            .request_json(
                "GET",
                &format!("/tasks/{}/comments", format_number(task_id)),
                None,
                None,
            )
            .await?;
        decode_array("listComments", data)
    }

    pub async fn create_comment(
        &self,
        task_id: f64,
        comment: &str,
    ) -> Result<Option<VikunjaTaskComment>, IssueTrackerError> {
        let (data, _, _) = self
            .request_json(
                "PUT",
                &format!("/tasks/{}/comments", format_number(task_id)),
                None,
                Some(json!({ "comment": comment })),
            )
            .await?;
        decode("createComment", data).map(Some)
    }

    pub async fn set_task_labels(
        &self,
        task_id: f64,
        label_ids: &[f64],
    ) -> Result<(), IssueTrackerError> {
        let labels: Vec<Value> = label_ids.iter().map(|id| json!({ "id": id })).collect();
        self.request_json(
            "POST",
            &format!("/tasks/{}/labels/bulk", format_number(task_id)),
            None,
            Some(json!({ "labels": labels })),
        )
        .await?;
        Ok(())
    }

    pub async fn set_task_assignees(
        &self,
        task_id: f64,
        user_ids: &[f64],
    ) -> Result<(), IssueTrackerError> {
        let assignees: Vec<Value> = user_ids.iter().map(|id| json!({ "id": id })).collect();
        self.request_json(
            "POST",
            &format!("/tasks/{}/assignees/bulk", format_number(task_id)),
            None,
            Some(json!({ "assignees": assignees })),
        )
        .await?;
        Ok(())
    }

    pub async fn add_reaction(
        &self,
        kind: &str,
        id: f64,
        value: &str,
    ) -> Result<(), IssueTrackerError> {
        self.request_json(
            "PUT",
            &format!("/{kind}/{}/reactions", format_number(id)),
            None,
            Some(json!({ "value": value })),
        )
        .await?;
        Ok(())
    }

    pub async fn delete_reaction(
        &self,
        kind: &str,
        id: f64,
        value: &str,
    ) -> Result<(), IssueTrackerError> {
        self.request_json(
            "POST",
            &format!("/{kind}/{}/reactions/delete", format_number(id)),
            None,
            Some(json!({ "value": value })),
        )
        .await?;
        Ok(())
    }
}

fn format_number(value: f64) -> String {
    if value.fract() == 0.0 && value.abs() < 9.007_199_254_740_992e15 {
        format!("{}", value as i64)
    } else {
        value.to_string()
    }
}

/// `Layer.effect(VikunjaApi, make)`: builds the client from stored credentials.
pub fn layer(base_url: String, token: String) -> Result<VikunjaApiClient, IssueTrackerError> {
    VikunjaApiClient::new(base_url, token)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    #[test]
    fn layer_builds_a_validated_client() {
        let client = layer(
            "https://vikunja.example.com".to_string(),
            "token123".to_string(),
        )
        .expect("client");
        assert_eq!(client.base_url, "https://vikunja.example.com");
        assert!(layer("not a url".to_string(), "tok".to_string()).is_err());
    }

    #[test]
    fn number_formatting_matches_js_interpolation() {
        assert_eq!(format_number(42.0), "42");
        assert_eq!(format_number(0.0), "0");
        assert_eq!(format_number(1.5), "1.5");
    }

    #[test]
    fn query_pairs_drop_undefined_values() {
        let query = query_pairs(vec![
            ("page", Some("1".to_string())),
            ("s", None),
            ("expand", Some("comment_count".to_string())),
        ]);
        assert_eq!(
            query,
            vec![
                ("page", "1".to_string()),
                ("expand", "comment_count".to_string())
            ]
        );
        let mut headers: HashMap<String, String> = HashMap::new();
        headers.insert("x-pagination-total-pages".to_string(), "4".to_string());
        assert_eq!(parse_total_pages(&headers), 4);
    }

    #[test]
    fn decode_array_tolerates_null_bodies_and_reports_bad_ones() {
        let users: Vec<VikunjaUser> = decode_array("listProjectUsers", Value::Null).expect("null");
        assert!(users.is_empty());
        let tasks: Vec<VikunjaTask> = decode_array(
            "listTasks",
            json!([{ "id": 1, "project_id": 2, "title": "Ship it" }]),
        )
        .expect("tasks");
        assert_eq!(tasks[0].title, "Ship it");
        let error = decode_array::<VikunjaUser>("listProjectUsers", json!({ "message": "x" }))
            .expect_err("not a list");
        assert_eq!(
            error.detail,
            "Vikunja returned an unexpected response shape."
        );
        assert_eq!(error.operation, "listProjectUsers");
    }
}
