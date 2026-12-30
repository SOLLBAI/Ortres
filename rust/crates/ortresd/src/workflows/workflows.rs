#![allow(dead_code)]

//! Port of `apps/server/src/workflows/Workflows.ts`: hook ids, typed workflow errors, the
//! `Workflows` service surface, and its `disabled` and `off` implementations.
//!
//! The live engine (`WorkflowEngine.ts`), `WorkflowStore.ts`, the contract workflow types, and
//! the workflow definition runtime are not ported yet; shapes owned by those modules are carried
//! as `serde_json::Value` here, and only the disabled/off services are implemented.

use std::fmt;
use std::sync::Arc;

use futures::StreamExt;
use futures::future::{BoxFuture, FutureExt};
use futures::stream::BoxStream;
use ortres_shared::js_json::number_text;
use rusqlite::ToSql;
use rusqlite::types::Assign;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// `HOOK_PREFIX`: hook ids of workflows start with this; scheduled tasks never do.
pub const HOOK_PREFIX: &str = "wf-";

/// `hookPart`: `encodeURIComponent` then escape `.`, which never appears in either part.
pub fn hook_part(part: &str) -> String {
    let mut encoded = String::with_capacity(part.len());
    for byte in part.bytes() {
        let plain = byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
            );
        if plain {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded.replace('.', "%2E")
}

/// `hookId`: the id of the hook `name` of `workflow`, which its URL and secret are kept by.
pub fn hook_id(workflow: &str, name: &str) -> String {
    format!("{HOOK_PREFIX}{}.{}", hook_part(workflow), hook_part(name))
}

/// `WorkflowNotRegisteredError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowNotRegisteredError {
    pub workflow: String,
    pub version: Option<i64>,
}

impl fmt::Display for WorkflowNotRegisteredError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.version {
            None => write!(
                formatter,
                "No workflow named {} is registered.",
                self.workflow
            ),
            Some(version) => write!(
                formatter,
                "Version {version} of workflow {} is not registered.",
                self.workflow
            ),
        }
    }
}

impl std::error::Error for WorkflowNotRegisteredError {}

/// `WorkflowRunNotFoundError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowRunNotFoundError {
    pub run_id: String,
}

impl fmt::Display for WorkflowRunNotFoundError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "Workflow run {} was not found.", self.run_id)
    }
}

impl std::error::Error for WorkflowRunNotFoundError {}

/// `WorkflowInputError`: `message` is the `problem` verbatim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowInputError {
    pub problem: String,
}

impl fmt::Display for WorkflowInputError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.problem)
    }
}

impl std::error::Error for WorkflowInputError {}

/// `WorkflowHookBusyError`: a hook that started as many runs as it may for now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowHookBusyError {
    pub hook: String,
}

impl fmt::Display for WorkflowHookBusyError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "Hook {} has started as many runs as it may in a minute.",
            self.hook
        )
    }
}

impl std::error::Error for WorkflowHookBusyError {}

/// `WorkflowError`: the union of the four workflow errors, and a defect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkflowError {
    NotRegistered(WorkflowNotRegisteredError),
    RunNotFound(WorkflowRunNotFoundError),
    Input(WorkflowInputError),
    HookBusy(WorkflowHookBusyError),
    /// Not one of them: what TypeScript dies of, such as a stored value that is not JSON.
    Broke(String),
}

impl WorkflowError {
    /// The `_tag` the TS tagged errors carry.
    pub fn tag(&self) -> &'static str {
        match self {
            Self::NotRegistered(_) => "WorkflowNotRegisteredError",
            Self::RunNotFound(_) => "WorkflowRunNotFoundError",
            Self::Input(_) => "WorkflowInputError",
            Self::HookBusy(_) => "WorkflowHookBusyError",
            Self::Broke(_) => "Defect",
        }
    }

    pub fn message(&self) -> String {
        match self {
            Self::NotRegistered(error) => error.to_string(),
            Self::RunNotFound(error) => error.to_string(),
            Self::Input(error) => error.to_string(),
            Self::HookBusy(error) => error.to_string(),
            Self::Broke(message) => message.clone(),
        }
    }
}

