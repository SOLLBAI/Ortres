//! Workflow code runs in Node; its runs are this process's. One pass over a body is a job there,
//! which asks here for everything a run keeps: the journal by the pass, the rest by the engine.
//! Node says when nothing in a body can go on. What a pass that is over still asks is answered
//! with `suspended`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures::FutureExt;
use futures::future::BoxFuture;
use ortres_forge::node_calls::NodeCalls;
use serde_json::{Value, json};
use tokio::sync::{oneshot, watch};

use super::store_calls;
use super::wire::text;
use crate::workflows::run_references::{ReferenceInput, StepReferences};
use crate::workflows::workflow::ask_kinds::{DefinitionServices, Outcome, RunHandler};
use crate::workflows::workflow::{Cause, WorkflowInstance};
use crate::workflows::workflow_agents::{
    AgentLaunch, AgentModel, AgentResult, AgentTurn, WorkflowAgentError, WorkflowAgents,
};
use crate::workflows::workflow_engine::WaitSchemas;
use crate::workflows::workflow_forge::RemoteForge;

const ANSWER: Duration = Duration::from_secs(60);
const ASK_AGAIN: Duration = Duration::from_millis(500);
const UNANSWERED: &str = "The server did not answer.";

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Asks for something that may be asked twice, again while Node cannot be reached.
pub async fn ask_until(
    node: &NodeCalls,
    tag: &str,
    payload: Value,
    limit: Duration,
) -> Option<Value> {
    let asking = async {
        loop {
            match node.call(tag, payload.clone(), limit).await {
                Ok(answer) => return answer,
                Err(error) => tracing::debug!(?error, tag, "Asking Node again"),
            }
            tokio::time::sleep(ASK_AGAIN).await;
        }
    };
    tokio::time::timeout(limit, asking).await.ok()
}

/// `{value}`, or `{error}` with its reason.
fn answered(mut answer: Value) -> Result<Value, String> {
    match answer["error"].as_str() {
        Some(error) => Err(error.to_owned()),
        None => Ok(answer["value"].take()),
    }
}

fn touched(answer: &mut Value) -> Vec<ReferenceInput> {
    let references = answer["references"].take();
    let references = references.as_array().into_iter().flatten();
    references.filter_map(store_calls::reference).collect()
}

#[derive(Clone)]
struct Pass {
    run_id: String,
    instance: Arc<dyn WorkflowInstance>,
    services: DefinitionServices,
    ended: watch::Receiver<bool>,
}

pub struct Bodies {
    node: Arc<NodeCalls>,
    /// Who waits for each job that Node was given.
    jobs: Mutex<HashMap<String, oneshot::Sender<Value>>>,
    passes: Mutex<HashMap<String, Pass>>,
    /// The engine's that was built last, for steps that outlive their pass.
    services: Mutex<Option<DefinitionServices>>,
}

/// Has Node stop a job nobody waits for any more.
struct Given {
    bodies: Arc<Bodies>,
    id: String,
}

impl Drop for Given {
    fn drop(&mut self) {
        if lock(&self.bodies.jobs).remove(&self.id).is_none() {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let (bodies, id) = (Arc::clone(&self.bodies), self.id.clone());
        runtime.spawn(async move {
            let stop = json!({ "id": id });
            let _ = bodies.node.call("workflowJobStop", stop, ANSWER).await;
        });
    }
}

/// The pass is over, however it ended.
struct Passing {
    bodies: Arc<Bodies>,
    id: String,
    ended: watch::Sender<bool>,
}

impl Drop for Passing {
    fn drop(&mut self) {
        lock(&self.bodies.passes).remove(&self.id);
        self.ended.send_replace(true);
    }
}

impl Bodies {
    pub fn new(node: Arc<NodeCalls>) -> Arc<Self> {
        Arc::new(Self {
            node,
            jobs: Mutex::default(),
            passes: Mutex::default(),
            services: Mutex::default(),
        })
    }

    pub async fn ask(&self, tag: &str, payload: Value) -> Result<Value, String> {
        let answer = ask_until(&self.node, tag, payload, ANSWER).await;
        answered(answer.ok_or_else(|| UNANSWERED.to_owned())?)
    }

