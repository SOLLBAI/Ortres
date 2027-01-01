//! The engine while Node runs the threads: Node executes and writes the runs, and this reads them.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::FutureExt;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use ortres_forge::node_calls::NodeCalls;
use ortres_orchestration::sql_client::{Clock, SqlClient};
use serde_json::{Value, json};

use super::reader::Reader;
use super::{Registered, lock};
use crate::pull_request::pull_request_service::pull_request_merge_event::Sleep;
use crate::workflows::host::bodies::ask_until;
use crate::workflows::host::remote::RemoteDefinition;
use crate::workflows::host::wire;
use crate::workflows::step_services::{KeyValues, layer_key_values};
use crate::workflows::workflow_runtime::{Definition, Engine, RunningEngine};
use crate::workflows::workflow_store::{self, WorkflowStore, json_value};
use crate::workflows::workflows::{
    Delivery, ListFilter, Reply, RunPredicate, SignalAddress, SignalOptions, SignalOutcome,
    StartOptions, StartResult, StoredValue, UnfinishedRun, WorkflowError, WorkflowInputError,
    WorkflowsService,
};

/// A cancel waits for steps under way, and nobody but the user gives up on it.
const CALL: Duration = Duration::from_secs(60 * 60);
const BUILD: Duration = Duration::from_secs(5 * 60);
const UNCONFIRMED: &str = "The server did not confirm the change to the workflow run. Look at the run before trying again.";

/// Where Node tells of the runs it changed.
#[derive(Clone, Default)]
pub struct RunFeed(Arc<Mutex<Option<WorkflowStore>>>);

impl RunFeed {
    pub fn changed(&self, run_ids: &[String]) {
        if let Some(store) = lock(&self.0).as_ref() {
            for run_id in run_ids {
                store.tell_changed(run_id);
            }
        }
    }
}

pub struct NodeEngine {
    pub node: Arc<NodeCalls>,
    pub sql: SqlClient,
    pub clock: Clock,
    pub sleep: Sleep,
    pub feed: RunFeed,
}

fn unconfirmed(problem: impl Into<String>) -> WorkflowError {
    WorkflowInputError {
        problem: problem.into(),
    }
    .into()
}

impl Engine<RemoteDefinition> for NodeEngine {
    fn build(
        &self,
        definitions: Vec<RemoteDefinition>,
        _before: Option<Vec<RemoteDefinition>>,
    ) -> BoxFuture<'static, Result<Arc<dyn RunningEngine>, String>> {
        let ids: Vec<String> = definitions.iter().map(|one| one.id().to_owned()).collect();
        let registered = definitions
            .into_iter()
            .map(|one| Registered {
                name: one.name().to_owned(),
                version: one.version(),
                definition: Arc::new(one),
            })
            .collect();
        let store = workflow_store::make(self.sql.clone(), Arc::clone(&self.clock), None);
        // Before the engine is there, so that its first change is heard of.
        *lock(&self.feed.0) = Some(store.clone());
        let key_values = layer_key_values(self.sql.clone(), Arc::clone(&self.clock));
        let reader = Arc::new(Reader::new(registered, store, Arc::clone(&self.sleep)));
        let node = Arc::clone(&self.node);
        async move {
            let payload = json!({ "definitions": ids });
            let built = ask_until(&node, "workflowBuild", payload, BUILD).await;
            let built = built.ok_or("The server did not answer.")?;
            if let Some(error) = built["error"].as_str() {
                return Err(error.to_owned());
            }
            Ok(Arc::new(Built(Arc::new(NodeRuns {
                node,
                reader,
                key_values,
            }))) as Arc<dyn RunningEngine>)
        }
        .boxed()
    }
}

struct Built(Arc<NodeRuns>);

impl RunningEngine for Built {
    fn service(&self) -> Arc<dyn WorkflowsService> {
        self.0.clone()
    }

    fn close(&self) -> BoxFuture<'static, ()> {
        let runs = Arc::clone(&self.0);
        async move {
            runs.reader.scope.close().await;
            if let Err(error) = runs.node.call("workflowClose", json!({}), CALL).await {
                tracing::warn!(?error, "The workflow engine was not closed");
            }
        }
        .boxed()
    }
}

struct NodeRuns {
    node: Arc<NodeCalls>,
    reader: Arc<Reader>,
    key_values: KeyValues,
}

impl NodeRuns {
    async fn call(&self, method: &str, args: Value) -> Result<Value, WorkflowError> {
        let payload = json!({ "method": method, "args": args });
        let answer = self.node.call("workflowCall", payload, CALL).await;
        let mut answer = answer.map_err(|_| unconfirmed(UNCONFIRMED))?;
        match answer.get("error") {
            Some(error) => Err(wire::error_of(error)),
            None => Ok(answer["value"].take()),
        }
    }

    fn change<'a>(&'a self, method: &'static str, args: Value) -> Reply<'a, ()> {
        async move { self.call(method, args).await.map(drop) }.boxed()
    }
}

