//! `apps/server/src/textGeneration/AntigravityTextGeneration.test.ts`. Line 706 has no case here:
//! it checks that Effect services given at construction are kept.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::VecDeque;
use std::fs;
use std::future::pending;
use std::path::PathBuf;

use futures::FutureExt;
use futures::channel::mpsc;
use ortres_provider::provider_acp::server_adapter::node_status::AcpDeferred;
use ortres_provider::provider_core::server_text_generation_operations::GitBranchNames;
use ortres_provider::provider_core::server_text_generation_prompts as prompts;
use ortres_provider::provider_core::server_text_generation_prompts::prompt_from_message_input::ThreadTitlePromptInput;
use ortres_provider::provider_options::{ModelSelection, ProviderOptionSelection};
use ortres_shared::server_settings::ANTIGRAVITY_DEFAULT_MODEL;
use pretty_assertions::assert_eq;

use super::*;

const SESSION_ID: &str = "047c62f6-607b-44db-bfbe-f83b67e9e8b1";
const TEST_MODEL: &str = "gemini-test";

fn selection(model: &str, thinking: Option<&str>) -> ModelSelection {
    ModelSelection {
        instance_id: "antigravity-test".to_owned(),
        model: model.to_owned(),
        options: thinking.map(|value| {
            vec![ProviderOptionSelection {
                id: "thinking_level".to_owned(),
                value: OptionValue::String(value.to_owned()),
            }]
        }),
    }
}

/// What a scripted prompt is given.
struct PromptContext {
    update: AntigravitySessionUpdateHandler,
    cwd: PathBuf,
}

impl PromptContext {
    fn emit(&self, update: Value) {
        (self.update)(json!({ "sessionId": SESSION_ID, "update": update }));
    }

    fn chunk(&self, text: &str) {
        self.emit(json!({
            "sessionUpdate": "agent_message_chunk",
            "content": { "type": "text", "text": text },
        }));
    }
}

type Prompt =
    Arc<dyn Fn(PromptContext) -> BoxFuture<'static, Result<Value, AcpErrorSurface>> + Send + Sync>;

#[derive(Default)]
struct FixtureOptions {
    outputs: Vec<String>,
    prompt: Option<Prompt>,
    reject_admission: bool,
    session_id: Option<&'static str>,
    startup_skills: bool,
    initial_model: Option<&'static str>,
    reject_thinking_update: bool,
}

#[derive(Default)]
struct State {
    outputs: VecDeque<String>,
    workspaces: Vec<String>,
    closed: Vec<String>,
    prompts: Vec<Value>,
    selected_models: Vec<String>,
    selected_modes: Vec<String>,
    prompt_thinking_levels: Vec<String>,
    thinking_updates: Vec<String>,
    native_files_at_close: Vec<bool>,
    cancellations: u32,
    stop: Option<StopHelper>,
    requests: Option<AntigravityRequestHandler>,
}

struct Shared {
    options: FixtureOptions,
    state: Mutex<State>,
    entered_prompt: watch::Sender<bool>,
    conversations: PathBuf,
    session_base: PathBuf,
    brain: PathBuf,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    fn session_file(&self, suffix: &str) -> PathBuf {
        let mut path = self.session_base.clone().into_os_string();
        path.push(suffix);
        PathBuf::from(path)
    }
}

struct Session {
    model: String,
    thinking_level: String,
    update: AntigravitySessionUpdateHandler,
}

struct FakeRuntime {
    shared: Arc<Shared>,
    cwd: String,
    session: Mutex<Session>,
    events: mpsc::UnboundedSender<AcpSessionRuntimeEvent>,
    stream: Mutex<Option<mpsc::UnboundedReceiver<AcpSessionRuntimeEvent>>>,
}

impl Drop for FakeRuntime {
    fn drop(&mut self) {
        let native = self.shared.session_file(".db").exists();
        let mut state = self.shared.state();
        state.native_files_at_close.push(native);
        state.closed.push(self.cwd.clone());
    }
}