    /// Gives Node work without a time limit. Node takes an id once, so an unanswered request is
    /// made again.
    async fn work(self: &Arc<Self>, kind: &str, payload: Value) -> Result<Value, String> {
        let id = uuid::Uuid::new_v4().to_string();
        let (done, answer) = oneshot::channel();
        lock(&self.jobs).insert(id.clone(), done);
        let _given = Given {
            bodies: Arc::clone(self),
            id: id.clone(),
        };
        let request = json!({ "id": id, "kind": kind, "payload": payload });
        let give = async {
            while (self.node.call("workflowJob", request.clone(), ANSWER).await).is_err() {
                tokio::time::sleep(ASK_AGAIN).await;
            }
            std::future::pending::<()>().await;
        };
        tokio::select! {
            biased;
            answer = answer => answer.map_err(|_| UNANSWERED.to_owned()),
            () = give => Err(UNANSWERED.to_owned()),
        }
    }

    pub async fn job(self: &Arc<Self>, kind: &str, payload: Value) -> Result<Value, String> {
        answered(self.work(kind, payload).await?)
    }

    pub fn finish(&self, id: &str, answer: Value) {
        if let Some(waiting) = lock(&self.jobs).remove(id) {
            let _ = waiting.send(answer);
        }
    }

    pub fn services(&self) -> Option<DefinitionServices> {
        lock(&self.services).clone()
    }

    pub fn handler(self: &Arc<Self>, definition: &str, services: DefinitionServices) -> RunHandler {
        *lock(&self.services) = Some(services.clone());
        let (bodies, definition) = (Arc::clone(self), definition.to_owned());
        Arc::new(move |payload, run_id, instance| {
            let (bodies, services) = (Arc::clone(&bodies), services.clone());
            let definition = definition.clone();
            async move {
                let (ended, ends) = watch::channel(false);
                let id = uuid::Uuid::new_v4().to_string();
                let pass = Pass {
                    run_id: run_id.clone(),
                    instance: Arc::clone(&instance),
                    services,
                    ended: ends,
                };
                lock(&bodies.passes).insert(id.clone(), pass);
                let _passing = Passing {
                    bodies: Arc::clone(&bodies),
                    id: id.clone(),
                    ended,
                };
                let body = json!({
                    "pass": id,
                    "definition": definition,
                    "runId": run_id,
                    "payload": payload,
                });
                let ended = bodies.work("body", body).await.map_err(Cause::die)?;
                if ended["suspended"] == true {
                    // The engine drops this pass, so it goes no further.
                    instance.suspend().await;
                }
                let ended = answered(ended).map_err(Cause::die)?;
                serde_json::from_value::<Outcome>(ended)
                    .map_err(|error| Cause::die(error.to_string()))
            }
            .boxed()
        })
    }

    /// What the body of `pass` asks of its journal. `None` when the request is not one.
    pub async fn journal(
        self: &Arc<Self>,
        pass_id: &str,
        method: &str,
        args: &Value,
    ) -> Option<Value> {
        let suspended = json!({ "suspended": true });
        let Some(pass) = lock(&self.passes).get(pass_id).cloned() else {
            return Some(suspended);
        };
        let mut ended = pass.ended.clone();
        let kept: BoxFuture<'static, Option<Value>> = match method {
            "activity" => {
                let name = text(args, "name")?;
                let (bodies, run_id) = (Arc::clone(self), pass.run_id.clone());
                let in_flight = pass.services.link.in_flight.clone();
                let own = name.starts_with("run/");
                let payload = json!({ "pass": pass_id, "name": name });
                let execute = async move {
                    let done = bodies.job("activity", payload);
                    // `run/told` may wait for another run's cancel, which waits for steps.
                    let done = if own {
                        done.await
                    } else {
                        in_flight.track(&run_id, done).await
                    };
                    done.map_err(Cause::die)
                };
                pass.instance.activity_result(&name, execute.boxed())
            }
            "deferred" => pass.instance.deferred_result(&text(args, "name")?),
            "clock" => {
                let ms = args["ms"].as_f64()?;
                let length = Duration::try_from_secs_f64(ms / 1000.0).unwrap_or(Duration::MAX);
                let slept = pass.instance.clock_result(&text(args, "name")?, length);
                slept.map(|slept| slept.then_some(Value::Null)).boxed()
            }
            "succeed" => {
                let value = args.get("value")?.clone();
                let done = pass.instance.deferred_succeed(&text(args, "token")?, value);
                return Some(match done.await {
                    Ok(()) => json!({ "value": null }),
                    Err(cause) => json!({ "error": crate::workflows::workflow::text(&cause) }),
                });
            }
            _ => return None,
        };
        Some(tokio::select! {
            biased;
            value = kept => value.map_or(suspended, |value| json!({ "value": value })),
            _ = ended.wait_for(|ended| *ended) => json!({ "suspended": true }),
        })
    }
}

