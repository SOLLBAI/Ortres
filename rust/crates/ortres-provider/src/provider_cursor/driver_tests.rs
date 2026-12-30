#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! Port of `driver.test.ts`.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use futures::StreamExt;
use pretty_assertions::assert_eq;
use tokio::sync::watch;

use super::super::server_adapter::cursor_projection_target::CursorProviderHost;
use super::super::server_auth::{ProviderAuthController, SdkLoginResult};
use super::super::server_text_generation::{TextGenerationAgents, TextGenerationStore};
use super::*;
use crate::provider_acp::server_adapter::acp_wire_test_support::{
    WireSession, last_item, last_turn, selection,
};
use crate::provider_adapter_input::{
    ProviderAdapterV2EnsureThreadInput, ProviderAdapterV2OpenSessionInput,
};
use crate::provider_core::server_driver_snapshot_test_support::{
    create_input, recording_spawner, snapshot_services,
};
use crate::provider_core::server_provider_adapter::{
    ProviderAdapterV2EventStream, ProviderAdapterV2SessionRuntime,
};
use crate::provider_core::server_provider_continuation_requests;
use crate::provider_core::server_provider_host::{ProviderCredentials, ProviderCredentialsBinding};
use crate::provider_core::server_usage_limits::{
    MakeUnavailableUsageLimitsInput, make_unavailable_usage_limits,
};
use crate::server_cursor_sdk_catalog::{
    self, CatalogModel, CursorSdkCatalogError, CursorSdkCatalogSnapshot, ReadCursorSdkCatalog,
    layer_test, test_api,
};
use crate::server_handoff_budget::{DEFAULT_HANDOFF_TOKEN_CAP, handoff_budget};
use crate::server_mcp_provider_sessions;

const HANG: Duration = Duration::from_secs(20);

async fn within<T>(what: &str, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(HANG, future)
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
}

struct NoTextGeneration;

impl CursorTextGenerationSdk for NoTextGeneration {
    fn load(&self) -> Result<Arc<dyn TextGenerationAgents>, Value> {
        panic!("the driver tests generate no text")
    }

    fn open_store(
        &self,
        _workspace_ref: String,
        _state_root: String,
    ) -> BoxFuture<'static, Result<Arc<dyn TextGenerationStore>, Value>> {
        panic!("the driver tests generate no text")
    }
}

/// Records what is opened, sent and closed.
#[derive(Default)]
struct Recorded {
    opened: Mutex<Vec<Value>>,
    sent: Mutex<Vec<Value>>,
    closed: AtomicUsize,
}

struct FakeRunner(Arc<Recorded>);

fn done<T: Send + 'static>(value: T) -> CursorSdkCall<T> {
    std::future::ready(Ok(value)).boxed()
}

impl CursorAgentSdkRunner for FakeRunner {
    fn open(
        &self,
        input: CursorAgentSdkOpenInput,
    ) -> CursorSdkCall<Arc<dyn CursorAgentSdkSession>> {
        self.0.opened.lock().unwrap().push(input.options);
        done(Arc::new(FakeSession(Arc::clone(&self.0))) as Arc<dyn CursorAgentSdkSession>)
    }

    fn assert_complete(&self) -> CursorSdkCall<()> {
        done(())
    }
}

struct FakeSession(Arc<Recorded>);

impl CursorAgentSdkSession for FakeSession {
    fn agent_id(&self) -> String {
        "native-cursor-window".to_owned()
    }

    fn send(
        &self,
        input: CursorAgentSdkSendInput,
        _callbacks: CursorAgentSdkSendCallbacks,
    ) -> CursorSdkCall<Arc<dyn CursorAgentSdkRun>> {
        let mut sent = self.0.sent.lock().unwrap();
        sent.push(input.options.unwrap_or_default()["model"].clone());
        let run_id = format!("native-cursor-window-run-{}", sent.len());
        done(Arc::new(FakeRun(run_id)) as Arc<dyn CursorAgentSdkRun>)
    }

