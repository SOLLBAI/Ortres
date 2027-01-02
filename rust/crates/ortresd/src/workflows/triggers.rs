#![allow(dead_code)]
#![allow(clippy::type_complexity)]

//! Port of `apps/server/src/workflows/triggers.ts`.

use std::collections::{BTreeMap, HashSet};

use ortres_shared::js_json;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::scheduled_tasks::schedule::{ScheduledTaskSchedule, parse_time_of_day};
use crate::workflows::options::{check_options, duration_of, number_text};

/// `Tick`: the time a scheduled run was due, which is not the time it started.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Tick {
    pub scheduled_at: String,
}

/// `WebhookRequest`: a request to a workflow's hook URL, as it arrived.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebhookRequest {
    pub method: String,
    pub headers: BTreeMap<String, String>,
    pub query: String,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleTrigger {
    pub kind: String,
    pub id: String,
    pub schedule: ScheduledTaskSchedule,
}

pub struct WebhookTrigger {
    pub kind: String,
    pub name: String,
    pub key: Option<Box<dyn Fn(&WebhookRequest) -> Option<String> + Send + Sync>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenedTrigger {
    pub kind: String,
    pub id: String,
    pub project: String,
    pub labels: Option<Vec<String>>,
    pub query: Option<String>,
}

/// `Trigger<Fires>`: a schedule, webhook or opened trigger with its optional fires callback.
pub enum Trigger<Fires> {
    Schedule {
        trigger: ScheduleTrigger,
        fires: Option<Box<dyn Fn(&Fires) + Send + Sync>>,
    },
    Webhook {
        trigger: WebhookTrigger,
        fires: Option<Box<dyn Fn(&Fires) + Send + Sync>>,
    },
    Opened {
        trigger: OpenedTrigger,
        fires: Option<Box<dyn Fn(&Fires) + Send + Sync>>,
    },
}

impl<Fires> std::fmt::Debug for Trigger<Fires> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Trigger::Schedule { trigger, .. } => formatter
                .debug_struct("Trigger::Schedule")
                .field("trigger", trigger)
                .finish_non_exhaustive(),
            Trigger::Webhook { trigger, .. } => formatter
                .debug_struct("Trigger::Webhook")
                .field("kind", &trigger.kind)
                .field("name", &trigger.name)
                .finish_non_exhaustive(),
            Trigger::Opened { trigger, .. } => formatter
                .debug_struct("Trigger::Opened")
                .field("trigger", trigger)
                .finish_non_exhaustive(),
        }
    }
}

fn json_stringify(value: &Value) -> String {
    js_json::stringify(value).unwrap_or_else(|_| "null".to_owned())
}

fn value_as_integer(value: &Value) -> Option<i64> {
    let number = value.as_f64()?;
    if !number.is_finite() || number.fract() != 0.0 {
        return None;
    }
    if number < i64::MIN as f64 || number > i64::MAX as f64 {
        return None;
    }
    Some(number as i64)
}

fn js_join(items: &[Value]) -> String {
    items
        .iter()
        .map(|item| match item {
            Value::Null => String::new(),
            Value::String(text) => text.clone(),
            other => json_stringify(other),
        })
        .collect::<Vec<String>>()
        .join(", ")
}

/// `every`: a run every so often, counted from when the last one was started. At least a minute.
pub fn every(interval: &Value) -> Result<Trigger<Tick>, String> {
    let what = format!("every({})", json_stringify(interval));
    let every_ms = duration_of(&what, interval)?;
    if !every_ms.is_finite() {
        return Err(format!("{what} needs a finite interval."));
    }
    // The sweep would quietly stretch a shorter one to a minute.
    if every_ms < 60_000.0 {
        return Err(format!("{what} is shorter than the shortest, one minute."));
    }
    Ok(Trigger::Schedule {
        trigger: ScheduleTrigger {
            kind: "schedule".to_owned(),
            id: format!("every:{}", number_text(every_ms)),
            // The schedule keeps whole milliseconds, and no more than an i64 holds.
            schedule: ScheduledTaskSchedule::Interval {
                every_ms: every_ms as i64,
            },
        },
        fires: None,
    })
}

