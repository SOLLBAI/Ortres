//! `Workflows` calls as JSON, between this process and the Node server it started.

use serde_json::{Value, json};

use crate::workflows::step_services::RunFilter;
use crate::workflows::workflows::{
    Delivery, ListFilter, RunParent, SignalAddress, SignalOptions, SignalOutcome, StartOptions,
    WorkflowError, WorkflowHookBusyError, WorkflowInputError, WorkflowNotRegisteredError,
    WorkflowRunNotFoundError, WorkflowsService, WrittenText,
};

pub fn text(args: &Value, key: &str) -> Option<String> {
    args.get(key)?.as_str().map(str::to_owned)
}

pub fn parent_of(options: &Value) -> Option<RunParent> {
    let parent = options.get("parent")?;
    Some(RunParent {
        run_id: text(parent, "runId")?,
        wait: text(parent, "wait")?,
    })
}

pub fn start_options(options: &Value) -> Option<StartOptions> {
    Some(StartOptions {
        idempotency_key: text(options, "idempotencyKey")?,
        parent: parent_of(options),
        version: options.get("version").and_then(Value::as_i64),
    })
}

pub fn written(value: &Value) -> Option<WrittenText> {
    serde_json::from_value(value.clone()).ok()
}

pub fn address_of(address: &Value) -> Option<SignalAddress> {
    Some(match address.get("runId") {
        Some(_) => SignalAddress::Run {
            run_id: text(address, "runId")?,
            wait: text(address, "wait")?,
        },
        None => SignalAddress::Workflow {
            workflow: text(address, "workflow")?,
            channel: written(address.get("channel")?)?,
        },
    })
}

pub fn address_value(address: &SignalAddress) -> Value {
    match address {
        SignalAddress::Run { run_id, wait } => json!({ "runId": run_id, "wait": wait }),
        SignalAddress::Workflow { workflow, channel } => {
            json!({ "workflow": workflow, "channel": channel })
        }
    }
}

pub fn signal_options(options: &Value) -> Option<SignalOptions> {
    Some(SignalOptions {
        id: text(options, "id")?,
        ttl: options.get("ttl").cloned(),
    })
}

pub fn outcome_text(outcome: SignalOutcome) -> &'static str {
    match outcome {
        SignalOutcome::Delivered => "delivered",
        SignalOutcome::Buffered => "buffered",
    }
}

pub fn run_filter(filter: &Value) -> RunFilter {
    RunFilter {
        workflow: text(filter, "workflow"),
        status: text(filter, "status"),
        key_prefix: text(filter, "keyPrefix"),
        kind: text(filter, "kind"),
        tag: text(filter, "tag"),
        before: None,
        limit: None,
    }
}

pub fn error_value(error: &WorkflowError) -> Value {
    match error {
        WorkflowError::NotRegistered(error) => match error.version {
            None => json!({ "_tag": "WorkflowNotRegisteredError", "workflow": error.workflow }),
            Some(version) => json!({
                "_tag": "WorkflowNotRegisteredError",
                "workflow": error.workflow,
                "version": version,
            }),
        },
        WorkflowError::RunNotFound(error) => {
            json!({ "_tag": "WorkflowRunNotFoundError", "runId": error.run_id })
        }
        WorkflowError::Input(error) => {
            json!({ "_tag": "WorkflowInputError", "problem": error.problem })
        }
        WorkflowError::HookBusy(error) => {
            json!({ "_tag": "WorkflowHookBusyError", "hook": error.hook })
        }
        // Node's callers are told of no defect here, only that the call did not go through.
        WorkflowError::Broke(message) => {
            json!({ "_tag": "WorkflowInputError", "problem": message })
        }
    }
}

pub fn error_of(error: &Value) -> WorkflowError {
    let field = |key: &str| text(error, key).unwrap_or_default();
    match error["_tag"].as_str() {
        Some("WorkflowNotRegisteredError") => WorkflowNotRegisteredError {
            workflow: field("workflow"),
            version: error["version"].as_i64(),
        }
        .into(),
        Some("WorkflowRunNotFoundError") => WorkflowRunNotFoundError {
            run_id: field("runId"),
        }
        .into(),
        Some("WorkflowHookBusyError") => WorkflowHookBusyError {
            hook: field("hook"),
        }
        .into(),
        _ => WorkflowInputError {
            problem: field("problem"),
        }
        .into(),
    }
}

/// Runs `method` as Node's `Workflows` would. `None` when the arguments are not its own.
pub async fn serve(
    workflows: &dyn WorkflowsService,
    method: &str,
    args: &Value,
) -> Option<Result<Value, WorkflowError>> {
    let value = || args.get("value").cloned().unwrap_or(Value::Null);
    let string = |key: &str| text(args, key);
    Some(match method {
        "start" => {
            let options = start_options(&args["options"])?;
            let input = args.get("input").cloned().unwrap_or(Value::Null);
            let started = workflows.start(&string("workflow")?, input, options).await;
            started.map(|started| json!({ "runId": started.run_id }))
        }
        "signal" => {
            let address = address_of(&args["address"])?;
            let options = signal_options(&args["options"])?;
            let sent = workflows.signal(address, value(), options).await;
            sent.map(|outcome| json!(outcome_text(outcome)))
        }
        "answer" => {
            let (run_id, name) = (string("runId")?, string("name")?);
            (workflows.answer(&run_id, &name, value()).await).map(|()| Value::Null)
        }
        "resume" => (workflows.resume(&string("runId")?).await).map(|()| Value::Null),
        "cancel" => {
            let reason = string("reason");
            let cancelled = workflows.cancel(&string("runId")?, reason.as_deref()).await;
            cancelled.map(|()| Value::Null)
        }
        "get" => workflows.get(&string("runId")?).await,
        "list" => {
            let filter = ListFilter {
                status: string("status"),
                tag: string("tag"),
            };
            workflows.list(Some(filter)).await.map(Value::Array)
        }
        "questions" => workflows.questions().await.map(Value::Array),
        "unfinished" => {
            let runs = workflows.unfinished().await;
            let runs = runs.into_iter();
            Ok(runs
                .map(|run| json!({ "workflow": run.workflow, "version": run.version }))
                .collect())
        }
        "hooks" => workflows.hooks().await.map(Value::Array),
        "deliver" => {
            let delivery = Delivery {
                hook_id: string("hookId")?,
                token: string("token")?,
                request: args.get("request")?.clone(),
                delivery_id: string("deliveryId"),
            };
            let delivered = workflows.deliver(delivery).await;
            delivered.map(|run| run.map_or(Value::Null, |run| json!({ "runId": run.run_id })))
        }
        "stored" => {
            let stored = workflows.stored(&string("prefix")?).await;
            stored.map(|entries| {
                let entries = entries.into_iter();
                entries
                    .map(|entry| json!({ "key": entry.key, "value": entry.value }))
                    .collect()
            })
        }
        "storeSet" => (workflows.store_set(&string("key")?, value()).await).map(|()| Value::Null),
        "storeDelete" => (workflows.store_delete(&string("key")?).await).map(|()| Value::Null),
        "sweep" => workflows.sweep().await.map(|()| Value::Null),
        _ => return None,
    })
}