impl fmt::Display for WorkflowError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for WorkflowError {}

impl From<WorkflowNotRegisteredError> for WorkflowError {
    fn from(error: WorkflowNotRegisteredError) -> Self {
        Self::NotRegistered(error)
    }
}

impl From<WorkflowRunNotFoundError> for WorkflowError {
    fn from(error: WorkflowRunNotFoundError) -> Self {
        Self::RunNotFound(error)
    }
}

impl From<WorkflowInputError> for WorkflowError {
    fn from(error: WorkflowInputError) -> Self {
        Self::Input(error)
    }
}

impl From<WorkflowHookBusyError> for WorkflowError {
    fn from(error: WorkflowHookBusyError) -> Self {
        Self::HookBusy(error)
    }
}

/// `WorkflowStore.RunParent`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunParent {
    pub run_id: String,
    pub wait: String,
}

/// Text a file may write as a number, such as a channel named by a pull request's. The two are told
/// apart, as in TypeScript: a text column keeps 5 as `5.0`, which is not the channel `"5"`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged, expecting = "Expected a string")]
pub enum WrittenText {
    Text(String),
    Number(f64),
}

impl WrittenText {
    /// What a text column keeps of it.
    pub fn kept(&self) -> String {
        match self {
            Self::Text(text) => text.clone(),
            Self::Number(number) => format!("{number:?}"),
        }
    }
}

/// `String(value)`.
impl fmt::Display for WrittenText {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Text(text) => formatter.write_str(text),
            Self::Number(number) => formatter.write_str(&number_text(*number)),
        }
    }
}

impl From<&str> for WrittenText {
    fn from(text: &str) -> Self {
        Self::Text(text.to_owned())
    }
}

impl ToSql for WrittenText {
    fn to_sql(&self, assign: Assign<'_>) -> rusqlite::Result<()> {
        match self {
            Self::Text(text) => text.to_sql(assign),
            Self::Number(number) => number.to_sql(assign),
        }
    }
}

/// `WorkflowStore.SignalAddress`.
#[derive(Debug, Clone, PartialEq)]
pub enum SignalAddress {
    Run {
        run_id: String,
        wait: String,
    },
    Workflow {
        workflow: String,
        channel: WrittenText,
    },
}

/// `start`'s options argument.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartOptions {
    pub idempotency_key: String,
    pub parent: Option<RunParent>,
    pub version: Option<i64>,
}

/// `signal`'s options argument.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignalOptions {
    pub id: String,
    /// A `Duration.Input`, as the sender wrote it.
    pub ttl: Option<Value>,
}

/// `signal` result: a wake or mail kept for a later wait.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignalOutcome {
    Delivered,
    Buffered,
}

/// `list` filter.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListFilter {
    pub status: Option<String>,
    pub tag: Option<String>,
}

/// `deliver` argument.
#[derive(Debug, Clone, PartialEq)]
pub struct Delivery {
    pub hook_id: String,
    pub token: String,
    pub request: Value,
    pub delivery_id: Option<String>,
}

/// Inline `{ runId }` returned by `start` and `deliver`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartResult {
    pub run_id: String,
}

/// Inline `{ workflow, version }` from `unfinished`. The TypeScript server also ran versions such as
/// 1.5.
#[derive(Debug, Clone, PartialEq)]
pub struct UnfinishedRun {
    pub workflow: String,
    pub version: f64,
}

/// Inline `{ key, value }` from `stored`.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredValue {
    pub key: String,
    pub value: Value,
}

/// Problem text of `refuse` (`Workflows.disabled`).
pub const REFUSE_PROBLEM: &str =
    "This server defines no workflows yet. Add a file to the workflows folder of its T3 home.";

/// `OFF`: the message when workflows are disabled in settings.
pub const OFF: &str = "Workflows are off on this server. Turn them on in its Settings → Labs → Workflows, or without a desktop, set \"workflowsEnabled\": true in userdata/settings.json in its T3 home (~/.t3 by default).";

