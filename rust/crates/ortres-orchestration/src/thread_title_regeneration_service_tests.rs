use std::sync::Mutex;

use futures::FutureExt;
use ortres_shared::composer_context_references::ATTACHMENT_ONLY_BOOTSTRAP_PROMPT;
use ortres_store::thread_records::records::ThreadRecords;
use pretty_assertions::assert_eq;

use super::*;
use crate::effect_outbox::OrchestrationEffectRequestV2;
use crate::orchestrator::OrchestratorV2DispatchResult;
use crate::orchestrator::world::{PROJECT, World, WorldOptions, create, message, on};
use crate::placeholder_thread_title::placeholder_thread_title;

struct Threads(Arc<World>);

impl ThreadRecordReads for Threads {
    fn get_thread_records<'a>(
        &'a self,
        thread_id: &'a str,
        fields: &'a [ProjectionRecordField],
        filter: ProjectionRecordFilter,
    ) -> BoxFuture<'a, Result<ThreadRecords, OrchestratorError>> {
        let orchestrator = &self.0.orchestrator;
        Box::pin(orchestrator.get_thread_records(thread_id, fields, filter))
    }
}

impl ThreadDispatch for Threads {
    fn dispatch<'a>(
        &'a self,
        command: &'a Value,
    ) -> BoxFuture<'a, Result<OrchestratorV2DispatchResult, ThreadManagementFailure>> {
        Box::pin(async move { Ok(self.0.dispatch(command).await?) })
    }
}

struct Projects;

impl TitleProjects for Projects {
    fn get<'a>(
        &'a self,
        project_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<ProjectRow>, ProjectStoreV2Error>> {
        let row = (project_id == PROJECT).then(|| ProjectRow {
            project_id: PROJECT.to_owned(),
            title: "Project".to_owned(),
            has_custom_title: false,
            workspace_root: "/repo".to_owned(),
            default_model_selection: None,
            default_thread_env_mode: None,
            auto_pull: false,
            favicon_path: None,
            project_icon: None,
            scripts: json!([]),
            tracked_folders: json!([]),
            pinned_at: None,
            archived_at: None,
            created_at: "2026-06-20T00:00:00.000Z".to_owned(),
            updated_at: "2026-06-20T00:00:00.000Z".to_owned(),
            deleted_at: None,
        });
        Box::pin(async move { Ok(row) })
    }
}

struct Call {
    cwd: String,
    input: ThreadTitlePromptInput,
}

/// Answers `titles` in turn, the last one again and again. `Err` is the detail of a failure.
struct Generation {
    titles: Mutex<Vec<Result<&'static str, String>>>,
    calls: Mutex<Vec<Call>>,
    /// Sent to the thread while the title is being written.
    meanwhile: Mutex<Option<Value>>,
    world: Arc<World>,
}

impl TitleGeneration for Generation {
    fn generate_thread_title<'a>(
        &'a self,
        cwd: &'a str,
        _model_selection: &'a ModelSelection,
        _project_id: &'a str,
        input: ThreadTitlePromptInput,
    ) -> BoxFuture<'a, Result<ThreadTitleGenerationResult, TextGenerationError>> {
        Box::pin(async move {
            self.calls.lock().unwrap().push(Call {
                cwd: cwd.to_owned(),
                input,
            });
            let command = self.meanwhile.lock().unwrap().take();
            if let Some(command) = command {
                self.world.dispatch(&command).await.unwrap();
            }
            let title = {
                let mut titles = self.titles.lock().unwrap();
                if titles.len() > 1 {
                    titles.remove(0)
                } else {
                    titles[0].clone()
                }
            };
            title
                .map(|title| ThreadTitleGenerationResult {
                    title: title.to_owned(),
                    needs_refinement: None,
                })
                .map_err(|detail| TextGenerationError {
                    operation: "generateThreadTitle".to_owned(),
                    detail,
                    cause: None,
                })
        })
    }
}

struct Harness {
    world: Arc<World>,
    generation: Arc<Generation>,
    service: ThreadTitleRegenerationService,
}