/// `daily`: a run at a time of day on the server's clock, every day or on the given weekdays.
pub fn daily(time_of_day: &str, options: Option<&Value>) -> Result<Trigger<Tick>, String> {
    let what = format!("daily(\"{time_of_day}\")");
    check_options(&what, options, &["weekdays"])?;
    // Read once here: a time the schedule cannot read would otherwise never fire, without a word.
    if parse_time_of_day(time_of_day).is_none() {
        return Err(format!(
            "daily(\"{time_of_day}\") needs a 24-hour time such as \"09:00\"."
        ));
    }
    let weekdays_value = options.and_then(|options| options.get("weekdays"));
    let weekdays: Option<Vec<i64>> = match weekdays_value {
        None | Some(Value::Null) => None,
        Some(Value::Array(items)) => {
            let mut days = Vec::new();
            let mut invalid = false;
            for item in items {
                match value_as_integer(item) {
                    Some(day) if (0..=6).contains(&day) => days.push(day),
                    _ => invalid = true,
                }
            }
            if invalid {
                return Err(format!(
                    "daily's weekdays are 0 (Sunday) to 6 (Saturday), not {}.",
                    js_join(items)
                ));
            }
            Some(days)
        }
        Some(other) => {
            return Err(format!(
                "daily's weekdays are 0 (Sunday) to 6 (Saturday), not {}.",
                json_stringify(other)
            ));
        }
    };
    let sorted_weekdays = weekdays.as_ref().map(|days| {
        let mut sorted = days.clone();
        sorted.sort_unstable();
        sorted
            .iter()
            .map(i64::to_string)
            .collect::<Vec<String>>()
            .join(",")
    });
    let id = format!(
        "daily:{time_of_day}:{}",
        sorted_weekdays.as_deref().unwrap_or("all")
    );
    Ok(Trigger::Schedule {
        trigger: ScheduleTrigger {
            kind: "schedule".to_owned(),
            id,
            schedule: ScheduledTaskSchedule::FixedTime {
                time_of_day: time_of_day.to_owned(),
                weekdays,
            },
        },
        fires: None,
    })
}

/// `webhook`: a run for each request to this workflow's hook URL.
pub fn webhook(
    name: &str,
    options: Option<&Value>,
    key: Option<Box<dyn Fn(&WebhookRequest) -> Option<String> + Send + Sync>>,
) -> Result<Trigger<WebhookRequest>, String> {
    check_options(&format!("webhook(\"{name}\")"), options, &["key"])?;
    Ok(Trigger::Webhook {
        trigger: WebhookTrigger {
            kind: "webhook".to_owned(),
            name: name.to_owned(),
            key,
        },
        fires: None,
    })
}

/// `checkTriggers`: refuses two hooks of one name, or two triggers that would fire on the same thing.
pub fn check_triggers<Fires>(workflow: &str, triggers: &[Trigger<Fires>]) -> Result<(), String> {
    let mut seen: HashSet<String> = HashSet::new();
    for trigger in triggers {
        let (id, message) = match trigger {
            Trigger::Schedule { trigger, .. } => (
                trigger.id.clone(),
                format!("workflow(\"{workflow}\") lists the same schedule twice. List it once."),
            ),
            Trigger::Webhook { trigger, .. } => (
                format!("webhook:{}", trigger.name),
                format!(
                    "workflow(\"{workflow}\") has two hooks named \"{}\". Give each its own name.",
                    trigger.name
                ),
            ),
            Trigger::Opened { trigger, .. } => (
                trigger.id.clone(),
                format!("workflow(\"{workflow}\") lists the same trigger twice. List it once."),
            ),
        };
        if !seen.insert(id) {
            return Err(message);
        }
    }
    Ok(())
}

