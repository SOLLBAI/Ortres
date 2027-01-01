use std::sync::Mutex;

use pretty_assertions::assert_eq;

use super::*;
use crate::auth::pairing_grant_store::AuthMcpClientAccess;
use crate::mcp::mcp_invocation_context::McpClientCaller;
use crate::mcp::orchestrator_mcp_service::tests::{PROJECT, World, codex_provider, scope};
use crate::scheduled_tasks::scheduled_task_service::{RunStatus, WebhookEndpoint};

/// A scheduler that keeps its tasks in memory, as the real one stores them.
#[derive(Default)]
struct Kept {
    tasks: Mutex<Vec<ScheduledTask>>,
    webhook_url: Option<String>,
    failing: bool,
}

impl Kept {
    fn holding(task: ScheduledTask) -> Self {
        Self {
            tasks: Mutex::new(vec![task]),
            ..Self::default()
        }
    }

    fn only(&self) -> ScheduledTask {
        let tasks = self.tasks.lock().unwrap();
        assert_eq!(tasks.len(), 1);
        tasks[0].clone()
    }

    fn save(&self, input: ScheduledTaskUpsertInput) -> ScheduledTask {
        let id = input
            .id
            .or_else(|| {
                input
                    .command_id
                    .as_deref()
                    .map(scheduled_task_id_for_command)
            })
            .unwrap_or_else(|| "scheduled-task:new".to_owned());
        let (schedule, webhook) = match input.schedule {
            UpsertSchedule::Timed(schedule) => (schedule, None),
            UpsertSchedule::Webhook {
                signature,
                max_delivery_age_minutes,
                dedupe,
                filters,
            } => (
                ScheduledTaskSchedule::Webhook {
                    signature: signature.map(|signature| signature.signature),
                    max_delivery_age_minutes: Some(max_delivery_age_minutes),
                    dedupe,
                    filters,
                },
                Some(WebhookEndpoint {
                    path: "/hooks/token".to_owned(),
                    url: self.webhook_url.clone(),
                    has_secret: false,
                }),
            ),
        };
        let task = ScheduledTask {
            id,
            title: input.title,
            prompt: input.prompt,
            enabled: input.enabled,
            schedule,
            project_id: input.project_id,
            thread_id: input.thread_id,
            thread_mode: input.thread_mode,
            workspace_strategy: input.workspace_strategy,
            model_selection: input.model_selection,
            runtime_mode: input.runtime_mode,
            interaction_mode: input.interaction_mode,
            created_by: input.created_by.unwrap(),
            creation_source: input.creation_source.unwrap(),
            created_at: "2026-01-01T00:00:00.000Z".to_owned(),
            updated_at: "2026-01-01T00:00:00.000Z".to_owned(),
            next_run_at: None,
            last_run_at: None,
            last_run_status: RunStatus::Never,
            last_run_error: None,
            run_count: 0,
            webhook,
            blocked_by_policy: None,
        };
        let mut tasks = self.tasks.lock().unwrap();
        tasks.retain(|kept| kept.id != task.id);
        tasks.push(task.clone());
        task
    }
}

impl Schedules for Kept {
    fn list(&self) -> Reply<'_, Vec<ScheduledTask>> {
        async { Ok(self.tasks.lock().unwrap().clone()) }.boxed()
    }

    fn upsert(&self, input: ScheduledTaskUpsertInput) -> Reply<'_, ScheduledTask> {
        async move {
            if self.failing {
                return Err("Schedule task not found.".to_owned());
            }
            Ok(self.save(input))
        }
        .boxed()
    }

    fn base_ref<'a>(&'a self, _cwd: &'a str) -> BoxFuture<'a, String> {
        async { "origin/main".to_owned() }.boxed()
    }
}

async fn world(runtime_mode: &str) -> World {
    let world = World::new().await;
    world.thread("parent", "Parent", runtime_mode).await;
    world.start_run("parent", "go").await;
    world
}

async fn world_with_providers(providers: Vec<Value>) -> World {
    let world = World::with_providers(providers).await;
    world.thread("parent", "Parent", "auto").await;
    world.start_run("parent", "go").await;
    world
}

fn outside(access: AuthMcpClientAccess) -> McpInvocationScope {
    McpInvocationScope {
        client: Some(McpClientCaller {
            session_id: "client".to_owned(),
            label: "Client".to_owned(),
            access,
            linked: false,
            link_expires_at: None,
            narrowed_to: None,
            sender_thread: None,
            hosted_app_url: None,
        }),
        ..scope(None)
    }
}