async fn harness(titles: Vec<Result<&'static str, String>>) -> Harness {
    let selection = json!({"instanceId": "codex", "model": "gpt-5.4"});
    let options = WorldOptions {
        settings: json!({
            "textGenerationModelSelection": selection,
            "threadTitleInstructions": "",
        }),
        ..WorldOptions::default()
    };
    let world = Arc::new(World::with(options).await);
    let generation = Arc::new(Generation {
        titles: Mutex::new(titles),
        calls: Mutex::default(),
        meanwhile: Mutex::default(),
        world: Arc::clone(&world),
    });
    let threads = Arc::new(Threads(Arc::clone(&world)));
    let service = layer(ThreadTitleRegenerationServices {
        thread_records: threads.clone(),
        thread_dispatch: threads,
        projects: Arc::new(Projects),
        server_settings: world.settings.clone(),
        text_generation: generation.clone(),
        clock: world.clock.clone(),
    });
    Harness {
        world,
        generation,
        service,
    }
}

impl Harness {
    async fn dispatch(&self, command: Value) {
        self.world.dispatch(&command).await.unwrap();
    }

    async fn create(&self, thread_id: &str, fields: Value) {
        let mut command = create(thread_id, json!({"title": "Seed title"}));
        for (key, value) in fields.as_object().unwrap() {
            command[key] = value.clone();
        }
        self.dispatch(command).await;
    }

    /// Without a run, as a deferred message has none.
    async fn send(&self, thread_id: &str, id: &str, text: &str) {
        let fields = json!({"text": text, "dispatchMode": {"type": "defer_start"}});
        self.dispatch(message(thread_id, id, fields)).await;
    }

    async fn send_first(&self, thread_id: &str, id: &str, seed: &str) {
        let fields = json!({
            "text": seed,
            "titleSeed": seed,
            "dispatchMode": {"type": "defer_start"},
        });
        self.dispatch(message(thread_id, id, fields)).await;
    }

    async fn arm(&self, thread_id: &str, request_id: &str) {
        let fields = json!({"commandId": request_id, "regenerateTitle": true});
        self.dispatch(on(thread_id, "thread.metadata.update", fields))
            .await;
    }

    async fn rename(&self, thread_id: &str, title: &str) {
        let command_id = format!("rename:{thread_id}:{title}");
        let fields = json!({"commandId": command_id, "title": title});
        self.dispatch(on(thread_id, "thread.metadata.update", fields))
            .await;
    }

    async fn regenerate(&self, thread_id: &str, request_id: &str) {
        self.service
            .execute(thread_id, request_id, &TitleRegenerationKind::Regenerate)
            .await
            .unwrap();
    }

    async fn arm_and_regenerate(&self, thread_id: &str) {
        let request_id = format!("request:{thread_id}");
        self.arm(thread_id, &request_id).await;
        self.regenerate(thread_id, &request_id).await;
    }

    async fn change_thread(&self, thread_id: &str, key: &str, value: Value) {
        let mut thread = self.world.thread(thread_id).await;
        thread[key] = value;
        let event = json!({
            "type": "thread.metadata-updated",
            "threadId": thread_id,
            "payload": thread,
        });
        self.world.write(vec![event]).await;
    }

    async fn asks_for_a_title(&self, command_id: &str) -> bool {
        let effects = self.world.effects(command_id).await;
        effects.iter().any(|effect| {
            matches!(
                effect.request,
                OrchestrationEffectRequestV2::ThreadTitleGenerate { .. }
            )
        })
    }

    fn calls(&self) -> usize {
        self.generation.calls.lock().unwrap().len()
    }

    fn call<T>(&self, index: usize, read: impl FnOnce(&Call) -> T) -> T {
        read(&self.generation.calls.lock().unwrap()[index])
    }

    fn history(&self) -> String {
        self.call(0, |call| {
            call.input.fork_source.as_ref().unwrap().history.clone()
        })
    }

