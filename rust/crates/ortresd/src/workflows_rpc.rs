//! The nine `workflows.*` handlers of `apps/server/src/ws.ts`, over the service in
//! `workflows/host`, and what they share.

use std::sync::Arc;

use futures::future::FutureExt;
use futures::stream::{self, StreamExt};
use ortres_protocol::{Failure, Router};
use serde::Serialize;
use serde_json::{Value, json};

use crate::methods::{Deferred, hand_back_because, require_scope};
use crate::workflows::host::{Hosted, WORKFLOWS};
use crate::workflows::workflows::WorkflowError;
use crate::{
    workflows_answer, workflows_cancel, workflows_counts, workflows_delete_definition,
    workflows_get, workflows_get_definition, workflows_resume, workflows_save_definition,
    workflows_subscribe,
};

const OPERATE: &str = "orchestration:operate";
const READ: &str = "orchestration:read";
const UNARY: [(&str, &str); 7] = [
    ("workflows.answer", OPERATE),
    ("workflows.cancel", OPERATE),
    ("workflows.deleteDefinition", "terminal:operate"),
    ("workflows.get", READ),
    ("workflows.getDefinition", "filesystem:read"),
    ("workflows.resume", OPERATE),
    ("workflows.saveDefinition", "terminal:operate"),
];
const COUNTS: &str = "workflows.counts";
const SUBSCRIBE: &str = "workflows.subscribe";

pub fn handles(tag: &str) -> bool {
    [COUNTS, SUBSCRIBE].contains(&tag) || UNARY.iter().any(|(method, _)| *method == tag)
}

/// Whether ortresd may answer this request: only an input Node's schema takes.
pub fn is_local(tag: &str, payload: &Value) -> bool {
    match tag {
        "workflows.answer" => workflows_answer::is_valid_input(payload),
        "workflows.cancel" => workflows_cancel::is_valid_input(payload),
        COUNTS => workflows_counts::is_valid_input(payload),
        "workflows.deleteDefinition" => workflows_delete_definition::is_valid_input(payload),
        "workflows.get" => workflows_get::is_valid_input(payload),
        "workflows.getDefinition" => workflows_get_definition::is_valid_input(payload),
        "workflows.resume" => workflows_resume::is_valid_input(payload),
        "workflows.saveDefinition" => workflows_save_definition::is_valid_input(payload),
        SUBSCRIBE => workflows_subscribe::is_valid_input(payload),
        _ => false,
    }
}

/// Until Node asked ortresd to serve workflows, a request is Node's.
fn hosted() -> Result<Hosted, Failure> {
    WORKFLOWS
        .get()
        .ok_or_else(|| hand_back_because(Deferred::Db))
}

pub fn routes(mut router: Router, scopes: &Arc<Vec<String>>) -> Router {
    for (tag, scope) in UNARY {
        let scopes = Arc::clone(scopes);
        router = router.unary(tag, move |payload, _| {
            let scopes = Arc::clone(&scopes);
            async move {
                require_scope(&scopes, scope)?;
                let hosted = hosted()?;
                let answered = hosted.run(async move |gate| match tag {
                    "workflows.answer" => workflows_answer::answer(&payload, &gate).await,
                    "workflows.cancel" => workflows_cancel::answer(&payload, &gate).await,
                    "workflows.deleteDefinition" => {
                        workflows_delete_definition::answer(&payload, &gate).await
                    }
                    "workflows.get" => workflows_get::answer(&payload, &gate).await,
                    "workflows.getDefinition" => workflows_get_definition::answer(&gate).await,
                    "workflows.resume" => workflows_resume::answer(&payload, &gate).await,
                    _ => workflows_save_definition::answer(&payload, &gate).await,
                });
                answered.await?
            }
            .boxed()
        });
    }
    for tag in [COUNTS, SUBSCRIBE] {
        let scopes = Arc::clone(scopes);
        router = router.stream(tag, move |_, _| {
            let hosted = require_scope(&scopes, READ).and_then(|()| hosted());
            match hosted {
                Ok(hosted) if tag == COUNTS => workflows_counts::subscribe(&hosted.gate),
                Ok(hosted) => workflows_subscribe::subscribe(&hosted.gate),
                Err(failure) => stream::once(async { Err(failure) }).boxed(),
            }
        });
    }
    router
}

/// `toWorkflowRequestError`, encoded.
pub fn request_error(error: WorkflowError) -> Failure {
    match error {
        WorkflowError::Broke(message) => Failure::Die(json!(message)),
        error => Failure::Fail(json!({
            "_tag": "WorkflowRequestError",
            "message": error.message(),
        })),
    }
}

pub fn string<'a>(payload: &'a Value, key: &str) -> Option<&'a str> {
    payload.get(key)?.as_str()
}

