//! The `ScheduledTask` records of `packages/contracts/src/scheduledTask.ts`, decoded as its
//! schemas decode them.

use std::fmt;
use std::sync::LazyLock;

use ortres_orchestration::dispatch_mode_limit::{ProviderInteractionMode, RuntimeMode};
use ortres_orchestration::thread_launch_service::ThreadLaunchWorkspaceStrategy;
use ortres_shared::date_parse::date_parse;
use ortres_shared::js_text::js_trim;
use regex::Regex;
use serde::Serialize;
use serde_json::{Map, Value};

use crate::scheduled_tasks::schedule::{
    ScheduledTaskSchedule, WebhookSignature, parse_time_of_day,
};
use crate::settings_models::model_selection;
use crate::settings_plain::trimmed_non_empty;

const MIN_SCHEDULED_TASK_INTERVAL_MS: i64 = 60_000;
const MAX_WEBHOOK_DELIVERY_AGE_MINUTES: i64 = 24 * 60;
const MAX_WEBHOOK_FILTERS: usize = 16;
const PROJECT_TRACKED_FOLDERS_MAX: usize = 128;

/// `ScheduledTaskError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduledTaskError {
    pub message: String,
    pub task_id: Option<String>,
    /// The cause as `Schema.Defect` sends it.
    pub cause: Option<Value>,
}

impl ScheduledTaskError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            task_id: None,
            cause: None,
        }
    }

    #[must_use]
    pub fn task(mut self, task_id: impl Into<String>) -> Self {
        self.task_id = Some(task_id.into());
        self
    }

    #[must_use]
    pub fn cause(mut self, cause: impl Cause) -> Self {
        self.cause = Some(cause.defect());
        self
    }
}

/// What can be behind a [`ScheduledTaskError`], under the name Node's error has.
pub trait Cause {
    fn defect(self) -> Value;
}

impl Cause for rusqlite::Error {
    fn defect(self) -> Value {
        crate::nested_defect::sql_failure(&ortres_store::errors::sqlite_error_cause(&self))
    }
}

impl Cause for ScheduledTaskError {
    fn defect(self) -> Value {
        match self.cause {
            Some(cause) => {
                crate::nested_defect::caused_by("ScheduledTaskError", &self.message, cause)
            }
            None => ortres_protocol::message::error_defect("ScheduledTaskError", &self.message),
        }
    }
}

macro_rules! plain_cause {
    ($($kind:ty),+) => {
        $(impl Cause for $kind {
            fn defect(self) -> Value {
                ortres_protocol::message::error_defect("Error", &self.to_string())
            }
        })+
    };
}
plain_cause!(String, &str, serde_json::Error, getrandom::Error);

impl fmt::Display for ScheduledTaskError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

/// `ScheduledTaskThreadMode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadMode {
    NewThread,
    Continue,
    FreshSession,
}

impl ThreadMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NewThread => "new_thread",
            Self::Continue => "continue",
            Self::FreshSession => "fresh_session",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "new_thread" => Some(Self::NewThread),
            "continue" => Some(Self::Continue),
            "fresh_session" => Some(Self::FreshSession),
            _ => None,
        }
    }
}

/// `ScheduledTaskRunStatus`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Never,
    Running,
    Succeeded,
    Failed,
}

impl RunStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Never => "never",
            Self::Running => "running",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "never" => Some(Self::Never),
            "running" => Some(Self::Running),
            "succeeded" => Some(Self::Succeeded),
            "failed" => Some(Self::Failed),
            _ => None,
        }
    }
}

/// `ScheduledTaskWebhookEndpoint`. `path` and `url` hold the URL token.
#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WebhookEndpoint {
    pub path: String,
    pub url: Option<String>,
    pub has_secret: bool,
}

impl fmt::Debug for WebhookEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebhookEndpoint")
            .field("has_secret", &self.has_secret)
            .finish_non_exhaustive()
    }
}

fn runtime_mode_text<S: serde::Serializer>(
    mode: &RuntimeMode,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(mode.as_str())
}

fn interaction_mode_text<S: serde::Serializer>(
    mode: &ProviderInteractionMode,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(mode.as_str())
}

