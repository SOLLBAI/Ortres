//! `layerTest`, with a provider that never runs.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use futures::FutureExt;
use futures::future::ready;
use ortres_orchestration::command_output_hub::HubDeps;
use ortres_orchestration::context_handoff_service::make_context_handoff_service;
use ortres_orchestration::effect_outbox::{OrchestrationEffectRequestV2, OrchestrationEffectV2};
use ortres_orchestration::effect_worker::{EffectExecutionError, EffectExecutor, EffectWorker};
use ortres_orchestration::event_sink::sql_context::{self, EventSinkOptions, SqlEventSink};
use ortres_orchestration::event_sink::write_effect::{WriteCause, WriteWithEffectsInput};
use ortres_orchestration::orchestrator::{
    self, LiveSession, LiveSessions, OrchestratorServices, OutputSchemas, TaskFolders,
};
use ortres_orchestration::provider_adapter_registry;
use ortres_orchestration::provider_commit_batch::BoxError;
use ortres_orchestration::run_execution_service::RunExecutionServerSettings;
use ortres_orchestration::run_output::OutputRejection;
use ortres_orchestration::runtime_policy::{self, RuntimePolicySources};
use ortres_orchestration::sql_client::SqlClient;
use ortres_orchestration::thread_command_executor;
use ortres_orchestration::thread_find::ThreadFind;
use ortres_provider::provider_acp::server_adapter::acp_negotiated_flag::acp_provider_capabilities_v2;
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_adapter_input::{
    ProviderAdapterV2OpenSessionInput, ProviderAdapterV2RuntimeWorkspace, RuntimeMode,
};
use ortres_provider::provider_core::server_id_allocator::IdAllocatorV2;
use ortres_provider::provider_core::server_provider_adapter::{
    OrchestrationV2ProviderCapabilities, ProviderAdapterV2, ProviderAdapterV2SessionRuntime,
    ProviderSelectionTransitionInput, ProviderSelectionTransitionPlan,
};
use ortres_provider::provider_core::server_provider_continuation_requests;
use ortres_shared::server_settings::ServerSettings;
use ortres_store::thread_records::ProjectionRecordField;
use ortres_store::thread_records::ProjectionRecordFilter;
use ortres_store::thread_records::records::ThreadRecords;
use tokio::sync::oneshot;

use super::*;
use crate::assets::attachment_upload::resolve_attachment_path_by_id;
use crate::project::project_service::test_fixture::{NoHosts, database};
use crate::provider::document_text;

pub const THREAD: &str = "thread:guest-share-service";
pub const HOST: &str = "env.t3.test";
pub const PNG: [u8; 12] = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13];
/// 2026-05-01T00:00:00.000Z.
const START: i64 = 1_777_593_600_000;

type Sleeper = (i64, oneshot::Sender<()>);

/// `TestClock`: the time, and who waits for which.
#[derive(Default)]
pub struct TestClock(Mutex<(i64, Vec<Sleeper>)>);

impl TestClock {
    pub fn advance(&self, millis: i64) {
        let mut state = self.0.lock().unwrap();
        state.0 += millis;
        let now = state.0;
        let sleepers = std::mem::take(&mut state.1);
        let (due, asleep): (Vec<_>, _) = sleepers.into_iter().partition(|(until, _)| *until <= now);
        state.1 = asleep;
        for (_, sleeper) in due {
            let _ = sleeper.send(());
        }
    }
}

impl ProviderSessionClock for TestClock {
    fn now(&self) -> i64 {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).0
    }

    fn sleep(&self, duration: Duration) -> BoxFuture<'static, ()> {
        let (wake, woken) = oneshot::channel();
        let mut state = self.0.lock().unwrap();
        let until = state.0 + i64::try_from(duration.as_millis()).unwrap();
        state.1.push((until, wake));
        woken.map(drop).boxed()
    }
}

struct Codex;

