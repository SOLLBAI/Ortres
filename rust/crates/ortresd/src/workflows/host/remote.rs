//! Definitions from the files in the workflows folder. Node loads each file, keeps what it defines
//! by an id, and runs all of its code.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt;
use futures::future::BoxFuture;
use ortres_forge::node_calls::NodeCalls;
use serde::Deserialize;
use serde_json::{Value, json};

use super::bodies::{Bodies, ask_until};
use crate::workflows::step_services::InStep;
use crate::workflows::triggers::{OpenedTrigger, ScheduleTrigger};
use crate::workflows::workflow::Cause;
use crate::workflows::workflow::ask_kinds::{AskKinds, DefinitionServices, RunEnd, RunHandler};
use crate::workflows::workflow_engine::{EngineDefinition, EngineTrigger};
use crate::workflows::workflow_runtime::{
    Definition, WorkflowDefinitionsLoadError, WorkflowDefinitionsLoader,
};

/// Past Node's own limit for one file, with others waiting before it.
const LOAD: Duration = Duration::from_secs(5 * 60);

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
enum RemoteTrigger {
    Schedule {
        id: String,
        schedule: crate::scheduled_tasks::schedule::ScheduledTaskSchedule,
    },
    Webhook {
        name: String,
    },
    Issues(Opened),
    PullRequests(Opened),
}

#[derive(Deserialize)]
struct Opened {
    id: String,
    project: String,
    labels: Option<Vec<String>>,
    query: Option<String>,
}

impl Opened {
    fn trigger(self, kind: &str) -> EngineTrigger {
        EngineTrigger::Opened(OpenedTrigger {
            kind: kind.to_owned(),
            id: self.id,
            project: self.project,
            labels: self.labels,
            query: self.query,
        })
    }
}

impl From<RemoteTrigger> for EngineTrigger {
    fn from(trigger: RemoteTrigger) -> Self {
        match trigger {
            RemoteTrigger::Schedule { id, schedule } => Self::Schedule(ScheduleTrigger {
                kind: "schedule".to_owned(),
                id,
                schedule,
            }),
            RemoteTrigger::Webhook { name } => Self::Webhook { name },
            RemoteTrigger::Issues(opened) => opened.trigger("issues"),
            RemoteTrigger::PullRequests(opened) => opened.trigger("pullRequests"),
        }
    }
}

/// What Node says of one definition.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Described {
    id: String,
    name: String,
    version: f64,
    resume_after_ms: Vec<f64>,
    triggers: Vec<RemoteTrigger>,
    asks: AskKinds,
    #[serde(default)]
    pools: std::collections::HashMap<String, usize>,
    has_on_end: bool,
}

struct Known {
    id: String,
    name: String,
    version: f64,
    resume_after: Vec<Duration>,
    triggers: Vec<EngineTrigger>,
    asks: AskKinds,
    pools: std::collections::HashMap<String, usize>,
    has_on_end: bool,
}

#[derive(Clone)]
pub struct RemoteDefinition {
    known: Arc<Known>,
    bodies: Arc<Bodies>,
}

impl RemoteDefinition {
    fn read(described: Value, bodies: Arc<Bodies>) -> Result<Self, serde_json::Error> {
        let described: Described = serde_json::from_value(described)?;
        Ok(Self {
            known: Arc::new(Known {
                id: described.id,
                name: described.name,
                version: described.version,
                resume_after: (described.resume_after_ms.iter())
                    .map(|ms| Duration::try_from_secs_f64(ms / 1000.0).unwrap_or(Duration::MAX))
                    .collect(),
                triggers: described.triggers.into_iter().map(Into::into).collect(),
                asks: described.asks,
                pools: described.pools,
                has_on_end: described.has_on_end,
            }),
            bodies,
        })
    }

    pub fn id(&self) -> &str {
        &self.known.id
    }
}

impl Definition for RemoteDefinition {
    fn name(&self) -> &str {
        &self.known.name
    }

    fn version(&self) -> f64 {
        self.known.version
    }
}

impl EngineDefinition for RemoteDefinition {
    fn resume_after(&self) -> &[Duration] {
        &self.known.resume_after
    }

    fn triggers(&self) -> Vec<EngineTrigger> {
        self.known.triggers.clone()
    }

    fn asks(&self) -> &AskKinds {
        &self.known.asks
    }

    fn pools(&self) -> std::collections::HashMap<String, usize> {
        self.known.pools.clone()
    }

    fn has_on_end(&self) -> bool {
        self.known.has_on_end
    }

    fn encode_payload(&self, input: Value) -> BoxFuture<'static, Result<Value, String>> {
        let payload = json!({ "definition": self.id(), "input": input });
        let bodies = Arc::clone(&self.bodies);
        async move { bodies.ask("workflowEncode", payload).await }.boxed()
    }

    fn hook_key(
        &self,
        hook: &str,
        request: &Value,
    ) -> BoxFuture<'static, Result<Option<String>, String>> {
        let payload = json!({ "definition": self.id(), "hook": hook, "request": request });
        let bodies = Arc::clone(&self.bodies);
        async move {
            let key = bodies.ask("workflowHookKey", payload).await?;
            Ok(key.as_str().map(str::to_owned))
        }
        .boxed()
    }

    fn layer(&self, services: DefinitionServices) -> RunHandler {
        self.bodies.handler(self.id(), services)
    }

    fn on_end(
        &self,
        input: Value,
        end: RunEnd,
        _services: InStep,
    ) -> BoxFuture<'static, Result<(), Cause>> {
        let payload = json!({
            "definition": self.id(),
            "input": input,
            "end": { "id": end.id, "outcome": end.outcome, "reason": end.reason },
        });
        let bodies = Arc::clone(&self.bodies);
        async move {
            let ended = bodies.job("onEnd", payload).await;
            ended.map(drop).map_err(Cause::die)
        }
        .boxed()
    }
}

pub struct RemoteLoader {
    pub node: Arc<NodeCalls>,
    pub bodies: Arc<Bodies>,
}

impl WorkflowDefinitionsLoader<RemoteDefinition> for RemoteLoader {
    fn load_definitions(
        &self,
        module: PathBuf,
        load: u64,
    ) -> BoxFuture<'static, Result<Vec<RemoteDefinition>, WorkflowDefinitionsLoadError>> {
        let (node, bodies) = (Arc::clone(&self.node), Arc::clone(&self.bodies));
        async move {
            let module = module.to_string_lossy().into_owned();
            let failed = |cause: &str, stack: &str| WorkflowDefinitionsLoadError {
                module: module.clone(),
                cause: cause.to_owned(),
                stack: stack.to_owned(),
            };
            let payload = json!({ "module": module, "load": load });
            let mut answer = (ask_until(&node, "workflowLoad", payload, LOAD).await)
                .ok_or_else(|| failed("The server did not answer while it loaded the file.", ""))?;
            if let Some(error) = answer.get("error") {
                let text = |key: &str| error[key].as_str().unwrap_or_default();
                return Err(failed(text("cause"), text("stack")));
            }
            let Value::Array(definitions) = answer["definitions"].take() else {
                return Err(failed("The server answered with no definitions.", ""));
            };
            (definitions.into_iter())
                .map(|described| {
                    RemoteDefinition::read(described, Arc::clone(&bodies))
                        .map_err(|error| failed(&error.to_string(), ""))
                })
                .collect()
        }
        .boxed()
    }
}
