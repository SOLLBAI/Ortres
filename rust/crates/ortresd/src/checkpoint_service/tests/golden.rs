//! Replays `rust/fixtures/golden/checkpoint_capture`: the capture service of the orchestrator over
//! this checkpoint service, on a database of its own and the scripted folders Node had.

use std::sync::atomic::AtomicI64;

use ortres_orchestration::checkpoint_capture_service::{
    CaptureEvents, CaptureExecuteInput, CaptureServices, CheckpointCaptureServiceV2,
    CheckpointCaptureServiceV2Shape, layer,
};
use ortres_orchestration::event_sink::EventSinkWriteError;
use ortres_orchestration::event_sink::write_effect::CommitCommandInput;
use ortres_orchestration::sql_client::SqlClient;
use ortres_orchestration::thread_command_executor;
use ortres_store::control_reads::capture_context::get_checkpoint_capture_context;
use ortres_store::projection_apply::ProjectionWriter;
use pretty_assertions::assert_eq;

use super::*;
use crate::project::project_service::test_fixture::{Fixture, NoHosts};

/// Applies what a capture commits to the projections, and keeps it.
pub(super) struct AppliedEvents {
    pub sql: SqlClient,
    pub committed: Mutex<Vec<CommitCommandInput>>,
}

impl AppliedEvents {
    pub fn new(sql: SqlClient) -> Arc<Self> {
        Arc::new(Self {
            sql,
            committed: Mutex::default(),
        })
    }

    pub fn taken(&self) -> Vec<CommitCommandInput> {
        std::mem::take(&mut *self.committed.lock().unwrap())
    }
}

pub(super) async fn apply(sql: &SqlClient, events: &[Value]) {
    sql.run(|connection| {
        let writer = ProjectionWriter {
            connection,
            hosts: &NoHosts,
        };
        for event in events {
            writer.apply(event, None).unwrap();
        }
    })
    .await;
}

impl CaptureEvents for AppliedEvents {
    fn commit_command(
        &self,
        input: CommitCommandInput,
    ) -> BoxFuture<'_, Result<(), EventSinkWriteError>> {
        async move {
            apply(&self.sql, &input.events).await;
            self.committed.lock().unwrap().push(input);
            Ok(())
        }
        .boxed()
    }
}

pub(super) fn capture_service(
    events: &Arc<AppliedEvents>,
    checkpoints: &CheckpointService,
    now: Clock,
) -> CheckpointCaptureServiceV2 {
    layer(CaptureServices {
        sql: events.sql.clone(),
        events: Arc::clone(events) as Arc<dyn CaptureEvents>,
        checkpoints: Arc::new(checkpoints.clone()),
        thread_commands: Arc::new(thread_command_executor::make()),
        now,
    })
}

/// What Git answers in the scripted folders, and what it was asked.
struct Script {
    sql: SqlClient,
    folders: Mutex<Value>,
    refs: Mutex<HashSet<(String, String)>>,
    calls: Mutex<serde_json::Map<String, Value>>,
    /// Events to apply once the next capture runs.
    meanwhile: Mutex<Vec<Value>>,
}

fn git_error(kind: &str) -> Value {
    let tag = match kind {
        "timeout" => "VcsProcessTimeoutError",
        "unsupported" => "VcsUnsupportedOperationError",
        _ => "VcsProcessExitError",
    };
    json!({ "_tag": tag })
}

impl Script {
    /// Notes the call, and answers what the folder has under `key`.
    fn ask(&self, cwd: &str, key: &str, call: String) -> Result<Value, Value> {
        let mut calls = self.calls.lock().unwrap();
        let calls = calls.entry(cwd).or_insert_with(|| json!([]));
        calls.as_array_mut().unwrap().push(call.into());
        let folders = self.folders.lock().unwrap();
        let folder = folders.get(cwd);
        let folder = folder.unwrap_or_else(|| panic!("Git was not scripted in {cwd}"));
        match &folder[key] {
            found if found == "error" => Err(git_error("exit")),
            found => Ok(found.clone()),
        }
    }

    fn write(&self, cwd: &str, key: &str, name: &str, call: String) -> Result<(), Value> {
        if let Some(kind) = self.ask(cwd, key, call)?.as_str() {
            return Err(git_error(kind));
        }
        let mut refs = self.refs.lock().unwrap();
        refs.insert((cwd.to_owned(), name.to_owned()));
        Ok(())
    }
}

fn or_null<T: ToString>(value: Option<T>) -> String {
    value.map_or_else(|| "null".to_owned(), |value| value.to_string())
}