/// `ScheduledTask`. It serializes to the encoded form.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduledTask {
    pub id: String,
    pub title: String,
    pub prompt: String,
    pub enabled: bool,
    pub schedule: ScheduledTaskSchedule,
    pub project_id: String,
    pub thread_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_mode: Option<ThreadMode>,
    pub workspace_strategy: ThreadLaunchWorkspaceStrategy,
    pub model_selection: Value,
    #[serde(serialize_with = "runtime_mode_text")]
    pub runtime_mode: RuntimeMode,
    #[serde(serialize_with = "interaction_mode_text")]
    pub interaction_mode: ProviderInteractionMode,
    pub created_by: String,
    pub creation_source: String,
    pub created_at: String,
    pub updated_at: String,
    pub next_run_at: Option<String>,
    pub last_run_at: Option<String>,
    pub last_run_status: RunStatus,
    pub last_run_error: Option<String>,
    pub run_count: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub webhook: Option<WebhookEndpoint>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocked_by_policy: Option<String>,
}

/// `scheduledTaskThreadMode`.
pub fn scheduled_task_thread_mode(task: &ScheduledTask) -> ThreadMode {
    task.thread_mode.unwrap_or(if task.thread_id.is_none() {
        ThreadMode::NewThread
    } else {
        ThreadMode::Continue
    })
}

impl ScheduledTask {
    /// `Schema.decodeUnknownEffect(ScheduledTask)`.
    pub fn from_value(value: &Value) -> Option<Self> {
        let object = value.as_object()?;
        Some(Self {
            id: trimmed_non_empty(object.get("id")?)?,
            title: trimmed_non_empty(object.get("title")?)?,
            prompt: trimmed_non_empty(object.get("prompt")?)?,
            enabled: object.get("enabled")?.as_bool()?,
            schedule: decode_schedule(object.get("schedule")?)?,
            project_id: trimmed_non_empty(object.get("projectId")?)?,
            thread_id: nullable(object.get("threadId")?, trimmed_non_empty)?,
            thread_mode: optional(object, "threadMode", |mode| {
                ThreadMode::parse(mode.as_str()?)
            })?,
            workspace_strategy: decode_workspace_strategy(object.get("workspaceStrategy")?)?,
            model_selection: model_selection(object.get("modelSelection")?)?,
            runtime_mode: parse_runtime_mode(object.get("runtimeMode")?.as_str()?)?,
            interaction_mode: parse_interaction_mode(object.get("interactionMode")?.as_str()?)?,
            created_by: actor(object.get("createdBy")?)?,
            creation_source: creation_source(object.get("creationSource")?)?,
            created_at: string(object.get("createdAt")?)?,
            updated_at: string(object.get("updatedAt")?)?,
            next_run_at: nullable(object.get("nextRunAt")?, string)?,
            last_run_at: nullable(object.get("lastRunAt")?, string)?,
            last_run_status: RunStatus::parse(object.get("lastRunStatus")?.as_str()?)?,
            last_run_error: nullable(object.get("lastRunError")?, string)?,
            run_count: object
                .get("runCount")?
                .as_i64()
                .filter(|count| *count >= 0)?,
            webhook: optional(object, "webhook", |webhook| {
                Some(WebhookEndpoint {
                    path: trimmed_non_empty(webhook.get("path")?)?,
                    url: nullable(webhook.get("url")?, trimmed_non_empty)?,
                    has_secret: webhook.get("hasSecret")?.as_bool()?,
                })
            })?,
            blocked_by_policy: optional(object, "blockedByPolicy", string)?,
        })
    }
}

/// An absent key is `Some(None)`; a value the schema refuses is `None`.
fn optional<T>(
    object: &Map<String, Value>,
    key: &str,
    read: impl FnOnce(&Value) -> Option<T>,
) -> Option<Option<T>> {
    match object.get(key) {
        None => Some(None),
        Some(value) => read(value).map(Some),
    }
}

/// `Schema.Int`: any spelling of a safe integer, so `6e4` and `60000.0` too.
fn integer(value: &Value) -> Option<i64> {
    let number = value.as_f64()?;
    (number.fract() == 0.0 && number.abs() <= 9_007_199_254_740_991.0).then_some(number as i64)
}

/// `Schema.NullOr`.
fn nullable<T>(value: &Value, read: impl FnOnce(&Value) -> Option<T>) -> Option<Option<T>> {
    if value.is_null() {
        Some(None)
    } else {
        read(value).map(Some)
    }
}

fn string(value: &Value) -> Option<String> {
    value.as_str().map(str::to_owned)
}

fn literal(value: &Value, literals: &[&str]) -> Option<String> {
    let text = value.as_str()?;
    literals.contains(&text).then(|| text.to_owned())
}