    async fn last(&self, thread_id: &str) -> Value {
        let mut last = self.world.thread(thread_id).await["lastTitleRegeneration"].take();
        last.as_object_mut().unwrap().remove("completedAt");
        last
    }

    /// Records a settled source run with one exchange, as a provider turn would.
    async fn record_run(
        &self,
        thread_id: &str,
        run_id: &str,
        ordinal: i64,
        exchange: [&str; 2],
        status: &str,
    ) {
        let now = self.world.iso();
        let event = |event_type: &str, payload: Value| {
            json!({
                "type": event_type,
                "threadId": thread_id,
                "runId": run_id,
                "payload": payload,
            })
        };
        let said = |role: &str, text: &str| {
            event(
                "message.updated",
                json!({
                    "id": format!("{run_id}:{role}"),
                    "threadId": thread_id,
                    "runId": run_id,
                    "nodeId": null,
                    "role": role,
                    "text": text,
                    "attachments": [],
                    "streaming": false,
                    "createdBy": "user",
                    "creationSource": "web",
                    "createdAt": now,
                    "updatedAt": now,
                }),
            )
        };
        let provider_thread_id = format!("{thread_id}:provider");
        let run = json!({
            "id": run_id,
            "threadId": thread_id,
            "ordinal": ordinal,
            "providerInstanceId": "codex",
            "modelSelection": {"instanceId": "codex", "model": "gpt-5.4"},
            "providerThreadId": provider_thread_id,
            "userMessageId": format!("{run_id}:user"),
            "rootNodeId": null,
            "activeAttemptId": null,
            "status": status,
            "requestedAt": now,
            "startedAt": now,
            "completedAt": now,
            "checkpointId": null,
            "contextHandoffId": null,
        });
        let provider_thread = json!({
            "id": provider_thread_id,
            "driver": "codex",
            "providerInstanceId": "codex",
            "providerSessionId": null,
            "appThreadId": thread_id,
            "ownerNodeId": null,
            "nativeThreadRef": {"driver": "codex", "nativeId": "native", "strength": "strong"},
            "nativeConversationHeadRef": null,
            "status": "idle",
            "firstRunOrdinal": 1,
            "lastRunOrdinal": ordinal,
            "handoffIds": [],
            "forkedFrom": null,
            "createdAt": now,
            "updatedAt": now,
        });
        self.world
            .write(vec![
                event("run.created", run),
                event("provider-thread.updated", provider_thread),
                said("user", exchange[0]),
                said("assistant", exchange[1]),
            ])
            .await;
    }

    async fn fork(&self, source: &str, target: &str, run_id: &str, side_chat: bool) {
        self.dispatch(json!({
            "type": "thread.fork",
            "commandId": format!("fork:{target}"),
            "sourceThreadId": source,
            "targetThreadId": target,
            "sourcePoint": {"type": "run", "runId": run_id},
            "sideChat": side_chat,
            "createdBy": "user",
            "creationSource": "web",
        }))
        .await;
    }

    /// Forks the thread `source` into `fork` at its middle run, between a rolled-back run and later
    /// work.
    async fn fork_seeded_source(&self, side_chat: bool, first_run: &str) {
        self.create("source", json!({})).await;
        let rolled_back = ["Rolled back attempt", "Discarded."];
        self.record_run("source", "run:0", 1, rolled_back, first_run)
            .await;
        let forked = [
            "Move session storage from Redis to Postgres",
            "Sessions now persist in the Postgres sessions table.",
        ];
        self.record_run("source", "run:1", 2, forked, "completed")
            .await;
        let later = ["Later work the fork never saw", "Done."];
        self.record_run("source", "run:2", 3, later, "completed")
            .await;
        self.fork("source", "fork", "run:1", side_chat).await;
    }
}

fn no_messages(request_id: &str) -> Value {
    json!({
        "requestId": request_id,
        "status": "failed",
        "message": "This thread has no messages to title yet.",
    })
}

