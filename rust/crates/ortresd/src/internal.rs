//! The loopback listener the Node server dials back into, so it can call what
//! ortresd owns (apps/server/src/ortresd/OrtresdInternal.ts). Only a client
//! presenting the sidecar secret gets a socket; one serves the whole process.

use crate::acp_registry_host::agent_process_host;
use crate::acp_registry_routes;
use crate::device::device_service::rpc as devices;
use crate::inference::inference_host::rpc as inference;
use crate::inference::local_engine_manager::rpc as local_engines;
use crate::net::{SIDECAR_HEADER, secret_matches};
use crate::node_calls::NodeCalls;
use crate::orchestration_worker_schedule::{Outcome, Schedule};
use crate::owned_tables::{Caller, OwnedTables};
use crate::project::project_clone_host;
use crate::proxy::status;
use crate::pull_request::pull_request_service::live::guides as review_guides;
use crate::pull_request::pull_request_service::live::refreshes as pull_request_refreshes;
use crate::secrets::secret_host;
use crate::server_lifecycle_events::ServerLifecycleEvents;
use crate::task_input::{Source, TaskWrite};
use crate::task_service;
use crate::team_workspace_service::{self, WorkspaceWrite};
use crate::usage::usage_limit_sources_host as usage_limits;
use crate::vcs_branch::{self, VcsState};
use crate::workspace::task_folders::store::{put_owned, remove_owned};
use crate::workspace::workspace_folders::TaskFolder;
use axum::body::Body;
use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::http::{HeaderMap, Response, StatusCode};
use futures::{FutureExt, SinkExt, StreamExt, TryStreamExt, future, stream};
use ortres_orchestration::event_store_sql::SqlOrchestrationEventStore;
use ortres_orchestration::sql_client::SqlClient;
use ortres_protocol::{Failure, Router, ServerOptions, serve_connection};
use ortres_shared::host_process::repaired_environment;
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::sync::{Arc, OnceLock};
use tokio::net::TcpListener;

/// Where Node finds this listener; Node keeps its own code paths without it.
pub const URL_ENV: &str = "ORTRES_ORTRESD_URL";
const PATH: &str = "/internal";
const PING: &str = "internal.ping";
const HOST_ENVIRONMENT: &str = "internal.host.environment";
const TICKS: &str = "internal.ticks";
const STREAM_BRANCH_STATUS: &str = "internal.vcs.streamBranchStatus";
const REFRESH_BRANCH_STATUS: &str = "internal.vcs.refreshBranchStatus";
const STREAM_BRANCH_CHANGES: &str = "internal.vcs.streamBranchChanges";
const READ_LOCAL_STATUS: &str = "internal.vcs.readLocalStatus";
const READ_REMOTE_DETAILS: &str = "internal.vcs.readRemoteDetails";
const READ_REMOTE_STATUS: &str = "internal.vcs.readRemoteStatus";
const STREAM_STATUS: &str = "internal.vcs.streamStatus";
const GET_STATUS: &str = "internal.vcs.getStatus";
const REFRESH_STATUS: &str = "internal.vcs.refreshStatus";
const REFRESH_LOCAL_STATUS: &str = "internal.vcs.refreshLocalStatus";
const REFRESH_PULL_REQUEST_STATUS: &str = "internal.vcs.refreshPullRequestStatus";
const REFRESH_AFTER_CHECKOUT: &str = "internal.vcs.refreshAfterCheckout";
const FORGET_REPOSITORY_IDENTITIES: &str = "internal.projects.forgetRepositoryIdentities";
const NODE_REQUESTS: &str = "internal.vcs.nodeRequests";
const ANSWER: &str = "internal.vcs.answer";
const LIFECYCLE_PUBLISH: &str = "internal.lifecycle.publish";
const PLAN_THREAD_CREATE: &str = "internal.orchestration.planThreadCreate";
const SCHEDULE_EFFECT_WORK: &str = "internal.orchestration.scheduleEffectWork";
const FINISH_EFFECT_ATTEMPT: &str = "internal.orchestration.finishEffectAttempt";
const WAKE_EFFECT_WORK: &str = "internal.orchestration.wakeEffectWork";
const CLEANUP_ATTACHMENTS: &str = "internal.orchestration.cleanupAttachments";
const REPLAY_THREAD: &str = "internal.orchestration.replayThread";
const STREAM_THREAD: &str = "internal.orchestration.streamThread";
const THREAD_COMMITS: &str = "internal.orchestration.threadCommits";
const THREAD_REPLAY_LIMIT: i64 = 129;
const MAX_REPLAY_BYTES: usize = 2 * 1024 * 1024;
const TASKS: &str = "internal.tasks.";
const TEAM_WORKSPACE: &str = "internal.teamWorkspace.";
const TASK_FOLDERS: &str = "internal.taskFolders.";
const STREAM_TASK_CHANGES: &str = "internal.tasks.streamChanges";
/// What Node's services write to the tables ortresd owns.
const TABLE_WRITES: [&str; 14] = [
    "internal.tasks.create",
    "internal.tasks.update",
    "internal.tasks.setStatus",
    "internal.tasks.claim",
    "internal.tasks.confirm",
    "internal.tasks.assign",
    "internal.tasks.addUpdate",
    "internal.tasks.delete",
    "internal.teamWorkspace.save",
    "internal.teamWorkspace.claimRequest",
    "internal.teamWorkspace.releaseRequest",
    "internal.teamWorkspace.moveTeam",
    "internal.taskFolders.put",
    "internal.taskFolders.remove",
];
const MAX_MESSAGE_BYTES: usize = 64 << 20;

pub fn url(address: SocketAddr) -> String {
    format!("ws://{address}{PATH}")
}

type LiveThreads = Arc<OnceLock<SqlOrchestrationEventStore>>;

struct Internal {
    secret: String,
    vcs: Arc<VcsState>,
    lifecycle: ServerLifecycleEvents,
    tables: Arc<OwnedTables>,
    read_store: Arc<OnceLock<Arc<crate::db::Store>>>,
    live_threads: LiveThreads,
    effect_schedule: Arc<Schedule>,
    background: Arc<crate::background::background_policy::live_policy::LivePolicy>,
}

/// Takes what Node repaired in its own environment, and the certificates it trusts. The values are
/// never logged or echoed.
fn receive_environment(payload: &Value) -> Result<Value, Failure> {
    let variables = payload.get("variables").and_then(Value::as_object);
    let Some(variables) = variables else {
        return Err(Failure::Die(json!("Expected variables")));
    };
    repaired_environment().replace(
        variables.iter().filter_map(|(name, value)| {
            value.as_str().map(|value| (name.clone(), value.to_owned()))
        }),
    );
    if let Some(certificates) = payload.get("certificates").and_then(Value::as_str) {
        ortres_provider::outbound_client::trust(certificates);
    }
    Ok(Value::Null)
}