impl ProviderAdapterV2 for Codex {
    fn instance_id(&self) -> &str {
        "codex"
    }

    fn driver(&self) -> &str {
        "codex"
    }

    fn get_capabilities(
        &self,
    ) -> BoxFuture<'static, Result<OrchestrationV2ProviderCapabilities, ProviderAdapterV2Error>>
    {
        ready(Ok(acp_provider_capabilities_v2())).boxed()
    }

    fn plan_selection_transition(
        &self,
        _input: ProviderSelectionTransitionInput,
    ) -> BoxFuture<'static, Result<ProviderSelectionTransitionPlan, ProviderAdapterV2Error>> {
        ready(Ok(json!({ "type": "apply_on_next_turn" }))).boxed()
    }

    fn open_session(
        &self,
        _input: ProviderAdapterV2OpenSessionInput,
    ) -> BoxFuture<'static, Result<Arc<dyn ProviderAdapterV2SessionRuntime>, ProviderAdapterV2Error>>
    {
        panic!("no provider process is needed for guest shares")
    }
}

/// The orchestrator's inputs that no case here gets an answer from.
struct Nothing;

impl LiveSessions for Nothing {
    fn get(&self, _id: &str) -> BoxFuture<'static, Result<Option<LiveSession>, WriteCause>> {
        ready(Ok(None)).boxed()
    }
}

impl TaskFolders for Nothing {
    fn find_containing<'a>(
        &'a self,
        _worktree_path: &'a str,
    ) -> BoxFuture<'a, Result<Option<Value>, WriteCause>> {
        ready(Ok(None)).boxed()
    }
}

impl OutputSchemas for Nothing {
    fn compile(&self, _schema: &Value) -> bool {
        true
    }

    fn check_output(&self, _schema: &Value, _json: &str) -> Result<Value, OutputRejection> {
        Ok(Value::Null)
    }
}

impl RunExecutionServerSettings for Nothing {
    fn get_settings(&self) -> BoxFuture<'_, Result<ServerSettings, BoxError>> {
        ready(Ok(ServerSettings::default())).boxed()
    }
}

impl RuntimePolicySources for Nothing {
    fn workspace_root(&self, _id: &str) -> BoxFuture<'static, Result<Option<String>, String>> {
        ready(Ok(Some("/work".to_owned()))).boxed()
    }

    fn supported_runtime_modes(&self, _id: &str) -> BoxFuture<'static, Option<Vec<RuntimeMode>>> {
        ready(None).boxed()
    }

    fn workspace_for_thread(
        &self,
        _project_id: &str,
        _worktree_path: Option<&str>,
    ) -> BoxFuture<'static, Result<ProviderAdapterV2RuntimeWorkspace, String>> {
        ready(Ok(ProviderAdapterV2RuntimeWorkspace::default())).boxed()
    }
}

/// The real cleanup also closes terminals, previews and devices; these tests only need the files
/// gone.
struct Cleanup(String);

impl EffectExecutor for Cleanup {
    fn execute(
        &self,
        effect: OrchestrationEffectV2,
        _will_retry: bool,
    ) -> BoxFuture<'_, Result<(), EffectExecutionError>> {
        if let OrchestrationEffectRequestV2::AttachmentCleanup { attachment_ids, .. } =
            effect.request
        {
            for id in attachment_ids {
                if let Some(path) = resolve_attachment_path_by_id(&self.0, &id) {
                    std::fs::remove_file(path).unwrap();
                }
            }
        }
        ready(Ok(())).boxed()
    }
}

pub struct Joined {
    pub session: String,
    pub share_id: String,
}

pub struct World {
    pub guests: GuestShareService,
    pub orchestrator: Arc<OrchestratorV2>,
    pub command_outputs: CommandOutputHub,
    pub clock: Arc<TestClock>,
    /// The Connect hostname the fake tunnel reports, `None` for an unlink.
    pub hostname: Arc<Mutex<Option<String>>>,
    pub enabled: Arc<AtomicBool>,
    pub attachments_dir: String,
    sink: Arc<SqlEventSink>,
    directory: tempfile::TempDir,
    /// How many events and files the test wrote.
    written: AtomicUsize,
}