    fn list_messages(&self) -> CursorSdkCall<Vec<Value>> {
        done(Vec::new())
    }

    fn close(&self) -> CursorSdkCall<()> {
        self.0.closed.fetch_add(1, Ordering::SeqCst);
        done(())
    }
}

struct FakeRun(String);

impl CursorAgentSdkRun for FakeRun {
    fn run_id(&self) -> String {
        self.0.clone()
    }

    fn agent_id(&self) -> String {
        "native-cursor-window".to_owned()
    }

    fn wait(&self) -> CursorSdkCall<Value> {
        done(json!({
            "id": self.0,
            "requestId": self.0,
            "status": "finished",
            "model": { "id": "claude-opus-5-5" },
            "durationMs": 1,
        }))
    }

    fn cancel(&self) -> CursorSdkCall<()> {
        done(())
    }
}

type Stored = Arc<Mutex<HashMap<String, Vec<u8>>>>;

/// The host's credentials, shared by every instance made from the same `stored`.
fn credential_store(stored: Stored) -> MakeCursorCredentialStore {
    Arc::new(move |instance_id, legacy_file| {
        assert!(legacy_file.unwrap().ends_with("cursor.json"));
        let key = instance_id.to_owned();
        let (get, set, remove) = (stored.clone(), stored.clone(), stored.clone());
        let (get_key, set_key) = (key.clone(), key.clone());
        let host = crate::provider_core::server_provider_host::ProviderHost {
            credentials: Box::new(move |provider, _| {
                assert_eq!(provider, "cursor");
                let (get, set, remove) = (get.clone(), set.clone(), remove.clone());
                let (get_key, set_key) = (get_key.clone(), set_key.clone());
                let remove_key = key.clone();
                ProviderCredentials {
                    binding: ProviderCredentialsBinding {
                        owner: "test".to_owned(),
                        key: key.clone(),
                    },
                    get: Box::new(move || Ok(get.lock().unwrap().get(&get_key).cloned())),
                    set: Box::new(move |value| {
                        set.lock().unwrap().insert(set_key.clone(), value.to_vec());
                        Ok(())
                    }),
                    remove: Box::new(move || {
                        remove.lock().unwrap().remove(&remove_key);
                        Ok(())
                    }),
                }
            }),
            ..empty_host()
        };
        super::super::server_credential_store::make_cursor_credential_store(
            &host,
            instance_id,
            None,
        )
    })
}

fn empty_host() -> crate::provider_core::server_provider_host::ProviderHost {
    use crate::provider_core::server_provider_host::{
        ProviderHost, ProviderHostPaths, ProviderHostSettings,
    };
    ProviderHost {
        paths: ProviderHostPaths {
            cwd: String::new(),
            base_dir: String::new(),
            state_dir: String::new(),
            provider_status_cache_dir: String::new(),
            attachments_dir: String::new(),
        },
        settings: ProviderHostSettings {
            get: Box::new(|| Ok(json!({}))),
            with_snapshot: Box::new(|_| Ok(json!({}))),
            changes: futures::stream::pending().boxed(),
            subscribe: Box::new(|| Ok(futures::stream::pending().boxed())),
        },
        should_run_background_work: Box::new(|_| false),
        await_server_ready: None,
        resolve_attachment_path: Box::new(|_| None),
        resolve_extracted_text_path: None,
        track_agent: None,
        credentials: Box::new(|_, _| panic!("replaced by the caller")),
        compatibility: None,
    }
}

