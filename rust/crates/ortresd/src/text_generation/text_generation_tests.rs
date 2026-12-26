use std::sync::Mutex;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use futures::stream::{self, BoxStream, StreamExt as _};
use ortres_provider::provider_core::server_text_generation_operations::Request;
use ortres_provider::provider_core::server_text_generation_prompts::ReviewGuidePromptInput;
use ortres_shared::server_settings::default_text_generation_model_selection;
use pretty_assertions::assert_eq;
use serde_json::json;
use tokio::sync::{broadcast, oneshot};

use super::*;
use crate::forge::source_control_core::server_discovery::is_vcs_process_spawn_error::HostServices;
use crate::forge::source_control_core::server_discovery::{
    SourceControlApiDiscoverySpec, SourceControlProviderDiscoverySpec,
};
use crate::forge::source_control_definitions::registry::built_in_source_control_definitions;
use crate::provider::provider_instance_registry::ManagedServerProvider;
use crate::provider::provider_registry::make_manual_provider_maintenance_capabilities;
use crate::source_control::source_control_provider_registry::{
    SourceControlProviderRegistration, SourceControlProviderRegistryServices,
};
use crate::source_control::test_drivers::SilentProvider;
use crate::source_control::test_host::ProbeHost;
use crate::text_generation::text_generators;
use crate::{provider_installation_gate, server_secret_resolver};

type Calls = Arc<Mutex<Vec<Request>>>;

/// `ProviderInstanceRegistry` over instances a test can swap.
#[derive(Default)]
struct Registry(Mutex<Vec<ProviderInstance>>);

impl ProviderInstanceRegistry for Registry {
    fn get_instance(&self, instance_id: &str) -> Option<ProviderInstance> {
        let instances = self.0.lock().unwrap();
        let found = instances
            .iter()
            .find(|instance| instance.instance_id == instance_id);
        found.cloned()
    }

    fn list_instances(&self) -> Vec<ProviderInstance> {
        self.0.lock().unwrap().clone()
    }

    fn list_unavailable(&self) -> Vec<ServerProvider> {
        Vec::new()
    }

    fn stream_changes(&self) -> BoxStream<'static, ()> {
        stream::pending().boxed()
    }

    fn subscribe_changes(&self) -> broadcast::Receiver<()> {
        broadcast::channel(1).1
    }
}

/// An instance whose text generation records what it is asked and answers with `title`.
fn instance(snapshot: Value, calls: &Calls, title: &'static str) -> ProviderInstance {
    let calls = Arc::clone(calls);
    let service = Arc::new(from_runner(
        Arc::new(move |request: Request| {
            let reply = match request.operation {
                Operation::GenerateReviewGuide => json!({ "guide": "g" }),
                Operation::GenerateThreadTitle => json!({ "title": title }),
                _ => json!({ "subject": "s", "body": "" }),
            };
            calls.lock().unwrap().push(request);
            std::future::ready(Ok(reply)).boxed()
        }),
        Arc::new(GitBranchNames),
    ));
    let instance_id = text(&snapshot, "instanceId").unwrap().to_owned();
    let driver_kind = text(&snapshot, "driver").unwrap().to_owned();
    let get_snapshot = Arc::new(move || std::future::ready(snapshot.clone()).boxed());
    ProviderInstance {
        instance_id,
        driver_kind,
        enabled: true,
        display_name: Arc::new(|| None),
        accent_color: Arc::new(|| None),
        snapshot: ManagedServerProvider {
            get_snapshot: get_snapshot.clone(),
            refresh: get_snapshot,
            stream_changes: Arc::new(|| stream::pending().boxed()),
            is_awaiting_first_check: None,
            resolve_maintenance: Arc::new(|_| {
                std::future::ready(make_manual_provider_maintenance_capabilities("fake")).boxed()
            }),
        },
        snapshot_for_cwd: None,
        workspace_rescans: None,
        refresh_models: None,
        invalidate_caches: None,
        after_update: None,
        driver_members: Arc::new(service),
    }
}