impl World {
    pub async fn new() -> Self {
        let clock = Arc::new(TestClock::default());
        clock.advance(START);
        let now: ortres_orchestration::sql_client::Clock = {
            let clock = Arc::clone(&clock);
            Arc::new(move || clock.now())
        };
        let sql = SqlClient::new(database());
        let sink = Arc::new(sql_context::layer(
            sql.clone(),
            EventSinkOptions {
                hosts: Arc::new(NoHosts),
                now,
                batch_provider_commits: true,
                is_viewed: Arc::new(|_| false),
            },
        ));
        let nothing = Arc::new(Nothing);
        let ids = Arc::new(IdAllocatorV2::default());
        let services = OrchestratorServices {
            sql: sql.clone(),
            event_sink: Arc::clone(&sink),
            id_allocator: ids.clone(),
            thread_dispatch: Arc::new(thread_command_executor::layer()),
            provider_adapters: provider_adapter_registry::from_adapters(vec![Arc::new(Codex)]),
            provider_sessions: nothing.clone(),
            context_handoff_service: make_context_handoff_service::layer(ids),
            runtime_policy: runtime_policy::from_project_store(nothing.clone(), None),
            server_settings: nothing.clone(),
            managed_policy: None,
            task_folder_store: nothing.clone(),
            is_managed_worktree_path: Arc::new(|_| Box::pin(async { false })),
            continuation_requests: server_provider_continuation_requests::layer(),
            output_schemas: nothing,
            change_request_hosts: Arc::new(NoHosts),
            canonicalize_git_cafe_pull_request_url: Arc::new(str::to_owned),
            checkpoint_restore_safety: Arc::new(sql.clone()),
            clock: clock.clone(),
            render_attachment_ids: Arc::new(|_, _| Vec::new()),
            thread_find: ThreadFind::new(sql.clone(), Arc::new(|_, _| Ok(Vec::new()))),
            cwd: "/server".to_owned(),
        };
        let orchestrator = Arc::new(orchestrator::layer(services).await.unwrap());
        let hostname = Arc::new(Mutex::new(Some(HOST.to_owned())));
        let enabled = Arc::new(AtomicBool::new(true));
        let directory = tempfile::tempdir().unwrap();
        let attachments_dir = directory.path().join("attachments");
        std::fs::create_dir(&attachments_dir).unwrap();
        let attachments_dir = attachments_dir.to_str().unwrap().to_owned();
        let command_outputs = CommandOutputHub::new(HubDeps::new(Arc::clone(&sink), sql));
        let guests = GuestShareService::new(GuestShareInputs {
            orchestrator: Arc::clone(&orchestrator),
            command_outputs: command_outputs.clone(),
            get_providers: Arc::new(|| ready(Vec::new()).boxed()),
            get_settings: {
                let enabled = Arc::clone(&enabled);
                Arc::new(move || {
                    let enabled = enabled.load(Ordering::SeqCst);
                    ready(Some(json!({ "guestSharingEnabled": enabled }))).boxed()
                })
            },
            connect_hostname: {
                let hostname = Arc::clone(&hostname);
                Arc::new(move || ready(hostname.lock().unwrap().clone()).boxed())
            },
            documents: document_text::make_echoing(),
            signer: guest_share_signer(|_, length| Ok(vec![7; length])),
            clock: clock.clone(),
            attachments_dir: attachments_dir.clone(),
        });
        Self {
            guests,
            orchestrator,
            command_outputs,
            clock,
            hostname,
            enabled,
            attachments_dir,
            sink,
            directory,
            written: AtomicUsize::new(0),
        }
    }