fn input(value: Value) -> SaveInput {
    SaveInput::decode(value.as_object().unwrap()).unwrap()
}

fn hourly(extra: Value) -> SaveInput {
    let mut arguments = json!({
        "prompt": "Review the open pull requests\nand report",
        "schedule": { "type": "interval", "everyMs": 3_600_000 },
    });
    for (key, value) in extra.as_object().unwrap() {
        arguments[key] = value.clone();
    }
    input(arguments)
}

fn failed(result: Result<Value>) -> (&'static str, String) {
    match result {
        Err(OrchestratorMcpError::Failure(failure)) => (failure.code, failure.message),
        other => panic!("expected a failure, got {other:?}"),
    }
}

#[test]
fn a_schedule_may_be_sent_as_json_text_and_a_bad_one_is_left_to_node() {
    let decode = |schedule: Value| {
        let arguments = json!({ "schedule": schedule });
        SaveInput::decode(arguments.as_object().unwrap()).map(|input| input.schedule)
    };
    let object = json!({ "type": "interval", "everyMs": 60_000 });
    let expected = UpsertSchedule::Timed(ScheduledTaskSchedule::Interval { every_ms: 60_000 });
    assert_eq!(
        decode(json!(object.to_string())),
        Some(Some(expected.clone()))
    );
    assert_eq!(decode(object), Some(Some(expected)));
    assert_eq!(decode(json!("every hour")), None);
    assert_eq!(decode(json!({ "type": "interval", "everyMs": 1000 })), None);
    assert_eq!(decode(Value::Null), None);
}

#[test]
fn a_title_is_the_prompts_first_line_and_never_splits_a_character() {
    assert_eq!(derived_title("Review it \nand report"), "Review it");
    assert_eq!(derived_title(&"x".repeat(100)), "x".repeat(80));
    let cut = format!("{}👋", "x".repeat(79));
    assert_eq!(derived_title(&cut), "x".repeat(79));
}

#[test]
fn a_base_ref_is_the_remotes_default_then_a_conventional_branch() {
    let names = |remote, default| {
        base_ref_candidates(remote, default)
            .into_iter()
            .map(|(_, name)| name)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        names(Some("upstream"), Some("trunk")),
        [
            "upstream/trunk",
            "upstream/main",
            "upstream/master",
            "main",
            "master"
        ]
    );
    assert_eq!(names(None, None), ["main", "master"]);
    assert_eq!(
        base_ref_candidates(Some("origin"), None)[0].0,
        "refs/remotes/origin/main"
    );
}

#[tokio::test]
async fn an_agents_task_is_bound_to_its_thread_unless_it_says_otherwise() {
    let world = world("auto").await;
    let caller = scope(Some("parent"));
    let kept = Kept::default();
    let saved = create(&world.service, &kept, &caller, hourly(json!({})))
        .await
        .unwrap();
    assert_eq!(saved["title"], "Review the open pull requests");
    assert_eq!(saved["boundThreadId"], "parent");
    assert_eq!(saved["freshSession"], false);
    let task = kept.only();
    assert_eq!(task.thread_mode, Some(ThreadMode::Continue));
    assert_eq!(task.runtime_mode.as_str(), "auto");
    assert_eq!(task.created_by, "agent");
    assert_eq!(
        task.workspace_strategy,
        ThreadLaunchWorkspaceStrategy::Root { branch: None }
    );

    let kept = Kept::default();
    let unbound = hourly(json!({ "bindToCurrentThread": false }));
    let saved = create(&world.service, &kept, &caller, unbound)
        .await
        .unwrap();
    assert_eq!(saved["boundThreadId"], Value::Null);
    let task = kept.only();
    assert_eq!(task.thread_mode, Some(ThreadMode::NewThread));
    assert_eq!(
        task.workspace_strategy,
        ThreadLaunchWorkspaceStrategy::Worktree {
            base_ref: "origin/main".to_owned(),
            branch: None,
            start_from_origin: Some(true),
            repositories: None,
        }
    );
}