/// `openedId`: a tuple, so no label or query can be read as part of another.
pub fn opened_id(kind: &str, options: &Value) -> String {
    let project = options.get("project").and_then(Value::as_str).unwrap_or("");
    let labels: Vec<String> = options
        .get("labels")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let mut sorted_labels = labels;
    sorted_labels.sort();
    let query = options.get("query").and_then(Value::as_str).unwrap_or("");
    serde_json::to_string(&serde_json::json!([kind, project, sorted_labels, query]))
        .unwrap_or_else(|_| "null".to_owned())
}

/// `issuesOpened`: a run for each issue opened in the project's tracker from now on.
pub fn issues_opened(options: &Value) -> Result<Trigger<Value>, String> {
    check_options(
        "issues.opened",
        Some(options),
        &["project", "labels", "query"],
    )?;
    let project = options
        .get("project")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let labels = options
        .get("labels")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect::<Vec<String>>()
        });
    let query = options
        .get("query")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let id = opened_id("issues", options);
    Ok(Trigger::Opened {
        trigger: OpenedTrigger {
            kind: "issues".to_owned(),
            id,
            project,
            labels,
            query,
        },
        fires: None,
    })
}

/// `pullRequestsOpened`: a run for each pull request opened against the project's repository.
pub fn pull_requests_opened(options: &Value) -> Result<Trigger<Value>, String> {
    check_options("pullRequests.opened", Some(options), &["project", "query"])?;
    let project = options
        .get("project")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let query = options
        .get("query")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let id = opened_id("pullRequests", options);
    Ok(Trigger::Opened {
        trigger: OpenedTrigger {
            kind: "pullRequests".to_owned(),
            id,
            project,
            labels: None,
            query,
        },
        fires: None,
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn tick_and_webhook_request_use_the_contract_json_shapes() {
        let tick = Tick {
            scheduled_at: "2026-12-20T09:00:00.000Z".to_owned(),
        };
        assert_eq!(
            serde_json::to_value(&tick).expect("tick"),
            json!({"scheduledAt": "2026-12-20T09:00:00.000Z"})
        );
        let mut headers = BTreeMap::new();
        headers.insert("content-type".to_owned(), "application/json".to_owned());
        let request = WebhookRequest {
            method: "POST".to_owned(),
            headers,
            query: "a=1".to_owned(),
            body: "{}".to_owned(),
        };
        assert_eq!(
            serde_json::to_value(&request).expect("request"),
            json!({
                "method": "POST",
                "headers": {"content-type": "application/json"},
                "query": "a=1",
                "body": "{}"
            })
        );
    }

    #[test]
    fn every_builds_an_interval_trigger_and_rejects_short_durations() {
        let trigger = every(&json!("2 minutes")).expect("every");
        match trigger {
            Trigger::Schedule { trigger, fires } => {
                assert!(fires.is_none());
                assert_eq!(trigger.kind, "schedule");
                assert_eq!(trigger.id, "every:120000");
                assert_eq!(
                    serde_json::to_value(&trigger.schedule).expect("schedule"),
                    json!({"type": "interval", "everyMs": 120000})
                );
            }
            _ => panic!("expected schedule trigger"),
        }
        let numeric = every(&json!(60_000)).expect("numeric");
        match numeric {
            Trigger::Schedule { trigger, .. } => {
                assert_eq!(trigger.id, "every:60000");
            }
            _ => panic!("expected schedule trigger"),
        }
        assert_eq!(
            every(&json!("30 seconds")).unwrap_err(),
            "every(\"30 seconds\") is shorter than the shortest, one minute."
        );
        assert_eq!(
            every(&json!("soon")).unwrap_err(),
            "every(\"soon\") cannot read \"soon\" as a duration. Write one such as \"5 minutes\"."
        );
    }

    #[test]
    fn every_takes_each_way_to_write_a_duration() {
        let scheduled = |interval: Value| match every(&interval) {
            Ok(Trigger::Schedule { trigger, .. }) => (trigger.id, trigger.schedule),
            Ok(_) => panic!("expected schedule trigger"),
            Err(problem) => panic!("{problem}"),
        };
        for interval in [json!({"hours": 2}), json!([7200, 0]), json!("2 hours")] {
            assert_eq!(scheduled(interval).0, "every:7200000");
        }
        assert_eq!(scheduled(json!(90_000.5)).0, "every:90000.5");
        assert_eq!(
            every(&json!("Infinity")).unwrap_err(),
            "every(\"Infinity\") needs a finite interval."
        );
        assert_eq!(
            every(&json!("-Infinity")).unwrap_err(),
            "every(\"-Infinity\") needs a finite interval."
        );
        assert_eq!(
            every(&json!("-5 minutes")).unwrap_err(),
            "every(\"-5 minutes\") is shorter than the shortest, one minute."
        );
        assert!(
            every(&json!({}))
                .unwrap_err()
                .starts_with("every({}) does not name a duration unit.")
        );
        assert!(
            every(&json!("5 MINUTES"))
                .unwrap_err()
                .contains("cannot read")
        );
    }

    #[test]
    fn daily_builds_fixed_time_trigger_with_sorted_weekday_id() {
        let all_days = daily("09:00", None).expect("daily");
        match all_days {
            Trigger::Schedule { trigger, .. } => {
                assert_eq!(trigger.id, "daily:09:00:all");
                assert_eq!(
                    serde_json::to_value(&trigger.schedule).expect("schedule"),
                    json!({"type": "fixed_time", "timeOfDay": "09:00"})
                );
            }
            _ => panic!("expected schedule trigger"),
        }
        let weekdays = daily("09:00", Some(&json!({"weekdays": [5, 1, 3]}))).expect("weekdays");
        match weekdays {
            Trigger::Schedule { trigger, .. } => {
                assert_eq!(trigger.id, "daily:09:00:1,3,5");
                assert_eq!(
                    serde_json::to_value(&trigger.schedule).expect("schedule"),
                    json!({"type": "fixed_time", "timeOfDay": "09:00", "weekdays": [5, 1, 3]})
                );
            }
            _ => panic!("expected schedule trigger"),
        }
    }

    #[test]
    fn daily_rejects_bad_time_bad_weekdays_and_unknown_options() {
        assert_eq!(
            daily("25:00", None).unwrap_err(),
            "daily(\"25:00\") needs a 24-hour time such as \"09:00\"."
        );
        assert_eq!(
            daily("09:00", Some(&json!({"weekdays": [1, 7]}))).unwrap_err(),
            "daily's weekdays are 0 (Sunday) to 6 (Saturday), not 1, 7."
        );
        assert_eq!(
            daily("09:00", Some(&json!({"tz": "UTC"}))).unwrap_err(),
            "daily(\"09:00\") does not take `tz`. It takes `weekdays`."
        );
    }

    #[test]
    fn webhook_builds_trigger_key_and_rejects_unknown_options() {
        let trigger = webhook(
            "deploy",
            Some(&json!({"key": "ignored-json"})),
            Some(Box::new(|request| Some(request.query.clone()))),
        )
        .expect("webhook");
        match trigger {
            Trigger::Webhook { trigger, fires } => {
                assert!(fires.is_none());
                assert_eq!(trigger.kind, "webhook");
                assert_eq!(trigger.name, "deploy");
                let request = WebhookRequest {
                    method: "POST".to_owned(),
                    headers: BTreeMap::new(),
                    query: "id=7".to_owned(),
                    body: String::new(),
                };
                assert_eq!(
                    trigger.key.as_ref().and_then(|key| key(&request)),
                    Some("id=7".to_owned())
                );
            }
            _ => panic!("expected webhook trigger"),
        }
        assert_eq!(
            webhook("deploy", Some(&json!({"secret": "x"})), None).unwrap_err(),
            "webhook(\"deploy\") does not take `secret`. It takes `key`."
        );
    }

    #[test]
    fn check_triggers_refuses_duplicate_schedules_hooks_and_opened_triggers() {
        let schedule_a = daily("09:00", None).expect("daily");
        let schedule_b = daily("09:00", None).expect("daily");
        assert_eq!(
            check_triggers("check", &[schedule_a, schedule_b]).unwrap_err(),
            "workflow(\"check\") lists the same schedule twice. List it once."
        );

        let hook_a = webhook("deploy", None, None).expect("hook");
        let hook_b = webhook("deploy", None, None).expect("hook");
        assert_eq!(
            check_triggers("check", &[hook_a, hook_b]).unwrap_err(),
            "workflow(\"check\") has two hooks named \"deploy\". Give each its own name."
        );

        let issues_a = issues_opened(&json!({"project": "p"})).expect("issues");
        let issues_b = issues_opened(&json!({"project": "p"})).expect("issues");
        assert_eq!(
            check_triggers("check", &[issues_a, issues_b]).unwrap_err(),
            "workflow(\"check\") lists the same trigger twice. List it once."
        );

        let distinct = daily("09:00", Some(&json!({"weekdays": [1]}))).expect("daily");
        let other = daily("09:00", Some(&json!({"weekdays": [2]}))).expect("daily");
        assert_eq!(check_triggers("check", &[distinct, other]), Ok(()));
    }

    #[test]
    fn opened_id_and_opened_triggers_keep_tuple_order_and_sorted_labels() {
        assert_eq!(
            opened_id(
                "issues",
                &json!({"project": "p", "labels": ["b", "a"], "query": "is:open"})
            ),
            "[\"issues\",\"p\",[\"a\",\"b\"],\"is:open\"]"
        );
        assert_eq!(
            opened_id("issues", &json!({"project": "p"})),
            "[\"issues\",\"p\",[],\"\"]"
        );
        assert_eq!(
            opened_id("pullRequests", &json!({"project": "p", "query": "draft"})),
            "[\"pullRequests\",\"p\",[],\"draft\"]"
        );

        let issues = issues_opened(&json!({
            "project": "p",
            "labels": ["b", "a"],
            "query": "is:open"
        }))
        .expect("issues");
        match issues {
            Trigger::Opened { trigger, fires } => {
                assert!(fires.is_none());
                assert_eq!(trigger.kind, "issues");
                assert_eq!(trigger.id, "[\"issues\",\"p\",[\"a\",\"b\"],\"is:open\"]");
                assert_eq!(trigger.project, "p");
                assert_eq!(trigger.labels, Some(vec!["b".to_owned(), "a".to_owned()]));
                assert_eq!(trigger.query, Some("is:open".to_owned()));
            }
            _ => panic!("expected opened trigger"),
        }
        let pulls =
            pull_requests_opened(&json!({"project": "p", "query": "draft"})).expect("pulls");
        match pulls {
            Trigger::Opened { trigger, .. } => {
                assert_eq!(trigger.kind, "pullRequests");
                assert_eq!(trigger.id, "[\"pullRequests\",\"p\",[],\"draft\"]");
                assert_eq!(trigger.labels, None);
            }
            _ => panic!("expected opened trigger"),
        }
    }

    #[test]
    fn opened_triggers_reject_unknown_options() {
        assert_eq!(
            issues_opened(&json!({"project": "p", "state": "open"})).unwrap_err(),
            "issues.opened does not take `state`. It takes `project`, `labels`, `query`."
        );
        assert_eq!(
            pull_requests_opened(&json!({"project": "p", "labels": ["bug"]})).unwrap_err(),
            "pullRequests.opened does not take `labels`. It takes `project`, `query`."
        );
    }
}