/// Reads every GitHub link as "github subject".
fn source_control() -> SourceControlProviderRegistry {
    let kind = "github".to_owned();
    let services = SourceControlProviderRegistryServices {
        cwd: "/server".to_owned(),
        host: Arc::new(ProbeHost::versions(|_| None)),
        definitions: Arc::new(built_in_source_control_definitions().unwrap()),
        host_services: Arc::new(HostServices::process),
        clock: Arc::new(std::time::Instant::now),
    };
    let github = SourceControlProviderRegistration {
        kind: kind.clone(),
        provider: Arc::new(SilentProvider {
            kind: kind.clone(),
            link: Some("github"),
        }),
        discovery: SourceControlProviderDiscoverySpec::Api(SourceControlApiDiscoverySpec {
            kind: kind.clone(),
            label: kind,
            install_hint: String::new(),
            probe_auth: Arc::new(|| std::future::pending().boxed()),
        }),
    };
    SourceControlProviderRegistry::with_providers(services, vec![github])
}

struct Fixture {
    service: TextGeneration,
    registry: Arc<Registry>,
    calls: Calls,
}

/// `settings` holds what a test sets; the port reads a missing field as its decoding default.
fn setup(providers: Vec<Value>, settings: Option<Value>) -> Fixture {
    let calls = Calls::default();
    let instances = providers
        .into_iter()
        .map(|provider| instance(provider, &calls, "Generated title"))
        .collect();
    let registry = Arc::new(Registry(Mutex::new(instances)));
    let get_settings: GetSettings = Arc::new(move || std::future::ready(settings.clone()).boxed());
    let secrets = server_secret_resolver::layer(Vec::new(), std::collections::HashMap::new);
    let service = TextGeneration {
        registry: registry.clone(),
        text_generation: Arc::new(|instance| {
            let service = instance
                .driver_members
                .downcast_ref::<Arc<ProviderTextGeneration>>();
            Arc::clone(service.unwrap())
        }),
        source_control: Arc::new(source_control()),
        get_settings: get_settings.clone(),
        installation_gate: Arc::new(provider_installation_gate::layer()),
        text_generators: Arc::new(text_generators::make(get_settings, None, secrets)),
        clock: Arc::new(|| 1_762_473_600_000),
    };
    Fixture {
        service,
        registry,
        calls,
    }
}

impl Fixture {
    async fn commit(&self, selection: &ModelSelection) -> Result<(), TextGenerationError> {
        let input = CommitMessagePromptInput {
            branch: None,
            staged_summary: String::new(),
            staged_patch: String::new(),
            include_branch: None,
            policy: None,
        };
        let generated = self
            .service
            .generate_commit_message("/repo", selection, None, input)
            .await?;
        assert_eq!(generated.subject, "s");
        Ok(())
    }

    async fn review_guide(&self, selection: &ModelSelection) -> Result<Value, TextGenerationError> {
        let input = ReviewGuideGeneration {
            cwd: "/tmp".to_owned(),
            project_cwd: "/tmp".to_owned(),
            model_selection: selection.clone(),
            project_id: "project-a".to_owned(),
            prompt: ReviewGuidePromptInput {
                number: 1,
                title: "Change".to_owned(),
                description: String::new(),
                base_branch: "main".to_owned(),
                base_commit: "abc".to_owned(),
                settled_review: String::new(),
                instructions: None,
                stack: None,
            },
        };
        self.service.generate_review_guide(input).await
    }

    async fn title(
        &self,
        selection: &ModelSelection,
        message: &str,
        linked_context: Option<&str>,
    ) -> Result<String, TextGenerationError> {
        let input = ThreadTitlePromptInput {
            linked_context: linked_context.map(str::to_owned),
            message: message.to_owned(),
            project_title: None,
            previous_title: None,
            fork_source: None,
            attachments: None,
            instructions: None,
        };
        let generated = self
            .service
            .generate_thread_title("/tmp", selection, Some("project-a"), input)
            .await?;
        Ok(generated.title)
    }

    /// The model selections the instances were asked with.
    fn selections(&self) -> Vec<Value> {
        let calls = self.calls.lock().unwrap();
        calls
            .iter()
            .map(|request| serde_json::to_value(&request.model_selection).unwrap())
            .collect()
    }
}

fn selection(value: Value) -> ModelSelection {
    serde_json::from_value(value).unwrap()
}

