//! `workflow`, `invoke` and `layerDefinition` of `workflow.ts`: what a workflow is, and the life of
//! one run of it, from the row that lists it to telling whoever invoked it.

use std::collections::HashSet;
use std::fmt::Display;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::FutureExt;
use futures::future::BoxFuture;
use ortres_orchestration::sql_client::Clock;
use ortres_shared::js_text::js_trim;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::sleep::{WaitOptions, wait_claimed};
use super::{
    Cause, ChildEnd, Codec, EndOutcome, RunContext, SchemaError, StepFailed, StepOptions,
    StepRetry, WorkflowInstance, claim, codec_of, step, step_as, text,
};
use crate::pull_request::pull_request_service::pull_request_merge_event::Sleep;
use crate::workflows::options::{check_options, duration_of, wait_of};
use crate::workflows::step_services::{EngineLink, InStep, KeyValues, for_step};
use crate::workflows::triggers::{Trigger, check_triggers};
use crate::workflows::workflow_forge::{WorkflowForge, unavailable};
use crate::workflows::workflow_store::{RunStarted, WorkflowStore};
use crate::workflows::workflows::{RunParent, StartOptions, WorkflowInputError};

/// What `workflow(…)`'s `asks` declares: each kind of question with the label a list shows, in the
/// order the file wrote them.
pub type AskKinds = Map<String, Value>;

/// The `asks` a workflow was given, refused when it is not kinds with a label each.
fn check_ask_kinds(workflow: &str, asks: Option<&Value>) -> Result<AskKinds, String> {
    let example = "as in asks: { feature: \"Feature wanted?\" }";
    let asks = match asks {
        None => return Ok(AskKinds::new()),
        Some(Value::Object(asks)) => asks,
        Some(_) => {
            return Err(format!(
                "workflow(\"{workflow}\")'s asks is each kind with its label, {example}."
            ));
        }
    };
    let blank = |text: &str| js_trim(text).is_empty();
    for (kind, label) in asks {
        if blank(kind) || label.as_str().is_none_or(blank) {
            return Err(format!(
                "workflow(\"{workflow}\")'s asks gives the kind \"{kind}\" no label. Each kind takes one, {example}."
            ));
        }
    }
    Ok(asks.clone())
}

/// How a run ended, as its `onEnd` is told. A paused run has not ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunEnd {
    pub id: String,
    pub outcome: EndOutcome,
    pub reason: Option<String>,
}

type Body<P, A> = Arc<dyn Fn(P, RunContext) -> BoxFuture<'static, Result<A, Cause>> + Send + Sync>;
type OnEnd<P> =
    Arc<dyn Fn(P, RunEnd, InStep) -> BoxFuture<'static, Result<(), Cause>> + Send + Sync>;

/// `P` is what a run is started with and `A` what it returns.
pub struct WorkflowDefinition<P, A> {
    pub name: String,
    pub version: i64,
    pub payload: Codec<P>,
    pub returns: Codec<A>,
    /// How long a paused run rests before it is resumed by itself, per pause in a row.
    pub resume_after: Vec<Duration>,
    pub triggers: Vec<Trigger<P>>,
    /// Named pools: how many steps of this workflow may run in each at once.
    pub pools: std::collections::HashMap<String, usize>,
    /// The kinds of question it asks, each with the label a list shows, in the order to show them.
    pub asks: AskKinds,
    /// Fails with the reason as text: by here nothing reads the error but a person.
    pub on_end: Option<OnEnd<P>>,
    pub body: Body<P, A>,
}

impl<P, A> WorkflowDefinition<P, A> {
    /// `payload` as a start carries it. The engine's own `start` says this of one that does not fit.
    pub(in crate::workflows) fn input_of(&self, payload: &P) -> Result<Value, WorkflowInputError> {
        self.payload
            .encode(payload)
            .map_err(|error| WorkflowInputError {
                problem: format!(
                    "The payload does not fit workflow {}: {}",
                    self.name,
                    text(&error.into())
                ),
            })
    }
}

/// How an invoked run ended, for the body that invoked it.
#[derive(Clone, PartialEq)]
pub enum Invoked<A> {
    Completed {
        value: A,
    },
    /// Stopped, skipped or cancelled.
    Ended {
        outcome: EndOutcome,
        reason: String,
    },
}

/// `jsonSchemaOf(ChildEnd)`.
fn child_end_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "outcome": {
                "type": "string",
                "enum": ["completed", "stopped", "skipped", "cancelled"],
            },
            "value": {},
            "reason": { "anyOf": [{ "type": "string" }, { "type": "null" }] },
        },
        "required": ["outcome", "value"],
        "additionalProperties": true,
        "$defs": {},
    })
}