pub async fn serve(
    listener: TcpListener,
    secret: String,
    vcs: Arc<VcsState>,
    lifecycle: ServerLifecycleEvents,
    tables: Arc<OwnedTables>,
    read_store: Arc<OnceLock<Arc<crate::db::Store>>>,
    background: Arc<crate::background::background_policy::live_policy::LivePolicy>,
) -> std::io::Result<()> {
    crate::preview::sessions_rpc::start(vcs.node());
    let app = axum::Router::new()
        .route(PATH, axum::routing::get(upgrade))
        .with_state(Arc::new(Internal {
            secret,
            vcs,
            lifecycle,
            tables,
            read_store,
            live_threads: Arc::default(),
            effect_schedule: Arc::default(),
            background,
        }));
    let app = app.merge(crate::auth::cli_channel::router(listener.local_addr()?));
    axum::serve(listener, app).await
}

async fn upgrade(
    State(internal): State<Arc<Internal>>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response<Body> {
    let authorized = headers
        .get(SIDECAR_HEADER)
        .is_some_and(|presented| secret_matches(presented.as_bytes(), internal.secret.as_bytes()));
    if !authorized {
        return status(StatusCode::UNAUTHORIZED);
    }
    let vcs = internal.vcs.clone();
    let lifecycle = internal.lifecycle.clone();
    let tables = internal.tables.clone();
    let read_store = internal.read_store.clone();
    let live_threads = internal.live_threads.clone();
    let effect_schedule = internal.effect_schedule.clone();
    let background = internal.background.clone();
    upgrade
        .max_message_size(MAX_MESSAGE_BYTES)
        .on_upgrade(move |socket| {
            serve_socket(
                socket,
                router(
                    vcs,
                    lifecycle,
                    tables,
                    read_store,
                    live_threads,
                    effect_schedule,
                    background,
                ),
            )
        })
}

async fn serve_socket(socket: WebSocket, router: Router) {
    let (outgoing, incoming) = socket.split();
    let incoming = incoming
        .take_while(|message| future::ready(message.is_ok()))
        .filter_map(|message| {
            future::ready(match message {
                Ok(Message::Text(text)) => Some(text.as_str().to_string()),
                _ => None,
            })
        })
        .boxed();
    let outgoing = outgoing
        .with(|text: String| future::ready(Ok::<_, axum::Error>(Message::Text(text.into()))));
    serve_connection(
        incoming,
        Box::pin(outgoing),
        Arc::new(router),
        ServerOptions::default(),
    )
    .await;
}

fn invalid(tag: &str) -> Failure {
    Failure::Die(json!(format!("Invalid payload for {tag}")))
}

/// A write of Node's `TaskFolderStore`.
async fn write_task_folders(
    tables: &OwnedTables,
    tag: &str,
    method: &str,
    payload: &Value,
) -> Result<Value, Failure> {
    let written = match method {
        "put" => {
            let task_folder: TaskFolder =
                serde_json::from_value(payload.clone()).map_err(|_| invalid(tag))?;
            let now = crate::owned_tables::now_iso();
            put_owned(tables, Caller::Node, task_folder, now).await?
        }
        "remove" => {
            let root = payload.get("root").and_then(Value::as_str);
            let root = root.ok_or_else(|| invalid(tag))?.to_owned();
            remove_owned(tables, Caller::Node, root).await?
        }
        _ => return Err(invalid(tag)),
    };
    written
        .map(|()| Value::Null)
        .map_err(|error| Failure::Fail(error.to_json()))
}

/// A write of Node's `TaskService`, `TeamWorkspaceService` or `TaskFolderStore`.
async fn write_tables(
    tables: &OwnedTables,
    node: &Arc<NodeCalls>,
    tag: &str,
    payload: &Value,
) -> Result<Value, Failure> {
    if let Some(method) = tag.strip_prefix(TASKS) {
        let write = TaskWrite::read(method, payload, Source::Node).ok_or_else(|| invalid(tag))?;
        return task_service::write(tables, Caller::Node, write).await;
    }
    if let Some(method) = tag.strip_prefix(TASK_FOLDERS) {
        return write_task_folders(tables, tag, method, payload).await;
    }
    let write = tag
        .strip_prefix(TEAM_WORKSPACE)
        .and_then(|method| WorkspaceWrite::read(method, payload, Source::Node))
        .ok_or_else(|| invalid(tag))?;
    team_workspace_service::write(tables, node, Caller::Node, write).await
}

fn read_thread_replay(connection: &rusqlite::Connection, payload: &Value) -> Option<Value> {
    use ortres_store::orchestration_event_store::{AgentEventFilter, read_agent_events_page};

    let thread_id = payload.get("threadId")?.as_str()?;
    let after = payload.get("afterSequence")?.as_i64()?;
    let through = payload.get("throughSequence")?.as_i64()?;
    if thread_id.is_empty() || !(0..=through).contains(&after) || through > 9_007_199_254_740_991 {
        return None;
    }
    let page = read_agent_events_page(
        connection,
        after,
        THREAD_REPLAY_LIMIT,
        &AgentEventFilter {
            thread_id: Some(thread_id.to_owned()),
            through_sequence: Some(through),
            ..AgentEventFilter::default()
        },
    )
    .ok()?;
    let value = Value::Array(page.events);
    (serde_json::to_vec(&value).ok()?.len() <= MAX_REPLAY_BYTES).then_some(value)
}

/// The `cwd` of a `VcsStatusInput` Node already decoded.
fn cwd(payload: &Value) -> Result<String, Failure> {
    payload
        .get("cwd")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| Failure::Die(json!("Expected string\n  at [\"cwd\"]")))
}

/// A detailed status call of Node's broadcaster proxy: `None` hands it back.
fn status_call<F, Fut>(
    vcs: &Arc<VcsState>,
    run: F,
) -> impl Fn(Value, ortres_protocol::RequestContext) -> ortres_protocol::server::UnaryResult + use<F, Fut>
where
    F: Fn(Arc<VcsState>, Value) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Option<Value>> + Send + 'static,
{
    let vcs = vcs.clone();
    move |payload, _| {
        let answer = run(vcs.clone(), payload);
        async move { answer.await.ok_or_else(crate::methods::hand_back) }.boxed()
    }
}

/// `internal.storageCleanup.sweep` (OrtresdStorageCleanup.ts).
fn with_storage_cleanup(router: Router, vcs: &Arc<VcsState>, tables: &Arc<OwnedTables>) -> Router {
    let (vcs, tables) = (vcs.clone(), tables.clone());
    router.unary("internal.storageCleanup.sweep", move |payload, _| {
        let (vcs, tables) = (vcs.clone(), tables.clone());
        async move { crate::storage_cleanup::live::sweep(&vcs, &tables, &payload).await }.boxed()
    })
}