/// `base` with the fields of `overrides` in place of its own.
fn with(mut base: Value, overrides: &Value) -> Value {
    for (key, value) in overrides.as_object().unwrap() {
        base[key] = value.clone();
    }
    base
}

fn snapshot(instance_id: &str, driver: &str, models: &[&str], overrides: &Value) -> Value {
    let models: Vec<Value> = models
        .iter()
        .map(|slug| json!({ "slug": slug, "name": slug, "isCustom": false, "capabilities": null }))
        .collect();
    let base = json!({
        "instanceId": instance_id,
        "driver": driver,
        "enabled": true,
        "installed": true,
        "version": null,
        "status": "ready",
        "auth": { "status": "authenticated" },
        "checkedAt": "2026-11-07T00:00:00.000Z",
        "models": models,
        "slashCommands": [],
        "skills": [],
    });
    with(base, overrides)
}

fn codex() -> Value {
    snapshot("codex", "codex", &["gpt-6-luna"], &json!({}))
}

fn pi_local(models: &[&str]) -> Value {
    snapshot("pi_local", "pi", models, &json!({ "inference": "local" }))
}

fn marked_local() -> Value {
    json!({
        "providerInstances": {
            "pi_local": { "driver": "pi", "inference": "local", "enabled": true },
        },
    })
}

fn built_in() -> ModelSelection {
    default_text_generation_model_selection()
}

#[tokio::test]
async fn sends_the_untouched_default_to_a_ready_local_model() {
    let fixture = setup(
        vec![codex(), pi_local(&["default", "tensorfold/GLM-5.3-Flash"])],
        Some(marked_local()),
    );
    fixture.commit(&built_in()).await.unwrap();
    assert_eq!(
        fixture.selections(),
        [json!({ "instanceId": "pi_local", "model": "tensorfold/GLM-5.3-Flash" })]
    );
}

#[tokio::test]
async fn asks_a_substituted_local_model_for_low_reasoning_when_it_offers_it() {
    let mut local = pi_local(&["rtx/GLM-5.3-Flash"]);
    local["models"][0]["capabilities"] = json!({
        "optionDescriptors": [{
            "id": "thinking",
            "label": "Thinking",
            "type": "select",
            "options": [
                { "id": "off", "label": "off" },
                { "id": "low", "label": "low" },
                { "id": "high", "label": "high", "isDefault": true },
            ],
        }],
    });
    let fixture = setup(vec![codex(), local], Some(marked_local()));
    fixture.commit(&built_in()).await.unwrap();
    assert_eq!(
        fixture.selections(),
        [json!({
            "instanceId": "pi_local",
            "model": "rtx/GLM-5.3-Flash",
            "options": [{ "id": "thinking", "value": "low" }],
        })]
    );
}

#[tokio::test]
async fn keeps_a_model_the_user_picked_even_the_built_in_one() {
    let settings = with(
        marked_local(),
        &json!({ "textGenerationModelSelectionExplicit": true }),
    );
    let fixture = setup(
        vec![codex(), pi_local(&["tensorfold/GLM-5.3-Flash"])],
        Some(settings),
    );
    fixture.commit(&built_in()).await.unwrap();
    assert_eq!(
        fixture.selections(),
        [serde_json::to_value(built_in()).unwrap()]
    );
}

#[tokio::test]
async fn refuses_to_send_background_writing_to_the_cloud_when_no_local_model_is_ready() {
    let unavailable = with(
        pi_local(&["tensorfold/GLM-5.3-Flash"]),
        &json!({ "status": "error", "installed": false }),
    );
    let unavailable_local = setup(vec![codex(), unavailable], Some(marked_local()));
    // "Local models only" also holds before any instance is marked local.
    let nothing_local = setup(vec![codex()], Some(json!({})));
    for fixture in [unavailable_local, nothing_local] {
        let error = fixture.commit(&built_in()).await.unwrap_err();
        assert!(error.message().contains("No local model is ready"));
        assert_eq!(fixture.selections(), Vec::<Value>::new());
    }
}

