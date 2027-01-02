//! `store`, `signal`, `start`, `signalAll`, `cancel` and `runs` of `stepServices.ts`: what a
//! workflow file calls inside `step` or `onEnd`. An address, an option or a filter arrives as the
//! JSON the file wrote, and is read as strictly as TypeScript reads it.

use ortres_shared::js_json;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use super::{EveryoneAt, KeyValues, RunFilter, RunSummary, Runs, Signals, StoreValueError};
use crate::workflows::options::{check_options, duration_of};
use crate::workflows::workflow::ask_kinds::WorkflowDefinition;
use crate::workflows::workflow::{Cause, Codec, SchemaError};
use crate::workflows::workflow_store::json_text;
use crate::workflows::workflows::{
    SignalAddress, SignalOutcome, StartOptions, StartResult, WrittenText,
};

fn invalid(key: &str, error: &SchemaError) -> StoreValueError {
    StoreValueError {
        key: key.to_owned(),
        problem: error.to_string(),
    }
}

fn decode<A>(codec: &Codec<A>, text: &str) -> Result<A, SchemaError> {
    let value = js_json::parse(text).ok_or_else(|| SchemaError {
        message: "Expected a valid JSON string".to_owned(),
    })?;
    codec.decode(&value)
}

/// One key of the store, with the schema of what it holds.
pub struct Entry<A> {
    pub key: String,
    codec: Codec<A>,
}

pub fn entry<A>(key: &str, schema: Codec<A>) -> Entry<A> {
    Entry {
        key: key.to_owned(),
        codec: schema,
    }
}

impl<A> Entry<A> {
    pub async fn get(&self, store: &KeyValues) -> Result<Option<A>, Cause> {
        let Some(text) = store.get(&self.key).await? else {
            return Ok(None);
        };
        let value = decode(&self.codec, &text).map_err(|error| invalid(&self.key, &error))?;
        Ok(Some(value))
    }

    pub async fn set(&self, store: &KeyValues, value: &A) -> Result<(), Cause> {
        let encoded = self.codec.encode(value);
        let encoded = encoded.map_err(|error| invalid(&self.key, &error))?;
        store.set(&self.key, &json_text(&encoded)?).await?;
        Ok(())
    }

    pub async fn delete(&self, store: &KeyValues) -> Result<(), Cause> {
        Ok(store.delete(&self.key).await?)
    }

    /// Reads and writes as one action, so two runs counting on the same key never lose a count.
    /// Returning nothing from `change` deletes the key.
    pub async fn update(
        &self,
        store: &KeyValues,
        change: impl FnOnce(Option<A>) -> Option<A>,
    ) -> Result<Option<A>, Cause> {
        let update = async {
            let Some(next) = change(self.get(store).await?) else {
                self.delete(store).await?;
                return Ok(None);
            };
            self.set(store, &next).await?;
            Ok(Some(next))
        };
        store.transaction(update).await
    }
}

/// Every key that starts with `prefix`, in key order, with what it holds.
pub async fn entries<A>(
    store: &KeyValues,
    prefix: &str,
    schema: &Codec<A>,
) -> Result<Vec<(String, A)>, Cause> {
    let rows = store.list(prefix).await?;
    rows.into_iter()
        .map(|(key, text)| match decode(schema, &text) {
            Ok(value) => Ok((key, value)),
            Err(error) => Err(invalid(&key, &error).into()),
        })
        .collect()
}

/// Several reads and writes as one: all of them happen, or none.
pub async fn transaction<T>(
    store: &KeyValues,
    effect: impl Future<Output = Result<T, Cause>>,
) -> Result<T, Cause> {
    store.transaction(effect).await
}

/// A workflow by its name or its definition, wherever one is named.
#[derive(Deserialize)]
#[serde(untagged, expecting = "Expected a workflow or its name")]
enum WorkflowName {
    Name(String),
    Definition { name: String },
}

/// `nameOf` the `workflow` of an address or a filter. Only one left out means every workflow: a null
/// names none.
fn name_of(given: &Value) -> Result<Option<String>, Cause> {
    let workflow = match given.get("workflow") {
        Some(Value::Null) => {
            return Err(Cause::die(
                "Cannot read properties of null (reading 'name')",
            ));
        }
        given => given.map(read).transpose()?,
    };
    Ok(workflow.map(|workflow| match workflow {
        WorkflowName::Name(name) | WorkflowName::Definition { name } => name,
    }))
}

/// What a file passed, as the type its call takes. TypeScript checks only the names there, and a
/// value of another type breaks the step further on.
fn read<T: DeserializeOwned>(value: &Value) -> Result<T, Cause> {
    Ok(T::deserialize(value).map_err(SchemaError::from)?)
}

fn checked(what: &str, options: Option<&Value>, allowed: &[&str]) -> Result<(), Cause> {
    check_options(what, options, allowed).map_err(Cause::die)
}