fn actor(value: &Value) -> Option<String> {
    literal(value, &["user", "agent", "system"])
}

fn creation_source(value: &Value) -> Option<String> {
    literal(value, &["web", "mobile", "mcp", "provider", "server"])
}

pub fn parse_runtime_mode(value: &str) -> Option<RuntimeMode> {
    [
        RuntimeMode::ApprovalRequired,
        RuntimeMode::AutoAcceptEdits,
        RuntimeMode::Auto,
        RuntimeMode::FullAccess,
    ]
    .into_iter()
    .find(|mode| mode.as_str() == value)
}

pub fn parse_interaction_mode(value: &str) -> Option<ProviderInteractionMode> {
    [
        ProviderInteractionMode::Plan,
        ProviderInteractionMode::Default,
    ]
    .into_iter()
    .find(|mode| mode.as_str() == value)
}

/// `GitRefName`: trims ASCII whitespace only.
fn git_ref_name(name: &str) -> Option<String> {
    let trimmed = name.trim_matches(['\t', '\n', '\u{b}', '\u{c}', '\r', ' ']);
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn trimmed_text(text: &str) -> Option<String> {
    let trimmed = js_trim(text);
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// `OrchestrationV2ThreadLaunchWorkspaceStrategy`.
fn decode_workspace_strategy(value: &Value) -> Option<ThreadLaunchWorkspaceStrategy> {
    use ThreadLaunchWorkspaceStrategy as Strategy;

    // The optional fields may be absent, never `null`.
    if ["branch", "startFromOrigin", "repositories"]
        .iter()
        .any(|key| value.get(key).is_some_and(Value::is_null))
    {
        return None;
    }
    let mut strategy: Strategy = serde_json::from_value(value.clone()).ok()?;
    match &mut strategy {
        Strategy::Root { branch } => trim_branch(branch)?,
        Strategy::ExistingWorktree {
            worktree_path,
            branch,
        } => {
            *worktree_path = trimmed_text(worktree_path)?;
            trim_branch(branch)?;
        }
        Strategy::Worktree {
            base_ref,
            branch,
            repositories,
            ..
        } => {
            *base_ref = git_ref_name(base_ref)?;
            trim_branch(branch)?;
            if let Some(repositories) = repositories {
                if repositories.len() > PROJECT_TRACKED_FOLDERS_MAX {
                    return None;
                }
                for repository in repositories {
                    repository.path = trimmed_text(&repository.path)?;
                }
            }
        }
    }
    Some(strategy)
}

fn trim_branch(branch: &mut Option<String>) -> Option<()> {
    if let Some(name) = branch {
        *name = git_ref_name(name)?;
    }
    Some(())
}

/// `isIsoWithOffset`.
fn is_iso_with_offset(value: &str) -> bool {
    static PATTERN: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(
            r"^([0-9]{4})-([0-9]{2})-([0-9]{2})T([01][0-9]|2[0-3]):[0-5][0-9](:[0-5][0-9](\.[0-9]+)?)?(Z|[+-][0-9]{2}:[0-9]{2})$",
        )
        .ok()
    });
    let Some(found) = PATTERN.as_ref().and_then(|pattern| pattern.captures(value)) else {
        return false;
    };
    let number = |at: usize| {
        found
            .get(at)
            .and_then(|part| part.as_str().parse::<i64>().ok())
    };
    let (Some(year), Some(month), Some(day)) = (number(1), number(2), number(3)) else {
        return false;
    };
    let (Some(time), Some(year_0000), Some(year_10000)) = (
        date_parse(value),
        date_parse("0000-01-01T00:00:00Z"),
        date_parse("+010000-01-01T00:00:00Z"),
    ) else {
        return false;
    };
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    time >= year_0000 && time < year_10000 && day >= 1 && day <= days
}

/// `isWebhookDedupeTemplate`.
fn is_webhook_dedupe_template(template: &str) -> bool {
    static PLACEHOLDERS: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(r"\{\{\s*(?:(?:body|headers|query)(?:\.[^{}.\s]+)*|request)\s*\}\}").ok()
    });
    let Some(placeholders) = PLACEHOLDERS.as_ref() else {
        return false;
    };
    let remainder = placeholders.replace_all(template, "");
    placeholders.is_match(template) && !remainder.contains("{{") && !remainder.contains("}}")
}

