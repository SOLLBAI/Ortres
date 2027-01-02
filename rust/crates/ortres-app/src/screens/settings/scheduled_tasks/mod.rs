//! Settings → Scheduled tasks: the list the server streams, and the dialogs that add or change a
//! task and show the requests of its webhook (`ScheduledTasksSettings.tsx` and
//! `scheduledTasksSettings.logic.ts`).

pub mod strings;
mod view;

pub use view::ScheduledTasksScreen;

use gpui_kit::*;
use serde_json::{Value, json};

use crate::live::commands::{from_local, offset_minutes};
use crate::screens::settings::connected::{flag, list, text};
use crate::screens::snooze::iso_from_ms;

pub use strings as copy;

const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];

/// `formatTimeOfDay`: `HH:MM` as the person reads times.
pub fn time_of_day(time: &str, twelve_hour: bool) -> String {
    let parsed = time
        .split_once(':')
        .and_then(|(hour, minute)| Some((hour.parse::<u32>().ok()?, minute)));
    match parsed {
        Some((hour, minute)) if twelve_hour => {
            let half = if hour < 12 { "AM" } else { "PM" };
            let hour = match hour % 12 {
                0 => 12,
                hour => hour,
            };
            format!("{hour}:{minute} {half}")
        }
        _ => time.to_owned(),
    }
}

/// The wall clock of an instant here, as `2026-11-02T15:00`.
pub fn local_wall(instant: &str) -> String {
    let Some(ms) = from_local(instant) else {
        return String::new();
    };
    let wall = iso_from_ms(ms + offset_minutes(ms) * 60_000);
    wall.get(..16).unwrap_or_default().to_owned()
}

/// `scheduleLabel`
pub fn schedule_label(schedule: &Value, twelve_hour: bool) -> String {
    match text(schedule, "type") {
        Some("webhook") => copy::ON_WEBHOOK.to_owned(),
        Some("once") => {
            let wall = local_wall(text(schedule, "runAt").unwrap_or_default());
            let (day, time) = wall.split_once('T').unwrap_or((&wall, ""));
            format!("Once, {day} {}", time_of_day(time, twelve_hour))
        }
        Some("interval") => {
            let every = schedule["everyMs"].as_u64().unwrap_or_default();
            if every.is_multiple_of(60_000) {
                format!("Every {} min", every / 60_000)
            } else {
                format!("Every {} sec", (every + 500) / 1000)
            }
        }
        _ => {
            let days: Vec<u64> = list(schedule, "weekdays")
                .iter()
                .filter_map(Value::as_u64)
                .collect();
            let time = time_of_day(text(schedule, "timeOfDay").unwrap_or_default(), twelve_hour);
            if days.is_empty() {
                format!("Daily at {time}")
            } else if days.len() == 5 && days.iter().all(|day| (1..=5).contains(day)) {
                format!("Weekdays at {time}")
            } else {
                let names: Vec<&str> = days
                    .iter()
                    .filter_map(|day| WEEKDAYS.get(usize::try_from(*day).ok()?).copied())
                    .collect();
                format!("{} at {time}", names.join(", "))
            }
        }
    }
}

/// `relativeLabel`: how long until `at`, or how long ago it was.
pub fn relative_label(at: &str, now: i64) -> String {
    let Some(at) = from_local(at) else {
        return copy::NOT_SCHEDULED.to_owned();
    };
    let left = at - now;
    if left <= 0 {
        let minutes = -left / 60_000;
        return match minutes {
            0 => "just now".to_owned(),
            1..60 => format!("{minutes}m ago"),
            60..1440 => format!("{}h ago", minutes / 60),
            _ => format!("{}d ago", minutes / 1440),
        };
    }
    let minutes = (left + 59_999) / 60_000;
    let hours = (minutes + 30) / 60;
    if minutes < 2 {
        "in under a minute".to_owned()
    } else if minutes < 60 {
        format!("in {minutes}m")
    } else if hours < 24 {
        format!("in {hours}h")
    } else {
        format!("in {}d", (hours + 12) / 24)
    }
}