/// Run another workflow as part of this one and wait for how it ends. The other run is a run of
/// its own, listed and resumable by itself; cancelling this run cancels it. A run that paused has
/// not ended, so this waits on while someone resumes it. `options` are `{ key }`.
pub async fn invoke<P, A>(
    run: &RunContext,
    name: &str,
    workflow: &WorkflowDefinition<P, A>,
    payload: &P,
    options: Option<&Value>,
) -> Result<Invoked<A>, Cause> {
    check_options(&format!("invoke(\"{name}\")"), options, &["key"]).map_err(Cause::die)?;
    // Taken before the child starts: a name already used would refuse the wait after the start.
    claim(run, name, false)?;
    let key = match options.and_then(|options| options.get("key")) {
        None | Some(Value::Null) => Ok(format!("{}/{name}", run.run_id)),
        Some(key) => String::deserialize(key).map_err(SchemaError::from),
    };
    let start = key.map(|idempotency_key| StartOptions {
        version: Some(workflow.version),
        idempotency_key,
        parent: Some(RunParent {
            run_id: run.run_id.clone(),
            wait: name.to_owned(),
        }),
    });
    let child = workflow.name.clone();
    let input = workflow.input_of(payload);
    let started = StepOptions {
        returns: codec_of::<String>(),
        retry: None,
        pool: None,
    };
    let start = Arc::new(move |services: InStep| {
        let (child, input, start) = (child.clone(), input.clone(), start.clone());
        async move {
            let started = services.runs.start(&child, input, start?).await?;
            Ok(started.run_id)
        }
        .boxed()
    });
    step(run, &format!("{name}/start"), started, start).await?;
    let options = WaitOptions {
        returns: codec_of::<ChildEnd>(),
        schema: child_end_schema(),
        timeout: None,
        channel: None,
        request: None,
        watch: None,
    };
    let failed = |reason: String| {
        Cause::StepFailed(StepFailed {
            step: name.to_owned(),
            reason,
        })
    };
    let Some(ended) = wait_claimed(run, "wait", name, &options).await? else {
        return Err(failed("the wait ended without an outcome".to_owned()));
    };
    if ended.outcome != EndOutcome::Completed {
        return Ok(Invoked::Ended {
            outcome: ended.outcome,
            reason: ended.reason.unwrap_or_default(),
        });
    }
    let value = workflow.returns.decode(&ended.value);
    let value = value.map_err(|error| failed(text(&error.into())))?;
    Ok(Invoked::Completed { value })
}

/// The step `onEnd` runs as.
pub const END_STEP: &str = "onEnd";

/// `END_RETRY`: three more tries, 2, 4 and 8 seconds apart.
fn end_retry() -> StepRetry {
    StepRetry {
        times: 3,
        schedule: Some(Arc::new(|attempt| {
            let factor = 2_u32.checked_pow(attempt.checked_sub(1)?)?;
            Duration::from_secs(2).checked_mul(factor)
        })),
    }
}

const DEFAULT_RESUME_AFTER: [Duration; 3] = [
    Duration::from_secs(5 * 60),
    Duration::from_secs(20 * 60),
    Duration::from_secs(80 * 60),
];

pub struct WorkflowOptions<P, A> {
    pub version: i64,
    pub payload: Codec<P>,
    /// [`super::ANY_JSON`] for a workflow without `returns`.
    pub returns: Codec<A>,
    /// `Duration.Input`s as the file wrote them.
    pub resume_after: Option<Vec<Value>>,
    /// What starts a run by itself. Each must give what `payload` takes.
    pub triggers: Vec<Trigger<P>>,
    /// Named pools: how many steps of this workflow may run in each at once.
    pub pools: Option<Value>,
    /// The kinds of question this workflow asks, each with the label a list shows, in the order to
    /// show them: an `ask` names one as its `kind`. A question of a kind that is not here is listed
    /// as Other.
    pub asks: Option<Value>,
    /// Runs once when the run ends, however it ends, to give back what the run took: a machine, a
    /// lock. It gets the payload and the run's id, not the body's values, so name what the run
    /// takes after its id. It must be safe to run for a run that took nothing.
    pub on_end: Option<OnEnd<P>>,
}

