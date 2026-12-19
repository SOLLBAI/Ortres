#![allow(dead_code)]
//! `webhookFilter.ts` from `apps/server/src/scheduledTasks/`.
//!
//! `ScheduledTaskWebhookFilter` from `@ortres/contracts` is not generated in
//! `ortres-types`; filters are read as `serde_json::Value` objects (see QUESTIONS).

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::webhook_template::{WebhookRequest, webhook_expression_resolver};

/// `FailedWebhookFilter`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailedWebhookFilter {
    pub index: usize,
    pub path: String,
}

fn js_number_string(number: &serde_json::Number) -> String {
    if let Some(integer) = number.as_i64() {
        return integer.to_string();
    }
    if let Some(unsigned) = number.as_u64() {
        return unsigned.to_string();
    }
    match number.as_f64() {
        Some(float) => format!("{float}"),
        None => number.to_string(),
    }
}

/// `scalarText`: strings stay as-is, numbers and booleans become JS `String(value)`.
fn scalar_text(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(js_number_string(number)),
        Value::Bool(flag) => Some(flag.to_string()),
        _ => None,
    }
}

fn filter_op(filter: &Value) -> Option<&str> {
    filter.get("op").and_then(Value::as_str)
}

fn filter_value_string(filter: &Value) -> Option<&str> {
    filter.get("value").and_then(Value::as_str)
}

fn filter_path(filter: &Value) -> &str {
    filter.get("path").and_then(Value::as_str).unwrap_or("")
}

/// `matchesScalar`.
fn matches_scalar(filter: &Value, text: &str) -> bool {
    let value = filter_value_string(filter);
    match filter_op(filter) {
        Some("equals") => value == Some(text),
        Some("notEquals") => value != Some(text),
        Some("in") => filter
            .get("value")
            .and_then(Value::as_array)
            .is_some_and(|values| values.iter().any(|item| item.as_str() == Some(text))),
        Some("startsWith") => value.is_some_and(|prefix| text.starts_with(prefix)),
        Some("exists") => true,
        _ => false,
    }
}

/// `matchesWebhookFilter`: wildcard lists match when any element does; `notEquals`
/// only when none equals the value, and `exists` when the list has an element.
fn matches_webhook_filter(filter: &Value, value: Option<&Value>) -> bool {
    if let Some(Value::Array(items)) = value
        && filter_path(filter).contains("[]")
    {
        if filter_op(filter) == Some("exists") {
            return items.iter().any(|element| !element.is_null());
        }
        let texts: Vec<String> = items
            .iter()
            .filter_map(|element| scalar_text(Some(element)))
            .collect();
        if filter_op(filter) == Some("notEquals") {
            let filter_value = filter_value_string(filter);
            return texts.iter().all(|text| Some(text.as_str()) != filter_value);
        }
        return texts
            .iter()
            .any(|text| matches_scalar(filter, text.as_str()));
    }
    if filter_op(filter) == Some("exists") {
        return value.is_some_and(|value| !value.is_null());
    }
    let Some(text) = scalar_text(value) else {
        return false;
    };
    matches_scalar(filter, &text)
}

/// The first filter the request fails, or `None` when every filter matches.
pub fn find_failed_webhook_filter(
    filters: &[Value],
    request: &WebhookRequest,
) -> Option<FailedWebhookFilter> {
    if filters.is_empty() {
        return None;
    }
    let resolve = webhook_expression_resolver(request);
    for (index, filter) in filters.iter().enumerate() {
        let path = filter_path(filter);
        let value = resolve(path);
        if !matches_webhook_filter(filter, value.as_ref()) {
            return Some(FailedWebhookFilter {
                index,
                path: path.to_string(),
            });
        }
    }
    None
}