/// The line under a task: when it runs, then whether it is waiting to.
pub fn status_line(task: &Value, now: i64, twelve_hour: bool) -> String {
    let schedule = &task["schedule"];
    let state = if let Some(policy) = text(task, "blockedByPolicy") {
        policy.to_owned()
    } else if flag(task, "enabled") != Some(true) {
        copy::PAUSED.to_owned()
    } else if text(schedule, "type") == Some("webhook") {
        copy::LISTENING.to_owned()
    } else if let Some(next) = text(task, "nextRunAt") {
        format!("Next run {}", relative_label(next, now))
    } else {
        copy::NOT_SCHEDULED.to_owned()
    };
    let line = format!("{} · {state}", schedule_label(schedule, twelve_hour));
    match text(task, "lastRunError") {
        Some(error) => format!("{line} · {error}"),
        None => line,
    }
}

/// `webhookDeliveryLabel`
pub fn delivery_label(delivery: &Value) -> String {
    let outcome = text(delivery, "outcome").unwrap_or_default();
    let label = match outcome {
        "accepted" if flag(delivery, "pendingWindow") == Some(true) => "Opened window",
        "accepted" => "Ran",
        "dispatch_failed" => "Run failed",
        "duplicate" => "Duplicate",
        "coalesced" => "Coalesced",
        "filtered" => "Filtered",
        "rejected_signature" => "Bad signature",
        "disabled" => "Task paused",
        "rate_limited" => "Rate limited",
        "expired" => "Too old",
        _ => return outcome.replace('_', " "),
    };
    label.to_owned()
}

/// One filter of a webhook as its row holds it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Filter {
    pub path: String,
    pub op: String,
    /// The values of "is one of" are separated by commas.
    pub value: String,
}

impl Filter {
    fn read(filter: &Value) -> Self {
        let value = match &filter["value"] {
            Value::Array(values) => values
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", "),
            value => value.as_str().unwrap_or_default().to_owned(),
        };
        Self {
            path: text(filter, "path").unwrap_or_default().to_owned(),
            op: text(filter, "op").unwrap_or("equals").to_owned(),
            value,
        }
    }

    fn write(&self) -> Result<Value, &'static str> {
        let path = self.path.trim();
        let root = path.split('.').next().unwrap_or_default();
        if !matches!(root, "body" | "headers" | "query") {
            return Err(copy::FILTER_PATH);
        }
        Ok(match self.op.as_str() {
            "exists" => json!({ "path": path, "op": "exists" }),
            "in" => {
                let values: Vec<&str> = self
                    .value
                    .split(',')
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .collect();
                if values.is_empty() {
                    return Err(copy::FILTER_VALUE);
                }
                json!({ "path": path, "op": "in", "value": values })
            }
            op => json!({ "path": path, "op": op, "value": self.value }),
        })
    }
}

/// What the dialog holds (`DraftState`), without the text of its fields until it saves.
#[derive(Clone, Debug, PartialEq)]
pub struct Draft {
    /// The task as it was opened; null for a new one.
    pub task: Value,
    pub title: String,
    pub prompt: String,
    pub enabled: bool,
    /// `fixed_time`, `once`, `interval` or `webhook`.
    pub mode: String,
    pub minutes: String,
    pub time: String,
    /// Local, as `2026-11-02T15:00` or with a space.
    pub run_at: String,
    pub weekdays: Vec<u64>,
    pub project_id: String,
    /// Empty for a new thread each run.
    pub thread_id: String,
    pub thread_mode: String,
    /// `worktree`, `root` or `existing_worktree`.
    pub workspace: String,
    pub base_ref: String,
    pub from_origin: bool,
    pub checkout: String,
    pub model: Value,
    pub filters: Vec<Filter>,
    pub max_age: String,
    pub replay_key: String,
    pub coalesce_key: String,
    pub coalesce_window: String,
    pub signature_enabled: bool,
    pub signature_header: String,
    /// `hex` or `base64`.
    pub signature_encoding: String,
    pub signature_prefix: String,
    /// Write only: empty keeps the secret the server has.
    pub signature_secret: String,
}