fn scripted(script: &Arc<Script>) -> FakeStore {
    fn with<I: 'static, T: Send + 'static>(
        script: &Arc<Script>,
        answer: impl Fn(&Script, I) -> Result<T, Value> + Send + Sync + 'static,
    ) -> Reply<I, T> {
        let script = Arc::clone(script);
        answers(move |input| answer(&script, input))
    }
    FakeStore {
        is_git_repository: with(script, |script, cwd: String| {
            let found = script.ask(&cwd, "repository", "isGitRepository".to_owned())?;
            Ok(found.as_bool().unwrap())
        }),
        resolve_clean_head: with(script, |script, cwd: String| {
            let found = script.ask(&cwd, "cleanHead", "resolveCleanHead".to_owned())?;
            Ok(found.as_str().map(str::to_owned))
        }),
        has_checkpoint_ref: with(script, |script, (cwd, name): (String, String)| {
            script.ask(&cwd, "ref", format!("hasCheckpointRef {name}"))?;
            Ok(script.refs.lock().unwrap().contains(&(cwd, name)))
        }),
        capture_checkpoint: {
            let script = Arc::clone(script);
            Box::new(move |(folder, previous)| {
                let script = Arc::clone(&script);
                async move {
                    let events = std::mem::take(&mut *script.meanwhile.lock().unwrap());
                    apply(&script.sql, &events).await;
                    let CheckpointFolder {
                        cwd,
                        checkpoint_ref,
                        exclude_paths,
                    } = folder;
                    let call = format!(
                        "captureCheckpoint {checkpoint_ref} after {} without [{}]",
                        or_null(previous),
                        exclude_paths.join(",")
                    );
                    script.write(&cwd, "capture", &checkpoint_ref, call)
                }
                .boxed()
            })
        },
        capture_head_checkpoint: with(script, |script, input: CaptureHeadInput| {
            let CaptureHeadInput {
                cwd,
                checkpoint_ref,
                head,
                seen_at,
            } = input;
            let call = format!(
                "captureHeadCheckpoint {checkpoint_ref} of {head} seen {}",
                or_null(seen_at)
            );
            script.write(&cwd, "captureHead", &checkpoint_ref, call)
        }),
        numstat: with(
            script,
            |script, (range, excluded): (CheckpointRange, Vec<String>)| {
                let CheckpointRange { cwd, from, to } = range;
                let call = format!("numstat {from} {to} without [{}]", excluded.join(","));
                let found = script.ask(&cwd, "numstat", call)?;
                Ok(text(&found).to_owned())
            },
        ),
        list_authored_paths: with(script, |script, range: CheckpointRange| {
            let CheckpointRange { cwd, from, to } = range;
            let call = format!("listAuthoredPaths {from} {to}");
            let found = script.ask(&cwd, "authored", call)?;
            let paths = found.as_array().map(|paths| paths.iter());
            Ok(paths.map(|paths| paths.map(|path| text(path).to_owned()).collect()))
        }),
        ..FakeStore::default()
    }
}

/// `{ commandId, threadId, … }` as the recorder wrote it, with the events' own ids left out.
fn recorded(command: CommitCommandInput) -> Value {
    let CommitCommandInput {
        command_id,
        thread_id,
        command_type,
        accepted_at,
        mut events,
        effects,
        cancel_unsettled_effects,
        update_delegated_completion_only_run_id,
    } = command;
    assert!(effects.is_empty() && cancel_unsettled_effects.is_none());
    assert_eq!(update_delegated_completion_only_run_id, None);
    for event in &mut events {
        assert!(event.as_object_mut().unwrap().remove("id").is_some());
    }
    json!({
        "commandId": command_id,
        "threadId": thread_id,
        "commandType": command_type,
        "acceptedAt": accepted_at,
        "events": events,
        "effects": [],
    })
}

fn cause_of(cause: &Value) -> Value {
    match &cause["_tag"] {
        Value::Null => cause.clone(),
        tag => tag.clone(),
    }
}