/// A workflow: a name, a version, and a body.
///
/// A run keeps the version it started with. To change the order of steps or the shape of a stored
/// result, register the new body under a higher version and keep the old one registered until its
/// runs have ended.
pub fn workflow<P, A>(
    name: &str,
    options: WorkflowOptions<P, A>,
    body: Body<P, A>,
) -> Result<WorkflowDefinition<P, A>, String> {
    // Read once now, so a duration that does not parse fails the file and not a paused run later.
    let what = format!("workflow(\"{name}\")'s resumeAfter");
    let resume_after = match options.resume_after {
        None => DEFAULT_RESUME_AFTER.to_vec(),
        Some(rests) => (rests.iter())
            .map(|rest| duration_of(&what, rest).map(wait_of))
            .collect::<Result<_, _>>()?,
    };
    check_triggers(name, &options.triggers)?;
    Ok(WorkflowDefinition {
        name: name.to_owned(),
        version: options.version,
        payload: options.payload,
        returns: options.returns,
        resume_after,
        triggers: options.triggers,
        pools: check_pools(name, options.pools.as_ref())?,
        asks: check_ask_kinds(name, options.asks.as_ref())?,
        on_end: options.on_end,
        body,
    })
}

/// Named pools: each takes a whole number of slots of at least one.
fn check_pools(
    workflow: &str,
    pools: Option<&Value>,
) -> Result<std::collections::HashMap<String, usize>, String> {
    let mut out = std::collections::HashMap::new();
    let Some(pools) = pools else {
        return Ok(out);
    };
    let Some(pools) = pools.as_object() else {
        return Err(format!(
            "workflow(\"{workflow}\")'s pools is each pool with its number of slots, as in pools: {{ browser: 1 }}."
        ));
    };
    for (name, size) in pools {
        if js_trim(name).is_empty() {
            return Err(format!(
                "workflow(\"{workflow}\")'s pools gives a pool no name."
            ));
        }
        let size = size
            .as_u64()
            .filter(|size| *size > 0)
            .and_then(|size| usize::try_from(size).ok());
        let Some(size) = size else {
            return Err(format!(
                "workflow(\"{workflow}\")'s pool \"{name}\" needs a whole number of slots of at least one."
            ));
        };
        out.insert(name.clone(), size);
    }
    Ok(out)
}

/// `version` is a definition's, or a stored run's, which may be one such as 1.5.
pub fn engine_tag(name: &str, version: impl Display) -> String {
    format!("{name}@{version}")
}

/// What the engine keeps of a run that ended by itself.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Outcome {
    pub outcome: EndOutcome,
    pub value: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// What `engineWorkflow` is executed with. The idempotency key names the run.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnginePayload {
    pub idempotency_key: String,
    pub input: Value,
}

/// What a run needs of the server.
#[derive(Clone)]
pub struct DefinitionServices {
    pub store: WorkflowStore,
    pub key_values: KeyValues,
    pub link: EngineLink,
    /// Without one, every call of it says it is not available.
    pub forge: Option<WorkflowForge>,
    pub clock: Clock,
    pub sleep: Sleep,
}

/// One pass over a run, for the engine to call each time the run goes on: with what it was executed
/// with, its id, and the journal it goes on from. The engine suspends the run on an error, which is
/// already written on its row, until someone resumes it.
pub type RunHandler = Arc<
    dyn Fn(
            EnginePayload,
            String,
            Arc<dyn WorkflowInstance>,
        ) -> BoxFuture<'static, Result<Outcome, Cause>>
        + Send
        + Sync,
>;

pub fn layer_definition<P, A>(
    definition: Arc<WorkflowDefinition<P, A>>,
    services: DefinitionServices,
) -> RunHandler
where
    P: Clone + Send + Sync + 'static,
    A: Send + Sync + 'static,
{
    Arc::new(move |payload, run_id, instance| {
        let (definition, services) = (Arc::clone(&definition), services.clone());
        async move {
            let workflow_tag = engine_tag(&definition.name, definition.version);
            let run = run_context(&workflow_tag, &definition.name, &services, run_id, instance);
            let ended = run_once(&definition, &services.link, &run, payload).await;
            if let Err(cause) = &ended {
                // A failing step paused the run itself, and never comes here. What does is the body
                // breaking outside a step: a duplicate name, a payload that no longer decodes.
                run.store
                    .run_paused(&run.run_id, &text(cause), None)
                    .await?;
            }
            ended
        }
        .boxed()
    })
}