/// A driver whose files are all in `home`.
fn driver_env(
    home: &str,
    recorded: &Arc<Recorded>,
    stored: &Stored,
    cursor_sdk_catalog: CursorSdkCatalog,
) -> CursorDriverEnv {
    let mut adapter = CursorAdapterServices::new(
        Arc::new(FakeRunner(Arc::clone(recorded))),
        CursorProviderHost {
            base_dir: home.to_owned(),
            resolve_attachment_path: Arc::new(|_| None),
            resolve_extracted_text_path: None,
        },
        server_mcp_provider_sessions::layer(),
        server_provider_continuation_requests::layer(),
        Arc::new(|input| input.prompt.to_owned()),
    );
    // No test may read the developer's own Cursor files.
    adapter.cursor_workspace_mcp_servers = Arc::new(|_, _, _| Box::pin(async { Ok(Map::new()) }));
    let (spawn, _) = recording_spawner(|launch| panic!("unexpected {launch:?}"));
    CursorDriverEnv {
        state_dir: home.to_owned(),
        make_cursor_credential_store: credential_store(Arc::clone(stored)),
        adapter,
        snapshot: snapshot_services(spawn),
        cursor_sdk_catalog,
        login: None,
        text_generation_sdk: Arc::new(NoTextGeneration),
        read_cursor_usage_limits: Arc::new(|_, environment| {
            assert!(environment.contains_key("CURSOR_API_KEY"));
            let limits = make_unavailable_usage_limits(MakeUnavailableUsageLimitsInput {
                checked_at: "2026-01-01T00:00:00.000Z".to_owned(),
                reason: "probeFailed".to_owned(),
                message: None,
            });
            std::future::ready(limits).boxed()
        }),
        host_environment: HashMap::from([
            ("HOME".to_owned(), home.to_owned()),
            ("USERPROFILE".to_owned(), home.to_owned()),
        ]),
        home: home.to_owned(),
        log_warning: Arc::new(|_, _| ()),
    }
}

fn instance_input(instance_id: &str, api_key: &str) -> ProviderDriverCreateInput<CursorSettings> {
    ProviderDriverCreateInput {
        environment: vec![json!({ "name": "CURSOR_API_KEY", "value": api_key, "sensitive": true })],
        ..create_input(instance_id, CursorSettings::default())
    }
}

fn policy(cwd: &str) -> Value {
    json!({ "runtimeMode": "full-access", "interactionMode": "default", "cwd": cwd })
}

async fn open_session(
    instance: &ProviderInstance,
    thread_id: &str,
    selection: &Value,
    cwd: &str,
) -> Arc<dyn ProviderAdapterV2SessionRuntime> {
    let adapter = &instance.orchestration_adapter;
    let session = adapter.open_session(ProviderAdapterV2OpenSessionInput {
        thread_id: thread_id.to_owned(),
        provider_session_id: format!("{thread_id}-session"),
        model_selection: serde_json::from_value(selection.clone()).unwrap(),
        runtime_policy: serde_json::from_value(policy(cwd)).unwrap(),
        prompt_suggestions: None,
        resume_from_session: None,
        initial_native_thread_id: None,
        initial_provider_item_identity_version: None,
    });
    within("the session", session).await.unwrap()
}

fn ensure_input(
    thread_id: &str,
    selection: &Value,
    cwd: &str,
) -> ProviderAdapterV2EnsureThreadInput {
    serde_json::from_value(json!({
        "threadId": thread_id,
        "modelSelection": selection,
        "runtimePolicy": policy(cwd),
    }))
    .unwrap()
}