async fn replay(name: &str, steps: &[Value]) {
    let start = ortres_store::payload_scalars::iso_millis("2026-05-01T00:00:00.000Z");
    let millis = Arc::new(AtomicI64::new(start.unwrap()));
    let now: Clock = {
        let millis = Arc::clone(&millis);
        Arc::new(move || millis.load(Ordering::Relaxed))
    };
    let events = AppliedEvents::new(Fixture::new().deps.sql.clone());
    let script = Arc::new(Script {
        sql: events.sql.clone(),
        folders: Mutex::new(json!({})),
        refs: Mutex::default(),
        calls: Mutex::default(),
        meanwhile: Mutex::default(),
    });
    let tracked = TrackedFolders::default();
    let store = Arc::new(scripted(&script));
    let checkpoints = service_with(store, "/work/shop", &tracked, Arc::clone(&now));
    let captures = capture_service(&events, &checkpoints, now);
    let calls = || Value::Object(std::mem::take(&mut *script.calls.lock().unwrap()));

    for (index, step) in steps.iter().enumerate() {
        let at = format!("{name}, step {index}");
        let id = |key: &str| text(&step[key]).to_owned();
        match text(&step["op"]) {
            "apply" => apply(&events.sql, step["events"].as_array().unwrap()).await,
            "git" => *script.folders.lock().unwrap() = step["folders"].clone(),
            "folders" => {
                *tracked.lock().unwrap() = (step["folders"].as_array().unwrap().iter())
                    .map(|folder| Tracked {
                        name: text(&folder["name"]).to_owned(),
                        path: text(&folder["path"]).to_owned(),
                        is_git_repository: folder["isGitRepository"] == true,
                    })
                    .collect();
            }
            "now" => {
                let next = ortres_store::payload_scalars::iso_millis(text(&step["now"]));
                millis.store(next.unwrap(), Ordering::Relaxed);
            }
            "captureBaseline" => {
                let captured = (checkpoints.0).capture_baseline(
                    step["scope"].clone(),
                    step["ordinalWithinScope"].as_i64().unwrap(),
                    Some(step["thread"].clone()),
                );
                let error = match captured.await {
                    Ok(()) => Value::Null,
                    Err(mut error) => {
                        error["cause"] = cause_of(&error["cause"]);
                        error
                    }
                };
                assert_eq!(error, step["error"], "{at}");
                assert_eq!(calls(), step["calls"], "{at}");
            }
            "execute" => {
                let meanwhile = step["meanwhile"].as_array().cloned();
                *script.meanwhile.lock().unwrap() = meanwhile.unwrap_or_default();
                let input = CaptureExecuteInput {
                    thread_id: id("threadId"),
                    run_id: id("runId"),
                    scope_id: id("scopeId"),
                };
                let error = match captures.execute(&input).await {
                    Ok(()) => Value::Null,
                    Err(error) => json!({
                        "_tag": "CheckpointCaptureExecutionError",
                        "threadId": error.thread_id,
                        "runId": error.run_id,
                        "scopeId": error.scope_id,
                        "cause": cause_of(&error.cause.0),
                    }),
                };
                assert_eq!(error, step["error"], "{at}");
                assert_eq!(calls(), step["calls"], "{at}");
                let commands: Vec<_> = events.taken().into_iter().map(recorded).collect();
                assert_eq!(Value::Array(commands), step["commands"], "{at}");
            }
            "context" => {
                let found = events
                    .sql
                    .read(|connection| {
                        get_checkpoint_capture_context(
                            connection,
                            &id("threadId"),
                            &id("runId"),
                            &id("scopeId"),
                        )
                    })
                    .await;
                let Ok(mut found) = found else {
                    assert_eq!(step["error"], "ProjectionStoreThreadNotFoundError", "{at}");
                    continue;
                };
                found.preserved_checkpoint_ordinals.sort_unstable();
                found.repository_scopes_with_baseline.sort_unstable();
                let found = json!({
                    "thread": {
                        "projectId": found.project_id,
                        "worktreePath": found.worktree_path,
                    },
                    "sideChat": found.side_chat,
                    "run": found.run,
                    "rootNode": found.root_node,
                    "scope": found.scope,
                    "providerThread": found.provider_thread,
                    "preservedCheckpointOrdinals": found.preserved_checkpoint_ordinals,
                    "repositoryScopes": found.repository_scopes,
                    "repositoryScopesWithBaseline": found.repository_scopes_with_baseline,
                });
                assert_eq!(found, step["context"], "{at}");
            }
            other => panic!("unknown step {other}"),
        }
    }
}

#[tokio::test]
async fn captures_what_node_captured() {
    let recorded = include_str!("../../../../../fixtures/golden/checkpoint_capture/node.jsonl");
    let scenarios: Vec<Value> = (recorded.lines())
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(scenarios.len(), 18);
    for scenario in &scenarios {
        let steps = scenario["steps"].as_array().unwrap();
        replay(text(&scenario["name"]), steps).await;
    }
}