#[tokio::test]
async fn sends_background_writing_to_the_cloud_only_when_the_user_chose_it() {
    let luna = json!({ "instanceId": "codex", "model": "gpt-6-luna" });
    let chosen = setup(
        vec![codex()],
        Some(json!({
            "textGenerationModelSelection": luna,
            "textGenerationModelSelectionExplicit": true,
        })),
    );
    chosen.commit(&selection(luna.clone())).await.unwrap();
    assert_eq!(chosen.selections(), [luna]);

    let any_provider = setup(
        vec![codex()],
        Some(json!({ "textGenerationFallback": "any" })),
    );
    any_provider.commit(&built_in()).await.unwrap();
    assert_eq!(any_provider.selections().len(), 1);
}

#[tokio::test]
async fn routes_review_guides_only_to_an_investigating_local_instance() {
    let mut settings = marked_local();
    settings["providerInstances"]["claude_local"] =
        json!({ "driver": "claudeAgent", "inference": "local", "enabled": true });
    let fixture = setup(
        vec![
            pi_local(&["tensorfold/GLM-5.3-Flash"]),
            snapshot(
                "claude_local",
                "claudeAgent",
                &["glm"],
                &json!({ "inference": "local" }),
            ),
        ],
        Some(settings),
    );
    let requested =
        selection(json!({ "instanceId": "pi_local", "model": "tensorfold/GLM-5.3-Flash" }));
    fixture.review_guide(&requested).await.unwrap();
    assert_eq!(
        fixture.selections(),
        [json!({ "instanceId": "claude_local", "model": "glm" })]
    );
}

fn chat_selection() -> Value {
    json!({
        "instanceId": "codex",
        "model": "chat-model",
        "options": [{ "id": "effort", "value": "high" }],
    })
}

fn thread_default() -> Value {
    json!({
        "instanceId": "claude_work",
        "model": "z-ai/glm-5.3-flash",
        "options": [{ "id": "thinking", "value": false }],
    })
}

/// The fixture of the `text generation preflight` cases in `CodexTextGeneration.test.ts`. Those
/// leave `enabled` out, which made the fallback usable until Claude instances became off by
/// default; `fallback` sets it.
fn preflight(primary_state: &str, fallback: &Value) -> Fixture {
    let primary = match primary_state {
        "pending" => {
            json!({ "installed": false, "status": "warning", "auth": { "status": "unknown" } })
        }
        state if state.starts_with("not installed") => {
            json!({ "installed": false, "status": "error", "auth": { "status": "unknown" } })
        }
        state if state.starts_with("signed out") => {
            json!({ "status": "error", "auth": { "status": "unauthenticated" } })
        }
        "cannot generate text" => json!({ "supportsTextGeneration": false }),
        "model cannot generate text" => json!({
            "models": [{
                "slug": "chat-model",
                "name": "chat-model",
                "isCustom": false,
                "supportsTextGeneration": false,
                "capabilities": null,
            }],
        }),
        state if state.starts_with("disabled") => {
            json!({ "enabled": false, "status": "disabled" })
        }
        "exhausted" => json!({
            "usageLimits": {
                "checkedAt": "1970-01-01T00:00:00Z",
                "windows": [
                    { "id": "session", "kind": "session", "label": "Session", "usedPercent": 100 },
                ],
            },
        }),
        _ => json!({}),
    };
    let secondary = if primary_state == "signed out, fallback failed" {
        json!({ "status": "error", "auth": { "status": "unknown" } })
    } else {
        json!({})
    };
    let mut settings = json!({
        // Cross-provider fallback is the "Any provider" policy; the default keeps writing local.
        "textGenerationFallback": "any",
        "providerInstances": {
            "claude_work": with(
                json!({
                    "driver": "claudeAgent",
                    "config": { "customModels": ["z-ai/glm-5.3-flash"] },
                }),
                fallback,
            ),
        },
        "defaultModelSelection": thread_default(),
    });
    if primary_state.ends_with("fallback disabled for project") {
        settings["projectSettingsOverrides"] = json!({
            "project-a": { "providerInstances": { "claude_work": { "enabled": false } } },
        });
    }
    setup(
        vec![
            snapshot("codex", "codex", &[], &primary),
            snapshot("claude_work", "claudeAgent", &[], &secondary),
        ],
        Some(settings),
    )
}