pub(super) fn run_context(
    workflow_tag: &str,
    workflow: &str,
    services: &DefinitionServices,
    run_id: String,
    instance: Arc<dyn WorkflowInstance>,
) -> RunContext {
    let step = {
        let (services, run_id) = (services.clone(), run_id.clone());
        let forge = services.forge.clone().unwrap_or_else(unavailable);
        move |name: &str| {
            let DefinitionServices {
                store,
                key_values,
                link,
                ..
            } = &services;
            for_step(store, key_values, link, &forge, &run_id, name)
        }
    };
    let watch_turn = {
        let (link, run_id) = (services.link.clone(), run_id.clone());
        move |wait: String| {
            let watched = (link.current()).map(|engine| (engine.watch_turn)(run_id.clone(), wait));
            async move {
                match watched {
                    Some(watched) => watched.await,
                    None => Ok(()),
                }
            }
            .boxed()
        }
    };
    let pool = {
        let (link, run_id, tag) = (
            services.link.clone(),
            run_id.clone(),
            workflow_tag.to_owned(),
        );
        move |pool: String| {
            let Some(engine) = link.current() else {
                return std::future::ready(Err(super::Cause::die(
                    "The workflow engine is not up.",
                )))
                .boxed();
            };
            (engine.pool)(tag.clone(), run_id.clone(), pool)
        }
    };
    RunContext {
        run_id,
        workflow: workflow.to_owned(),
        store: services.store.clone(),
        names: Arc::new(Mutex::new(HashSet::new())),
        for_step: Arc::new(step),
        in_flight: services.link.in_flight.clone(),
        watch_turn: Arc::new(watch_turn),
        pool: Arc::new(pool),
        instance,
        clock: Arc::clone(&services.clock),
        sleep: Arc::clone(&services.sleep),
    }
}

async fn run_once<P, A>(
    definition: &WorkflowDefinition<P, A>,
    link: &EngineLink,
    run: &RunContext,
    payload: EnginePayload,
) -> Result<Outcome, Cause>
where
    P: Clone + Send + 'static,
{
    let begin = {
        let store = run.store.clone();
        let started = RunStarted {
            run_id: run.run_id.clone(),
            workflow: definition.name.clone(),
            version: definition.version as f64,
            engine_tag: engine_tag(&definition.name, definition.version),
            idempotency_key: payload.idempotency_key,
            input: payload.input.clone(),
            parent: None,
        };
        async move { Ok(store.run_started(&started).await.map(|()| Value::Null)?) }
    };
    run.instance.activity("run/begin", begin.boxed()).await;
    let input = definition.payload.decode(&payload.input)?;
    let ended = match (definition.body)(input.clone(), run.clone()).await {
        Ok(value) => {
            let value = definition.returns.encode(&value).map_err(|error| {
                Cause::die(format!(
                    "The run's result does not fit its returns: {}",
                    text(&error.into())
                ))
            })?;
            Outcome {
                outcome: EndOutcome::Completed,
                value,
                reason: None,
            }
        }
        Err(Cause::WorkflowStop(stopped)) => Outcome {
            outcome: if stopped.skipped == Some(true) {
                EndOutcome::Skipped
            } else {
                EndOutcome::Stopped
            },
            value: Value::Null,
            reason: Some(stopped.reason),
        },
        Err(cause) => return Err(cause),
    };
    if let Some(on_end) = &definition.on_end {
        clean_up(run, on_end, input, &ended).await?;
    }
    let end = {
        let (store, run_id, ended) = (run.store.clone(), run.run_id.clone(), ended.clone());
        async move {
            let outcome = match ended.outcome {
                EndOutcome::Completed => "completed",
                EndOutcome::Stopped => "stopped",
                EndOutcome::Skipped => "skipped",
                EndOutcome::Cancelled => "cancelled",
            };
            store
                .run_ended(&run_id, outcome, ended.reason.as_deref(), &ended.value)
                .await?;
            Ok(Value::Null)
        }
    };
    run.instance.activity("run/end", end.boxed()).await;
    let told = {
        let (link, run_id) = (link.clone(), run.run_id.clone());
        async move {
            if let Some(engine) = link.current() {
                (engine.ended)(run_id).await?;
            }
            Ok(Value::Null)
        }
    };
    run.instance.activity("run/told", told.boxed()).await;
    Ok(ended)
}

/// Runs `onEnd` as a step like any other: a cleanup that fails pauses the run, and resuming tries it
/// again.
async fn clean_up<P: Clone + Send + 'static>(
    run: &RunContext,
    on_end: &OnEnd<P>,
    input: P,
    ended: &Outcome,
) -> Result<(), Cause> {
    claim(run, END_STEP, true)?;
    let end = RunEnd {
        id: run.run_id.clone(),
        outcome: ended.outcome,
        reason: ended.reason.clone(),
    };
    // A cleanup is safe to run again, and has nobody else to try it.
    let options = StepOptions {
        returns: codec_of::<()>(),
        retry: Some(end_retry()),
        pool: None,
    };
    let on_end = Arc::clone(on_end);
    let input = Mutex::new(input);
    let code = Arc::new(move |services: InStep| {
        let input = input
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        on_end(input, end.clone(), services)
    });
    step_as(run, END_STEP, options, code, |tried| tried).await
}