// driver.test.ts:73 "persists browser credentials, uses them for chat, and closes the SDK session
// on logout"
#[tokio::test]
async fn persists_browser_credentials_and_closes_the_session_on_logout() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path().to_str().unwrap();
    let (recorded, stored) = (Arc::<Recorded>::default(), Stored::default());
    let api = test_api::serve(|path| {
        let body = if path == "/v1/me" {
            json!({
                "apiKeyName": "Ortres",
                "createdAt": "2026-01-01T00:00:00.000Z",
                "userEmail": "cursor@example.com",
            })
        } else {
            json!({ "items": [{ "id": "auto", "displayName": "Auto" }] })
        };
        (200, body.to_string())
    })
    .await;
    let mut env = driver_env(
        home,
        &recorded,
        &stored,
        server_cursor_sdk_catalog::layer(test_api::client(), &api.environment),
    );
    env.login = Some(Arc::new(|options| {
        Box::pin(async move {
            (options.on_login_url)(
                "https://cursor.com/loginDeepControl?challenge=test-only".to_owned(),
            );
            let credentials = StoredSdkCredentials {
                version: 1,
                backend_url: "https://api2.cursor.sh".to_owned(),
                api_key: "instance-browser-key".to_owned(),
                created_at_ms: 0.0,
                api_key_expires_at_ms: Some(4_000_000_000_000.0),
                email: Some("cursor@example.com".to_owned()),
            };
            options.store.save(credentials).await.unwrap();
            Ok(SdkLoginResult {
                api_key: "instance-browser-key".to_owned(),
                api_key_expires_at_ms: Some(4_000_000_000_000.0),
                email: None,
            })
        })
    }));
    let input = ProviderDriverCreateInput {
        display_name: Some("Personal Cursor".to_owned()),
        ..instance_input("cursor-browser-persisted", "")
    };
    let created = create_cursor_instance(input.clone(), env.clone())
        .await
        .unwrap();
    let (instance, snapshot, sessions) = (created.instance, created.snapshot, created.sessions);
    let status = |provider: Value| provider["auth"]["status"].clone();
    assert_eq!(status(json!(snapshot.refresh().await)), "unauthenticated");
    let refused = (sessions.api_key)().await.unwrap_err();
    assert_eq!(
        refused.detail,
        "Sign in with Cursor or add CURSOR_API_KEY in provider settings."
    );
    let nothing = json!({ "models": [], "sdkModels": [] });
    assert_eq!((sessions.catalog)(), nothing);

    let auth = instance
        .auth
        .as_ref()
        .unwrap()
        .downcast_ref::<ProviderAuthController>()
        .unwrap();
    auth.start("client", None).await.unwrap();
    let signed_in = auth
        .subscribe("client")
        .filter(|state| std::future::ready(state.phase == "succeeded"));
    within("the sign-in", std::pin::pin!(signed_in).next())
        .await
        .unwrap();
    let account_request = (
        "GET /v1/me".to_owned(),
        "Bearer instance-browser-key".to_owned(),
    );
    assert!(api.requests.lock().unwrap().contains(&account_request));
    let provider = snapshot_json(&snapshot).await;
    assert_eq!(provider["status"], "ready");
    assert_eq!(
        provider["auth"],
        json!({
            "status": "authenticated",
            "type": "browser",
            "label": "Cursor account",
            "canLogout": true,
            "email": "cursor@example.com",
        })
    );
    assert_eq!(
        provider["setup"],
        json!({ "canAuthenticate": true, "canInstall": false })
    );

    let thread_id = "cursor-browser-thread";
    let selection = json!({ "instanceId": "cursor-browser-persisted", "model": "auto" });
    let runtime = open_session(&instance, thread_id, &selection, home).await;
    let ensure = || {
        within(
            "the thread",
            runtime.ensure_thread(ensure_input(thread_id, &selection, home)),
        )
    };
    ensure().await.unwrap();
    let opened_keys = || -> Vec<Value> {
        let opened = recorded.opened.lock().unwrap();
        opened
            .iter()
            .map(|options| options["apiKey"].clone())
            .collect()
    };
    assert_eq!(opened_keys(), ["instance-browser-key"]);
    assert_eq!(recorded.closed.load(Ordering::SeqCst), 0);
    let key = (sessions.api_key)().await.unwrap();
    assert_eq!(key, "instance-browser-key");
    let catalog = (sessions.catalog)();
    assert_eq!(catalog["sdkModels"][0]["id"], "auto");
    assert_eq!(catalog["models"][0]["isCustom"], false);

    let (_, recreated) = create_cursor_provider_instance(input, env).await.unwrap();
    assert_eq!(status(json!(recreated.refresh().await)), "authenticated");
    auth.logout(|| async { Ok(()) }).await.unwrap();
    assert_eq!(recorded.closed.load(Ordering::SeqCst), 1);
    assert_eq!(status(snapshot_json(&snapshot).await), "unauthenticated");
    assert_eq!(status(json!(recreated.refresh().await)), "unauthenticated");
    assert!(ensure().await.is_err());
    assert_eq!(opened_keys(), ["instance-browser-key"]);
    assert_eq!(recorded.closed.load(Ordering::SeqCst), 1);
}

