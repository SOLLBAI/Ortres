//! What the orchestrator takes in, answered by the test.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

use futures::future::BoxFuture;
use futures::stream::{self, StreamExt};
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_adapter_input::{
    ProviderAdapterV2EnsureThreadInput, ProviderAdapterV2InterruptInput,
    ProviderAdapterV2OpenSessionInput, ProviderAdapterV2RuntimeRequestResponseInput,
    ProviderAdapterV2RuntimeWorkspace, ProviderAdapterV2SteerInput, ProviderAdapterV2TurnInput,
    RuntimeMode,
};
use ortres_provider::provider_core::server_id_allocator::allocate::{self, EventInput};
use ortres_provider::provider_core::server_provider_adapter::*;
use ortres_shared::server_settings::ServerSettings;
use ortres_store::project_store;
use ortres_store::thread_pull_requests::{ChangeRequestHosts, ChangeRequestLink};
use serde_json::{Value, json};

use crate::context_handoff_service::make_context_handoff_service::ContextHandoffIds;
use crate::event_sink::write_effect::WriteCause;
use crate::orchestrator::OrchestratorIds;
use crate::orchestrator::helpers::{list, spread, text};
use crate::orchestrator::recorded::counted_ids::CountedIds;
use crate::orchestrator::services::{
    CheckpointRestoreSafety, LiveSession, LiveSessions, OutputSchemas, TaskFolders,
};
use crate::provider_adapter_registry::{ProviderAdapterRegistryV2, ProviderAdapterRegistryV2Error};
use crate::provider_commit_batch::BoxError;
use crate::run_execution_service::RunExecutionServerSettings;
use crate::run_output::OutputRejection;
use crate::runtime_policy::RuntimePolicySources;
use crate::sql_client::SqlClient;

/// `providers` of `rust/fixtures/golden/orchestrator/world.mts`: codex, codex_alternate, claude, and
/// antigravity, which has native goals.
pub static PROVIDERS: LazyLock<Vec<Value>> = LazyLock::new(|| {
    let recording = include_str!("../../../../../fixtures/golden/orchestrator/sequences.jsonl");
    let mut first: Value = serde_json::from_str(recording.lines().next().unwrap()).unwrap();
    serde_json::from_value(first["providers"].take()).unwrap()
});

pub fn provider(instance_id: &str) -> Option<&'static Value> {
    PROVIDERS
        .iter()
        .find(|provider| provider["instanceId"] == instance_id)
}

/// `IdAllocatorV2` with a count per id in place of its random part.
#[derive(Default)]
pub struct WorldIds(CountedIds);

impl OrchestratorIds for WorldIds {
    fn event(&self, input: EventInput<'_>) -> String {
        self.0.count(&allocate::event(input))
    }

    fn message(&self, thread_id: &str, ordinal: i64) -> String {
        self.0.count(&allocate::message(thread_id, ordinal))
    }

    fn provider_session(&self, provider_instance_id: &str, thread_id: &str) -> String {
        self.0
            .count(&allocate::provider_session(provider_instance_id, thread_id))
    }

    fn context_transfer(
        &self,
        source_thread_id: &str,
        target_thread_id: &str,
        transfer_type: &str,
    ) -> String {
        self.0.count(&allocate::context_transfer(
            source_thread_id,
            target_thread_id,
            transfer_type,
        ))
    }
}

impl ContextHandoffIds for WorldIds {
    fn context_handoff<'a>(
        &'a self,
        thread_id: &'a str,
        from_provider_instance_id: &'a str,
        to_provider_instance_id: &'a str,
    ) -> BoxFuture<'a, Result<String, String>> {
        let id = self.0.count(&allocate::context_handoff(
            thread_id,
            from_provider_instance_id,
            to_provider_instance_id,
        ));
        Box::pin(async move { Ok(id) })
    }
}