async fn preflight_runs_on(primary_state: &str, expected: Value) {
    let fixture = preflight(primary_state, &json!({ "enabled": true }));
    let title = fixture
        .title(&selection(chat_selection()), "hello", Some(""))
        .await;
    assert_eq!(title.as_deref(), Ok("Generated title"));
    assert_eq!(fixture.selections(), [expected]);
}

#[tokio::test]
async fn text_generation_preflight_ready() {
    preflight_runs_on("ready", chat_selection()).await;
}

#[tokio::test]
async fn text_generation_preflight_pending() {
    preflight_runs_on("pending", chat_selection()).await;
}

#[tokio::test]
async fn text_generation_preflight_exhausted() {
    preflight_runs_on("exhausted", thread_default()).await;
}

#[tokio::test]
async fn text_generation_preflight_not_installed() {
    preflight_runs_on("not installed", thread_default()).await;
}

#[tokio::test]
async fn text_generation_preflight_not_installed_fallback_disabled_for_project() {
    let state = "not installed, fallback disabled for project";
    preflight_runs_on(state, chat_selection()).await;
}

#[tokio::test]
async fn text_generation_preflight_signed_out() {
    preflight_runs_on("signed out", thread_default()).await;
}

#[tokio::test]
async fn text_generation_preflight_signed_out_fallback_failed() {
    preflight_runs_on("signed out, fallback failed", chat_selection()).await;
}

#[tokio::test]
async fn text_generation_preflight_cannot_generate_text() {
    preflight_runs_on("cannot generate text", thread_default()).await;
}

#[tokio::test]
async fn text_generation_preflight_model_cannot_generate_text() {
    preflight_runs_on("model cannot generate text", thread_default()).await;
}

#[tokio::test]
async fn text_generation_preflight_disabled() {
    preflight_runs_on("disabled", thread_default()).await;
}

#[tokio::test]
async fn text_generation_preflight_disabled_fallback_disabled_for_project() {
    let state = "disabled, fallback disabled for project";
    let fixture = preflight(state, &json!({ "enabled": true }));
    let failure = fixture
        .title(&selection(chat_selection()), "hello", Some(""))
        .await
        .unwrap_err();
    assert_eq!(
        failure.message(),
        "Text generation failed in generateThreadTitle: No text generation provider is available. Enable a provider that can generate text in Settings → Providers."
    );
    assert_eq!(fixture.selections(), Vec::<Value>::new());
}

// The TypeScript cases with their settings as written: Claude instances are off until enabled, so
// nothing stands in for the primary one.
#[tokio::test]
async fn a_fallback_instance_nobody_enabled_is_not_used() {
    let fixture = preflight("not installed", &json!({}));
    let requested = selection(chat_selection());
    fixture.title(&requested, "hello", Some("")).await.unwrap();
    assert_eq!(fixture.selections(), [chat_selection()]);

    let fixture = preflight("disabled", &json!({}));
    let failure = fixture.title(&requested, "hello", Some("")).await;
    assert!(failure.is_err());
    assert_eq!(fixture.selections(), Vec::<Value>::new());
}

fn text_generator(enabled: bool) -> Value {
    json!({
        "openrouter": {
            "kind": "openaiCompatible",
            "label": "Router",
            "baseUrl": "https://router.test/v1",
            "apiKey": "",
            "enabled": enabled,
        },
    })
}

#[tokio::test]
async fn a_review_guide_aimed_at_a_text_generator_falls_back_to_an_agent_that_can_read_the_checkout()
 {
    // `enabled` for the same reason as in `preflight`.
    let settings = json!({
        "textGenerators": text_generator(true),
        "providerInstances": { "claudeAgent": { "driver": "claudeAgent", "enabled": true } },
    });
    let requested = selection(json!({ "instanceId": "openrouter", "model": "some/model" }));
    let claude = snapshot("claudeAgent", "claudeAgent", &[], &json!({}));
    let fixture = setup(vec![claude], Some(settings.clone()));
    fixture.review_guide(&requested).await.unwrap();
    let selections = fixture.selections();
    assert_eq!(selections.len(), 1);
    assert_eq!(selections[0]["instanceId"], "claudeAgent");

    // With no agent ready, it says what is missing instead of looking up a provider by that id.
    let failure = setup(Vec::new(), Some(settings))
        .review_guide(&requested)
        .await
        .unwrap_err();
    assert!(
        failure
            .detail
            .starts_with("Review guides need a coding agent that can read the checkout")
    );
}