impl AntigravityModelRuntime for FakeRuntime {
    fn get_config_options(&self) -> BoxFuture<'_, Vec<Value>> {
        let session = lock(&self.session);
        let mut config = vec![json!({
            "id": "model",
            "name": "Model",
            "category": "model",
            "type": "select",
            "currentValue": session.model,
            "options": [
                { "value": TEST_MODEL, "name": "Gemini test" },
                { "value": "gemini-native-default", "name": "Gemini native default" },
            ],
        })];
        if session.model == TEST_MODEL {
            config.push(json!({
                "id": "thinking_level",
                "name": "Thinking level",
                "category": "thought_level",
                "type": "select",
                "currentValue": session.thinking_level,
                "options": [{ "value": "low", "name": "Low" }, { "value": "high", "name": "High" }],
            }));
        }
        async move { config }.boxed()
    }

    fn set_model<'a>(&'a self, model: &'a str) -> BoxFuture<'a, Result<(), AcpErrorSurface>> {
        self.shared.state().selected_models.push(model.to_owned());
        lock(&self.session).model = model.to_owned();
        async { Ok(()) }.boxed()
    }

    fn set_config_option<'a>(
        &'a self,
        config_id: &'a str,
        value: &'a str,
        _allow_unlisted_value: bool,
    ) -> BoxFuture<'a, Result<(), AcpErrorSurface>> {
        let mut result = Ok(());
        if config_id == "thinking_level" {
            self.shared.state().thinking_updates.push(value.to_owned());
            if self.shared.options.reject_thinking_update {
                result = Err(AcpErrorSurface::Request(AcpRequestError {
                    code: -32602,
                    error_message: "Thinking level is no longer available.".to_owned(),
                }));
            } else {
                lock(&self.session).thinking_level = value.to_owned();
            }
        }
        async move { result }.boxed()
    }
}

impl AntigravityTextRuntime for FakeRuntime {
    fn start(&self) -> BoxFuture<'_, Result<String, AcpErrorSurface>> {
        async move {
            let shared = &self.shared;
            if shared.options.startup_skills {
                for directory in [".agents", ".gemini"] {
                    fs::create_dir_all(Path::new(&self.cwd).join(directory).join("skills"))
                        .unwrap();
                }
            }
            fs::create_dir_all(&shared.brain).unwrap();
            fs::write(shared.session_file(".db"), "helper session").unwrap();
            fs::write(shared.session_file(".db-wal"), "helper journal").unwrap();
            let metadata = json!({ "cwd": self.cwd }).to_string();
            fs::write(shared.session_file(".meta"), metadata).unwrap();
            fs::write(shared.brain.join("output.txt"), "helper artifact").unwrap();
            Ok(shared.options.session_id.unwrap_or(SESSION_ID).to_owned())
        }
        .boxed()
    }

    fn set_mode<'a>(&'a self, mode_id: &'a str) -> BoxFuture<'a, Result<(), AcpErrorSurface>> {
        self.shared.state().selected_modes.push(mode_id.to_owned());
        async { Ok(()) }.boxed()
    }

    fn get_events(&self) -> BoxStream<'static, AcpSessionRuntimeEvent> {
        lock(&self.stream).take().unwrap().boxed()
    }

    fn prompt(&self, payload: Value) -> BoxFuture<'_, Result<Value, AcpErrorSurface>> {
        let (update, thinking) = {
            let session = lock(&self.session);
            (Arc::clone(&session.update), session.thinking_level.clone())
        };
        let output = {
            let mut state = self.shared.state();
            state.prompts.push(payload);
            state.prompt_thinking_levels.push(thinking);
            state.outputs.pop_front()
        };
        self.shared.entered_prompt.send_replace(true);
        let context = PromptContext {
            update,
            cwd: PathBuf::from(&self.cwd),
        };
        if let Some(prompt) = &self.shared.options.prompt {
            return prompt(context);
        }
        let output = output.unwrap_or_else(|| r#"{"title":"Repair login"}"#.to_owned());
        context.emit(json!({
            "sessionUpdate": "agent_thought_chunk",
            "content": { "type": "text", "text": "Choose concise text." },
        }));
        (context.update)(json!({
            "sessionId": "another-session",
            "update": {
                "sessionUpdate": "agent_message_chunk",
                "content": { "type": "text", "text": "unrelated session" },
            },
        }));
        let split = output.len().min(9);
        context.chunk(&output[..split]);
        context.chunk(&output[split..]);
        async { Ok(json!({ "stopReason": "end_turn" })) }.boxed()
    }

    fn cancel(&self) -> BoxFuture<'_, Result<(), AcpErrorSurface>> {
        self.shared.state().cancellations += 1;
        let acknowledge = AcpDeferred::new();
        self.events
            .unbounded_send(AcpSessionRuntimeEvent::EventStreamBarrier {
                acknowledge: acknowledge.clone(),
            })
            .unwrap();
        async move {
            acknowledge.wait().await;
            Ok(())
        }
        .boxed()
    }

    fn handle_session_update(&self, handler: AntigravitySessionUpdateHandler) -> BoxFuture<'_, ()> {
        lock(&self.session).update = handler;
        async {}.boxed()
    }

    fn handle_requests(&self, handler: AntigravityRequestHandler) -> BoxFuture<'_, ()> {
        self.shared.state().requests = Some(handler);
        async {}.boxed()
    }
}