/// `refuse`: every request on the disabled service fails with `WorkflowInputError`.
pub fn refuse() -> WorkflowError {
    WorkflowInputError {
        problem: REFUSE_PROBLEM.to_string(),
    }
    .into()
}

/// `refuseOff`: every request on the off service fails with `WorkflowInputError { problem: OFF }`.
pub fn refuse_off() -> WorkflowError {
    WorkflowInputError {
        problem: OFF.to_string(),
    }
    .into()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Disabled,
    Off,
}

/// `Workflows` service with nothing registered and no engine behind it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Workflows {
    mode: Mode,
}

impl Workflows {
    /// `disabled`: nothing registered and no engine behind it.
    pub fn disabled() -> Self {
        Self {
            mode: Mode::Disabled,
        }
    }

    /// `off`: workflows are off; every request is refused and a hook answers as one not there.
    pub fn off() -> Self {
        Self { mode: Mode::Off }
    }

    fn refuses(&self) -> bool {
        self.mode == Mode::Off
    }

    fn refusal(&self, operation: &'static str) -> WorkflowError {
        if self.refuses() {
            refuse_off()
        } else if operation == "get" {
            WorkflowRunNotFoundError {
                run_id: String::new(),
            }
            .into()
        } else {
            refuse()
        }
    }

    pub fn start(
        &self,
        _workflow: &str,
        _input: Value,
        _options: StartOptions,
    ) -> Result<StartResult, WorkflowError> {
        Err(self.refusal("start"))
    }

    pub fn signal(
        &self,
        _address: SignalAddress,
        _value: Value,
        _options: SignalOptions,
    ) -> Result<SignalOutcome, WorkflowError> {
        Err(self.refusal("signal"))
    }

    pub fn answer(&self, _run_id: &str, _name: &str, _value: Value) -> Result<(), WorkflowError> {
        Err(self.refusal("answer"))
    }

    pub fn resume(&self, _run_id: &str) -> Result<(), WorkflowError> {
        Err(self.refusal("resume"))
    }

    pub fn cancel(&self, _run_id: &str, _reason: Option<&str>) -> Result<(), WorkflowError> {
        Err(self.refusal("cancel"))
    }

    pub fn get(&self, run_id: &str) -> Result<Value, WorkflowError> {
        if self.refuses() {
            Err(refuse_off())
        } else {
            Err(WorkflowRunNotFoundError {
                run_id: run_id.to_string(),
            }
            .into())
        }
    }

    pub fn list(&self, _filter: Option<ListFilter>) -> Result<Vec<Value>, WorkflowError> {
        if self.refuses() {
            Err(refuse_off())
        } else {
            Ok(Vec::new())
        }
    }

    /// `waitFor`: `Effect.never` on both disabled and off services.
    pub async fn wait_for<F>(&self, _run_id: &str, _done: F) -> Result<Value, WorkflowError>
    where
        F: Fn(&Value) -> bool,
    {
        std::future::pending::<Result<Value, WorkflowError>>().await
    }

    pub fn questions(&self) -> Result<Vec<Value>, WorkflowError> {
        if self.refuses() {
            Err(refuse_off())
        } else {
            Ok(Vec::new())
        }
    }

    pub fn unfinished(&self) -> Vec<UnfinishedRun> {
        Vec::new()
    }

    pub fn hooks(&self) -> Result<Vec<Value>, WorkflowError> {
        if self.refuses() {
            Err(refuse_off())
        } else {
            Ok(Vec::new())
        }
    }

    pub fn deliver(&self, _delivery: Delivery) -> Result<Option<StartResult>, WorkflowError> {
        Ok(None)
    }

    pub fn stored(&self, _prefix: &str) -> Result<Vec<StoredValue>, WorkflowError> {
        if self.refuses() {
            Err(refuse_off())
        } else {
            Ok(Vec::new())
        }
    }

    pub fn store_set(&self, _key: &str, _value: Value) -> Result<(), WorkflowError> {
        Err(self.refusal("storeSet"))
    }

    pub fn store_delete(&self, _key: &str) -> Result<(), WorkflowError> {
        Err(self.refusal("storeDelete"))
    }