/// `isWebhookDedupeTemplate`: at least one `{{body…}}`, `{{headers…}}`, `{{query…}}` or
/// `{{request}}`, and no other braces pair.
fn is_dedupe_template(template: &str) -> bool {
    let is_placeholder = |inner: &str| {
        let mut parts = inner.trim().split('.');
        let root = parts.next().unwrap_or_default();
        let is_word = |part: &str| {
            !part.is_empty()
                && !part.contains(|it: char| it == '{' || it == '}' || it.is_whitespace())
        };
        match root {
            "request" => parts.next().is_none(),
            "body" | "headers" | "query" => parts.all(is_word),
            _ => false,
        }
    };
    let (mut rest, mut found) = (template, false);
    let mut remainder = String::new();
    while let Some(start) = rest.find("{{") {
        let after = &rest[start + 2..];
        match after
            .find("}}")
            .filter(|end| is_placeholder(&after[..*end]))
        {
            Some(end) => {
                remainder.push_str(&rest[..start]);
                (rest, found) = (&after[end + 2..], true);
            }
            None => return false,
        }
    }
    remainder.push_str(rest);
    found && !remainder.contains("{{") && !remainder.contains("}}")
}

/// The stored filters of a task.
fn saved_filters(task: &Value) -> Vec<Filter> {
    list(&task["schedule"], "filters")
        .iter()
        .map(Filter::read)
        .collect()
}

impl Draft {
    pub fn new(project_id: String, model: Value) -> Self {
        Self {
            task: Value::Null,
            title: String::new(),
            prompt: String::new(),
            enabled: true,
            mode: "fixed_time".to_owned(),
            minutes: "15".to_owned(),
            time: "09:00".to_owned(),
            run_at: String::new(),
            weekdays: vec![1, 2, 3, 4, 5],
            project_id,
            thread_id: String::new(),
            thread_mode: "new_thread".to_owned(),
            workspace: "worktree".to_owned(),
            base_ref: String::new(),
            from_origin: true,
            checkout: String::new(),
            model,
            filters: Vec::new(),
            max_age: String::new(),
            replay_key: String::new(),
            coalesce_key: String::new(),
            coalesce_window: String::new(),
            signature_enabled: false,
            signature_header: "x-hub-signature-256".to_owned(),
            signature_encoding: "hex".to_owned(),
            signature_prefix: "sha256=".to_owned(),
            signature_secret: String::new(),
        }
    }

    /// `taskToDraft`
    pub fn of(task: &Value) -> Self {
        let string = |value: &Value, key: &str| text(value, key).unwrap_or_default().to_owned();
        let schedule = &task["schedule"];
        let workspace = &task["workspaceStrategy"];
        let thread_id = string(task, "threadId");
        let mut draft = Self::new(string(task, "projectId"), task["modelSelection"].clone());
        draft.title = string(task, "title");
        draft.prompt = string(task, "prompt");
        draft.enabled = flag(task, "enabled") == Some(true);
        draft.mode = string(schedule, "type");
        if let Some(every) = schedule["everyMs"].as_u64() {
            draft.minutes = (every as f64 / 60_000.0).max(1.0).to_string();
        }
        if let Some((hour, minute)) =
            text(schedule, "timeOfDay").and_then(|time| time.split_once(':'))
        {
            draft.time = format!("{hour:0>2}:{minute}");
        }
        draft.run_at = text(schedule, "runAt").map(local_wall).unwrap_or_default();
        let days: Vec<u64> = list(schedule, "weekdays")
            .iter()
            .filter_map(Value::as_u64)
            .collect();
        draft.weekdays = if days.is_empty() {
            (0..7).collect()
        } else {
            days
        };
        draft.thread_mode = text(task, "threadMode")
            .unwrap_or(if thread_id.is_empty() {
                "new_thread"
            } else {
                "continue"
            })
            .to_owned();
        draft.thread_id = thread_id;
        draft.workspace = text(workspace, "type").unwrap_or("worktree").to_owned();
        draft.base_ref = string(workspace, "baseRef");
        draft.from_origin = if draft.workspace == "worktree" {
            flag(workspace, "startFromOrigin") == Some(true)
        } else {
            true
        };
        draft.checkout = string(workspace, "worktreePath");
        draft.filters = saved_filters(task);
        let number = |value: &Value| value.as_u64().map(|it| it.to_string()).unwrap_or_default();
        draft.max_age = number(&schedule["maxDeliveryAgeMinutes"]);
        draft.replay_key = string(&schedule["dedupe"], "replayKey");
        draft.coalesce_key = string(&schedule["dedupe"], "coalesceKey");
        draft.coalesce_window = number(&schedule["dedupe"]["coalesceWindowSeconds"]);
        let signature = &schedule["signature"];
        if signature.is_object() {
            draft.signature_enabled = true;
            draft.signature_header = string(signature, "header");
            draft.signature_encoding = string(signature, "encoding");
            draft.signature_prefix = string(signature, "prefix");
        }
        draft.task = task.clone();
        draft
    }