#[tokio::test]
async fn a_target_sets_the_provider_model_and_options_for_runs() {
    let world = world("auto").await;
    let caller = scope(Some("parent"));
    let kept = Kept::default();
    let saved = create(
        &world.service,
        &kept,
        &caller,
        hourly(json!({
            "target": {
                "providerInstanceId": "codex",
                "model": "gpt-5.4",
                "options": { "reasoningEffort": "low" },
            },
        })),
    )
    .await
    .unwrap();
    assert_eq!(saved["scheduledTaskId"], "scheduled-task:new");
    let task = kept.only();
    assert_eq!(
        task.model_selection,
        json!({
            "instanceId": "codex",
            "model": "gpt-5.4",
            "options": [{ "id": "reasoningEffort", "value": "low" }],
        })
    );

    update(
        &world.service,
        &kept,
        &caller,
        &task.id,
        input(json!({ "target": { "options": { "reasoningEffort": "high" } } })),
    )
    .await
    .unwrap();
    assert_eq!(
        kept.only().model_selection,
        json!({
            "instanceId": "codex",
            "model": "gpt-5.4",
            "options": [{ "id": "reasoningEffort", "value": "high" }],
        })
    );
}

#[tokio::test]
async fn an_unadvertised_model_is_refused_with_the_providers_models() {
    let world = world("auto").await;
    let kept = Kept::default();
    let refused = create(
        &world.service,
        &kept,
        &scope(Some("parent")),
        hourly(json!({
            "target": { "providerInstanceId": "codex", "model": "missing" },
        })),
    )
    .await;
    let (code, message) = failed(refused);
    assert_eq!(code, "model_unavailable");
    assert!(message.contains("Model missing is not advertised by provider codex."));
    assert!(message.contains("Advertised models:"));
    assert!(message.contains("gpt-5.4"));
    assert!(kept.tasks.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_provider_that_lists_no_models_accepts_any_slug() {
    let mut provider = codex_provider();
    provider["models"] = json!([]);
    let world = world_with_providers(vec![provider]).await;
    let kept = Kept::default();
    create(
        &world.service,
        &kept,
        &scope(Some("parent")),
        hourly(json!({
            "target": { "providerInstanceId": "codex", "model": "custom-model" },
        })),
    )
    .await
    .unwrap();
    assert_eq!(
        kept.only().model_selection,
        json!({ "instanceId": "codex", "model": "custom-model" })
    );
}

#[tokio::test]
async fn a_client_from_outside_names_a_project_and_cannot_bind() {
    let world = World::new().await;
    let client = outside(AuthMcpClientAccess::AutoAcceptEdits);
    let kept = Kept::default();
    let run = async |extra: Value| create(&world.service, &kept, &client, hourly(extra)).await;
    assert_eq!(failed(run(json!({})).await).0, "target_required");
    let bound = json!({ "projectId": PROJECT, "bindToCurrentThread": true });
    assert_eq!(
        failed(run(bound).await),
        (
            "invalid_request",
            "bindToCurrentThread needs an agent running inside an Ortres thread.".to_owned()
        )
    );
    assert!(kept.tasks.lock().unwrap().is_empty());

    run(json!({ "projectId": PROJECT })).await.unwrap();
    let task = kept.only();
    assert_eq!(task.thread_id, None);
    assert_eq!(task.runtime_mode.as_str(), "auto-accept-edits");
}

#[tokio::test]
async fn a_new_task_needs_a_prompt_and_a_schedule() {
    let world = world("auto").await;
    let caller = scope(Some("parent"));
    let kept = Kept::default();
    let only_prompt = input(json!({ "prompt": "Review" }));
    let refused = create(&world.service, &kept, &caller, only_prompt).await;
    assert_eq!(
        failed(refused),
        (
            "invalid_request",
            "A new scheduled task needs `prompt` and `schedule`.".to_owned()
        )
    );
}

#[tokio::test]
async fn a_repeated_request_edits_its_task_only_within_the_callers_modes() {
    let world = world("auto").await;
    let caller = scope(Some("parent"));
    let kept = Kept::default();
    let keyed = || hourly(json!({ "clientRequestId": "once", "bindToCurrentThread": false }));
    let first = create(&world.service, &kept, &caller, keyed())
        .await
        .unwrap();
    let again = create(&world.service, &kept, &caller, keyed())
        .await
        .unwrap();
    assert_eq!(first["scheduledTaskId"], again["scheduledTaskId"]);

    let raised = ScheduledTask {
        runtime_mode: parse_runtime_mode("full-access").unwrap(),
        ..kept.only()
    };
    let kept = Kept::holding(raised.clone());
    let refused = create(&world.service, &kept, &caller, keyed()).await;
    assert_eq!(failed(refused).0, "runtime_mode_escalation_denied");
    assert_eq!(kept.only(), raised);
}

#[tokio::test]
async fn a_webhooks_url_is_told_only_to_a_caller_that_may_start_its_runs() {
    let world = World::new().await;
    world.thread("parent", "Parent", "auto").await;
    let kept = Kept {
        webhook_url: Some("https://t3.example/hooks/token".to_owned()),
        ..Kept::default()
    };
    let caller = scope(Some("parent"));
    let hook = || {
        input(json!({
            "prompt": "Triage it",
            "schedule": { "type": "webhook", "signature": null },
        }))
    };
    let idle = create(&world.service, &kept, &caller, hook())
        .await
        .unwrap();
    assert_eq!(idle.get("webhookUrl"), None);
    assert_eq!(idle["webhookSignature"], "none");

    world.start_run("parent", "go").await;
    let live = create(&world.service, &kept, &caller, hook())
        .await
        .unwrap();
    assert_eq!(live["webhookUrl"], "https://t3.example/hooks/token");
    let keys: Vec<_> = live.as_object().unwrap().keys().rev().take(2).collect();
    assert_eq!(keys, ["webhookSignature", "webhookUrl"]);

    let id = kept.only().id;
    let paused = input(json!({ "enabled": false }));
    let updated = update(&world.service, &kept, &caller, &id, paused)
        .await
        .unwrap();
    assert_eq!(updated["enabled"], false);
    assert_eq!(updated.get("webhookUrl"), None);
}

#[tokio::test]
async fn an_update_keeps_what_it_does_not_name_and_resets_the_workspace_when_the_binding_flips() {
    let world = world("auto").await;
    let caller = scope(Some("parent"));
    let kept = Kept::default();
    create(&world.service, &kept, &caller, hourly(json!({})))
        .await
        .unwrap();
    // Saved before intervals had a minimum.
    let old = ScheduledTask {
        schedule: ScheduledTaskSchedule::Interval { every_ms: 1000 },
        ..kept.only()
    };
    let kept = Kept::holding(old.clone());
    let edit =
        async |value: Value| update(&world.service, &kept, &caller, &old.id, input(value)).await;

    edit(json!({ "title": "Renamed" })).await.unwrap();
    let renamed = ScheduledTask {
        title: "Renamed".to_owned(),
        ..old.clone()
    };
    assert_eq!(kept.only(), renamed);

    let both = json!({ "bindToCurrentThread": false, "freshSession": true });
    let (code, message) = failed(edit(both).await);
    assert_eq!(code, "invalid_request");
    assert!(message.starts_with("To move this task to a new thread with fresh sessions, first"));
    assert_eq!(kept.only(), renamed);

    edit(json!({ "freshSession": true })).await.unwrap();
    assert_eq!(kept.only().thread_mode, Some(ThreadMode::FreshSession));
    assert_eq!(kept.only().thread_id.as_deref(), Some("parent"));

    edit(json!({ "bindToCurrentThread": false })).await.unwrap();
    let unbound = kept.only();
    assert_eq!(unbound.thread_mode, Some(ThreadMode::NewThread));
    assert_eq!(unbound.thread_id, None);
    assert!(matches!(
        unbound.workspace_strategy,
        ThreadLaunchWorkspaceStrategy::Worktree { .. }
    ));

    edit(json!({ "bindToCurrentThread": true })).await.unwrap();
    let bound = kept.only();
    assert_eq!(bound.thread_mode, Some(ThreadMode::Continue));
    assert_eq!(
        bound.workspace_strategy,
        ThreadLaunchWorkspaceStrategy::Root { branch: None }
    );
}

#[tokio::test]
async fn an_update_is_refused_for_an_unknown_task_and_when_the_task_was_deleted_meanwhile() {
    let world = world("auto").await;
    let caller = scope(Some("parent"));
    let kept = Kept::default();
    let pause = || input(json!({ "enabled": false }));
    let unknown = update(&world.service, &kept, &caller, "nobody", pause()).await;
    assert_eq!(
        failed(unknown),
        (
            "task_not_found",
            "Scheduled task nobody was not found.".to_owned()
        )
    );

    create(&world.service, &kept, &caller, hourly(json!({})))
        .await
        .unwrap();
    let task = kept.only();
    let deleted = Kept {
        failing: true,
        ..Kept::holding(task.clone())
    };
    let refused = update(&world.service, &deleted, &caller, &task.id, pause()).await;
    assert_eq!(
        failed(refused),
        (
            "orchestration_error",
            "Could not update scheduled task: Schedule task not found.".to_owned()
        )
    );
}