/// A provider that answers questions and never runs. A model named `restart-*` needs a new session,
/// every other model applies on the next turn.
struct WorldAdapter(&'static Value);

impl ProviderAdapterV2 for WorldAdapter {
    fn instance_id(&self) -> &str {
        text(self.0, "instanceId").unwrap()
    }

    fn driver(&self) -> &str {
        text(self.0, "driver").unwrap()
    }

    fn get_capabilities(
        &self,
    ) -> BoxFuture<'static, Result<OrchestrationV2ProviderCapabilities, ProviderAdapterV2Error>>
    {
        let capabilities = self.0["capabilities"].clone();
        Box::pin(async move { Ok(capabilities) })
    }

    fn plan_selection_transition(
        &self,
        input: ProviderSelectionTransitionInput,
    ) -> BoxFuture<'static, Result<ProviderSelectionTransitionPlan, ProviderAdapterV2Error>> {
        let model = text(&input["target"], "model").unwrap();
        let transition = if model.starts_with("restart-") {
            "restart_session"
        } else {
            "apply_on_next_turn"
        };
        Box::pin(async move { Ok(json!({ "type": transition })) })
    }

    fn open_session(
        &self,
        _input: ProviderAdapterV2OpenSessionInput,
    ) -> BoxFuture<'static, Result<Arc<dyn ProviderAdapterV2SessionRuntime>, ProviderAdapterV2Error>>
    {
        panic!("no provider runs here")
    }
}

pub struct WorldAdapters;

impl ProviderAdapterRegistryV2 for WorldAdapters {
    fn get(
        &self,
        instance_id: &str,
    ) -> BoxFuture<'static, Result<Arc<dyn ProviderAdapterV2>, ProviderAdapterRegistryV2Error>>
    {
        let adapter = provider(instance_id)
            .map(|provider| Arc::new(WorldAdapter(provider)) as Arc<dyn ProviderAdapterV2>)
            .ok_or_else(|| ProviderAdapterRegistryV2Error::Lookup {
                instance_id: instance_id.to_owned(),
            });
        Box::pin(async move { adapter })
    }

    fn list(&self) -> BoxFuture<'static, Vec<String>> {
        let ids = PROVIDERS.iter().map(|provider| {
            let id = text(provider, "instanceId").unwrap();
            id.to_owned()
        });
        let ids = ids.collect();
        Box::pin(async move { ids })
    }
}

/// `ProviderSessionManagerV2.get`, by session id. A state is `{ instanceId, appliesModelSelection?,
/// backgroundWork?, turns? }`, where `backgroundWork` names the provider threads that have some and
/// `turns` replaces some of the provider's `capabilities.turns`.
#[derive(Default)]
pub struct WorldSessions(Mutex<HashMap<String, Value>>);

impl WorldSessions {
    /// Null for a session that is not alive.
    pub fn set(&self, provider_session_id: &str, state: &Value) {
        let mut sessions = self.0.lock().unwrap();
        if state.is_null() {
            sessions.remove(provider_session_id);
        } else {
            sessions.insert(provider_session_id.to_owned(), state.clone());
        }
    }
}

impl LiveSessions for WorldSessions {
    fn get(
        &self,
        provider_session_id: &str,
    ) -> BoxFuture<'static, Result<Option<LiveSession>, WriteCause>> {
        let state = self.0.lock().unwrap().get(provider_session_id).cloned();
        let session = state.map(|state| {
            let provider = provider(text(&state, "instanceId").unwrap()).unwrap();
            let mut capabilities = provider["capabilities"].clone();
            if let Some(turns) = state.get("turns") {
                capabilities["turns"] = spread(&capabilities["turns"], turns.clone());
            }
            Arc::new(WorldSession {
                id: provider_session_id.to_owned(),
                provider,
                session: json!({ "capabilities": capabilities }),
                state,
            }) as LiveSession
        });
        Box::pin(async move { Ok(session) })
    }
}

struct WorldSession {
    id: String,
    provider: &'static Value,
    session: Value,
    state: Value,
}

type Answer<T> = BoxFuture<'static, Result<T, ProviderAdapterV2Error>>;

impl WorldSession {
    fn background_work(&self) -> Option<&Vec<Value>> {
        self.state.get("backgroundWork")?.as_array()
    }
}

fn never<T>() -> Answer<T> {
    panic!("no provider runs here")
}

impl ProviderAdapterV2SessionRuntime for WorldSession {
    fn instance_id(&self) -> &str {
        text(self.provider, "instanceId").unwrap()
    }

    fn driver(&self) -> &str {
        text(self.provider, "driver").unwrap()
    }

    fn provider_session_id(&self) -> &str {
        &self.id
    }

    fn provider_session(&self) -> OrchestrationV2ProviderSession {
        self.session.clone()
    }