#[derive(Deserialize)]
struct AtRun {
    #[serde(rename = "runId")]
    run_id: String,
    wait: String,
}

#[derive(Deserialize)]
struct AtChannel {
    channel: WrittenText,
}

#[derive(Default, Deserialize)]
struct SignalSent {
    id: Option<WrittenText>,
    ttl: Option<Value>,
}

/// Wake a run that waits: `{ runId, wait }` for one wait of one run, `{ workflow, channel }` for
/// whichever run of a workflow waits on a channel. `options` are `{ id, ttl }`.
pub async fn signal(
    signals: &Signals,
    address: &Value,
    value: Value,
    options: Option<&Value>,
) -> Result<SignalOutcome, Cause> {
    let at_run = address.get("runId").is_some();
    let takes = if at_run {
        ["runId", "wait"]
    } else {
        ["workflow", "channel"]
    };
    checked("signal's address", Some(address), &takes)?;
    checked("signal", options, &["id", "ttl"])?;
    let address = if at_run {
        let AtRun { run_id, wait } = read(address)?;
        SignalAddress::Run { run_id, wait }
    } else {
        let AtChannel { channel } = read(address)?;
        SignalAddress::Workflow {
            workflow: name_of(address)?.ok_or_else(|| Cause::die("missing field `workflow`"))?,
            channel,
        }
    };
    let SignalSent { id, ttl } = options.map(read).transpose()?.unwrap_or_default();
    if let Some(ttl) = &ttl {
        duration_of("signal's ttl", ttl).map_err(Cause::die)?;
    }
    let id = id.map(|id| id.kept());
    signals.send(address, value, id, ttl).await
}

/// Start a run of another workflow and go on without it. The same `key` is the same run. To wait
/// for the run's result, use `invoke` in the body instead. `options` are `{ key }`.
pub async fn start<P, A>(
    runs: &Runs,
    workflow: &WorkflowDefinition<P, A>,
    payload: &P,
    options: &Value,
) -> Result<StartResult, Cause> {
    #[derive(Deserialize)]
    struct Options {
        key: String,
    }
    checked("start", Some(options), &["key"])?;
    let Options { key } = read(options)?;
    let options = StartOptions {
        idempotency_key: key,
        parent: None,
        version: Some(workflow.version),
    };
    let input = workflow.input_of(payload);
    runs.start(&workflow.name, input, options).await
}

/// Wake every run that waits on `channel`, in one workflow or, without `workflow`, in all of
/// them, and say how many. Nothing is kept for a wait that opens later, so a run that waits on a
/// condition checks the condition in a step first, and gives its wait a timeout to check again.
pub async fn signal_all(signals: &Signals, address: &Value, value: Value) -> Result<usize, Cause> {
    let takes = ["channel", "workflow"];
    checked("signalAll's address", Some(address), &takes)?;
    let AtChannel { channel } = read(address)?;
    let everyone = EveryoneAt {
        channel,
        workflow: name_of(address)?,
    };
    signals.send_all(everyone, value).await
}

/// Cancel another run, as a person would: its agents are stopped, its questions withdrawn, what
/// it invoked is cancelled, and its `onEnd` runs. A run that has ended is left alone.
pub async fn cancel(runs: &Runs, run_id: &str, reason: &str) -> Result<(), Cause> {
    runs.cancel(run_id, reason).await
}

/// Find runs: of one workflow, in one status, started with a key that begins with `keyPrefix`,
/// tagged with `tag`, or with an open question of `kind`. Newest first, 500 at most.
pub async fn runs(all: &Runs, filter: Option<&Value>) -> Result<Vec<RunSummary>, Cause> {
    #[derive(Default, Deserialize)]
    struct Filter {
        status: Option<String>,
        #[serde(rename = "keyPrefix")]
        key_prefix: Option<String>,
        kind: Option<String>,
        tag: Option<String>,
    }
    let takes = ["workflow", "status", "keyPrefix", "kind", "tag"];
    checked("runs", filter, &takes)?;
    let workflow = filter.map(name_of).transpose()?.flatten();
    // SQL finds no text equal to one of these, and a null is not a filter left out.
    let equals_nothing = |key| {
        let given = filter.and_then(|filter| filter.get(key));
        matches!(given, Some(Value::Null | Value::Bool(_) | Value::Number(_)))
    };
    if ["status", "kind", "tag"].into_iter().any(equals_nothing) {
        return Ok(Vec::new());
    }
    let filter: Filter = filter.map(read).transpose()?.unwrap_or_default();
    all.list(RunFilter {
        workflow,
        status: filter.status,
        key_prefix: filter.key_prefix,
        kind: filter.kind,
        tag: filter.tag,
        before: None,
        limit: None,
    })
    .await
}