    /// `watch`: one initial snapshot then never.
    pub fn watch(&self) -> impl futures::Stream<Item = Value> + Unpin + use<> {
        futures::stream::iter([json!({ "workflows": [], "runs": [], "questions": [] })])
            .chain(futures::stream::pending())
    }

    /// `counts`: one initial zeroed count then never.
    pub fn counts(&self) -> impl futures::Stream<Item = Value> + Unpin + use<> {
        futures::stream::iter([json!({ "needsYou": 0, "active": 0, "total": 0 })])
            .chain(futures::stream::pending())
    }

    pub fn sweep(&self) -> Result<(), WorkflowError> {
        Ok(())
    }
}

pub type Reply<'a, T> = BoxFuture<'a, Result<T, WorkflowError>>;

/// What `waitFor` waits for in a run.
pub type RunPredicate = Arc<dyn Fn(&Value) -> bool + Send + Sync>;

/// The `Workflows` service: what `WorkflowEngine.ts` provides for a set of definitions, and what
/// `WorkflowRuntime.ts` hands on across reloads.
pub trait WorkflowsService: Send + Sync {
    fn start<'a>(
        &'a self,
        workflow: &'a str,
        input: Value,
        options: StartOptions,
    ) -> Reply<'a, StartResult>;
    fn signal<'a>(
        &'a self,
        address: SignalAddress,
        value: Value,
        options: SignalOptions,
    ) -> Reply<'a, SignalOutcome>;
    fn answer<'a>(&'a self, run_id: &'a str, name: &'a str, value: Value) -> Reply<'a, ()>;
    fn resume<'a>(&'a self, run_id: &'a str) -> Reply<'a, ()>;
    fn cancel<'a>(&'a self, run_id: &'a str, reason: Option<&'a str>) -> Reply<'a, ()>;
    fn get<'a>(&'a self, run_id: &'a str) -> Reply<'a, Value>;
    fn list<'a>(&'a self, filter: Option<ListFilter>) -> Reply<'a, Vec<Value>>;
    fn wait_for<'a>(&'a self, run_id: &'a str, done: RunPredicate) -> Reply<'a, Value>;
    fn questions<'a>(&'a self) -> Reply<'a, Vec<Value>>;
    fn unfinished<'a>(&'a self) -> BoxFuture<'a, Vec<UnfinishedRun>>;
    fn hooks<'a>(&'a self) -> Reply<'a, Vec<Value>>;
    fn deliver<'a>(&'a self, delivery: Delivery) -> Reply<'a, Option<StartResult>>;
    fn stored<'a>(&'a self, prefix: &'a str) -> Reply<'a, Vec<StoredValue>>;
    fn store_set<'a>(&'a self, key: &'a str, value: Value) -> Reply<'a, ()>;
    fn store_delete<'a>(&'a self, key: &'a str) -> Reply<'a, ()>;
    fn watch(&self) -> BoxStream<'static, Value>;
    fn counts(&self) -> BoxStream<'static, Value>;
    fn sweep<'a>(&'a self) -> Reply<'a, ()>;
}