#[test]
fn pins_the_first_user_message_ahead_of_the_retained_tail_once_content_stops_fitting() {
    let messages = [
        json!({"role": "user", "text": format!("Ancient context that anchors the topic {}", "x".repeat(600))}),
        json!({"role": "assistant", "text": "y".repeat(6_000)}),
        json!({"role": "user", "text": "z".repeat(1_500)}),
    ];
    let context = title_context(&messages.iter().collect::<Vec<_>>()).message;
    assert!(context.contains("USER:\nAncient context that anchors the topic"));
    assert!(context.contains("[Earlier content truncated]\n\n"));
    assert!(context.contains(&"y".repeat(100)));
}

#[tokio::test]
async fn keeps_a_title_set_before_the_first_message_unless_it_is_a_placeholder() {
    let seed = "work on this and pr to dev";
    let harness = harness(vec![Ok("Generated title")]).await;
    let preset = "[API] #4821 - retry webhook deliveries after a timeout";
    let placeholder = placeholder_thread_title("Parent", 0);
    // An MCP launch names the thread, or leaves a placeholder, and sends no message.
    for (key, title, renamed, compact_first, expected, generates) in [
        ("preset", preset, false, false, preset, false),
        ("placeholder", &placeholder, false, false, seed, true),
        (
            "named",
            "Release thread 2",
            true,
            false,
            "Release thread 2",
            false,
        ),
        (
            "compacted",
            "Release notes",
            true,
            true,
            "Release notes",
            false,
        ),
        ("draft", "/compact", false, true, seed, true),
    ] {
        let mut fields = json!({"title": title, "createdBy": "agent", "creationSource": "mcp"});
        if renamed {
            fields["titleRenamed"] = json!(true);
        }
        harness.create(key, fields).await;
        if compact_first {
            let id = format!("{key}:compact");
            harness.send_first(key, &id, "/compact").await;
        }
        harness.send_first(key, key, seed).await;
        assert_eq!(harness.world.thread(key).await["title"], expected, "{key}");
        let asked = harness.asks_for_a_title(&format!("send:{key}")).await;
        assert_eq!(asked, generates, "{key}");
    }
}

#[tokio::test]
async fn keeps_a_forks_own_rename_when_its_first_message_arrives() {
    let seed = "Try SQLite instead";
    let harness = harness(vec![Ok("Generated title")]).await;
    harness.fork_seeded_source(false, "rolled_back").await;
    harness.rename("fork", "Storage migration notes").await;
    harness.rename("source", "Renamed source").await;
    harness.fork("source", "later", "run:1", false).await;
    harness.fork("source", "regenerated", "run:1", false).await;
    harness.rename("regenerated", "Scratch name").await;
    harness.arm_and_regenerate("regenerated").await;
    for (thread_id, expected, generates) in [
        ("fork", "Storage migration notes", false),
        ("later", seed, true),
        ("regenerated", seed, true),
    ] {
        harness.send_first(thread_id, thread_id, seed).await;
        let title = harness.world.thread(thread_id).await["title"].take();
        assert_eq!(title, expected, "{thread_id}");
        let asked = harness.asks_for_a_title(&format!("send:{thread_id}")).await;
        assert_eq!(asked, generates, "{thread_id}");
    }
}

#[tokio::test]
async fn titles_an_image_only_first_message_without_sending_bootstrap_text_to_the_title_model() {
    for prefix in ["", "Ultrathink:\n"] {
        let harness = harness(vec![Ok("Generated title")]).await;
        harness.create("image", json!({})).await;
        let text = format!("{prefix}{ATTACHMENT_ONLY_BOOTSTRAP_PROMPT}");
        let attachments = json!([{
            "type": "image",
            "id": "diagram",
            "name": "diagram.png",
            "mimeType": "image/png",
            "sizeBytes": 10,
        }]);
        let fields = json!({
            "text": text,
            "attachments": attachments,
            "dispatchMode": {"type": "defer_start"},
        });
        harness.dispatch(message("image", "1", fields)).await;
        harness.arm("image", "image:title").await;
        let kind = TitleRegenerationKind::Initial {
            message_id: "message:1".to_owned(),
        };
        let executed = harness.service.execute("image", "image:title", &kind);
        executed.await.unwrap();
        harness.call(0, |call| {
            assert_eq!(call.input.message, "");
            assert_eq!(json!(call.input.attachments), attachments);
            assert_eq!(call.input.previous_title, None);
        });
        let projection = harness.world.projection("image").await;
        assert_eq!(projection["messages"][0]["text"], text);
        assert_eq!(projection["thread"]["title"], "Generated title");
        // Only a title the user asked for again leaves a result.
        assert!(projection["thread"]["lastTitleRegeneration"].is_null());
    }
}