/// What Node's `VcsStatusBroadcaster` asks of ortresd. A read that fails with
/// `OrtresdDefer` (a stream's only ever before its first value) is Node's to run.
fn router(
    vcs: Arc<VcsState>,
    lifecycle: ServerLifecycleEvents,
    tables: Arc<OwnedTables>,
    read_store: Arc<OnceLock<Arc<crate::db::Store>>>,
    live_threads: LiveThreads,
    effect_schedule: Arc<Schedule>,
    background: Arc<crate::background::background_policy::live_policy::LivePolicy>,
) -> Router {
    use crate::vcs_status::owner;
    let lifecycle_publish = lifecycle;
    let detailed_vcs = vcs.clone();
    let identities_vcs = vcs.clone();
    let changes_vcs = vcs.clone();
    let status_vcs = vcs.clone();
    let refresh_vcs = vcs.clone();
    let local_vcs = vcs.clone();
    let remote_vcs = vcs.clone();
    let remote_status_vcs = vcs.clone();
    let node = vcs.node().clone();
    let answers = vcs.node().clone();
    let live_read_store = read_store.clone();
    let cleanup_store = read_store.clone();
    let commit_signals = live_threads.clone();
    let attempts = effect_schedule.clone();
    let completions = effect_schedule.clone();
    let router = acp_registry_routes::routes(Router::new(), agent_process_host);
    let router = background.routes(router);
    let router = crate::resource_monitor::resource_monitor::bridge::RESOURCES.routes(router);
    let router = crate::terminal_rpc::node_routes(
        router,
        &crate::terminal_rpc::TERMINALS,
        vcs.node(),
        Some(Arc::new(crate::terminal_native_pty::NativePty)),
    );
    let router = with_storage_cleanup(router, &vcs, &tables);
    let router = TABLE_WRITES.iter().fold(router, |router, tag| {
        let (tables, node) = (tables.clone(), vcs.node().clone());
        router.unary(tag, move |payload, _| {
            let (tables, node) = (tables.clone(), node.clone());
            async move { write_tables(&tables, &node, tag, &payload).await }.boxed()
        })
    });
    let router = local_engines::UNARY
        .iter()
        .fold(router, |router, (tag, _)| {
            router.unary(&format!("internal.{tag}"), move |payload, _| {
                async move { local_engines::answer_here(tag, &payload).await }.boxed()
            })
        });
    let router = devices::INTERNAL_UNARY.iter().fold(router, |router, tag| {
        router.unary(tag, move |payload, _| {
            async move { devices::answer_internal(tag, payload).await }.boxed()
        })
    });
    let router = router.stream(devices::INTERNAL_STREAM, |_, _| devices::internal_stream());
    let router = inference::routes(router);
    let router = secret_host::routes(router);
    let router = usage_limits::routes(router);
    let router = crate::preview::port_scanner::rpc::routes(router);
    let router = crate::preview::sessions_rpc::node_routes(router);
    let router = crate::provider_install::internal_routes(router);
    let router = crate::provider_sign_in::internal_routes(router);
    let router = crate::provider_reset_credit::internal_routes(router);
    let router = project_clone_host::routes(router, &project_clone_host::PROJECT_CLONES);
    let router = pull_request_refreshes::routes(router, &pull_request_refreshes::REFRESHES);
    let router = review_guides::node_routes(router, &review_guides::REVIEW_GUIDES);
    let router = crate::scheduled_tasks::host::routes(router, &tables, vcs.node());
    let router = crate::workflows::host::routes(router, &tables, vcs.node());
    let router = crate::database_storage_host::routes(router, &tables, vcs.node());
    let router = crate::peer::rpc::internal_routes(router, &tables, vcs.node());
    let router = crate::orchestrator_runtime::takeover_rpc::routes(router);
    let router = crate::auth::owner::routes(router);
    let router = crate::orchestrator_host_ports::host_events::routes(router);
    router
        .stream(SCHEDULE_EFFECT_WORK, move |_, _| attempts.start())
        .unary(FINISH_EFFECT_ATTEMPT, move |payload, _| {
            let completions = completions.clone();
            async move {
                let id = payload["id"]
                    .as_u64()
                    .ok_or_else(|| invalid(FINISH_EFFECT_ATTEMPT))?;
                let result = match payload["outcome"].as_str() {
                    Some("worked") => Outcome::Worked,
                    Some("idle") => Outcome::Idle(payload["nextClaimableAt"].as_i64()),
                    Some("failed") => Outcome::Failed,
                    _ => return Err(invalid(FINISH_EFFECT_ATTEMPT)),
                };
                completions.finish(id, result);
                Ok(Value::Null)
            }
            .boxed()
        })
        .unary(WAKE_EFFECT_WORK, move |_, _| {
            effect_schedule.wake();
            future::ready(Ok(Value::Null)).boxed()
        })
        .unary(CLEANUP_ATTACHMENTS, move |payload, _| {
            let attachments_dir = cleanup_store
                .get()
                .and_then(|store| store.attachments_dir());
            async move {
                let Some(attachments_dir) = attachments_dir else {
                    return Err(crate::methods::hand_back_because(
                        crate::methods::HandBack::Db,
                    ));
                };
                tokio::task::spawn_blocking(move || {
                    let ids = payload["attachmentIds"]
                        .as_array()
                        .ok_or_else(|| invalid(CLEANUP_ATTACHMENTS))?;
                    crate::attachments_delete::cleanup_effect(&attachments_dir, ids)
                })
                .await
                .map_err(|error| Failure::Die(json!(error.to_string())))?
            }
            .boxed()
        })
        .unary(PLAN_THREAD_CREATE, |payload, _| {
            async move {
                let command = &payload["command"];
                let occurred_at = payload["occurredAt"]
                    .as_str()
                    .ok_or_else(|| invalid(PLAN_THREAD_CREATE))?;
                let mut event_id = Some(
                    payload["eventId"]
                        .as_str()
                        .filter(|id| !id.is_empty())
                        .ok_or_else(|| invalid(PLAN_THREAD_CREATE))?
                        .to_owned(),
                );
                let plan = ortres_orchestration::thread_create::plan(command, occurred_at, || {
                    event_id
                        .take()
                        .ok_or_else(|| "Expected a single thread.created event".into())
                })
                .map_err(|_| invalid(PLAN_THREAD_CREATE))?;
                plan.events
                    .into_iter()
                    .next()
                    .ok_or_else(|| invalid(PLAN_THREAD_CREATE))
            }
            .boxed()
        })
        .unary(REPLAY_THREAD, move |payload, _| {
            let store = read_store.get().cloned();
            async move {
                let Some(store) = store else {
                    return Ok(Value::Null);
                };
                tokio::task::spawn_blocking(move || {
                    Ok(store
                        .read(|connection| read_thread_replay(connection, &payload))
                        .unwrap_or(Value::Null))
                })
                .await
                .map_err(|error| Failure::Die(json!(error.to_string())))?
            }
            .boxed()
        })
        .stream(STREAM_THREAD, move |payload, _| {
            let db = live_read_store.get().cloned();
            let live = live_threads.clone();
            stream::once(async move {
                let Some(thread_id) = payload
                    .get("threadId")
                    .and_then(Value::as_str)
                    .filter(|id| !id.is_empty())
                    .map(str::to_owned)
                else {
                    return Err(invalid(STREAM_THREAD));
                };
                let Some(after) = payload
                    .get("afterSequence")
                    .and_then(Value::as_i64)
                    .filter(|after| (0..=9_007_199_254_740_991).contains(after))
                else {
                    return Err(invalid(STREAM_THREAD));
                };
                let store = tokio::task::spawn_blocking(move || {
                    if let Some(store) = live.get() {
                        return Some(store.clone());
                    }
                    let database = db?.open_separate()?;
                    Some(
                        live.get_or_init(|| {
                            SqlOrchestrationEventStore::new(SqlClient::new(
                                database.into_connection(),
                            ))
                        })
                        .clone(),
                    )
                })
                .await
                .ok()
                .flatten()
                .ok_or_else(|| Failure::Die(json!({"_tag":"OrtresdDefer"})))?;
                Ok(store
                    .follow_external_thread(thread_id, after)
                    .map_ok(|event| vec![event])
                    .map_err(Failure::Die))
            })
            .try_flatten()
            .boxed()
        })
        .unary(THREAD_COMMITS, move |payload, _| {
            let signals = commit_signals.clone();
            async move {
                let ids = payload
                    .get("threadIds")
                    .and_then(Value::as_array)
                    .filter(|ids| ids.len() <= 256)
                    .ok_or_else(|| invalid(THREAD_COMMITS))?;
                if let Some(store) = signals.get() {
                    store.signal_threads(ids.iter().filter_map(Value::as_str));
                }
                Ok(Value::Null)
            }
            .boxed()
        })
        .stream(STREAM_TASK_CHANGES, move |payload, _| {
            match payload.get("projectId").and_then(Value::as_str) {
                Some(id) => task_service::stream_changes(tables.clone(), id.to_string()),
                None => stream::once(async { Err(invalid(STREAM_TASK_CHANGES)) }).boxed(),
            }
        })
        .stream(STREAM_BRANCH_STATUS, move |payload, _| {
            match cwd(&payload) {
                Ok(cwd) => vcs_branch::stream_branch_status(status_vcs.clone(), cwd),
                Err(failure) => stream::once(async { Err(failure) }).boxed(),
            }
        })
        .unary(REFRESH_BRANCH_STATUS, move |payload, _| {
            let vcs = refresh_vcs.clone();
            async move {
                let branch = vcs_branch::refresh_branch(vcs, cwd(&payload)?).await?;
                Ok(branch.to_json())
            }
            .boxed()
        })
        .stream(STREAM_BRANCH_CHANGES, move |_, _| {
            vcs_branch::stream_branch_changes(changes_vcs.clone())
        })
        .unary(READ_LOCAL_STATUS, move |payload, _| {
            let vcs = local_vcs.clone();
            async move { crate::vcs_status::read_local(&vcs, &payload).await }.boxed()
        })
        .unary(READ_REMOTE_DETAILS, move |payload, _| {
            let vcs = remote_vcs.clone();
            async move { crate::vcs_status::read_remote(&vcs, &payload).await }.boxed()
        })
        .unary(READ_REMOTE_STATUS, move |payload, _| {
            let vcs = remote_status_vcs.clone();
            async move {
                let cwd = cwd(&payload)?;
                crate::vcs_status::remote_status(&vcs, &cwd)
                    .await
                    .ok_or_else(crate::methods::hand_back)
            }
            .boxed()
        })
        .stream(STREAM_STATUS, move |payload, _| {
            let include_remote = payload.get("includeRemote") != Some(&Value::Bool(false));
            match cwd(&payload) {
                Ok(cwd) => owner::stream_status(detailed_vcs.clone(), cwd, include_remote),
                Err(failure) => stream::once(async { Err(failure) }).boxed(),
            }
        })
        .unary(
            GET_STATUS,
            status_call(&vcs, |vcs, payload| async move {
                owner::get_status(&vcs, cwd(&payload).ok()?).await.ok()
            }),
        )
        .unary(
            REFRESH_STATUS,
            status_call(&vcs, |vcs, payload| async move {
                let local_only = owner::flag(&payload, "localOnly")?;
                owner::refresh_status(&vcs, cwd(&payload).ok()?, local_only)
                    .await
                    .ok()
            }),
        )
        .unary(
            REFRESH_LOCAL_STATUS,
            status_call(&vcs, |vcs, payload| async move {
                owner::refresh_local_status(&vcs, cwd(&payload).ok()?)
                    .await
                    .ok()
            }),
        )
        .unary(
            REFRESH_PULL_REQUEST_STATUS,
            status_call(&vcs, |vcs, payload| async move {
                owner::refresh_pull_request_status(&vcs, cwd(&payload).ok()?)
                    .await
                    .ok()
            }),
        )
        .unary(
            REFRESH_AFTER_CHECKOUT,
            status_call(&vcs, |vcs, payload| async move {
                owner::refresh_after_checkout(&vcs, cwd(&payload).ok()?)
                    .await
                    .ok()
                    .map(|()| Value::Null)
            }),
        )
        .unary(FORGET_REPOSITORY_IDENTITIES, move |payload, _| {
            for root in payload["workspaceRoots"].as_array().into_iter().flatten() {
                identities_vcs.forget_repository_identity(root.as_str().unwrap_or_default());
            }
            future::ready(Ok(Value::Null)).boxed()
        })
        .stream(NODE_REQUESTS, move |_, _| node.subscribe())
        .unary(ANSWER, move |payload, _| {
            let id = payload.get("id").and_then(Value::as_u64);
            let exit = payload.get("exit").and_then(ortres_protocol::Exit::decode);
            let answered = match (id, exit) {
                (Some(id), Some(exit)) => {
                    answers.answer(id, exit);
                    Ok(Value::Null)
                }
                _ => Err(Failure::Die(json!("Expected an id and an exit"))),
            };
            future::ready(answered).boxed()
        })
        .unary(LIFECYCLE_PUBLISH, move |payload, _| {
            if !payload.is_object() {
                return future::ready(Err(Failure::Die(json!("Expected object")))).boxed();
            }
            lifecycle_publish.publish(payload);
            future::ready(Ok(Value::Null)).boxed()
        })
        .unary(PING, |_, _| async { Ok(json!("pong")) }.boxed())
        .unary(HOST_ENVIRONMENT, |payload, _| {
            future::ready(receive_environment(&payload)).boxed()
        })
        .stream(TICKS, |payload, _| {
            let Some(count) = payload.get("count").and_then(Value::as_u64) else {
                let defect = json!("Expected a non-negative integer\n  at [\"count\"]");
                return stream::once(async { Err(Failure::Die(defect)) }).boxed();
            };
            // One tick per Chunk, so each waits for the client's Ack.
            stream::iter(0..count)
                .then(|tick| async move {
                    tokio::task::yield_now().await;
                    Ok(vec![json!(tick)])
                })
                .boxed()
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ortres_protocol::{CallError, Client, ClientOptions};
    use pretty_assertions::assert_eq;
    use tokio_tungstenite::tungstenite::Message as WsMessage;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;

    async fn listen() -> std::io::Result<String> {
        listen_with(Arc::default()).await
    }

    async fn listen_with(vcs: Arc<VcsState>) -> std::io::Result<String> {
        listen_with_lifecycle(vcs, crate::server_lifecycle_events::layer()).await
    }

    async fn listen_with_lifecycle(
        vcs: Arc<VcsState>,
        lifecycle: ServerLifecycleEvents,
    ) -> std::io::Result<String> {
        listen_to(vcs, lifecycle, Arc::default()).await
    }

    async fn listen_to(
        vcs: Arc<VcsState>,
        lifecycle: ServerLifecycleEvents,
        tables: Arc<OwnedTables>,
    ) -> std::io::Result<String> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        tokio::spawn(serve(
            listener,
            "secret".into(),
            vcs,
            lifecycle,
            tables,
            Arc::default(),
            crate::background::background_policy::live_policy::LivePolicy::new(),
        ));
        Ok(url(address))
    }

    async fn connect(url: &str, secret: Option<&str>) -> Result<Client, String> {
        let mut request = url.into_client_request().map_err(|e| e.to_string())?;
        if let Some(secret) = secret {
            request.headers_mut().insert(
                SIDECAR_HEADER,
                secret.parse().map_err(|_| "bad header".to_string())?,
            );
        }
        let (socket, _) = tokio_tungstenite::connect_async(request)
            .await
            .map_err(|e| e.to_string())?;
        let (outgoing, incoming) = socket.split();
        let incoming = incoming
            .filter_map(|message| {
                future::ready(match message {
                    Ok(WsMessage::Text(text)) => Some(text.as_str().to_string()),
                    _ => None,
                })
            })
            .boxed();
        let outgoing = outgoing.with(|text: String| {
            future::ready(Ok::<_, tokio_tungstenite::tungstenite::Error>(
                WsMessage::Text(text.into()),
            ))
        });
        let (client, driver) =
            Client::connect(incoming, Box::pin(outgoing), ClientOptions::default());
        tokio::spawn(driver);
        Ok(client)
    }

    #[tokio::test]
    async fn serves_the_internal_methods_to_the_sidecar() -> Result<(), String> {
        let url = listen().await.map_err(|e| e.to_string())?;
        let client = connect(&url, Some("secret")).await?;
        assert_eq!(client.call(PING, Value::Null).await, Ok(json!("pong")));
        let ticks: Vec<_> = client
            .subscribe(TICKS, json!({ "count": 3 }))
            .collect()
            .await;
        assert_eq!(ticks, vec![Ok(json!(0)), Ok(json!(1)), Ok(json!(2))]);
        let invalid: Vec<_> = client.subscribe(TICKS, json!({})).collect().await;
        assert_eq!(
            invalid,
            vec![Err(CallError::Die(json!(
                "Expected a non-negative integer\n  at [\"count\"]"
            )))]
        );
        Ok(())
    }

    #[tokio::test]
    async fn leaves_the_threads_to_node_without_touching_its_database() -> Result<(), String> {
        let home = tempfile::tempdir().map_err(|e| e.to_string())?;
        let url = listen().await.map_err(|e| e.to_string())?;
        let client = connect(&url, Some("secret")).await?;
        let answer = client
            .call(
                "internal.orchestration.takeOver",
                json!({ "databasePath": home.path().join("statev2.sqlite"), "migrationHead": 1 }),
            )
            .await
            .map_err(|error| format!("{error:?}"))?;
        assert_eq!(answer["owner"], json!("node"));
        assert!(answer["reason"].is_string());
        // The lock comes before the first look at the database. Nothing else may appear.
        let files = std::fs::read_dir(home.path()).map_err(|e| e.to_string())?;
        let names: Result<Vec<_>, _> = files
            .map(|file| file.map(|file| file.file_name()))
            .collect();
        assert_eq!(
            names.map_err(|e| e.to_string())?,
            ["orchestration-owner.sqlite"]
        );
        Ok(())
    }

    #[tokio::test]
    async fn serves_the_acp_registry_methods_to_the_sidecar() -> Result<(), String> {
        let url = listen().await.map_err(|e| e.to_string())?;
        assert!(connect(&url, None).await.is_err());
        let client = connect(&url, Some("secret")).await?;
        assert_eq!(
            client
                .call("internal.acpRegistry.getCapabilities", json!({}))
                .await,
            Err(CallError::Die(json!(
                "internal.acpRegistry.connect is not open"
            )))
        );
        Ok(())
    }

    #[tokio::test]
    async fn schedules_effect_attempts_and_wakes_a_parked_slot() -> Result<(), String> {
        let url = listen().await.map_err(|error| error.to_string())?;
        let client = connect(&url, Some("secret")).await?;
        let mut attempts = client.subscribe(SCHEDULE_EFFECT_WORK, Value::Null);
        let mut ids = Vec::new();
        for _ in 0..4 {
            let permit = attempts
                .next()
                .await
                .ok_or("scheduler ended")?
                .map_err(|e| format!("{e:?}"))?;
            ids.push(permit["id"].as_u64().ok_or("invalid permit")?);
        }
        let duplicate = client
            .subscribe(SCHEDULE_EFFECT_WORK, Value::Null)
            .next()
            .await;
        assert!(matches!(duplicate, Some(Err(CallError::Die(_)))));
        assert_eq!(
            client
                .call(
                    FINISH_EFFECT_ATTEMPT,
                    json!({
                        "id": ids[0], "outcome": "idle", "nextClaimableAt": null,
                    })
                )
                .await,
            Ok(Value::Null)
        );
        assert_eq!(
            client.call(WAKE_EFFECT_WORK, Value::Null).await,
            Ok(Value::Null)
        );
        let permit = tokio::time::timeout(std::time::Duration::from_secs(2), attempts.next())
            .await
            .map_err(|error| error.to_string())?
            .ok_or("scheduler ended")?
            .map_err(|e| format!("{e:?}"))?;
        let next = permit["id"].as_u64().ok_or("invalid permit")?;
        assert!(!ids.contains(&next));
        Ok(())
    }

    #[tokio::test]
    async fn executes_attachment_cleanup_for_the_sidecar() -> Result<(), Box<dyn std::error::Error>>
    {
        let tables = crate::owned_tables::testing::tables();
        let store = tables.store();
        let directory = store
            .attachments_dir()
            .ok_or("missing attachments directory")?;
        std::fs::create_dir(&directory)?;
        let claimed = "thread-1-00000000-0000-4000-8000-0000000000dd-pdf";
        let text_only = "thread-1-00000000-0000-4000-8000-0000000000ed-pdf";
        let file = directory.join(format!("{claimed}.pdf"));
        let sidecar_text = directory.join(format!("{claimed}.pdf.txt"));
        let orphaned_text = directory.join(format!("{text_only}.pdf.txt"));
        let keep = directory.join("keep.pdf");
        for path in [&file, &sidecar_text, &orphaned_text, &keep] {
            std::fs::write(path, b"test")?;
        }
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        tokio::spawn(serve(
            listener,
            "secret".into(),
            Arc::default(),
            crate::server_lifecycle_events::layer(),
            tables.owned.clone(),
            Arc::new(OnceLock::from(store)),
            crate::background::background_policy::live_policy::LivePolicy::new(),
        ));
        let client = connect(&url(address), Some("secret")).await?;
        assert!(
            client
                .call(
                    CLEANUP_ATTACHMENTS,
                    json!({"attachmentIds":[claimed,"../keep"]})
                )
                .await
                .is_err()
        );
        assert!(file.is_file());
        for _ in 0..2 {
            assert_eq!(
                client
                    .call(
                        CLEANUP_ATTACHMENTS,
                        json!({"attachmentIds":[claimed,text_only]})
                    )
                    .await,
                Ok(Value::Null)
            );
        }
        assert!(!file.exists());
        assert!(!sidecar_text.exists());
        assert!(!orphaned_text.exists());
        assert!(keep.is_file());
        Ok(())
    }

    #[tokio::test]
    async fn replays_only_the_requested_thread_and_sequence_window() -> Result<(), String> {
        let tables = crate::owned_tables::testing::tables();
        let schema: Value = serde_json::from_str(include_str!(
            "../../../fixtures/golden/orchestration_writes/schema.json"
        ))
        .map_err(|error| error.to_string())?;
        let statement = schema["statements"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .find(|statement| statement.starts_with("CREATE TABLE orchestration_events "))
            .ok_or("event schema missing")?;
        let connection = tables.node();
        connection
            .execute_batch(statement)
            .map_err(|error| error.to_string())?;
        let base: Value = serde_json::from_str(
            include_str!("../../../fixtures/golden/orchestration_writes/operations.jsonl")
                .lines()
                .next()
                .ok_or("event fixture missing")?,
        )
        .map_err(|error| error.to_string())?;
        let event = |id: &str, thread: &str| {
            let mut payload = base["payload"].clone();
            payload["id"] = json!(thread);
            payload["lineage"]["rootThreadId"] = json!(thread);
            json!({
                "type": "thread.created", "id": id, "threadId": thread,
                "providerInstanceId": "codex", "occurredAt": "2026-02-03T04:05:06.789Z",
                "payload": payload,
            })
        };
        let committed = ortres_store::orchestration_event_store::OrchestrationEventLog::default()
            .append_agent_events(
                &connection,
                None,
                &[
                    event("before-cursor", "thread:1"),
                    event("other-thread", "thread:2"),
                    event("replayed", "thread:1"),
                    event("after-watermark", "thread:1"),
                ],
            )
            .map_err(|error| error.to_string())?;

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|error| error.to_string())?;
        let address = listener.local_addr().map_err(|error| error.to_string())?;
        tokio::spawn(serve(
            listener,
            "secret".into(),
            Arc::default(),
            crate::server_lifecycle_events::layer(),
            tables.owned.clone(),
            Arc::new(OnceLock::from(tables.store())),
            crate::background::background_policy::live_policy::LivePolicy::new(),
        ));
        let client = connect(&url(address), Some("secret")).await?;
        let fixture: Value = serde_json::from_str(include_str!(
            "../../../fixtures/golden/orchestration_writes/thread-create-acp.json"
        ))
        .map_err(|error| error.to_string())?;
        assert_eq!(
            client
                .call(
                    PLAN_THREAD_CREATE,
                    json!({
                        "command": fixture["command"],
                        "occurredAt": fixture["event"]["occurredAt"],
                        "eventId": fixture["event"]["id"],
                    }),
                )
                .await,
            Ok(fixture["event"].clone()),
        );
        assert_eq!(
            client
                .call(
                    REPLAY_THREAD,
                    json!({"threadId":"thread:1","afterSequence":1,"throughSequence":3})
                )
                .await,
            Ok(json!([committed[2].clone()])),
        );
        assert_eq!(
            client
                .call(
                    REPLAY_THREAD,
                    json!({"threadId":"thread:1","afterSequence":4,"throughSequence":3})
                )
                .await,
            Ok(Value::Null),
        );
        let mut live = client.subscribe(
            STREAM_THREAD,
            json!({
                "threadId": "thread:1", "afterSequence": 3,
            }),
        );
        assert_eq!(live.next().await, Some(Ok(committed[3].clone())));
        let committed = ortres_store::orchestration_event_store::OrchestrationEventLog::default()
            .append_agent_events(
                &connection,
                None,
                &[
                    event("live-other-thread", "thread:2"),
                    event("live-thread-event", "thread:1"),
                ],
            )
            .map_err(|error| error.to_string())?;
        assert_eq!(
            client
                .call(THREAD_COMMITS, json!({"threadIds":["thread:1","thread:2"]}))
                .await,
            Ok(Value::Null),
        );
        assert_eq!(
            tokio::time::timeout(std::time::Duration::from_secs(2), live.next())
                .await
                .map_err(|error| error.to_string())?,
            Some(Ok(committed[1].clone())),
        );
        Ok(())
    }

    #[tokio::test]
    async fn answers_for_the_local_engines_node_passes_on() -> Result<(), String> {
        use crate::inference::local_engine_manager as manager;
        let calls = Arc::default();
        let state = tempfile::tempdir().map_err(|error| error.to_string())?;
        manager::LOCAL_ENGINES.get_or_init(|| {
            manager::layer(manager::LocalEngineManagerServices {
                state_dir: state.path().to_path_buf(),
                home_directory: state.path().to_string_lossy().into_owned(),
                settings: Arc::new(manager::settings::NodeLocalEngineSettings::new(calls)),
            })
        });
        let url = listen().await.map_err(|error| error.to_string())?;
        let client = connect(&url, Some("secret")).await?;
        let logs = "internal.localEngines.getLogs";
        assert_eq!(
            client.call(logs, json!({ "kind": "ollama" })).await,
            Ok(json!({ "kind": "ollama", "lines": [] }))
        );
        assert_eq!(
            client.call(logs, json!({ "kind": "no-engine" })).await,
            Err(CallError::Die(
                json!({ "_tag": "OrtresdDefer", "reason": "gate" })
            ))
        );
        Ok(())
    }

    #[tokio::test]
    async fn writes_tasks_and_workspaces_for_node() -> Result<(), String> {
        let tables = crate::owned_tables::testing::tables();
        let url = listen_to(
            Arc::default(),
            crate::server_lifecycle_events::layer(),
            tables.owned.clone(),
        )
        .await
        .map_err(|e| e.to_string())?;
        let client = connect(&url, Some("secret")).await?;
        let mut changes = client.subscribe(STREAM_TASK_CHANGES, json!({ "projectId": "p" }));
        assert_eq!(changes.next().await, Some(Ok(Value::Null)));
        let create = json!({ "id": "t", "projectId": "p", "title": "From a tool" });
        let created = client.call("internal.tasks.create", create).await;
        assert_eq!(
            created.map(|created| created["task"]["title"].clone()),
            Ok(json!("From a tool"))
        );
        assert_eq!(changes.next().await, Some(Ok(Value::Null)));
        let steal = json!({ "id": "gone", "teamId": "t" });
        assert_eq!(
            client.call("internal.tasks.claim", steal).await,
            Err(CallError::Fail(json!({
                "_tag": "TaskError",
                "message": "That task no longer exists.",
                "taskId": "gone",
            })))
        );
        let save = json!({ "projectId": "p", "state": "{}", "checkWorkflow": true });
        assert!(
            client
                .call("internal.teamWorkspace.save", save)
                .await
                .is_ok()
        );
        for tag in TABLE_WRITES {
            assert_eq!(
                client.call(tag, json!({})).await,
                Err(CallError::Die(json!(format!("Invalid payload for {tag}"))))
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn writes_node_s_task_folders() -> Result<(), String> {
        use crate::owned_tables::testing::{HEAD, TASK_FOLDERS, tables, tables_expecting};

        let folder = json!({
            "root": "/trees/topic",
            "projectId": "p",
            "projectRoot": "/shop",
            "anchor": "/shop",
            "projectPath": "/trees/topic",
            "projectIsWorktree": true,
            "repositories": [
                { "repositoryPath": "/shop/api", "worktreePath": "/trees/topic/api", "name": "api" }
            ],
        });
        let rows = |database: &crate::owned_tables::testing::TestTables| {
            let count = "SELECT COUNT(*) FROM task_folders";
            database
                .node()
                .query_row(count, [], |row| row.get::<_, i64>(0))
        };
        for head in [HEAD, HEAD - 1] {
            let database = if head == HEAD {
                tables()
            } else {
                tables_expecting(head)
            };
            database
                .node()
                .execute_batch(TASK_FOLDERS)
                .map_err(|e| e.to_string())?;
            let url = listen_to(
                Arc::default(),
                crate::server_lifecycle_events::layer(),
                database.owned.clone(),
            )
            .await
            .map_err(|e| e.to_string())?;
            let client = connect(&url, Some("secret")).await?;
            let put = client
                .call("internal.taskFolders.put", folder.clone())
                .await;
            if head != HEAD {
                let deferred = json!({ "_tag": "OrtresdDefer", "reason": "db" });
                assert_eq!(put, Err(CallError::Die(deferred)));
                assert_eq!(rows(&database), Ok(0));
                continue;
            }
            assert_eq!(put, Ok(Value::Null));
            // What Node's `findContaining` selects and matches on.
            let found = crate::task_folder::task_folder_answer(
                &database.node(),
                &["/trees/topic".to_owned()],
            );
            assert_eq!(found, Some(json!({ "taskFolder": folder })));
            let stored: (String, String) = database
                .node()
                .query_row(
                    "SELECT real_root, created_at FROM task_folders",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .map_err(|e| e.to_string())?;
            assert_eq!(
                stored.0,
                crate::worktrees_directory::real_location("/trees/topic")
            );
            assert_eq!(stored.1.len(), 24, "{}", stored.1);
            let root = json!({ "root": "/trees/topic" });
            let removed = client.call("internal.taskFolders.remove", root).await;
            assert_eq!(removed, Ok(Value::Null));
            assert_eq!(rows(&database), Ok(0));
        }
        Ok(())
    }

    #[tokio::test]
    async fn keeps_the_variables_node_repaired() -> Result<(), String> {
        let lifecycle = crate::server_lifecycle_events::layer();
        let url = listen_with_lifecycle(Arc::default(), lifecycle)
            .await
            .map_err(|e| e.to_string())?;
        let client = connect(&url, Some("secret")).await?;
        // A variable no other test reads: the copy is shared by the whole test program.
        let send = json!({ "variables": { "FNM_DIR": "/fnm", "OTHER": "ignored" } });
        assert_eq!(client.call(HOST_ENVIRONMENT, send).await, Ok(Value::Null));
        assert_eq!(
            repaired_environment().variables(),
            [("FNM_DIR".to_owned(), "/fnm".to_owned())]
        );
        repaired_environment().replace([]);
        Ok(())
    }

    #[tokio::test]
    async fn publishes_lifecycle_events_from_node() -> Result<(), String> {
        let lifecycle = crate::server_lifecycle_events::layer();
        let url = listen_with_lifecycle(Arc::default(), lifecycle.clone())
            .await
            .map_err(|e| e.to_string())?;
        let client = connect(&url, Some("secret")).await?;
        let event = json!({"version": 1, "type": "welcome", "payload": {"cwd": "/repo"}});
        assert_eq!(
            client.call(LIFECYCLE_PUBLISH, event.clone()).await,
            Ok(Value::Null)
        );
        let snapshot = lifecycle.snapshot();
        assert_eq!(snapshot.sequence, 1);
        assert_eq!(
            snapshot.events,
            vec![json!({
                "version": 1,
                "type": "welcome",
                "payload": {"cwd": "/repo"},
                "sequence": 1
            })]
        );
        assert_eq!(
            client.call(LIFECYCLE_PUBLISH, json!("not an object")).await,
            Err(CallError::Die(json!("Expected object")))
        );
        Ok(())
    }

    #[tokio::test]
    async fn serves_branches_and_their_changes_to_node() -> Result<(), String> {
        let vcs = Arc::new(VcsState::default());
        vcs.set_git(Some("git".into()));
        let url = listen_with(vcs).await.map_err(|e| e.to_string())?;
        let client = connect(&url, Some("secret")).await?;
        let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
        let cwd = ortres_fs::read_file::node_realpath(&dir.path().to_string_lossy())
            .map_err(|e| e.to_string())?;
        let mut changes = client.subscribe(STREAM_BRANCH_CHANGES, json!({}));
        let none = json!({ "refName": null, "isRepo": false });
        assert_eq!(
            client
                .call(REFRESH_BRANCH_STATUS, json!({ "cwd": cwd }))
                .await,
            Ok(none.clone())
        );
        assert_eq!(
            changes.next().await,
            Some(Ok(json!({ "cwd": cwd, "refName": null })))
        );
        let mut branches = client.subscribe(STREAM_BRANCH_STATUS, json!({ "cwd": cwd }));
        assert_eq!(branches.next().await, Some(Ok(none)));
        Ok(())
    }

    #[tokio::test]
    async fn reads_local_status_for_node_or_hands_it_back() -> Result<(), String> {
        let vcs = Arc::new(VcsState::default());
        vcs.set_git(Some("git".into()));
        let url = listen_with(vcs.clone()).await.map_err(|e| e.to_string())?;
        let client = connect(&url, Some("secret")).await?;
        let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
        let cwd = ortres_fs::read_file::node_realpath(&dir.path().to_string_lossy())
            .map_err(|e| e.to_string())?;
        let read = json!({ "cwd": cwd, "includeBranchChanges": true });
        let deferred = Err(CallError::Die(json!({ "_tag": "OrtresdDefer" })));
        // Paths sort by Node's localeCompare, which only a ported collation matches.
        assert_eq!(client.call(READ_LOCAL_STATUS, read.clone()).await, deferred);
        vcs.set_collation_ported(true);
        assert_eq!(
            client.call(READ_LOCAL_STATUS, read).await,
            Ok(crate::vcs_status::local::non_repository())
        );
        assert_eq!(
            client.call(READ_LOCAL_STATUS, json!({ "cwd": cwd })).await,
            deferred
        );
        Ok(())
    }

    #[tokio::test]
    async fn reads_remote_details_for_node_without_its_collation() -> Result<(), String> {
        let vcs = Arc::new(VcsState::default());
        let url = listen_with(vcs.clone()).await.map_err(|e| e.to_string())?;
        let client = connect(&url, Some("secret")).await?;
        let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
        let cwd = ortres_fs::read_file::node_realpath(&dir.path().to_string_lossy())
            .map_err(|e| e.to_string())?;
        let read = json!({ "cwd": cwd, "includeAheadOfDefault": true });
        let deferred = Err(CallError::Die(json!({ "_tag": "OrtresdDefer" })));
        // Without the git Node runs there is nothing to read with.
        assert_eq!(
            client.call(READ_REMOTE_DETAILS, read.clone()).await,
            deferred
        );
        vcs.set_git(Some("git".into()));
        assert_eq!(
            client.call(READ_REMOTE_DETAILS, read).await,
            Ok(crate::vcs_status::remote::non_repository())
        );
        assert_eq!(
            client
                .call(READ_REMOTE_DETAILS, json!({ "cwd": cwd }))
                .await,
            deferred
        );
        Ok(())
    }

    #[tokio::test]
    async fn asks_node_for_the_pull_request_of_remote_status() -> Result<(), String> {
        let vcs = Arc::new(VcsState::default());
        vcs.set_git(Some("git".into()));
        let url = listen_with(vcs.clone()).await.map_err(|e| e.to_string())?;
        let client = connect(&url, Some("secret")).await?;
        let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
        let root = ortres_fs::read_file::node_realpath(&dir.path().to_string_lossy())
            .map_err(|e| e.to_string())?;
        let deferred = Err(CallError::Die(json!({ "_tag": "OrtresdDefer" })));
        // Outside a repository there is no pull request to ask Node about.
        let outside = json!({ "cwd": root });
        assert_eq!(
            client.call(READ_REMOTE_STATUS, outside).await,
            Ok(Value::Null)
        );
        let repo = std::path::Path::new(&root).join("repo");
        std::fs::create_dir(&repo).map_err(|e| e.to_string())?;
        for args in [
            &["init", "-q"][..],
            &["commit", "-q", "--allow-empty", "-m", "one"],
        ] {
            let output = std::process::Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args([
                    "-c",
                    "commit.gpgsign=false",
                    "-c",
                    "init.defaultBranch=main",
                ])
                .args(args)
                .current_dir(&repo)
                .output()
                .map_err(|e| e.to_string())?;
            assert!(output.status.success());
        }
        let cwd = repo.to_string_lossy().into_owned();
        let read = json!({ "cwd": cwd });
        // No Node subscribed: hand back at once.
        assert_eq!(
            client.call(READ_REMOTE_STATUS, read.clone()).await,
            deferred
        );

        let node = connect(&url, Some("secret")).await?;
        let mut requests = node.subscribe(NODE_REQUESTS, Value::Null);
        // The subscription is in place once a call reaches it.
        let answered = json!({
            "hasUpstream": false, "aheadCount": 0, "behindCount": 0,
            "aheadOfDefaultCount": 0, "pr": null,
        });
        let fake_node = async {
            let Some(Ok(request)) = requests.next().await else {
                return Err("no request".to_string());
            };
            assert_eq!(request.get("tag"), Some(&json!("pullRequestStatus")));
            let payload = request.get("payload").cloned().unwrap_or_default();
            assert_eq!(payload.get("cwd"), Some(&json!(cwd)));
            assert_eq!(payload.pointer("/details/isRepo"), Some(&Value::Bool(true)));
            let id = request.get("id").cloned().unwrap_or_default();
            let exit = json!({ "_tag": "Success", "value": answered });
            node.call(ANSWER, json!({ "id": id, "exit": exit }))
                .await
                .map_err(|e| format!("{e:?}"))?;
            // Node failing a callback hands the read back.
            let Some(Ok(request)) = requests.next().await else {
                return Err("no second request".to_string());
            };
            let id = request.get("id").cloned().unwrap_or_default();
            let exit = json!({ "_tag": "Failure", "cause": [{ "_tag": "Die", "defect": "x" }] });
            node.call(ANSWER, json!({ "id": id, "exit": exit }))
                .await
                .map_err(|e| format!("{e:?}"))?;
            Ok(requests)
        };
        let reads = async {
            // Retry until the subscription registered.
            let first = loop {
                match client.call(READ_REMOTE_STATUS, read.clone()).await {
                    answer if answer == deferred => tokio::task::yield_now().await,
                    answer => break answer,
                }
            };
            (first, client.call(READ_REMOTE_STATUS, read.clone()).await)
        };
        let (requests, (first, second)) = tokio::join!(fake_node, reads);
        assert_eq!(first, Ok(answered.clone()));
        assert_eq!(second, deferred);
        assert_eq!(
            node.call(ANSWER, json!({ "id": 1 })).await,
            Err(CallError::Die(json!("Expected an id and an exit")))
        );

        // Once Node's subscription goes, reads hand back again.
        drop(requests?);
        let mut handed_back = false;
        for _ in 0..1000 {
            if client.call(READ_REMOTE_STATUS, read.clone()).await == deferred {
                handed_back = true;
                break;
            }
            tokio::task::yield_now().await;
        }
        assert!(handed_back);
        Ok(())
    }

    #[tokio::test]
    async fn refuses_a_socket_without_the_secret() -> Result<(), String> {
        let url = listen().await.map_err(|e| e.to_string())?;
        for secret in [None, Some("guess!"), Some("secreT")] {
            let refused = connect(&url, secret).await.err().unwrap_or_default();
            assert!(refused.contains("401"), "{secret:?}: {refused}");
        }
        Ok(())
    }
}