    /// `scheduleFromDraft`, with the title and the text of what is wrong.
    fn schedule(&self) -> Result<Value, (&'static str, &'static str)> {
        match self.mode.as_str() {
            "once" => {
                let saved = text(&self.task["schedule"], "runAt");
                if let Some(saved) = saved.filter(|saved| local_wall(saved) == self.run_at) {
                    return Ok(json!({ "type": "once", "runAt": saved }));
                }
                let wall = self.run_at.trim().replace(' ', "T");
                let instant = from_local(&wall)
                    .filter(|_| wall.len() == 16)
                    .ok_or((copy::INVALID_RUN_TIME, copy::PICK_DATE_AND_TIME))?;
                let run_at = iso_from_ms(instant);
                if local_wall(&run_at) != wall {
                    return Err((copy::INVALID_RUN_TIME, copy::TIME_DOES_NOT_EXIST));
                }
                Ok(json!({ "type": "once", "runAt": run_at }))
            }
            "interval" => {
                let minutes: f64 = self.minutes.trim().parse().unwrap_or_default();
                let every = (minutes * 60_000.0).round();
                if !(60_000.0..=1e15).contains(&every) {
                    return Err((copy::INVALID_INTERVAL, copy::INTERVAL_TOO_SHORT));
                }
                Ok(json!({ "type": "interval", "everyMs": every as u64 }))
            }
            "webhook" => self.webhook_schedule(),
            _ => {
                let valid = self.time.trim().split_once(':').filter(|(hour, minute)| {
                    minute.len() == 2
                        && hour.parse::<u8>().is_ok_and(|hour| hour < 24)
                        && minute.parse::<u8>().is_ok_and(|minute| minute < 60)
                });
                if valid.is_none() {
                    return Err((copy::INVALID_RUN_TIME, copy::PICK_TIME));
                }
                let mut days = self.weekdays.clone();
                days.sort_unstable();
                let mut schedule = json!({ "type": "fixed_time", "timeOfDay": self.time.trim() });
                if !days.is_empty() && days.len() < 7 {
                    schedule["weekdays"] = json!(days);
                }
                Ok(schedule)
            }
        }
    }

    /// Whether the server holds a signing secret for this task.
    fn has_secret(&self) -> bool {
        text(&self.task["schedule"], "type") == Some("webhook")
            && flag(&self.task["webhook"], "hasSecret") == Some(true)
    }