fn window_selection(context_window: Option<&str>) -> Value {
    let mut selection = json!({
        "instanceId": "cursor-catalog-window",
        "model": "claude-opus-5-5",
    });
    if let Some(context_window) = context_window {
        selection["options"] = json!([{ "id": "contextWindow", "value": context_window }]);
    }
    selection
}

struct WindowConversation {
    runtime: Arc<dyn ProviderAdapterV2SessionRuntime>,
    events: ProviderAdapterV2EventStream,
    provider_thread: Value,
    cwd: String,
    recorded: Arc<Recorded>,
}

impl WindowConversation {
    /// Runs one turn; returns the model it sent, the window it reports and the handoff budget.
    async fn start_turn(&mut self, context_window: Option<&str>) -> (Value, Option<u64>, i64) {
        let selection = window_selection(context_window);
        let ordinal = self.recorded.sent.lock().unwrap().len() + 1;
        let thread_id = "cursor-catalog-window-thread";
        let now = "2026-01-01T00:00:00.000Z";
        let input = json!({
            "threadId": thread_id,
            "providerThread": self.provider_thread,
            "modelSelection": selection,
            "runtimePolicy": policy(&self.cwd),
            "runId": format!("cursor-window-run-{ordinal}"),
            "runOrdinal": ordinal,
            "providerTurnOrdinal": ordinal,
            "attemptId": format!("cursor-window-attempt-{ordinal}"),
            "rootNodeId": format!("cursor-window-root-{ordinal}"),
            "appThread": {
                "id": thread_id,
                "projectId": "cursor-window-project",
                "createdBy": "user",
                "creationSource": "web",
                "title": "Cursor context window",
                "providerInstanceId": "cursor-catalog-window",
                "modelSelection": selection,
                "runtimeMode": "full-access",
                "interactionMode": "default",
                "branch": null,
                "worktreePath": null,
                "activeProviderThreadId": self.provider_thread["id"],
                "lineage": {
                    "parentThreadId": null,
                    "relationshipToParent": null,
                    "rootThreadId": thread_id,
                },
                "forkedFrom": null,
                "createdAt": now,
                "updatedAt": now,
                "archivedAt": null,
                "settledOverride": null,
                "settledAt": null,
                "lastVisitedAt": null,
                "deletedAt": null,
            },
            "message": {
                "messageId": format!("cursor-window-message-{ordinal}"),
                "createdBy": "user",
                "creationSource": "web",
                "text": "Continue.",
                "attachments": [],
            },
        });
        let started = self
            .runtime
            .start_turn(serde_json::from_value(input).unwrap());
        within("the turn's start", started).await.unwrap();
        loop {
            let event = within("an event", self.events.next()).await.unwrap();
            if serde_json::to_value(event.unwrap()).unwrap()["type"] == "turn.terminal" {
                break;
            }
        }
        let window = self
            .runtime
            .get_model_context_window(&serde_json::from_value(selection).unwrap(), None);
        let mut budget = json!({
            "tokenCap": DEFAULT_HANDOFF_TOKEN_CAP,
            "userText": "Continue.",
            "attachments": [],
            "providerThread": self.provider_thread,
            "nativeContextEstimate": 400_000,
        });
        if let Some(window) = window {
            budget["modelContextWindow"] = json!(window);
        }
        let model = self.recorded.sent.lock().unwrap().last().unwrap().clone();
        (model, window, handoff_budget(&budget))
    }
}