/// `ScheduledTaskWebhookDedupe`, keeping only its own keys.
fn decode_dedupe(value: &Value) -> Option<Value> {
    let object = value.as_object()?;
    let mut decoded = Map::new();
    for key in ["replayKey", "coalesceKey"] {
        if let Some(template) = object.get(key) {
            let template = template.as_str()?;
            if !is_webhook_dedupe_template(template) {
                return None;
            }
            decoded.insert(key.to_owned(), Value::from(template));
        }
    }
    if let Some(window) = object.get("coalesceWindowSeconds") {
        let window = integer(window).filter(|seconds| (10..=3600).contains(seconds))?;
        decoded.insert("coalesceWindowSeconds".to_owned(), Value::from(window));
    }
    Some(Value::Object(decoded))
}

/// `ScheduledTaskWebhookFilter`, keeping only its own keys.
fn decode_filter(value: &Value) -> Option<Value> {
    let object = value.as_object()?;
    let path = trimmed_non_empty(object.get("path")?)?;
    let root = path.split('.').next().unwrap_or_default();
    if !matches!(root, "body" | "headers" | "query") {
        return None;
    }
    let op = object.get("op")?.as_str()?;
    let mut decoded = Map::new();
    decoded.insert("path".to_owned(), Value::from(path));
    decoded.insert("op".to_owned(), Value::from(op));
    match op {
        "equals" | "notEquals" | "startsWith" => {
            let value = object.get("value")?.as_str()?;
            decoded.insert("value".to_owned(), Value::from(value));
        }
        "in" => {
            let items = object.get("value")?.as_array()?;
            // `/^[^,\s](?:[^,]*[^,\s])?$/`.
            let plain = |item: &Value| {
                item.as_str().is_some_and(|text| {
                    !text.is_empty() && !text.contains(',') && js_trim(text) == text
                })
            };
            if items.is_empty() || !items.iter().all(plain) {
                return None;
            }
            decoded.insert("value".to_owned(), Value::Array(items.clone()));
        }
        "exists" => {}
        _ => return None,
    }
    Some(Value::Object(decoded))
}

fn decode_filters(value: &Value) -> Option<Vec<Value>> {
    let filters = value.as_array()?;
    if filters.len() > MAX_WEBHOOK_FILTERS {
        return None;
    }
    filters.iter().map(decode_filter).collect()
}

fn decode_signature(value: &Value) -> Option<WebhookSignature> {
    let encoding = value.get("encoding")?.as_str()?;
    if !matches!(encoding, "hex" | "base64") {
        return None;
    }
    Some(WebhookSignature {
        header: trimmed_non_empty(value.get("header")?)?,
        encoding: encoding.to_owned(),
        prefix: value.get("prefix")?.as_str()?.to_owned(),
    })
}

fn delivery_age(value: &Value) -> Option<i64> {
    integer(value).filter(|minutes| (1..=MAX_WEBHOOK_DELIVERY_AGE_MINUTES).contains(minutes))
}

/// `ScheduledTaskSchedule`.
pub fn decode_schedule(value: &Value) -> Option<ScheduledTaskSchedule> {
    let object = value.as_object()?;
    match object.get("type")?.as_str()? {
        "interval" => Some(ScheduledTaskSchedule::Interval {
            every_ms: integer(object.get("everyMs")?).filter(|every| *every > 0)?,
        }),
        "fixed_time" => {
            let time_of_day = trimmed_non_empty(object.get("timeOfDay")?)?;
            parse_time_of_day(&time_of_day)?;
            Some(ScheduledTaskSchedule::FixedTime {
                time_of_day,
                weekdays: optional(object, "weekdays", |days| {
                    days.as_array()?
                        .iter()
                        .map(|day| integer(day).filter(|day| (0..=6).contains(day)))
                        .collect()
                })?,
            })
        }
        "once" => Some(ScheduledTaskSchedule::Once {
            run_at: trimmed_non_empty(object.get("runAt")?)
                .filter(|run_at| is_iso_with_offset(run_at))?,
        }),
        "webhook" => Some(ScheduledTaskSchedule::Webhook {
            signature: nullable(object.get("signature")?, decode_signature)?,
            max_delivery_age_minutes: optional(object, "maxDeliveryAgeMinutes", |age| {
                nullable(age, delivery_age)
            })?,
            dedupe: optional(object, "dedupe", decode_dedupe)?,
            filters: optional(object, "filters", decode_filters)?,
        }),
        _ => None,
    }
}

/// The signature of `ScheduledTaskUpsertSchedule`: what is stored, plus where the secret is from.
#[derive(Clone, PartialEq, Eq)]
pub struct UpsertSignature {
    pub signature: WebhookSignature,
    pub secret: Option<String>,
    pub secret_ref: Option<String>,
}