struct Fixture {
    root: tempfile::TempDir,
    profile_directory: PathBuf,
    project_directory: PathBuf,
    shared: Arc<Shared>,
    text_generation: Arc<ProviderTextGeneration>,
}

fn fixture(options: FixtureOptions) -> Fixture {
    let root = tempfile::Builder::new()
        .prefix("t3-antigravity-text-test-")
        .tempdir()
        .unwrap();
    let profile_directory = root.path().join("profile");
    let project_directory = root.path().join("project");
    let native = profile_directory.join("antigravity-acp");
    let conversations = native.join("conversations");
    fs::create_dir_all(&project_directory).unwrap();
    fs::create_dir_all(&conversations).unwrap();
    fs::write(project_directory.join("keep.txt"), "untouched").unwrap();
    fs::write(conversations.join("user-session.db"), "keep native history").unwrap();
    let initial_model = options.initial_model.unwrap_or(TEST_MODEL);
    let reject_admission = options.reject_admission;
    let shared = Arc::new(Shared {
        state: Mutex::new(State {
            outputs: options.outputs.iter().cloned().collect(),
            ..State::default()
        }),
        options,
        entered_prompt: watch::Sender::new(false),
        session_base: conversations.join(SESSION_ID),
        brain: native.join("brain").join(SESSION_ID),
        conversations,
    });
    let make_runtime: MakeRuntime = {
        let shared = Arc::clone(&shared);
        Arc::new(move |cwd| {
            shared.state().workspaces.push(cwd.clone());
            assert_eq!(fs::read_dir(&cwd).unwrap().count(), 0);
            let (events, stream) = mpsc::unbounded();
            let runtime = FakeRuntime {
                shared: Arc::clone(&shared),
                cwd,
                session: Mutex::new(Session {
                    model: initial_model.to_owned(),
                    thinking_level: "high".to_owned(),
                    update: Arc::new(|_| {}),
                }),
                events,
                stream: Mutex::new(Some(stream)),
            };
            async move { Ok(Box::new(runtime) as Box<dyn AntigravityTextRuntime>) }.boxed()
        })
    };
    let with_process: WithProcess = {
        let shared = Arc::clone(&shared);
        Arc::new(move |stop, task| {
            let shared = Arc::clone(&shared);
            async move {
                if reject_admission {
                    return Err(ProviderSetupError {
                        instance_id: "antigravity-test".to_owned(),
                        operation: "launch".to_owned(),
                        detail: "Sign in before starting Antigravity.".to_owned(),
                    });
                }
                shared.state().stop = Some(stop);
                Ok(task.await)
            }
            .boxed()
        })
    };
    let text_generation = make_antigravity_text_generation(
        AntigravityTextGenerationOptions {
            profile_directory: profile_directory.to_string_lossy().into_owned(),
            default_model: None,
            make_runtime,
            with_process,
            read_rows: Arc::new(|_, _| Box::pin(async { Some(Vec::new()) })),
            sleep: Arc::new(|_| pending().boxed()),
        },
        Arc::new(GitBranchNames),
    );
    Fixture {
        root,
        profile_directory,
        project_directory,
        shared,
        text_generation: Arc::new(text_generation),
    }
}

fn title_input() -> ThreadTitlePromptInput {
    ThreadTitlePromptInput {
        linked_context: None,
        message: "Repair Google login".to_owned(),
        project_title: None,
        previous_title: None,
        fork_source: None,
        attachments: None,
        instructions: None,
    }
}

impl Fixture {
    fn cwd(&self) -> String {
        self.project_directory.to_string_lossy().into_owned()
    }