// driver.test.ts:190 "budgets handoffs for the SDK model across catalog refreshes and option
// changes"
#[tokio::test]
async fn budgets_handoffs_for_the_sdk_model_across_catalog_refreshes() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path().to_str().unwrap();
    let recorded = Arc::<Recorded>::default();
    let fail_user = Arc::new(AtomicBool::new(false));
    let (catalog, listed) = watch::channel::<Option<Vec<CatalogModel>>>(None);
    let requested = Arc::new(tokio::sync::Notify::new());
    let read: ReadCursorSdkCatalog = {
        let (fail_user, requested) = (Arc::clone(&fail_user), Arc::clone(&requested));
        Arc::new(move |_| {
            let (fail_user, requested) = (Arc::clone(&fail_user), Arc::clone(&requested));
            let mut listed = listed.clone();
            async move {
                if fail_user.load(Ordering::SeqCst) {
                    return Err(CursorSdkCatalogError {
                        authentication_failure: false,
                        status: Some(503),
                        code: None,
                        cause: "Cursor is unreachable".to_owned(),
                    });
                }
                requested.notify_one();
                let models = listed.wait_for(Option::is_some).await.unwrap().clone();
                Ok(CursorSdkCatalogSnapshot {
                    user: None,
                    models: models.unwrap(),
                })
            }
            .boxed()
        })
    };
    let env = driver_env(home, &recorded, &Stored::default(), layer_test(read));
    let input = instance_input("cursor-catalog-window", "catalog-window-key");
    let (instance, snapshot) = create_cursor_provider_instance(input, env).await.unwrap();

    let first = window_selection(Some("1m"));
    let thread_id = "cursor-catalog-window-thread";
    let runtime = open_session(&instance, thread_id, &first, home).await;
    let refresh = tokio::spawn({
        let snapshot = Arc::clone(&snapshot);
        async move { json!(snapshot.refresh().await) }
    });
    within("the catalog request", requested.notified()).await;
    let unset = serde_json::from_value(window_selection(None)).unwrap();
    assert_eq!(runtime.get_model_context_window(&unset, None), None);
    let provider_thread = runtime
        .ensure_thread(ensure_input(thread_id, &first, home))
        .await
        .unwrap();
    let mut conversation = WindowConversation {
        events: runtime.events(),
        runtime,
        provider_thread,
        cwd: home.to_owned(),
        recorded: Arc::clone(&recorded),
    };
    let model = |context: &str| json!({ "id": "claude-opus-5-5", "params": [{ "id": "context", "value": context }] });
    let full = (model("1m"), Some(1_000_000), DEFAULT_HANDOFF_TOKEN_CAP);
    assert_eq!(conversation.start_turn(Some("1m")).await, full);

    let models = serde_json::from_value(json!([{
        "id": "claude-opus-5-5",
        "displayName": "Claude Opus 5.5",
        "parameters": [{
            "id": "context",
            "displayName": "Context",
            "values": [{ "value": "300k" }, { "value": "1m" }],
        }],
        "variants": [{
            "displayName": "Claude Opus 5.5",
            "isDefault": true,
            "params": [{ "id": "context", "value": "1m" }],
        }],
    }]))
    .unwrap();
    catalog.send(Some(models)).unwrap();
    assert_eq!(
        within("the refresh", refresh).await.unwrap()["status"],
        "ready"
    );
    assert_eq!(conversation.start_turn(None).await, full);
    assert_eq!(
        conversation.start_turn(Some("500k")).await,
        (model("500k"), Some(500_000), 0)
    );
    assert_eq!(
        conversation.start_turn(Some("max")).await,
        (model("max"), None, 0)
    );
    fail_user.store(true, Ordering::SeqCst);
    assert_eq!(json!(snapshot.refresh().await)["status"], "error");
    assert_eq!(conversation.start_turn(None).await, full);
    let opened: Vec<Value> = recorded
        .opened
        .lock()
        .unwrap()
        .iter()
        .map(|options| options["model"].clone())
        .collect();
    assert_eq!(opened, [model("1m")]);
}