    fn events(&self) -> ProviderAdapterV2EventStream {
        stream::pending().boxed()
    }

    fn has_pending_background_work(&self) -> Option<BoxFuture<'static, bool>> {
        let pending = !self.background_work()?.is_empty();
        Some(Box::pin(async move { pending }))
    }

    fn has_pending_background_work_for_thread(
        &self,
        provider_thread: OrchestrationV2ProviderThread,
        _options: Option<ProviderAdapterV2HasPendingBackgroundWorkForThreadOptions>,
    ) -> Option<BoxFuture<'static, bool>> {
        let pending = self.background_work()?.contains(&provider_thread["id"]);
        Some(Box::pin(async move { pending }))
    }

    fn apply_model_selection(
        &self,
        _input: ProviderAdapterV2ApplyModelSelectionInput,
    ) -> Option<Answer<()>> {
        (self.state["appliesModelSelection"] == true)
            .then(|| Box::pin(async { Ok(()) }) as Answer<()>)
    }

    fn ensure_thread(
        &self,
        _input: ProviderAdapterV2EnsureThreadInput,
    ) -> Answer<OrchestrationV2ProviderThread> {
        never()
    }

    fn resume_thread(
        &self,
        _input: ProviderAdapterV2ResumeThreadInput,
    ) -> Answer<OrchestrationV2ProviderThread> {
        never()
    }

    fn start_turn(&self, _input: ProviderAdapterV2TurnInput) -> Answer<()> {
        never()
    }

    fn steer_turn(&self, _input: ProviderAdapterV2SteerInput) -> Answer<()> {
        never()
    }

    fn interrupt_turn(&self, _input: ProviderAdapterV2InterruptInput) -> Answer<()> {
        never()
    }

    fn respond_to_runtime_request(
        &self,
        _input: ProviderAdapterV2RuntimeRequestResponseInput,
    ) -> Answer<()> {
        never()
    }

    fn read_thread_snapshot(
        &self,
        _input: ProviderAdapterV2ReadThreadSnapshotInput,
    ) -> Answer<ProviderAdapterV2ThreadSnapshot> {
        never()
    }

    fn rollback_thread(
        &self,
        _input: ProviderAdapterV2RollbackThreadInput,
    ) -> Answer<ProviderAdapterV2ThreadSnapshot> {
        never()
    }

    fn fork_thread(
        &self,
        _input: ProviderAdapterV2ForkThreadInput,
    ) -> Answer<OrchestrationV2ProviderThread> {
        never()
    }
}

/// The source control definitions, narrower than a server's: only `https://github.com/`, without
/// GitHub Enterprise, and no URL with `http:`, a `?query` or a `#fragment`.
pub struct WorldHosts;

impl ChangeRequestHosts for WorldHosts {
    fn parse_change_request_url(&self, url: &str) -> Option<ChangeRequestLink> {
        let (repository, number) = url
            .strip_prefix("https://github.com/")?
            .split_once("/pull/")?;
        Some(ChangeRequestLink {
            host: "github.com".to_owned(),
            repository: repository.to_lowercase(),
            number: number.split('/').next()?.parse().ok()?,
            authority: None,
        })
    }

    fn canonical_repository_key(&self, key: &str) -> String {
        key.to_lowercase()
    }

    fn has_repository_key(&self, key: &str) -> bool {
        key.starts_with("github.com/")
    }
}

/// `canonicalizeGitCafePullRequestUrl`, which leaves every other host's URL alone.
pub fn canonicalize_git_cafe_pull_request_url(url: &str) -> String {
    let parts = url.strip_prefix("https://git.cafe/");
    let Some((repository, number)) = parts.and_then(|path| path.split_once("/pull/")) else {
        return url.to_owned();
    };
    let number = number.split('/').next().unwrap();
    format!(
        "https://git.cafe/{}/pulls/{number}",
        repository.to_lowercase()
    )
}

/// `isCheckpointRestoreIsolated`: true for a thread with a worktree, until the test shares it.
#[derive(Default)]
pub struct WorldRestoreSafety {
    pub shared: AtomicBool,
}

impl CheckpointRestoreSafety for WorldRestoreSafety {
    fn is_checkpoint_restore_isolated<'a>(
        &'a self,
        _thread_id: &'a str,
        worktree_path: Option<&'a str>,
        _scope_cwd: &'a str,
        _repository_worktree_paths: &'a [String],
        _managed_worktree: bool,
    ) -> BoxFuture<'a, Result<bool, WriteCause>> {
        let isolated = worktree_path.is_some() && !self.shared.load(Ordering::SeqCst);
        Box::pin(async move { Ok(isolated) })
    }
}