/// `Schema.optional(Schema.String)`: `None` for what is neither absent nor a string.
pub fn optional_string<'a>(payload: &'a Value, key: &str) -> Option<Option<&'a str>> {
    match payload.get(key) {
        None => Some(None),
        Some(value) => value.as_str().map(Some),
    }
}

/// For a payload `is_valid_input` refuses.
pub fn refused_input() -> Failure {
    hand_back_because(Deferred::Gate)
}

/// Never hands back: the change may have been made by now.
pub fn encoded(result: impl Serialize) -> Result<Value, Failure> {
    serde_json::to_value(result).map_err(|error| Failure::Die(json!(error.to_string())))
}

/// Node's recordings and the services that stand for the three servers they were made on: `off`
/// (workflows off), `empty` (on, no definitions) and `loaded` (on, `greet.ts`).
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
pub mod golden {
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    use futures::future::{BoxFuture, FutureExt};
    use futures::stream::{BoxStream, StreamExt};
    use ortres_protocol::Failure;
    use ortres_protocol::server::ChunkStream;
    use pretty_assertions::assert_eq;
    use serde_json::{Value, json};

    use crate::workflows::workflow_runtime::{
        Gate, WorkflowDefinitionChangeResult, WorkflowDefinitionFiles, WorkflowDefinitionProblem,
        WorkflowDefinitions, gate,
    };
    use crate::workflows::workflows::{
        Delivery, ListFilter, Reply, RunPredicate, SignalAddress, SignalOptions, SignalOutcome,
        StartOptions, StartResult, StoredValue, UnfinishedRun, WorkflowRunNotFoundError, Workflows,
        WorkflowsService,
    };

    /// Each case with the line Node answered it with.
    pub fn recorded(method: &str) -> Vec<(Value, String)> {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/golden")
            .join(format!("workflows.{method}"));
        let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap();
        let cases: Vec<Value> = serde_json::from_str(&read("cases.json")).unwrap();
        let lines: Vec<String> = read("node.ndjson").lines().map(str::to_string).collect();
        assert!(!cases.is_empty());
        assert_eq!(cases.len(), lines.len(), "golden cases");
        cases.into_iter().zip(lines).collect()
    }

    pub fn server(case: &Value) -> &str {
        case["name"].as_str().unwrap().split('-').next().unwrap()
    }

    pub fn check(case: &Value, line: &str, exit: Value) {
        let answered = json!({
            "name": case["name"],
            "method": case["method"],
            "payload": case["payload"],
            "exit": exit,
        });
        assert_eq!(answered.to_string(), line, "{}", case["name"]);
    }

    pub fn exit(result: Result<Value, Failure>) -> Value {
        match result {
            // The recorder writes a void result as an `exit` without `ok`.
            Ok(Value::Null) => json!({}),
            Ok(value) => json!({ "ok": value }),
            Err(Failure::Fail(error)) => json!({ "err": {
                "_id": "Cause",
                "reasons": [{ "_tag": "Fail", "error": error }],
            } }),
            Err(Failure::Die(defect)) => panic!("defect {defect}"),
        }
    }

    /// The exit of a stream that sent one chunk and stays open.
    pub async fn open_stream_exit(mut chunks: ChunkStream) -> Value {
        let first = chunks.next().await.expect("a chunk").expect("no failure");
        assert!(
            chunks.next().now_or_never().is_none(),
            "the stream stays open"
        );
        json!({ "ok": { "chunks": first } })
    }

    /// The real gate, never turned on.
    pub fn off() -> (Gate, PathBuf) {
        let directory = std::env::temp_dir().join("home").join("workflows");
        let gate = gate(
            Arc::new(|| std::future::ready(Err(String::new())).boxed()),
            directory.clone(),
        );
        (gate, directory)
    }

    /// The engine with `greet.ts` loaded, asked about a run it does not have.
    pub struct Loaded {
        pub calls: Mutex<Vec<Value>>,
        pub watched: Value,
        rest: Workflows,
    }

    impl Loaded {
        pub fn new(watched: Value) -> Self {
            Self {
                calls: Mutex::default(),
                watched,
                rest: Workflows::disabled(),
            }
        }

        fn called(&self, call: Value) {
            self.calls.lock().unwrap().push(call);
        }
    }