    async fn title_with(&self, selection: &ModelSelection) -> Result<String, TextGenerationError> {
        self.text_generation
            .generate_thread_title(&self.cwd(), selection, title_input())
            .await
            .map(|result| result.title)
    }

    async fn title(&self) -> Result<String, TextGenerationError> {
        self.title_with(&selection(TEST_MODEL, None)).await
    }

    fn spawn_title(&self) -> tokio::task::JoinHandle<Result<String, TextGenerationError>> {
        let text_generation = Arc::clone(&self.text_generation);
        let cwd = self.cwd();
        tokio::spawn(async move {
            text_generation
                .generate_thread_title(&cwd, &selection(TEST_MODEL, None), title_input())
                .await
                .map(|result| result.title)
        })
    }

    async fn entered_prompt(&self) {
        let mut entered = self.shared.entered_prompt.subscribe();
        entered.wait_for(|entered| *entered).await.unwrap();
    }

    fn request(&self, kind: AntigravityHelperRequest) -> Result<Value, AcpRequestError> {
        let handler = self.shared.state().requests.clone().unwrap();
        handler(kind)
    }

    fn assert_cleaned(&self) {
        let state = self.shared.state();
        assert_eq!(state.closed, state.workspaces);
        for workspace in &state.workspaces {
            assert!(!Path::new(workspace).exists(), "{workspace}");
        }
        for suffix in [".db", ".db-wal", ".meta"] {
            assert!(!self.shared.session_file(suffix).exists(), "{suffix}");
        }
        assert!(!self.shared.brain.exists());
        assert_eq!(
            fs::read_to_string(self.project_directory.join("keep.txt")).unwrap(),
            "untouched"
        );
        assert_eq!(
            fs::read_to_string(self.shared.conversations.join("user-session.db")).unwrap(),
            "keep native history"
        );
    }
}

fn never() -> Prompt {
    Arc::new(|_| pending().boxed())
}