#[tokio::test]
async fn names_a_disabled_instance_after_its_driver() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path().to_str().unwrap();
    let env = driver_env(
        home,
        &Arc::default(),
        &Stored::default(),
        layer_test(Arc::new(|_| {
            panic!("Disabled Cursor must not make an HTTP request")
        })),
    );
    let driver = cursor_driver(env);
    let input = ProviderDriverCreateInput {
        enabled: false,
        ..instance_input("cursor", "a-key")
    };
    let instance = (driver.create)(input).await.unwrap();
    assert_eq!(instance.display_name, None);
    assert_eq!(instance.snapshot["displayName"], "Cursor");
    assert_eq!(instance.snapshot["status"], "disabled");
    assert_eq!(instance.snapshot["auth"]["canLogout"], false);
    assert_eq!(instance.snapshot["setup"]["canAuthenticate"], false);
    let workspace = (instance.snapshot_for_cwd.unwrap())(home).await.unwrap();
    assert_eq!(workspace, instance.snapshot);
}

#[tokio::test]
async fn adds_the_skills_of_a_folder_to_the_machine_snapshot() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path().to_str().unwrap();
    let folder = Path::new(home).join("project");
    let skill = folder.join(".cursor").join("skills").join("review");
    std::fs::create_dir_all(&skill).unwrap();
    let text = "---\nname: review\ndescription: Reviews a change\n---\nReview it.\n";
    std::fs::write(skill.join("SKILL.md"), text).unwrap();
    let env = driver_env(
        home,
        &Arc::default(),
        &Stored::default(),
        layer_test(Arc::new(|_| std::future::pending().boxed())),
    );
    let (instance, _) = create_cursor_provider_instance(instance_input("cursor", "a-key"), env)
        .await
        .unwrap();
    let workspace = (instance.snapshot_for_cwd.unwrap())(folder.to_str().unwrap())
        .await
        .unwrap();
    assert_eq!(workspace["skills"][0]["name"], "review");
}

#[test]
fn finds_the_legacy_credentials_of_an_instance() {
    assert_eq!(
        legacy_credential_file("/state", "cursor work"),
        Path::new("/state")
            .join("provider-auth")
            .join("cursor%20work")
            .join("cursor.json")
    );
}

/// An agent whose first run calls a tool and whose second run fails.
struct ScriptedRunner;
struct ScriptedSession(AtomicUsize);
struct SettledRun(Value);

impl CursorAgentSdkRunner for ScriptedRunner {
    fn open(
        &self,
        input: CursorAgentSdkOpenInput,
    ) -> CursorSdkCall<Arc<dyn CursorAgentSdkSession>> {
        assert_eq!(input.options["apiKey"], "whole-turn-key");
        done(Arc::new(ScriptedSession(AtomicUsize::new(0))) as Arc<dyn CursorAgentSdkSession>)
    }

    fn assert_complete(&self) -> CursorSdkCall<()> {
        done(())
    }
}

impl CursorAgentSdkSession for ScriptedSession {
    fn agent_id(&self) -> String {
        "native-cursor-turn".to_owned()
    }