/// The agents of a run are threads that Node's `WorkflowAgents` starts and reads.
pub struct RemoteAgents(pub Arc<Bodies>);

type Reply<'a, T> = BoxFuture<'a, Result<T, WorkflowAgentError>>;

fn agent_error(reason: String) -> WorkflowAgentError {
    WorkflowAgentError { reason }
}

impl WorkflowAgents for RemoteAgents {
    fn start<'a>(
        &'a self,
        _key: &'a str,
        _run_id: &'a str,
        _workflow: &'a str,
        _step: &'a str,
        _title: &'a str,
        _prompt: &'a str,
        _output_schema: Option<&'a Value>,
        _model: Option<&'a AgentModel>,
        _project: Option<&'a str>,
        _environment: Option<&'a str>,
        _thread: Option<&'a str>,
        _issue: Option<&'a Value>,
        _launch: Option<&'a AgentLaunch>,
    ) -> Reply<'a, AgentTurn> {
        let reason = "An agent step starts its agent beside the workflow's own code.";
        std::future::ready(Err(agent_error(reason.to_owned()))).boxed()
    }

    fn result<'a>(
        &'a self,
        turn: &'a AgentTurn,
        quiet_ms: Option<f64>,
        references: Option<&'a StepReferences>,
    ) -> Reply<'a, AgentResult> {
        async move {
            let payload = json!({ "turn": turn, "quietMs": quiet_ms });
            let mut answer = (self.0.work("agentResult", payload).await).map_err(agent_error)?;
            for reference in touched(&mut answer) {
                if let Some(references) = references {
                    references.note(reference).await;
                }
            }
            let result = answered(answer).map_err(agent_error)?;
            serde_json::from_value(result).map_err(|error| agent_error(error.to_string()))
        }
        .boxed()
    }

    fn interrupt<'a>(
        &'a self,
        thread_id: &'a str,
        environment: Option<&'a str>,
        turn_id: Option<&'a str>,
    ) -> Reply<'a, String> {
        async move {
            let payload = json!({
                "threadId": thread_id,
                "environment": environment,
                "turnId": turn_id,
            });
            let stopped = self.0.job("agentInterrupt", payload).await;
            let stopped = stopped.map_err(agent_error)?;
            Ok(stopped.as_str().unwrap_or_default().to_owned())
        }
        .boxed()
    }
}

pub struct NodeForge(pub Arc<Bodies>);

impl RemoteForge for NodeForge {
    fn call(
        &self,
        method: &'static str,
        input: Value,
    ) -> BoxFuture<'static, Result<(Value, Vec<ReferenceInput>), String>> {
        let bodies = Arc::clone(&self.0);
        async move {
            let payload = json!({ "method": method, "input": input });
            let mut answer = bodies.work("forge", payload).await?;
            let references = touched(&mut answer);
            Ok((answered(answer)?, references))
        }
        .boxed()
    }
}

pub struct NodeSchemas(pub Arc<Bodies>);

impl WaitSchemas for NodeSchemas {
    fn check(&self, schema: Value, json: String) -> BoxFuture<'static, Result<(), String>> {
        let bodies = Arc::clone(&self.0);
        async move {
            let payload = json!({ "schema": schema, "json": json });
            bodies.ask("workflowCheckOutput", payload).await.map(drop)
        }
        .boxed()
    }
}