#[tokio::test]
async fn arms_and_clears_the_regeneration_marker_through_metadata_commands() {
    let harness = harness(vec![Ok("Generated title")]).await;
    harness.create("a", json!({})).await;
    harness.arm("a", "arm:1").await;
    let marker = harness.world.thread("a").await["titleRegeneration"].take();
    assert_eq!(marker["requestId"], "arm:1");
    assert!(harness.asks_for_a_title("arm:1").await);

    let abandon = json!({"commandId": "abandon", "regenerateTitle": false});
    harness
        .dispatch(on("a", "thread.metadata.update", abandon))
        .await;
    assert!(harness.world.thread("a").await["titleRegeneration"].is_null());

    harness.arm("a", "arm:2").await;
    harness.rename("a", "Manual title").await;
    let renamed = harness.world.thread("a").await;
    assert_eq!(renamed["title"], "Manual title");
    assert!(renamed["titleRegeneration"].is_null());
}

#[tokio::test]
async fn skips_execution_when_the_marker_was_superseded_by_a_newer_request() {
    let harness = harness(vec![Ok("Generated title")]).await;
    harness.create("a", json!({})).await;
    harness.send("a", "a", "Some conversation").await;
    harness.arm("a", "stale").await;
    harness.arm("a", "current").await;
    harness.regenerate("a", "stale").await;
    assert_eq!(harness.calls(), 0);
    let thread = harness.world.thread("a").await;
    assert_eq!(thread["title"], "Seed title");
    assert_eq!(thread["titleRegeneration"]["requestId"], "current");
}

#[tokio::test]
async fn a_title_written_while_the_user_acts_changes_nothing() {
    let harness = harness(vec![Ok("Late title")]).await;
    let rename = json!({"commandId": "rename", "title": "Mine"});
    let ask_again = json!({"commandId": "second", "regenerateTitle": true});
    for (thread_id, meanwhile, title, marker) in [
        ("renamed", rename, "Mine", Value::Null),
        ("asked", ask_again, "Seed title", json!("second")),
    ] {
        harness.create(thread_id, json!({})).await;
        harness
            .send(thread_id, thread_id, "Some conversation")
            .await;
        *harness.generation.meanwhile.lock().unwrap() =
            Some(on(thread_id, "thread.metadata.update", meanwhile));
        harness.arm_and_regenerate(thread_id).await;
        let thread = harness.world.thread(thread_id).await;
        assert_eq!(thread["title"], title);
        assert_eq!(thread["titleRegeneration"]["requestId"], marker);
        assert!(thread["lastTitleRegeneration"].is_null());
    }
    assert_eq!(harness.calls(), 2);
}

#[tokio::test]
async fn lands_the_regenerated_title_from_the_conversation_digest() {
    let harness = harness(vec![Ok("Fresh title")]).await;
    let existing = std::env::temp_dir().to_str().unwrap().to_owned();
    let removed = "/repo-worktrees/removed-by-cleanup";
    let cases = [
        ("removed", removed, "/repo"),
        ("existing", &existing, &existing),
    ];
    for (index, (thread_id, worktree_path, cwd)) in cases.into_iter().enumerate() {
        harness
            .create(thread_id, json!({"worktreePath": worktree_path}))
            .await;
        let text = "Investigate the flaky login test";
        harness.send(thread_id, thread_id, text).await;
        harness.arm_and_regenerate(thread_id).await;
        harness.call(index, |call| {
            assert_eq!(call.input.previous_title.as_deref(), Some("Seed title"));
            assert_eq!(call.cwd, cwd);
            assert!(call.input.message.contains(&format!("USER:\n{text}")));
        });
        let thread = harness.world.thread(thread_id).await;
        assert_eq!(thread["title"], "Fresh title");
        assert!(thread["titleRegeneration"].is_null());
        let request_id = format!("request:{thread_id}");
        let expected = json!({"requestId": request_id, "status": "renamed"});
        assert_eq!(harness.last(thread_id).await, expected);
    }
}