    fn send(
        &self,
        _input: CursorAgentSdkSendInput,
        callbacks: CursorAgentSdkSendCallbacks,
    ) -> CursorSdkCall<Arc<dyn CursorAgentSdkRun>> {
        let ordinal = self.0.fetch_add(1, Ordering::SeqCst) + 1;
        let id = format!("native-cursor-turn-run-{ordinal}");
        if ordinal > 1 {
            let error = json!({ "message": "Cursor could not finish the run." });
            let failed = json!({ "id": id, "status": "error", "error": error });
            return done(Arc::new(SettledRun(failed)) as Arc<dyn CursorAgentSdkRun>);
        }
        let shell = json!({ "type": "shell", "args": { "command": "echo hello" } });
        let mut ran = shell.clone();
        ran["result"] = json!({
            "status": "success",
            "value": {
                "exitCode": 0,
                "signal": "",
                "stdout": "hello",
                "stderr": "",
                "executionTime": 1,
            },
        });
        let tool = |kind: &str, call: Value| json!({ "type": kind, "modelCallId": "model-call", "callId": "shell-call", "toolCall": call });
        let updates = [
            tool("tool-call-started", shell),
            tool("tool-call-completed", ran),
            json!({ "type": "text-delta", "text": "Done." }),
            json!({
                "type": "turn-ended",
                "usage": {
                    "inputTokens": 31_961,
                    "outputTokens": 181,
                    "cacheReadTokens": 0,
                    "cacheWriteTokens": 31_955,
                },
            }),
        ];
        Box::pin(async move {
            let on_delta = callbacks.on_delta.as_ref().unwrap();
            for update in updates {
                on_delta(update).await.unwrap();
            }
            let finished = json!({ "id": id, "status": "finished", "durationMs": 1 });
            Ok(Arc::new(SettledRun(finished)) as Arc<dyn CursorAgentSdkRun>)
        })
    }

    fn list_messages(&self) -> CursorSdkCall<Vec<Value>> {
        done(Vec::new())
    }

    fn close(&self) -> CursorSdkCall<()> {
        done(())
    }
}

impl CursorAgentSdkRun for SettledRun {
    fn run_id(&self) -> String {
        self.0["id"].as_str().unwrap().to_owned()
    }

    fn agent_id(&self) -> String {
        "native-cursor-turn".to_owned()
    }

    fn wait(&self) -> CursorSdkCall<Value> {
        done(self.0.clone())
    }

    fn cancel(&self) -> CursorSdkCall<()> {
        done(())
    }
}

/// Cursor's SDK asks for no approvals, so the tool runs without one and an answer is refused.
#[tokio::test]
async fn runs_a_whole_turn_through_the_adapter_of_the_instance() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path().to_str().unwrap();
    let catalog = layer_test(Arc::new(|_| panic!("no catalog is read")));
    let mut env = driver_env(home, &Arc::default(), &Stored::default(), catalog);
    env.adapter.runner = Arc::new(ScriptedRunner);
    let input = instance_input("instance", "whole-turn-key");
    let (instance, _snapshot) = create_cursor_provider_instance(input, env).await.unwrap();
    let adapter = &*instance.orchestration_adapter;
    let model = || selection("composer-2.5", &[]);
    let mut session = WireSession::open_in(adapter, json!(home), "full-access", model(), None)
        .await
        .unwrap();

    session.start(1, model()).await;
    let events = session.collect_turn().await;
    assert_eq!(events.last().unwrap()["status"], "completed");
    let command = last_item(&events, "command_execution");
    assert_eq!(command["status"], "completed");
    assert_eq!(command["input"], "echo hello");
    assert_eq!(command["output"], "hello");
    assert_eq!(last_item(&events, "assistant_message")["text"], "Done.");
    let usage = &last_turn(&events)["turnTokenUsage"];
    assert_eq!(usage["usageStatus"], "complete");
    assert_eq!(usage["inputTokens"], 31_961);
    assert_eq!(usage["outputTokens"], 181);
    let approval = json!({ "requestId": "request", "decision": "accept" });
    let refused = session
        .runtime
        .respond_to_runtime_request(serde_json::from_value(approval).unwrap());
    assert!(within("the refusal", refused).await.is_err());

    session.start(2, model()).await;
    let failed = session.collect_turn().await.pop().unwrap();
    assert_eq!(failed["status"], "failed");
    assert_eq!(
        failed["failure"]["message"],
        "Cursor could not finish the run."
    );
}