/// Filters are numbered from 1, in the order the settings form lists them.
pub fn describe_failed_webhook_filter(failed: &FailedWebhookFilter) -> String {
    format!(
        "Filter {} ({}) did not match.",
        failed.index + 1,
        failed.path
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn issue_comment() -> WebhookRequest {
        WebhookRequest {
            method: "POST".to_string(),
            path: "/api/hooks/task-1".to_string(),
            query: String::new(),
            headers: vec![
                ("content-type".to_string(), "application/json".to_string()),
                ("x-github-event".to_string(), "issue_comment".to_string()),
            ],
            body_text: json!({
                "action": "created",
                "issue": {
                    "number": 7,
                    "labels": [{"name": "bug"}, {"name": "needs more info"}],
                    "assignees": [],
                },
                "comment": {"user": {"login": "reporter", "type": "User"}},
            })
            .to_string(),
        }
    }

    fn failed(index: usize, path: &str) -> Option<FailedWebhookFilter> {
        Some(FailedWebhookFilter {
            index,
            path: path.to_string(),
        })
    }

    #[test]
    fn matches_exists_on_wildcard_object_values() {
        assert_eq!(
            find_failed_webhook_filter(
                &[json!({"path": "body.issue.labels[]", "op": "exists"})],
                &issue_comment(),
            ),
            None
        );
        let mut request = issue_comment();
        request.body_text = json!({"issues": [{"labels": []}]}).to_string();
        assert_eq!(
            find_failed_webhook_filter(
                &[json!({"path": "body.issues[].labels", "op": "exists"})],
                &request,
            ),
            None
        );
    }

    #[test]
    fn rejects_exists_when_wildcard_values_are_all_null_or_missing() {
        let mut request = issue_comment();
        request.body_text = json!({"issues": [{"labels": null}, {}]}).to_string();
        assert_eq!(
            find_failed_webhook_filter(
                &[json!({"path": "body.issues[].labels", "op": "exists"})],
                &request,
            ),
            failed(0, "body.issues[].labels")
        );
    }

    #[test]
    fn matches_a_wildcard_path_when_any_element_matches() {
        let filters = vec![
            json!({"path": "body.issue.labels[].name", "op": "equals", "value": "needs more info"}),
            json!({"path": "body.issue.labels[].name", "op": "in", "value": ["needs more info", "triage"]}),
            json!({"path": "body.issue.labels[].name", "op": "startsWith", "value": "needs"}),
            json!({"path": "body.issue.labels[].name", "op": "exists"}),
        ];
        assert_eq!(find_failed_webhook_filter(&filters, &issue_comment()), None);
        assert_eq!(
            find_failed_webhook_filter(
                &[json!({"path": "body.issue.labels[].name", "op": "equals", "value": "wontfix"})],
                &issue_comment(),
            ),
            failed(0, "body.issue.labels[].name")
        );
    }

    #[test]
    fn fails_not_equals_on_a_wildcard_path_when_any_element_equals_the_value() {
        assert_eq!(
            find_failed_webhook_filter(
                &[json!({"path": "body.issue.labels[].name", "op": "notEquals", "value": "bug"})],
                &issue_comment(),
            ),
            failed(0, "body.issue.labels[].name")
        );
        assert_eq!(
            find_failed_webhook_filter(
                &[
                    json!({"path": "body.issue.labels[].name", "op": "notEquals", "value": "wontfix"})
                ],
                &issue_comment(),
            ),
            None
        );
    }

    #[test]
    fn treats_an_empty_or_missing_wildcard_list_as_nothing_to_match() {
        assert_eq!(
            find_failed_webhook_filter(
                &[json!({"path": "body.issue.assignees[].login", "op": "exists"})],
                &issue_comment(),
            ),
            failed(0, "body.issue.assignees[].login")
        );
        assert_eq!(
            find_failed_webhook_filter(
                &[
                    json!({"path": "body.issue.assignees[].login", "op": "notEquals", "value": "anyone"})
                ],
                &issue_comment(),
            ),
            None
        );
        let mut request = issue_comment();
        request.body_text = json!({"issue": {"assignees": null}}).to_string();
        assert_eq!(
            find_failed_webhook_filter(
                &[
                    json!({"path": "body.issue.assignees[].login", "op": "notEquals", "value": "anyone"})
                ],
                &request,
            ),
            None
        );
        assert_eq!(
            find_failed_webhook_filter(
                &[json!({"path": "body.issue.number[].x", "op": "exists"})],
                &issue_comment(),
            ),
            failed(0, "body.issue.number[].x")
        );
    }

    #[test]
    fn still_compares_scalars_without_a_wildcard() {
        let filters = vec![
            json!({"path": "body.action", "op": "equals", "value": "created"}),
            json!({"path": "body.comment.user.type", "op": "notEquals", "value": "Bot"}),
        ];
        assert_eq!(find_failed_webhook_filter(&filters, &issue_comment()), None);
        // A list without a wildcard in the path only satisfies exists.
        assert_eq!(
            find_failed_webhook_filter(
                &[json!({"path": "body.issue.labels", "op": "equals", "value": "bug"})],
                &issue_comment(),
            ),
            failed(0, "body.issue.labels")
        );
    }
}