#[tokio::test]
async fn titles_a_fork_from_the_source_history_up_to_the_fork_point() {
    for follow_up in [true, false] {
        let harness = harness(vec![Ok("Generated title")]).await;
        harness.fork_seeded_source(false, "rolled_back").await;
        if follow_up {
            harness.send_first("fork", "1", "Try SQLite instead").await;
            let kind = TitleRegenerationKind::Initial {
                message_id: "message:1".to_owned(),
            };
            let executed = harness.service.execute("fork", "send:1", &kind).await;
            executed.unwrap();
        } else {
            harness.arm_and_regenerate("fork").await;
        }
        harness.call(0, |call| {
            let expected = if follow_up { "Try SQLite instead" } else { "" };
            assert_eq!(call.input.message, expected);
            let source = call.input.fork_source.as_ref().unwrap();
            assert_eq!(source.title, "Seed title");
        });
        let history = harness.history();
        assert!(history.contains("Move session storage from Redis to Postgres"));
        assert!(history.contains("Sessions now persist in the Postgres"));
        assert!(!history.contains("Later work the fork never saw"));
        assert!(!history.contains("Rolled back attempt"));
        assert_eq!(
            harness.world.thread("fork").await["title"],
            "Generated title"
        );
    }
}

#[tokio::test]
async fn refuses_to_title_an_empty_thread_with_plain_or_deleted_source_history() {
    let absent = json!({"type": "run", "threadId": "absent", "runId": "absent"});
    for forked_from in [Value::Null, absent] {
        let harness = harness(vec![Ok("Generated title")]).await;
        harness.fork_seeded_source(false, "rolled_back").await;
        harness
            .change_thread("fork", "forkedFrom", forked_from)
            .await;
        harness.arm("fork", "empty").await;
        harness.regenerate("fork", "empty").await;
        assert_eq!(harness.calls(), 0);
        let thread = harness.world.orchestrator.get_thread_records(
            "fork",
            &[],
            ProjectionRecordFilter::default(),
        );
        let mut last = thread.await.unwrap().thread["lastTitleRegeneration"].take();
        last.as_object_mut().unwrap().remove("completedAt");
        assert_eq!(last, no_messages("empty"));
    }
}

#[tokio::test]
async fn keeps_the_fork_point_when_the_source_rolls_it_back_after_forking() {
    let harness = harness(vec![Ok("Generated title")]).await;
    harness.fork_seeded_source(false, "completed").await;
    harness.world.advance(1000);
    let mut run = harness.world.run("source", 2).await;
    run["status"] = json!("rolled_back");
    run["completedAt"] = json!(harness.world.iso());
    let event = json!({
        "type": "run.updated",
        "threadId": "source",
        "runId": "run:1",
        "payload": run,
    });
    harness.world.write(vec![event]).await;
    harness.arm_and_regenerate("fork").await;
    let history = harness.history();
    assert!(history.contains("Move session storage from Redis to Postgres"));
    assert!(history.contains("Rolled back attempt"));
    assert!(!history.contains("Later work the fork never saw"));
    assert_eq!(
        harness.world.thread("fork").await["title"],
        "Generated title"
    );
}

#[tokio::test]
async fn does_not_inherit_imported_history_when_the_fork_point_is_missing() {
    let harness = harness(vec![Ok("Generated title")]).await;
    harness.fork_seeded_source(false, "rolled_back").await;
    harness.send("source", "imported", "Imported history").await;
    harness
        .change_thread("source", "historyOrigin", json!("v1_import"))
        .await;
    let missing = json!({"type": "run", "threadId": "source", "runId": "absent:run"});
    harness.change_thread("fork", "forkedFrom", missing).await;
    harness.arm_and_regenerate("fork").await;
    assert_eq!(harness.calls(), 0);
    assert_eq!(harness.last("fork").await, no_messages("request:fork"));
}