fn run_of(answer: &Value) -> Result<StartResult, WorkflowError> {
    let run_id = wire::text(answer, "runId").ok_or_else(|| unconfirmed(UNCONFIRMED))?;
    Ok(StartResult { run_id })
}

impl WorkflowsService for NodeRuns {
    fn start<'a>(
        &'a self,
        workflow: &'a str,
        input: Value,
        options: StartOptions,
    ) -> Reply<'a, StartResult> {
        let mut args = json!({
            "workflow": workflow,
            "input": input,
            "options": { "idempotencyKey": options.idempotency_key },
        });
        if let Some(parent) = options.parent {
            args["options"]["parent"] = json!({ "runId": parent.run_id, "wait": parent.wait });
        }
        if let Some(version) = options.version {
            args["options"]["version"] = json!(version);
        }
        async move { run_of(&self.call("start", args).await?) }.boxed()
    }

    fn signal<'a>(
        &'a self,
        address: SignalAddress,
        value: Value,
        options: SignalOptions,
    ) -> Reply<'a, SignalOutcome> {
        let mut args = json!({
            "address": wire::address_value(&address),
            "value": value,
            "options": { "id": options.id },
        });
        if let Some(ttl) = options.ttl {
            args["options"]["ttl"] = ttl;
        }
        async move {
            Ok(if self.call("signal", args).await? == "delivered" {
                SignalOutcome::Delivered
            } else {
                SignalOutcome::Buffered
            })
        }
        .boxed()
    }

    fn answer<'a>(&'a self, run_id: &'a str, name: &'a str, value: Value) -> Reply<'a, ()> {
        let args = json!({ "runId": run_id, "name": name, "value": value });
        self.change("answer", args)
    }

    fn resume<'a>(&'a self, run_id: &'a str) -> Reply<'a, ()> {
        self.change("resume", json!({ "runId": run_id }))
    }

    fn cancel<'a>(&'a self, run_id: &'a str, reason: Option<&'a str>) -> Reply<'a, ()> {
        let mut args = json!({ "runId": run_id });
        if let Some(reason) = reason {
            args["reason"] = json!(reason);
        }
        self.change("cancel", args)
    }

    fn get<'a>(&'a self, run_id: &'a str) -> Reply<'a, Value> {
        async move { self.reader.detail(run_id).await.map_err(Into::into) }.boxed()
    }

    fn list<'a>(&'a self, filter: Option<ListFilter>) -> Reply<'a, Vec<Value>> {
        async move { self.reader.list(filter).await.map_err(Into::into) }.boxed()
    }

    fn wait_for<'a>(&'a self, run_id: &'a str, done: RunPredicate) -> Reply<'a, Value> {
        async move {
            let waited = self.reader.wait_while_open(run_id, done).await;
            waited.map_err(Into::into)
        }
        .boxed()
    }

    fn questions<'a>(&'a self) -> Reply<'a, Vec<Value>> {
        async move { self.reader.questions().await.map_err(Into::into) }.boxed()
    }

    fn unfinished<'a>(&'a self) -> BoxFuture<'a, Vec<UnfinishedRun>> {
        self.reader.unfinished_or_none().boxed()
    }

    fn hooks<'a>(&'a self) -> Reply<'a, Vec<Value>> {
        async move {
            let hooks = self.call("hooks", json!({})).await?;
            Ok(hooks.as_array().cloned().unwrap_or_default())
        }
        .boxed()
    }

    fn deliver<'a>(&'a self, delivery: Delivery) -> Reply<'a, Option<StartResult>> {
        let mut args = json!({
            "hookId": delivery.hook_id,
            "token": delivery.token,
            "request": delivery.request,
        });
        if let Some(id) = delivery.delivery_id {
            args["deliveryId"] = json!(id);
        }
        async move {
            let run = self.call("deliver", args).await?;
            if run.is_null() {
                return Ok(None);
            }
            run_of(&run).map(Some)
        }
        .boxed()
    }

    fn stored<'a>(&'a self, prefix: &'a str) -> Reply<'a, Vec<StoredValue>> {
        async move {
            let broke = |error: rusqlite::Error| unconfirmed(error.to_string());
            let entries = self.key_values.list(prefix).await.map_err(broke)?;
            (entries.into_iter())
                .map(|(key, value)| {
                    let value = json_value(&value).map_err(broke)?;
                    Ok(StoredValue { key, value })
                })
                .collect()
        }
        .boxed()
    }

    fn store_set<'a>(&'a self, key: &'a str, value: Value) -> Reply<'a, ()> {
        self.change("storeSet", json!({ "key": key, "value": value }))
    }

    fn store_delete<'a>(&'a self, key: &'a str) -> Reply<'a, ()> {
        self.change("storeDelete", json!({ "key": key }))
    }

    fn watch(&self) -> BoxStream<'static, Value> {
        self.reader.watch()
    }

    fn counts(&self) -> BoxStream<'static, Value> {
        self.reader.counts()
    }

    fn sweep<'a>(&'a self) -> Reply<'a, ()> {
        self.change("sweep", json!({}))
    }
}