impl WorkflowsService for Workflows {
    fn start<'a>(
        &'a self,
        workflow: &'a str,
        input: Value,
        options: StartOptions,
    ) -> Reply<'a, StartResult> {
        std::future::ready(Workflows::start(self, workflow, input, options)).boxed()
    }

    fn signal<'a>(
        &'a self,
        address: SignalAddress,
        value: Value,
        options: SignalOptions,
    ) -> Reply<'a, SignalOutcome> {
        std::future::ready(Workflows::signal(self, address, value, options)).boxed()
    }

    fn answer<'a>(&'a self, run_id: &'a str, name: &'a str, value: Value) -> Reply<'a, ()> {
        std::future::ready(Workflows::answer(self, run_id, name, value)).boxed()
    }

    fn resume<'a>(&'a self, run_id: &'a str) -> Reply<'a, ()> {
        std::future::ready(Workflows::resume(self, run_id)).boxed()
    }

    fn cancel<'a>(&'a self, run_id: &'a str, reason: Option<&'a str>) -> Reply<'a, ()> {
        std::future::ready(Workflows::cancel(self, run_id, reason)).boxed()
    }

    fn get<'a>(&'a self, run_id: &'a str) -> Reply<'a, Value> {
        std::future::ready(Workflows::get(self, run_id)).boxed()
    }

    fn list<'a>(&'a self, filter: Option<ListFilter>) -> Reply<'a, Vec<Value>> {
        std::future::ready(Workflows::list(self, filter)).boxed()
    }

    fn wait_for<'a>(&'a self, run_id: &'a str, done: RunPredicate) -> Reply<'a, Value> {
        Workflows::wait_for(self, run_id, move |run| done(run)).boxed()
    }

    fn questions<'a>(&'a self) -> Reply<'a, Vec<Value>> {
        std::future::ready(Workflows::questions(self)).boxed()
    }

    fn unfinished<'a>(&'a self) -> BoxFuture<'a, Vec<UnfinishedRun>> {
        std::future::ready(Workflows::unfinished(self)).boxed()
    }

    fn hooks<'a>(&'a self) -> Reply<'a, Vec<Value>> {
        std::future::ready(Workflows::hooks(self)).boxed()
    }

    fn deliver<'a>(&'a self, delivery: Delivery) -> Reply<'a, Option<StartResult>> {
        std::future::ready(Workflows::deliver(self, delivery)).boxed()
    }

    fn stored<'a>(&'a self, prefix: &'a str) -> Reply<'a, Vec<StoredValue>> {
        std::future::ready(Workflows::stored(self, prefix)).boxed()
    }

    fn store_set<'a>(&'a self, key: &'a str, value: Value) -> Reply<'a, ()> {
        std::future::ready(Workflows::store_set(self, key, value)).boxed()
    }

    fn store_delete<'a>(&'a self, key: &'a str) -> Reply<'a, ()> {
        std::future::ready(Workflows::store_delete(self, key)).boxed()
    }

    fn watch(&self) -> BoxStream<'static, Value> {
        Workflows::watch(self).boxed()
    }

    fn counts(&self) -> BoxStream<'static, Value> {
        Workflows::counts(self).boxed()
    }

    fn sweep<'a>(&'a self) -> Reply<'a, ()> {
        std::future::ready(Workflows::sweep(self)).boxed()
    }
}

/// `disabled`: exported disabled service value.
pub fn disabled() -> Workflows {
    Workflows::disabled()
}

/// `layerDisabled`: layer supplying the disabled service.
pub fn layer_disabled() -> Workflows {
    disabled()
}