    fn not_found<'a, T: Send + 'a>(run_id: &str) -> Reply<'a, T> {
        let error = WorkflowRunNotFoundError {
            run_id: run_id.to_string(),
        };
        std::future::ready(Err(error.into())).boxed()
    }

    impl WorkflowsService for Loaded {
        fn start<'a>(
            &'a self,
            workflow: &'a str,
            input: Value,
            options: StartOptions,
        ) -> Reply<'a, StartResult> {
            WorkflowsService::start(&self.rest, workflow, input, options)
        }

        fn signal<'a>(
            &'a self,
            address: SignalAddress,
            value: Value,
            options: SignalOptions,
        ) -> Reply<'a, SignalOutcome> {
            WorkflowsService::signal(&self.rest, address, value, options)
        }

        fn answer<'a>(&'a self, run_id: &'a str, name: &'a str, value: Value) -> Reply<'a, ()> {
            self.called(json!(["answer", run_id, name, value]));
            std::future::ready(Ok(())).boxed()
        }

        fn resume<'a>(&'a self, run_id: &'a str) -> Reply<'a, ()> {
            self.called(json!(["resume", run_id]));
            not_found(run_id)
        }

        fn cancel<'a>(&'a self, run_id: &'a str, reason: Option<&'a str>) -> Reply<'a, ()> {
            self.called(json!(["cancel", run_id, reason]));
            not_found(run_id)
        }

        fn get<'a>(&'a self, run_id: &'a str) -> Reply<'a, Value> {
            self.called(json!(["get", run_id]));
            not_found(run_id)
        }

        fn list<'a>(&'a self, filter: Option<ListFilter>) -> Reply<'a, Vec<Value>> {
            WorkflowsService::list(&self.rest, filter)
        }

        fn wait_for<'a>(&'a self, run_id: &'a str, done: RunPredicate) -> Reply<'a, Value> {
            WorkflowsService::wait_for(&self.rest, run_id, done)
        }

        fn questions<'a>(&'a self) -> Reply<'a, Vec<Value>> {
            WorkflowsService::questions(&self.rest)
        }

        fn unfinished<'a>(&'a self) -> BoxFuture<'a, Vec<UnfinishedRun>> {
            WorkflowsService::unfinished(&self.rest)
        }

        fn hooks<'a>(&'a self) -> Reply<'a, Vec<Value>> {
            WorkflowsService::hooks(&self.rest)
        }

        fn deliver<'a>(&'a self, delivery: Delivery) -> Reply<'a, Option<StartResult>> {
            WorkflowsService::deliver(&self.rest, delivery)
        }

        fn stored<'a>(&'a self, prefix: &'a str) -> Reply<'a, Vec<StoredValue>> {
            WorkflowsService::stored(&self.rest, prefix)
        }

        fn store_set<'a>(&'a self, key: &'a str, value: Value) -> Reply<'a, ()> {
            WorkflowsService::store_set(&self.rest, key, value)
        }

        fn store_delete<'a>(&'a self, key: &'a str) -> Reply<'a, ()> {
            WorkflowsService::store_delete(&self.rest, key)
        }

        fn watch(&self) -> BoxStream<'static, Value> {
            futures::stream::iter([self.watched.clone()])
                .chain(futures::stream::pending())
                .boxed()
        }

        fn counts(&self) -> BoxStream<'static, Value> {
            WorkflowsService::counts(&self.rest)
        }

        fn sweep<'a>(&'a self) -> Reply<'a, ()> {
            WorkflowsService::sweep(&self.rest)
        }
    }

    /// Definition files that answer what they are given.
    pub struct Files {
        pub read: WorkflowDefinitionFiles,
        pub change: WorkflowDefinitionChangeResult,
        pub calls: Mutex<Vec<Value>>,
    }

    impl Default for Files {
        fn default() -> Self {
            Self {
                read: WorkflowDefinitionFiles {
                    directory: "<home>/workflows".to_string(),
                    single: false,
                    files: Vec::new(),
                    problems: Vec::new(),
                    revision: 0,
                    problem: None,
                },
                change: WorkflowDefinitionChangeResult {
                    changed: true,
                    problems: Vec::new(),
                },
                calls: Mutex::default(),
            }
        }
    }

    impl Files {
        /// A change that is not made, for one problem.
        pub fn refusing(message: &str, file: Option<&str>, line: Option<u64>) -> Self {
            let mut files = Self::default();
            files.change.changed = false;
            files.change.problems = vec![WorkflowDefinitionProblem {
                message: message.to_string(),
                file: file.map(str::to_string),
                line,
            }];
            files
        }
    }

    impl WorkflowDefinitions for Files {
        fn read<'a>(&'a self) -> BoxFuture<'a, WorkflowDefinitionFiles> {
            std::future::ready(self.read.clone()).boxed()
        }

        fn save<'a>(
            &'a self,
            name: &'a str,
            source: &'a str,
        ) -> BoxFuture<'a, WorkflowDefinitionChangeResult> {
            self.calls
                .lock()
                .unwrap()
                .push(json!(["save", name, source]));
            std::future::ready(self.change.clone()).boxed()
        }

        fn remove<'a>(&'a self, name: &'a str) -> BoxFuture<'a, WorkflowDefinitionChangeResult> {
            self.calls.lock().unwrap().push(json!(["remove", name]));
            std::future::ready(self.change.clone()).boxed()
        }
    }
}