/// `ServerSettings.layerTest`: only the settings the test gives.
#[derive(Default)]
pub struct WorldSettings {
    pub values: Mutex<ServerSettings>,
    /// Whether a read fails, which ends an `Effect.orDie` with a defect.
    pub unreadable: AtomicBool,
}

impl RunExecutionServerSettings for WorldSettings {
    fn get_settings(&self) -> BoxFuture<'_, Result<ServerSettings, BoxError>> {
        let settings = if self.unreadable.load(Ordering::SeqCst) {
            Err(Arc::new(std::io::Error::other("The settings are unreadable.")) as BoxError)
        } else {
            Ok(self.values.lock().unwrap().clone())
        };
        Box::pin(async move { settings })
    }
}

/// `TaskFolderStore`: finds a folder by its `root`.
#[derive(Default)]
pub struct WorldTaskFolders(pub Mutex<Vec<Value>>);

impl TaskFolders for WorldTaskFolders {
    fn find_containing<'a>(
        &'a self,
        worktree_path: &'a str,
    ) -> BoxFuture<'a, Result<Option<Value>, WriteCause>> {
        let folders = self.0.lock().unwrap();
        let found = folders.iter().find(|folder| {
            let root = text(folder, "root").unwrap();
            worktree_path == root || worktree_path.starts_with(&format!("{root}/"))
        });
        let found = found.cloned();
        Box::pin(async move { Ok(found) })
    }
}

/// `compile` and `checkOutput` for schemas made of `type`, `properties` and `required`. A schema with
/// a `$ref` is not usable.
pub struct WorldOutputSchemas;

fn fits(schema: &Value, value: &Value) -> bool {
    let has_type = match text(schema, "type") {
        Some("object") => value.is_object(),
        Some("array") => value.is_array(),
        Some("string") => value.is_string(),
        Some("boolean") => value.is_boolean(),
        Some("number") => value.is_number(),
        None => true,
        Some(other) => panic!("the test's schema has an unknown type {other}"),
    };
    let mut properties = schema["properties"].as_object().into_iter().flatten();
    has_type
        && list(schema, "required")
            .iter()
            .all(|name| value.get(name.as_str().unwrap()).is_some())
        && properties.all(|(name, schema)| value.get(name).is_none_or(|value| fits(schema, value)))
}

impl OutputSchemas for WorldOutputSchemas {
    fn compile(&self, schema: &Value) -> bool {
        schema.get("$ref").is_none()
    }

    fn check_output(&self, schema: &Value, json: &str) -> Result<Value, OutputRejection> {
        let rejected = |problem: &str| OutputRejection {
            problem: problem.to_owned(),
            cause: None,
        };
        let value =
            serde_json::from_str(json).map_err(|_| rejected("`json` is not valid JSON text."))?;
        if fits(schema, &value) {
            Ok(value)
        } else {
            Err(rejected("The result does not match the schema."))
        }
    }
}

/// The projects of the database, without extra folders or provider instances of their own.
pub struct WorldProjects(pub SqlClient);

impl RuntimePolicySources for WorldProjects {
    fn workspace_root(
        &self,
        project_id: &str,
    ) -> BoxFuture<'static, Result<Option<String>, String>> {
        let (sql, project_id) = (self.0.clone(), project_id.to_owned());
        Box::pin(async move {
            let project = sql
                .read(|connection| project_store::get_project(connection, &project_id, false))
                .await
                .map_err(|cause| cause.to_string())?;
            Ok(project.map(|project| project.workspace_root))
        })
    }

    fn supported_runtime_modes(
        &self,
        _instance_id: &str,
    ) -> BoxFuture<'static, Option<Vec<RuntimeMode>>> {
        Box::pin(async { None })
    }

    fn workspace_for_thread(
        &self,
        _project_id: &str,
        _worktree_path: Option<&str>,
    ) -> BoxFuture<'static, Result<ProviderAdapterV2RuntimeWorkspace, String>> {
        Box::pin(async { Ok(ProviderAdapterV2RuntimeWorkspace::default()) })
    }
}