/// An update of `codex` that holds the gate until the sender fires.
async fn hold_update(fixture: &Fixture) -> (oneshot::Sender<()>, tokio::task::JoinHandle<()>) {
    let (started, is_started) = oneshot::channel();
    let (release, released) = oneshot::channel::<()>();
    let gate = Arc::clone(&fixture.service.installation_gate);
    let update = tokio::spawn(async move {
        let install = async {
            started.send(()).unwrap();
            released.await.unwrap();
            Ok::<_, ()>(())
        };
        gate.update(&["codex", "openrouter"], install)
            .await
            .unwrap();
    });
    is_started.await.unwrap();
    (release, update)
}

fn explicit() -> Value {
    json!({ "textGenerationModelSelectionExplicit": true })
}

#[tokio::test]
async fn a_title_waits_for_an_installation_update_and_runs_on_the_instance_it_leaves() {
    let fixture = setup(vec![codex()], Some(explicit()));
    let (release, update) = hold_update(&fixture).await;
    let requested = built_in();
    let mut title = Box::pin(fixture.title(&requested, "hello", Some("")));
    assert!(futures::poll!(&mut title).is_pending());
    assert_eq!(fixture.selections(), Vec::<Value>::new());

    let updated = instance(codex(), &fixture.calls, "Titled by the new version");
    *fixture.registry.0.lock().unwrap() = vec![updated];
    release.send(()).unwrap();

    assert_eq!(title.await.as_deref(), Ok("Titled by the new version"));
    update.await.unwrap();
}

#[tokio::test]
async fn a_title_whose_instance_is_removed_while_it_waits_names_the_missing_instance() {
    let fixture = setup(vec![codex()], Some(explicit()));
    let (release, update) = hold_update(&fixture).await;
    let requested = built_in();
    let mut title = Box::pin(fixture.title(&requested, "hello", Some("")));
    assert!(futures::poll!(&mut title).is_pending());

    fixture.registry.0.lock().unwrap().clear();
    release.send(()).unwrap();

    let failure = title.await.unwrap_err();
    assert_eq!(failure.operation, "generateThreadTitle");
    assert_eq!(
        failure.detail,
        "No provider instance registered for id 'codex'."
    );
    assert_eq!(fixture.selections(), Vec::<Value>::new());
    update.await.unwrap();
}

#[tokio::test]
async fn a_text_generator_runs_without_the_gate_or_the_local_only_policy() {
    let settings = json!({ "textGenerators": text_generator(false) });
    let fixture = setup(vec![codex()], Some(settings));
    let (release, update) = hold_update(&fixture).await;
    let requested = selection(json!({ "instanceId": "openrouter", "model": "some/model" }));

    // The type also keeps the work able to move between threads.
    let commit: BoxFuture<'_, _> = Box::pin(fixture.commit(&requested));
    let failure = commit.await.unwrap_err();

    assert_eq!(
        failure.detail,
        "Router is off. Turn it on in Settings → Providers."
    );
    release.send(()).unwrap();
    update.await.unwrap();
}

#[tokio::test]
async fn settings_that_cannot_be_read_stop_the_request() {
    let fixture = setup(vec![codex()], None);
    let failure = fixture.commit(&built_in()).await.unwrap_err();
    assert_eq!(failure.operation, "generateCommitMessage");
    assert_eq!(failure.detail, "Could not read text generation settings.");
    assert_eq!(fixture.selections(), Vec::<Value>::new());
}

#[tokio::test]
async fn looks_up_linked_changes_only_when_the_caller_gave_no_context() {
    let fixture = setup(vec![codex()], Some(explicit()));
    let message = "Look at https://github.com/SOLLBAI/Ortres/pull/1";
    for context in [None, Some("")] {
        fixture.title(&built_in(), message, context).await.unwrap();
    }
    let calls = fixture.calls.lock().unwrap();
    let looked_up: Vec<bool> = calls
        .iter()
        .map(|request| request.prompt.contains("github subject"))
        .collect();
    assert_eq!(looked_up, [true, false]);
}