    /// A world whose guest Sam has joined [`THREAD`].
    pub async fn joined() -> (Self, Joined) {
        let world = Self::new().await;
        let guest = world.share_and_join(THREAD).await;
        (world, guest)
    }

    pub fn now(&self) -> String {
        iso::format(self.clock.now() as f64).unwrap()
    }

    fn next(&self) -> usize {
        self.written.fetch_add(1, Ordering::SeqCst)
    }

    /// Dispatches a command of `thread_id` with a new command id.
    pub async fn dispatch(&self, thread_id: &str, command_type: &str, fields: Value) {
        let mut command = json!({
            "type": command_type,
            "commandId": format!("command:{}", self.next()),
            "threadId": thread_id,
        });
        merge(&mut command, fields);
        self.orchestrator.dispatch(&command).await.unwrap();
    }

    /// `shareThreadFor`: a new thread with a guest link, and the invite in it.
    pub async fn share(&self, thread_id: &str) -> String {
        let fields = json!({
            "projectId": "project:guest-share-service",
            "title": "Review me",
            "modelSelection": { "instanceId": "codex", "model": "gpt-5.1-codex" },
            "runtimeMode": "full-access",
            "interactionMode": "default",
            "branch": null,
            "worktreePath": null,
            "createdBy": "user",
            "creationSource": "web",
        });
        self.dispatch(thread_id, "thread.create", fields).await;
        self.link(thread_id).await
    }

    /// A new guest link on a thread, as its invite.
    pub async fn link(&self, thread_id: &str) -> String {
        let created = self.guests.create(thread_id).await.unwrap();
        let prefix = format!("https://{HOST}/guest#");
        created.url.strip_prefix(&prefix).unwrap().to_owned()
    }

    pub async fn join(&self, credential: &str, name: &str) -> Joined {
        let joined = self
            .guests
            .redeem(credential, name)
            .await
            .unwrap_or_else(|error| {
                panic!("{name} cannot join: {error}");
            });
        Joined {
            session: joined.token,
            share_id: joined.share_id,
        }
    }

    pub async fn share_and_join(&self, thread_id: &str) -> Joined {
        let credential = self.share(thread_id).await;
        self.join(&credential, "Sam").await
    }

    pub async fn close(&self) {
        self.dispatch(THREAD, "thread.guest-share.close", json!({}))
            .await;
    }

    /// A message of the owner, which starts a run that waits.
    pub async fn owner_says(&self, thread_id: &str, id: &str, text: &str, attachments: Value) {
        let fields = json!({
            "messageId": format!("message:{id}"),
            "text": text,
            "attachments": attachments,
            "dispatchMode": { "type": "defer_start" },
            "createdBy": "user",
            "creationSource": "web",
        });
        self.dispatch(thread_id, "message.dispatch", fields).await;
    }

    pub async fn records(&self, thread_id: &str) -> ThreadRecords {
        let filter = ProjectionRecordFilter::default();
        let records =
            self.orchestrator
                .get_thread_records(thread_id, &[ProjectionRecordField::Runs], filter);
        records.await.unwrap()
    }

    /// `ownerRun`: the thread's last run, which the owner's message starts if there is none.
    pub async fn owner_run(&self, thread_id: &str) -> Value {
        if let Some(run) = self.records(thread_id).await.runs.pop() {
            return run;
        }
        self.owner_says(
            thread_id,
            &format!("run:{thread_id}"),
            "Build it",
            json!([]),
        )
        .await;
        self.records(thread_id).await.runs.pop().unwrap()
    }

    pub async fn write(&self, events: Vec<Value>) {
        let input = WriteWithEffectsInput {
            events,
            ..WriteWithEffectsInput::default()
        };
        self.sink.write(input).await.unwrap();
    }

    fn event(&self, thread_id: &str, event_type: &str, payload: Value) -> Value {
        json!({
            "id": format!("event:{}", self.next()),
            "type": event_type,
            "threadId": thread_id,
            "driver": "codex",
            "providerInstanceId": "codex",
            "occurredAt": self.now(),
            "payload": payload,
        })
    }