// AntigravityTextGeneration.test.ts:330
#[tokio::test]
async fn generates_all_helper_types_and_cleans_up() {
    for startup_skills in [false, true] {
        let outputs = [
            r#"{"subject":"  Repair Google login.\nExtra line","body":"  Keep the remote callback.  ","branch":"Repair Login"}"#,
            "```json\n{\"title\":\" Repair Google login\\nExtra line\",\"body\":\"  ## Summary\\nSupport remote callbacks.  \"}\n```",
            r#"{"branch":" Repair Google Login "}"#,
            r#"{"title":"  \"Repair Google login\"  "}"#,
        ];
        let fixture = fixture(FixtureOptions {
            startup_skills,
            outputs: outputs.map(str::to_owned).to_vec(),
            ..FixtureOptions::default()
        });
        let cwd = fixture.cwd();
        let selected = selection(TEST_MODEL, None);
        let commit = fixture
            .text_generation
            .generate_commit_message(
                &cwd,
                &selected,
                prompts::CommitMessagePromptInput {
                    branch: Some("feature/login".to_owned()),
                    staged_summary: "M login.ts".to_owned(),
                    staged_patch: "+handleRemoteCallback()".to_owned(),
                    include_branch: Some(true),
                    policy: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(commit.subject, "Repair Google login");
        assert_eq!(commit.body, "Keep the remote callback.");
        assert_eq!(commit.branch.as_deref(), Some("feature/repair-login"));
        let pr = fixture
            .text_generation
            .generate_pr_content(
                &cwd,
                &selected,
                prompts::PrContentPromptInput {
                    base_branch: "main".to_owned(),
                    head_branch: "feature/login".to_owned(),
                    commit_summary: "Repair login".to_owned(),
                    diff_summary: "M login.ts".to_owned(),
                    diff_patch: "+handleRemoteCallback()".to_owned(),
                    change_request_template: None,
                    thread_context: None,
                    produced_by: None,
                    policy: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(pr.title, "Repair Google login");
        assert_eq!(pr.body, "## Summary\nSupport remote callbacks.");
        let branch = fixture
            .text_generation
            .generate_branch_name(
                &cwd,
                &selected,
                prompts::BranchNamePromptInput {
                    naming: None,
                    message: "Repair Google login".to_owned(),
                    attachments: None,
                    policy: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(branch, "repair-google-login");
        assert_eq!(fixture.title().await.unwrap(), "Repair Google login");
        {
            let state = fixture.shared.state();
            let distinct: HashSet<&String> = state.workspaces.iter().collect();
            assert_eq!(distinct.len(), 4);
            assert!(!state.workspaces.contains(&cwd));
            assert_eq!(state.native_files_at_close, [true; 4]);
            assert_eq!(state.selected_modes, ["default"; 4]);
            assert_eq!(state.selected_models, [TEST_MODEL; 4]);
            let prompt = state.prompts[0]["prompt"].as_array().unwrap();
            assert_eq!(prompt.len(), 1);
            assert!(
                prompt[0]["text"]
                    .as_str()
                    .unwrap()
                    .contains("+handleRemoteCallback()")
            );
        }
        fixture.assert_cleaned();
    }
}

// AntigravityTextGeneration.test.ts:388
#[tokio::test]
async fn aborts_on_tool_work_even_without_a_permission_request() {
    for kind in ["tool_call", "tool_call_update"] {
        let fixture = fixture(FixtureOptions {
            prompt: Some(Arc::new(move |context| {
                context.emit(json!({
                    "sessionUpdate": kind,
                    "toolCallId": "tool-1",
                    "title": "Read files",
                }));
                pending().boxed()
            })),
            ..FixtureOptions::default()
        });
        let error = fixture.title().await.unwrap_err();
        assert!(error.detail.contains("tool work"), "{}", error.detail);
        assert_eq!(fixture.shared.state().cancellations, 1);
        fixture.assert_cleaned();
    }
}

// AntigravityTextGeneration.test.ts:407
#[tokio::test]
async fn rejects_native_permission_requests_instead_of_answering_them() {
    let fixture = fixture(FixtureOptions {
        prompt: Some(never()),
        ..FixtureOptions::default()
    });
    let child = fixture.spawn_title();
    fixture.entered_prompt().await;
    let reply = fixture.request(AntigravityHelperRequest::Permission);
    let error = child.await.unwrap().unwrap_err();
    assert_eq!(reply, Ok(json!({ "outcome": { "outcome": "cancelled" } })));
    assert!(error.detail.contains("permission or user input"));
    fixture.assert_cleaned();
}

// AntigravityTextGeneration.test.ts:432
#[tokio::test]
async fn denies_unexpected_requests() {
    for kind in [
        AntigravityHelperRequest::ReadTextFile,
        AntigravityHelperRequest::CreateTerminal,
        AntigravityHelperRequest::UnknownExtension,
    ] {
        let fixture = fixture(FixtureOptions {
            prompt: Some(never()),
            ..FixtureOptions::default()
        });
        let child = fixture.spawn_title();
        fixture.entered_prompt().await;
        assert!(fixture.request(kind).is_err());
        let error = child.await.unwrap().unwrap_err();
        assert!(error.detail.contains("tool or user input"));
        fixture.assert_cleaned();
    }
}

// AntigravityTextGeneration.test.ts:461
#[tokio::test]
async fn rejects_bad_output_and_closes_the_runtime() {
    for (output, detail) in [
        ("   ".to_owned(), "empty"),
        ("No JSON here".to_owned(), "invalid structured output"),
        (r#"{"title":42}"#.to_owned(), "invalid structured output"),
        ("x".repeat(128_001), "output limit"),
    ] {
        let fixture = fixture(FixtureOptions {
            outputs: vec![output],
            ..FixtureOptions::default()
        });
        let error = fixture.title().await.unwrap_err();
        assert!(error.detail.contains(detail), "{}", error.detail);
        fixture.assert_cleaned();
    }
}

// AntigravityTextGeneration.test.ts:477
#[tokio::test]
async fn does_not_return_partial_json_after_native_cancellation() {
    let fixture = fixture(FixtureOptions {
        prompt: Some(Arc::new(|context| {
            context.chunk(r#"{"title":"Partial title"}"#);
            async { Ok(json!({ "stopReason": "cancelled" })) }.boxed()
        })),
        ..FixtureOptions::default()
    });
    let error = fixture.title().await.unwrap_err();
    assert!(error.detail.contains("cancelled"));
    fixture.assert_cleaned();
}

// AntigravityTextGeneration.test.ts:494
#[tokio::test]
async fn maps_an_acp_error_from_the_prompt_to_a_fixed_detail() {
    for (code, detail) in [
        (
            -32000,
            "Sign in to Antigravity in Settings before you continue.",
        ),
        (-32603, "Antigravity text generation failed."),
    ] {
        let fixture = fixture(FixtureOptions {
            prompt: Some(Arc::new(move |_| {
                let error = AcpErrorSurface::Request(AcpRequestError {
                    code,
                    error_message: "Raw provider failure text.".to_owned(),
                });
                async move { Err(error) }.boxed()
            })),
            ..FixtureOptions::default()
        });
        let error = fixture.title().await.unwrap_err();
        assert_eq!(error.detail, detail);
        fixture.assert_cleaned();
    }
}

#[derive(Debug, Clone, Copy)]
enum Entry {
    File,
    Directory,
    #[cfg(unix)]
    Symlink,
}

// AntigravityTextGeneration.test.ts:515
#[tokio::test]
async fn rejects_an_unexpected_entry_in_its_temporary_workspace() {
    // Only Unix adds a symlink case.
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut cases = vec![
        ("unexpected.txt", Entry::File),
        (".agents/skills/unexpected.txt", Entry::File),
        (".gemini/unexpected", Entry::Directory),
        (".agents/skills", Entry::File),
    ];
    #[cfg(unix)]
    cases.push((".gemini/skills", Entry::Symlink));
    for (relative_path, kind) in cases {
        let target = tempfile::Builder::new()
            .prefix("t3-antigravity-link-test-")
            .tempdir()
            .unwrap();
        let link_target = target.path().to_path_buf();
        let fixture = fixture(FixtureOptions {
            startup_skills: true,
            prompt: Some(Arc::new(move |context| {
                let entry = relative_path
                    .split('/')
                    .fold(context.cwd.clone(), |path, part| path.join(part));
                if entry.is_dir() {
                    fs::remove_dir_all(&entry).unwrap();
                }
                match kind {
                    Entry::File => fs::write(&entry, "unexpected").unwrap(),
                    Entry::Directory => fs::create_dir(&entry).unwrap(),
                    #[cfg(unix)]
                    Entry::Symlink => {
                        std::os::unix::fs::symlink(&link_target, &entry).unwrap();
                    }
                }
                let _ = &link_target;
                context.chunk(r#"{"title":"Ignored output"}"#);
                async { Ok(json!({ "stopReason": "end_turn" })) }.boxed()
            })),
            ..FixtureOptions::default()
        });
        let error = fixture.title().await.unwrap_err();
        assert!(
            error.detail.contains("wrote files"),
            "{relative_path}: {}",
            error.detail
        );
        assert!(target.path().exists());
        fixture.assert_cleaned();
    }
}

// AntigravityTextGeneration.test.ts:562
#[tokio::test]
async fn generates_a_title_with_the_thinking_level() {
    for (selected, expected, updates, initial_model, reject_thinking_update) in [
        (None, "high", vec![], None, false),
        (
            Some("low"),
            "low",
            vec!["low"],
            Some("gemini-native-default"),
            false,
        ),
        (Some("medium"), "high", vec![], None, false),
        (Some("low"), "high", vec!["low"], None, true),
    ] {
        let fixture = fixture(FixtureOptions {
            initial_model,
            reject_thinking_update,
            ..FixtureOptions::default()
        });
        let model = if initial_model.is_none() {
            ANTIGRAVITY_DEFAULT_MODEL
        } else {
            TEST_MODEL
        };
        let title = fixture
            .title_with(&selection(model, selected))
            .await
            .unwrap();
        assert_eq!(title, "Repair login");
        {
            let state = fixture.shared.state();
            let models: &[&str] = if initial_model.is_none() {
                &[]
            } else {
                &[TEST_MODEL]
            };
            assert_eq!(state.selected_models, models);
            assert_eq!(state.thinking_updates, updates);
            assert_eq!(state.prompt_thinking_levels, [expected]);
        }
        fixture.assert_cleaned();
    }
}

// AntigravityTextGeneration.test.ts:607
#[tokio::test]
async fn checks_configuration_files_before_starting_a_helper() {
    for (name, value, available) in [
        (
            "hooks.json",
            r#"{"default":{"PreInvocation":[{"command":"do-not-run"}]}}"#.to_owned(),
            false,
        ),
        (
            "mcp_config.json",
            r#"{"mcpServers":{"server":{"command":"do-not-run"}}}"#.to_owned(),
            false,
        ),
        ("hooks.json", "invalid JSON".to_owned(), false),
        ("mcp_config.json", "x".repeat(64_001), false),
        ("hooks.json", "{}".to_owned(), true),
        ("hooks.json", r#"{"hooks":{}}"#.to_owned(), true),
        ("mcp_config.json", r#"{"mcpServers":{}}"#.to_owned(), true),
        ("mcp_config.json", String::new(), true),
    ] {
        let fixture = fixture(FixtureOptions::default());
        let config = fixture.profile_directory.join("config");
        fs::create_dir_all(&config).unwrap();
        fs::write(config.join(name), &value).unwrap();
        let profile = fixture.profile_directory.to_string_lossy();
        assert_eq!(
            is_antigravity_text_generation_available(&profile).unwrap(),
            available,
            "{name} {value}"
        );
        assert_eq!(fixture.title().await.is_ok(), available);
        assert_eq!(
            fixture.shared.state().workspaces.len(),
            usize::from(available)
        );
        fixture.assert_cleaned();
    }
}

// AntigravityTextGeneration.test.ts:640
#[tokio::test]
async fn does_not_launch_during_sign_out_or_before_sign_in() {
    let fixture = fixture(FixtureOptions {
        reject_admission: true,
        ..FixtureOptions::default()
    });
    let error = fixture.title().await.unwrap_err();
    assert_eq!(error.detail, "Sign in before starting Antigravity.");
    assert_eq!(fixture.shared.state().workspaces, Vec::<String>::new());
    fixture.assert_cleaned();
}

// AntigravityTextGeneration.test.ts:653
#[tokio::test]
async fn closes_all_helper_resources_when_stopped() {
    for by_caller in [true, false] {
        let fixture = fixture(FixtureOptions {
            prompt: Some(never()),
            ..FixtureOptions::default()
        });
        let child = fixture.spawn_title();
        fixture.entered_prompt().await;
        let stop = fixture.shared.state().stop.clone().unwrap();
        if by_caller {
            child.abort();
            assert!(child.await.unwrap_err().is_cancelled());
            stop().await;
        } else {
            stop().await;
            assert!(child.await.unwrap().is_err());
        }
        assert_eq!(fixture.shared.state().cancellations, 1);
        fixture.assert_cleaned();
    }
}

// AntigravityTextGeneration.test.ts:674
#[tokio::test]
async fn refuses_unsafe_native_session_ids_without_deleting_other_files() {
    let fixture = fixture(FixtureOptions {
        session_id: Some("../../user-session"),
        ..FixtureOptions::default()
    });
    let error = fixture.title().await.unwrap_err();
    assert!(error.detail.contains("invalid text helper session ID"));
    let state = fixture.shared.state();
    assert_eq!(state.prompts, Vec::<Value>::new());
    assert_eq!(
        fs::read_to_string(fixture.shared.session_file(".db")).unwrap(),
        "helper session"
    );
    assert_eq!(state.closed, state.workspaces);
    assert!(fixture.root.path().exists());
}

// AntigravityTextGeneration.test.ts:687
#[tokio::test]
async fn keeps_native_sessions_whose_metadata_belongs_to_a_different_workspace() {
    let fixture = fixture(FixtureOptions::default());
    fs::write(fixture.shared.session_file(".db"), "keep this session").unwrap();
    let metadata = json!({ "cwd": fixture.cwd() }).to_string();
    fs::write(fixture.shared.session_file(".meta"), &metadata).unwrap();
    let profile = fixture.profile_directory.to_string_lossy().into_owned();
    remove_antigravity_session_files(
        &RemoveSessionFilesInput {
            profile_directory: &profile,
            session_id: Some(SESSION_ID),
            cwd: "different-temporary-workspace",
        },
        &(Arc::new(|_, _| {
            Box::pin(async { Some(Vec::new()) }) as futures::future::BoxFuture<'static, _>
        }) as ReadMetadataRowsFn),
    )
    .await;
    assert_eq!(
        fs::read_to_string(fixture.shared.session_file(".db")).unwrap(),
        "keep this session"
    );
    assert_eq!(
        fs::read_to_string(fixture.shared.session_file(".meta")).unwrap(),
        metadata
    );
}