    fn webhook_schedule(&self) -> Result<Value, (&'static str, &'static str)> {
        let whole =
            |typed: &str, from: u64, to: u64, wrong: (&'static str, &'static str)| match typed
                .trim()
            {
                "" => Ok(None),
                typed => typed
                    .parse::<u64>()
                    .ok()
                    .filter(|it| (from..=to).contains(it))
                    .map(Some)
                    .ok_or(wrong),
            };
        let max_age = whole(
            &self.max_age,
            1,
            24 * 60,
            (copy::INVALID_AGE, copy::AGE_RANGE),
        )?;
        let (replay, coalesce) = (self.replay_key.trim(), self.coalesce_key.trim());
        let mut dedupe = json!({});
        for (key, template, wrong) in [
            ("replayKey", replay, copy::REPLAY_PLACEHOLDER),
            ("coalesceKey", coalesce, copy::COALESCE_PLACEHOLDER),
        ] {
            if template.is_empty() {
                continue;
            }
            if !is_dedupe_template(template) {
                return Err((copy::INVALID_WEBHOOK, wrong));
            }
            dedupe[key] = template.into();
        }
        let window = whole(
            &self.coalesce_window,
            10,
            3600,
            (copy::INVALID_WEBHOOK, copy::WINDOW_RANGE),
        )?;
        if let Some(window) = window {
            dedupe["coalesceWindowSeconds"] = window.into();
        }
        let mut signature = Value::Null;
        if self.signature_enabled {
            let header = self.signature_header.trim();
            let secret = self.signature_secret.trim();
            if header.is_empty() || (secret.is_empty() && !self.has_secret()) {
                return Err((copy::SECRET_REQUIRED, copy::HEADER_AND_SECRET));
            }
            signature = json!({
                "header": header,
                "encoding": self.signature_encoding,
                "prefix": self.signature_prefix,
            });
            if !secret.is_empty() {
                signature["secret"] = secret.into();
            }
        }
        let mut schedule = json!({
            "type": "webhook",
            "signature": signature,
            "maxDeliveryAgeMinutes": max_age,
            "dedupe": dedupe,
        });
        // Filters that were not edited are left out, so the server keeps them.
        let was_webhook = text(&self.task["schedule"], "type") == Some("webhook");
        if self.filters != saved_filters(&self.task) || !was_webhook {
            let filters: Result<Vec<Value>, _> = self.filters.iter().map(Filter::write).collect();
            schedule["filters"] = filters
                .map_err(|error| (copy::INVALID_FILTER, error))?
                .into();
        }
        Ok(schedule)
    }

    /// The input of `scheduledTasks.upsert`, or the title and the text of what is missing.
    pub fn upsert(&self) -> Result<Value, (&'static str, &'static str)> {
        let (title, prompt) = (self.title.trim(), self.prompt.trim());
        if title.is_empty()
            || prompt.is_empty()
            || self.project_id.is_empty()
            || !self.model.is_object()
        {
            return Err((copy::TASK_INCOMPLETE, copy::INCOMPLETE));
        }
        let schedule = self.schedule()?;
        let workspace = match self.workspace.as_str() {
            "root" => json!({ "type": "root" }),
            "existing_worktree" => {
                let path = self.checkout.trim();
                if path.is_empty() {
                    return Err((copy::CHECKOUT_REQUIRED, copy::CHECKOUT_DETAIL));
                }
                json!({ "type": "existing_worktree", "worktreePath": path })
            }
            _ => json!({
                "type": "worktree",
                "baseRef": Some(self.base_ref.trim()).filter(|it| !it.is_empty()).unwrap_or("main"),
                "startFromOrigin": self.from_origin,
            }),
        };
        let kept = |key: &str, fallback: &str| text(&self.task, key).unwrap_or(fallback).to_owned();
        let mut input = json!({
            "title": title,
            "prompt": prompt,
            "enabled": self.enabled,
            "schedule": schedule,
            "projectId": self.project_id,
            "threadId": Some(&self.thread_id).filter(|it| !it.is_empty()),
            "threadMode": self.thread_mode,
            "workspaceStrategy": workspace,
            "modelSelection": self.model,
            "runtimeMode": kept("runtimeMode", "full-access"),
            "interactionMode": kept("interactionMode", "default"),
            "creationSource": "web",
        });
        if let Some(id) = text(&self.task, "id") {
            input["id"] = id.into();
            input["requireExisting"] = true.into();
        }
        if self.thread_id.is_empty() && text(&self.task, "threadId").is_some() {
            input["unbindThread"] = true.into();
        }
        Ok(input)
    }
}

pub const SCREEN_ID: &str = "S20";
pub const IMPLEMENTED: bool = true;

pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut Window,
    cx: &mut Context<crate::shell::Shell>,
) -> AnyElement {
    shell.view("main", SCREEN_ID, window, cx, |_, cx| {
        ScheduledTasksScreen::new(cx)
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "tests.rs"]
mod tests;