    /// A `turn-item.updated` event of a completed item, unless `fields` says otherwise.
    pub fn item(&self, run: &Value, id: &str, ordinal: usize, fields: Value) -> Value {
        let now = self.now();
        let mut payload = json!({
            "id": id,
            "threadId": run["threadId"],
            "runId": run["id"],
            "nodeId": null,
            "providerThreadId": null,
            "providerTurnId": null,
            "nativeItemRef": null,
            "parentItemId": null,
            "ordinal": ordinal,
            "title": null,
            "status": "completed",
            "startedAt": now,
            "completedAt": now,
            "updatedAt": now,
        });
        merge(&mut payload, fields);
        if payload["status"] == "running" {
            payload["completedAt"] = Value::Null;
        }
        let thread_id = run["threadId"].as_str().unwrap();
        self.event(thread_id, "turn-item.updated", payload)
    }

    /// `writeItem`: one item of the owner's run on [`THREAD`].
    pub async fn write_item(&self, id: &str, fields: Value) {
        let run = self.owner_run(THREAD).await;
        let event = self.item(&run, id, 1, fields);
        self.write(vec![event]).await;
    }

    /// Completes the run of [`THREAD`] and forks the thread there.
    pub async fn fork(&self, fork_id: &str) {
        let mut run = self.owner_run(THREAD).await;
        run["status"] = json!("completed");
        run["completedAt"] = json!(self.now());
        let run_id = run["id"].clone();
        let mut event = self.event(THREAD, "run.updated", run);
        event["runId"] = run_id.clone();
        self.write(vec![event]).await;
        let command = json!({
            "type": "thread.fork",
            "commandId": format!("command:{}", self.next()),
            "sourceThreadId": THREAD,
            "targetThreadId": fork_id,
            "sourcePoint": { "type": "run", "runId": run_id },
            "createdBy": "user",
            "creationSource": "web",
        });
        self.orchestrator.dispatch(&command).await.unwrap();
    }

    /// The messages of the share of [`THREAD`].
    pub async fn waiting(&self) -> Vec<Value> {
        let thread = self.records(THREAD).await.thread;
        let messages = thread["guestShare"]["messages"].as_array();
        messages.cloned().unwrap_or_default()
    }

    /// A file outside the attachments.
    pub fn file(&self, name: &str, bytes: &[u8]) -> String {
        let path = self.directory.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        path.to_str().unwrap().to_owned()
    }

    /// A file as the multipart parser leaves it: on disk, with the browser's name and type.
    pub fn upload(&self, name: &str, content_type: &str, bytes: &[u8]) -> GuestUpload {
        GuestUpload {
            name: name.to_owned(),
            content_type: content_type.to_owned(),
            path: self.file(&format!("upload-{}", self.next()), bytes),
        }
    }

    pub fn png(&self, name: &str) -> GuestUpload {
        self.upload(name, "image/png", &PNG)
    }

    /// Every stored attachment file.
    pub fn stored(&self) -> Vec<String> {
        let entries = std::fs::read_dir(&self.attachments_dir).unwrap();
        let names = entries.map(|entry| entry.unwrap().file_name().into_string().unwrap());
        let mut names: Vec<_> = names.collect();
        names.sort();
        names
    }

    /// Runs the effects that commands queued.
    pub async fn drain(&self) {
        let clock = Arc::clone(&self.clock);
        let worker = EffectWorker::new(
            self.sink.effect_outbox.clone(),
            Arc::new(Cleanup(self.attachments_dir.clone())),
            "worker".to_owned(),
            Arc::new(move || clock.now()),
        );
        worker.drain(1000).await.unwrap();
    }
}

fn merge(value: &mut Value, fields: Value) {
    let Value::Object(fields) = fields else {
        panic!("expected an object of fields");
    };
    value.as_object_mut().unwrap().extend(fields);
}