#[tokio::test]
async fn inherits_a_side_chats_own_exchange_without_its_parents_history() {
    let harness = harness(vec![Ok("Generated title")]).await;
    harness.fork_seeded_source(true, "rolled_back").await;
    let exchange = ["Side topic", "Side answer"];
    harness
        .record_run("fork", "side:run", 1, exchange, "completed")
        .await;
    harness.fork("fork", "side:fork", "side:run", false).await;
    harness.arm_and_regenerate("side:fork").await;
    let title = harness.call(0, |call| {
        call.input.fork_source.as_ref().unwrap().title.clone()
    });
    assert_eq!(title, "Seed title fork");
    let history = harness.history();
    assert!(history.contains("Side topic"));
    assert!(history.contains("Side answer"));
    assert!(!history.contains("Move session storage"));
}

#[tokio::test]
async fn clears_the_marker_and_keeps_the_title_when_generation_fails() {
    let detail =
        "Codex CLI command failed: OpenAI Codex\nuser\nConversation text\nmodel unavailable\n";
    let harness = harness(vec![Err(detail.to_owned())]).await;
    harness.create("a", json!({})).await;
    harness.send("a", "1", "Some conversation").await;
    harness.arm_and_regenerate("a").await;
    assert_eq!(harness.calls(), 1);
    let thread = harness.world.thread("a").await;
    assert_eq!(thread["title"], "Seed title");
    assert!(thread["titleRegeneration"].is_null());
    let expected = json!({
        "requestId": "request:a",
        "status": "failed",
        "message": "model unavailable",
    });
    assert_eq!(harness.last("a").await, expected);
}

#[tokio::test]
async fn cuts_a_long_failure_message_without_splitting_an_emoji() {
    let start = "a".repeat(298);
    let harness = harness(vec![Err(format!("{start}🚀 and the rest of the error"))]).await;
    harness.create("a", json!({})).await;
    harness.send("a", "1", "Some conversation").await;
    harness.arm_and_regenerate("a").await;
    assert_eq!(harness.last("a").await["message"], format!("{start}…"));
}

#[tokio::test]
async fn records_an_unchanged_outcome_when_the_model_keeps_the_current_title() {
    let harness = harness(vec![Ok("Seed title")]).await;
    harness.create("a", json!({})).await;
    harness.send("a", "1", "Some conversation").await;
    harness.arm_and_regenerate("a").await;
    let expected = json!({"requestId": "request:a", "status": "unchanged"});
    assert_eq!(harness.last("a").await, expected);
}

#[tokio::test]
async fn tries_a_first_title_three_times_two_and_four_seconds_apart() {
    let failed = || Err("busy".to_owned());
    let harness = harness(vec![failed(), failed(), Ok("Third time")]).await;
    harness.create("a", json!({})).await;
    harness.send("a", "1", "Some conversation").await;
    harness.arm("a", "first").await;
    let kind = TitleRegenerationKind::Initial {
        message_id: "message:1".to_owned(),
    };
    let mut executing = Box::pin(harness.service.execute("a", "first", &kind));
    for (calls, wait) in [(1, 2_000), (2, 4_000)] {
        while harness.calls() < calls {
            assert!(executing.as_mut().now_or_never().is_none());
            tokio::task::yield_now().await;
        }
        assert!(executing.as_mut().now_or_never().is_none());
        harness.world.advance(wait - 1);
        assert!(executing.as_mut().now_or_never().is_none());
        assert_eq!(harness.calls(), calls);
        harness.world.advance(1);
    }
    executing.await.unwrap();
    assert_eq!(harness.calls(), 3);
    assert_eq!(harness.world.thread("a").await["title"], "Third time");
}