/// `off`: exported off service value.
pub fn off() -> Workflows {
    Workflows::off()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use futures::StreamExt;

    fn start_options() -> StartOptions {
        StartOptions {
            idempotency_key: "k".to_string(),
            parent: None,
            version: None,
        }
    }

    #[test]
    fn hooks_of_different_workflows_never_share_an_id() {
        assert_ne!(hook_id("a.b", "c"), hook_id("a", "b.c"));
        assert_eq!(hook_id("inbound", "push"), "wf-inbound.push");
        assert_eq!(hook_id("a.b", "c"), "wf-a%2Eb.c");
        assert_eq!(hook_id("a", "b.c"), "wf-a.b%2Ec");
        assert_eq!(hook_part("a b/c.d"), "a%20b%2Fc%2Ed");
        assert_eq!(HOOK_PREFIX, "wf-");
    }

    #[test]
    fn error_messages_match_ts() {
        let not_registered = WorkflowNotRegisteredError {
            workflow: "review".to_string(),
            version: None,
        };
        assert_eq!(
            not_registered.to_string(),
            "No workflow named review is registered."
        );
        let versioned = WorkflowNotRegisteredError {
            workflow: "review".to_string(),
            version: Some(2),
        };
        assert_eq!(
            versioned.to_string(),
            "Version 2 of workflow review is not registered."
        );
        assert_eq!(
            WorkflowRunNotFoundError {
                run_id: "run-1".to_string()
            }
            .to_string(),
            "Workflow run run-1 was not found."
        );
        let input = WorkflowInputError {
            problem: "bad input".to_string(),
        };
        assert_eq!(input.to_string(), "bad input");
        assert_eq!(
            WorkflowHookBusyError {
                hook: "wf-inbound.push".to_string()
            }
            .to_string(),
            "Hook wf-inbound.push has started as many runs as it may in a minute."
        );
        assert_eq!(WorkflowError::from(input).tag(), "WorkflowInputError");
    }

    #[test]
    fn disabled_service_refuses_requests_and_returns_empty_collections() {
        let workflows = disabled();
        let error = workflows
            .start("review", json!({}), start_options())
            .unwrap_err();
        assert_eq!(error.tag(), "WorkflowInputError");
        assert_eq!(
            error.message(),
            "This server defines no workflows yet. Add a file to the workflows folder of its T3 home."
        );
        assert!(
            workflows
                .signal(
                    SignalAddress::Run {
                        run_id: "r".into(),
                        wait: "w".into()
                    },
                    json!(null),
                    SignalOptions {
                        id: "s".into(),
                        ttl: None
                    }
                )
                .is_err()
        );
        assert!(workflows.answer("r", "q", json!(null)).is_err());
        assert!(workflows.resume("r").is_err());
        assert!(workflows.cancel("r", None).is_err());
        assert!(workflows.store_set("k", json!(1)).is_err());
        assert!(workflows.store_delete("k").is_err());
        let not_found = workflows.get("run-1").unwrap_err();
        assert_eq!(not_found.tag(), "WorkflowRunNotFoundError");
        assert_eq!(not_found.message(), "Workflow run run-1 was not found.");
        assert!(workflows.list(None).unwrap().is_empty());
        assert!(workflows.questions().unwrap().is_empty());
        assert!(workflows.unfinished().is_empty());
        assert!(workflows.hooks().unwrap().is_empty());
        assert!(workflows.stored("prefix").unwrap().is_empty());
        assert_eq!(
            workflows
                .deliver(Delivery {
                    hook_id: "h".into(),
                    token: "t".into(),
                    request: json!({}),
                    delivery_id: None,
                })
                .unwrap(),
            None
        );
        assert!(workflows.sweep().is_ok());
    }

    #[test]
    fn off_service_refuses_every_request_with_the_off_message() {
        let workflows = off();
        assert_eq!(
            OFF,
            "Workflows are off on this server. Turn them on in its Settings → Labs → Workflows, or without a desktop, set \"workflowsEnabled\": true in userdata/settings.json in its T3 home (~/.t3 by default)."
        );
        for error in [
            workflows
                .start("review", json!({}), start_options())
                .unwrap_err(),
            workflows.answer("r", "q", json!(null)).unwrap_err(),
            workflows.resume("r").unwrap_err(),
            workflows.cancel("r", None).unwrap_err(),
            workflows.get("r").unwrap_err(),
            workflows.list(None).unwrap_err(),
            workflows.questions().unwrap_err(),
            workflows.hooks().unwrap_err(),
            workflows.stored("p").unwrap_err(),
            workflows.store_set("k", json!(1)).unwrap_err(),
            workflows.store_delete("k").unwrap_err(),
        ] {
            assert_eq!(error.tag(), "WorkflowInputError");
            assert_eq!(error.message(), OFF);
        }
        assert_eq!(
            workflows
                .deliver(Delivery {
                    hook_id: "h".into(),
                    token: "t".into(),
                    request: json!({}),
                    delivery_id: None,
                })
                .unwrap(),
            None
        );
        assert!(workflows.sweep().is_ok());
    }

    #[tokio::test]
    async fn watch_and_counts_emit_the_disabled_initial_snapshots() {
        let workflows = disabled();
        let first = workflows.watch().next().await.unwrap();
        assert_eq!(
            first,
            json!({ "workflows": [], "runs": [], "questions": [] })
        );
        let counts = workflows.counts().next().await.unwrap();
        assert_eq!(counts, json!({ "needsYou": 0, "active": 0, "total": 0 }));
    }
}