impl fmt::Debug for UpsertSignature {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UpsertSignature")
            .field("signature", &self.signature)
            .finish_non_exhaustive()
    }
}

/// `ScheduledTaskUpsertSchedule`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpsertSchedule {
    /// `interval`, `fixed_time` or `once`, which are saved as they come.
    Timed(ScheduledTaskSchedule),
    Webhook {
        signature: Option<UpsertSignature>,
        max_delivery_age_minutes: Option<i64>,
        dedupe: Option<Value>,
        filters: Option<Vec<Value>>,
    },
}

pub fn decode_upsert_schedule(value: &Value) -> Option<UpsertSchedule> {
    let object = value.as_object()?;
    if object.get("type")?.as_str()? != "webhook" {
        let schedule = decode_schedule(value)?;
        let too_often = matches!(
            schedule,
            ScheduledTaskSchedule::Interval { every_ms } if every_ms < MIN_SCHEDULED_TASK_INTERVAL_MS
        );
        return (!too_often).then_some(UpsertSchedule::Timed(schedule));
    }
    let signature = optional(object, "signature", |signature| {
        nullable(signature, |signature| {
            let fields = signature.as_object()?;
            Some(UpsertSignature {
                signature: decode_signature(signature)?,
                secret: optional(fields, "secret", trimmed_non_empty)?,
                secret_ref: optional(fields, "secretRef", trimmed_non_empty)?,
            })
        })
    })?;
    Some(UpsertSchedule::Webhook {
        signature: signature.flatten(),
        max_delivery_age_minutes: optional(object, "maxDeliveryAgeMinutes", |age| {
            nullable(age, delivery_age)
        })?
        .flatten(),
        dedupe: optional(object, "dedupe", decode_dedupe)?,
        filters: optional(object, "filters", decode_filters)?,
    })
}

/// `ScheduledTaskUpsertInput`.
#[derive(Debug, Clone, PartialEq)]
pub struct ScheduledTaskUpsertInput {
    pub id: Option<String>,
    pub require_existing: bool,
    pub command_id: Option<String>,
    pub title: String,
    pub prompt: String,
    pub enabled: bool,
    pub schedule: UpsertSchedule,
    pub project_id: String,
    /// Absent and `null` mean the same: keep the stored thread.
    pub thread_id: Option<String>,
    pub unbind_thread: bool,
    pub thread_mode: Option<ThreadMode>,
    pub workspace_strategy: ThreadLaunchWorkspaceStrategy,
    pub model_selection: Value,
    pub runtime_mode: RuntimeMode,
    pub interaction_mode: ProviderInteractionMode,
    pub created_by: Option<String>,
    pub creation_source: Option<String>,
}

impl ScheduledTaskUpsertInput {
    /// `Schema.decodeUnknownEffect(ScheduledTaskUpsertInput)`.
    pub fn from_value(value: &Value) -> Option<Self> {
        let object = value.as_object()?;
        let boolean = |value: &Value| value.as_bool();
        Some(Self {
            id: optional(object, "id", trimmed_non_empty)?,
            require_existing: optional(object, "requireExisting", boolean)?.unwrap_or(false),
            command_id: optional(object, "commandId", trimmed_non_empty)?,
            title: trimmed_non_empty(object.get("title")?)?,
            prompt: trimmed_non_empty(object.get("prompt")?)?,
            enabled: object.get("enabled")?.as_bool()?,
            schedule: decode_upsert_schedule(object.get("schedule")?)?,
            project_id: trimmed_non_empty(object.get("projectId")?)?,
            thread_id: optional(object, "threadId", |id| nullable(id, trimmed_non_empty))?
                .flatten(),
            unbind_thread: optional(object, "unbindThread", boolean)?.unwrap_or(false),
            thread_mode: optional(object, "threadMode", |mode| {
                ThreadMode::parse(mode.as_str()?)
            })?,
            workspace_strategy: decode_workspace_strategy(object.get("workspaceStrategy")?)?,
            model_selection: model_selection(object.get("modelSelection")?)?,
            runtime_mode: parse_runtime_mode(object.get("runtimeMode")?.as_str()?)?,
            interaction_mode: parse_interaction_mode(object.get("interactionMode")?.as_str()?)?,
            created_by: optional(object, "createdBy", actor)?,
            creation_source: optional(object, "creationSource", creation_source)?,
        })
    }
}
