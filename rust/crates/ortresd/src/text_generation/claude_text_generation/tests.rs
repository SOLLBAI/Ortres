use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

use ortres_provider::provider_core::server_text_generation_prompts::prompt_from_message_input::ThreadTitlePromptInput;
use ortres_provider::provider_core::server_text_generation_prompts::{
    BranchNamePromptInput, PrContentPromptInput, ReviewGuidePromptInput,
};
use ortres_provider::provider_core::server_text_generation_utils::sanitize_thread_title;
use ortres_provider::provider_options::{OptionValue, ProviderOptionSelection};
use pretty_assertions::assert_eq;

use super::fake_cli::{FakeCli, Invocation, Reply, current_directory, environment, fail, services};
use super::*;
use crate::process::node_child_process_spawner::NodeChildProcessSpawner;

const CAPABLE_MODEL: &str = "claude-synthetic-capable";
const COLLIDING_ALIAS: &str = "synthetic-collision";
const STANDARD_MODEL: &str = "claude-synthetic-standard";

/// `SYNTHETIC_CLAUDE_MODEL_CATALOG`.
fn synthetic_catalog() -> ClaudeModelCatalog {
    let effort = json!({
        "id": "effort",
        "label": "Reasoning",
        "type": "select",
        "options": [
            { "id": "low", "label": "Low" },
            { "id": "high", "label": "High", "isDefault": true },
            { "id": "max", "label": "Max" },
            { "id": "ultrathink", "label": "Ultrathink" },
        ],
        "promptInjectedValues": ["ultrathink"],
    });
    let context_window = json!({
        "id": "contextWindow",
        "label": "Context Window",
        "type": "select",
        "options": [
            { "id": "standard", "label": "Standard" },
            { "id": "expanded", "label": "Expanded", "isDefault": true },
        ],
    });
    let runtime = json!({
        "effortMap": { "ultrathink": null },
        "modelSuffixes": { "contextWindow": { "expanded": "[expanded]" } },
        "contextWindowTokens": { "standard": 200_000, "expanded": 1_000_000 },
    });
    serde_json::from_value(json!({
        "models": [
            {
                "model": {
                    "slug": CAPABLE_MODEL,
                    "name": "Claude Synthetic Capable",
                    "aliases": [COLLIDING_ALIAS],
                    "isCustom": false,
                    "capabilities": {
                        "optionDescriptors": [
                            effort,
                            { "id": "fastMode", "label": "Fast Mode", "type": "boolean" },
                            context_window,
                        ],
                    },
                },
                "runtime": runtime,
                "compatibility": {},
            },
            {
                "model": {
                    "slug": STANDARD_MODEL,
                    "name": "Claude Synthetic Standard",
                    "isCustom": false,
                    "capabilities": { "optionDescriptors": [effort, context_window] },
                },
                "runtime": runtime,
                "compatibility": {},
            },
        ],
    }))
    .unwrap()
}

/// `withFakeClaudeEnv`'s input; `None` and `false` leave a check out.
#[derive(Clone, Default)]
struct Fake {
    output: String,
    rejects_no_session_persistence: bool,
    exit_code: i32,
    stderr: Option<&'static str>,
    args_must_contain: Option<String>,
    expected_tools: &'static str,
    args_must_not_contain: Option<&'static str>,
    stdin_must_contain: Option<&'static str>,
    image_rejection: Option<&'static str>,
    image_attempts: Arc<AtomicUsize>,
    config_dir_must_be: Option<String>,
    cwd_must_not_be: Option<String>,
    settings_log: Arc<Mutex<Option<Value>>>,
    home_path: String,
    launch_args: String,
    custom_models: Value,
}

/// `ClaudeTextGeneration.fixture.mjs`.
fn run_fixture(fake: &Fake, run: &Invocation, stdin: &str) -> Reply {
    let has = |arg: &str| run.args.iter().any(|candidate| candidate == arg);
    let args = run.args.join(" ");
    if run.value_after("--permission-mode") != Some("dontAsk") {
        return fail("text generation must deny permission prompts", 12);
    }
    if run.value_after("--tools") != Some(fake.expected_tools) {
        return fail("text generation did not receive the expected tool set", 6);
    }
    if has("--dangerously-skip-permissions") {
        return fail("text generation must not bypass permissions", 7);
    }
    if !has("--disable-slash-commands") {
        return fail("text generation must disable skills", 8);
    }
    if !has("--strict-mcp-config") {
        return fail("text generation must not load configured MCP servers", 9);
    }
    if fake.rejects_no_session_persistence {
        if has("--no-session-persistence") {
            return fail("error: unknown option '--no-session-persistence'", 1);
        }
    } else if !has("--no-session-persistence") {
        return fail("text generation must not save a resumable session", 16);
    }
    let settings = run.value_after("--settings").unwrap_or("{}");
    let settings = if settings.starts_with('{') {
        settings.to_string()
    } else {
        std::fs::read_to_string(settings).unwrap()
    };
    let settings: Value = serde_json::from_str(&settings).unwrap();
    if settings.get("disableAllHooks") != Some(&Value::Bool(true)) {
        return fail("text generation must disable hooks", 10);
    }
    *fake.settings_log.lock().unwrap() = Some(settings);
    let real = |path: &str| std::fs::canonicalize(path).unwrap();
    if fake
        .cwd_must_not_be
        .as_deref()
        .is_some_and(|cwd| real(&run.cwd) == real(cwd))
    {
        return fail("text generation ran in the project directory", 11);
    }
    if fake
        .args_must_contain
        .as_deref()
        .is_some_and(|expected| !args.contains(expected))
    {
        return fail(&format!("args missing expected content: {args}"), 2);
    }
    if fake
        .args_must_not_contain
        .is_some_and(|forbidden| args.contains(forbidden))
    {
        return fail("args contained forbidden content", 3);
    }
    if fake
        .stdin_must_contain
        .is_some_and(|expected| !stdin.contains(expected))
    {
        return fail("stdin missing expected content", 4);
    }
    if let Some(rejection) = fake.image_rejection
        && stdin.contains(r#""type":"image""#)
    {
        fake.image_attempts.fetch_add(1, Ordering::SeqCst);
        let result = json!({
            "type": "result",
            "subtype": "success",
            "is_error": true,
            "api_error_status": 400,
            "result": format!("API Error: 400 {rejection}"),
        });
        return Reply {
            stdout: format!("{result}\n"),
            exit_code: 1,
            ..Reply::default()
        };
    }
    if let Some(expected) = &fake.config_dir_must_be
        && run.env.get("CLAUDE_CONFIG_DIR") != Some(expected)
    {
        return fail(
            &format!(
                "CLAUDE_CONFIG_DIR was {:?}",
                run.env.get("CLAUDE_CONFIG_DIR")
            ),
            5,
        );
    }
    Reply {
        stdout: fake.output.clone(),
        stderr: fake
            .stderr
            .map(|stderr| format!("{stderr}\n"))
            .unwrap_or_default(),
        exit_code: fake.exit_code,
    }
}

fn generation_in(fake: Fake, attachments_dir: &str) -> ProviderTextGeneration {
    let settings = ClaudeTextGenerationSettings {
        claude: ClaudeSettings {
            binary_path: "claude".to_string(),
            home_path: fake.home_path.clone(),
        },
        launch_args: fake.launch_args.clone(),
        custom_models: fake.custom_models.clone(),
    };
    let cli = FakeCli::new(Arc::new(move |run, stdin| {
        Some(run_fixture(&fake, run, stdin))
    }));
    make_claude_text_generation(
        settings,
        Some(environment()),
        Some(Arc::new(|| Box::pin(async { synthetic_catalog() }))),
        None,
        services(cli, attachments_dir),
    )
}

fn generation(fake: Fake) -> ProviderTextGeneration {
    generation_in(fake, "")
}

fn selection(model: &str) -> ModelSelection {
    ModelSelection {
        instance_id: "claudeAgent".to_string(),
        model: model.to_string(),
        options: None,
    }
}

fn title_input(message: &str) -> ThreadTitlePromptInput {
    ThreadTitlePromptInput {
        linked_context: None,
        message: message.to_string(),
        project_title: None,
        previous_title: None,
        fork_source: None,
        attachments: None,
        instructions: None,
    }
}

async fn title_of(
    fake: Fake,
    input: ThreadTitlePromptInput,
) -> Result<String, TextGenerationError> {
    generation(fake)
        .generate_thread_title(&current_directory(), &selection(STANDARD_MODEL), input)
        .await
        .map(|generated| generated.title)
}

fn output(structured_output: Value) -> String {
    json!({ "structured_output": structured_output }).to_string()
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn review_guide() -> ReviewGuidePromptInput {
    ReviewGuidePromptInput {
        number: 12,
        title: "Review a change".to_string(),
        description: String::new(),
        base_branch: "main".to_string(),
        base_commit: "base".to_string(),
        settled_review: String::new(),
        instructions: None,
        stack: None,
    }
}

#[tokio::test]
async fn reads_a_relative_settings_path_for_a_review_guide_from_the_project_folder() {
    let root = tempfile::tempdir().unwrap();
    let (project, checkout) = (root.path().join("project"), root.path().join("checkout"));
    for (directory, origin) in [(&project, "project"), (&checkout, "checkout")] {
        std::fs::create_dir(directory).unwrap();
        std::fs::write(
            directory.join("claude.json"),
            json!({ "env": { "ORIGIN": origin } }).to_string(),
        )
        .unwrap();
    }
    let fake = Fake {
        output: output(json!({ "stops": [] })),
        expected_tools: "Read,Grep,Glob,Bash",
        home_path: text(&root.path().join("home")),
        launch_args: "--settings claude.json".to_string(),
        ..Fake::default()
    };
    let settings_log = Arc::clone(&fake.settings_log);
    generation(fake)
        .generate_review_guide(
            &text(&checkout),
            &text(&project),
            &selection(CAPABLE_MODEL),
            review_guide(),
        )
        .await
        .unwrap();
    assert_eq!(
        settings_log.lock().unwrap().take(),
        Some(json!({ "env": { "ORIGIN": "project" }, "disableAllHooks": true }))
    );
}

#[tokio::test]
async fn gives_a_review_guide_the_users_settings_without_their_pre_approved_tools() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        home.path().join("settings.json"),
        json!({
            "env": { "ENDPOINT": "user", "SHARED": "user" },
            "permissions": { "allow": ["Bash(touch:*)"], "deny": ["Read(./private/**)"] },
        })
        .to_string(),
    )
    .unwrap();
    let launch_settings = json!({
        "env": { "SHARED": "launch" },
        "permissions": { "allow": ["Bash(npm test:*)"], "deny": ["Read(./keys/**)"] },
    });
    let fake = Fake {
        output: output(json!({ "stops": [] })),
        // The CLI loads no settings file of its own.
        args_must_contain: Some("--setting-sources  --disable-slash-commands".to_string()),
        args_must_not_contain: Some("ENDPOINT"),
        expected_tools: "Read,Grep,Glob,Bash",
        home_path: text(home.path()),
        launch_args: format!("--settings '{launch_settings}'"),
        ..Fake::default()
    };
    let settings_log = Arc::clone(&fake.settings_log);
    let cwd = current_directory();
    generation(fake)
        .generate_review_guide(&cwd, &cwd, &selection(CAPABLE_MODEL), review_guide())
        .await
        .unwrap();
    assert_eq!(
        settings_log.lock().unwrap().take(),
        Some(json!({
            "env": { "ENDPOINT": "user", "SHARED": "launch" },
            "permissions": { "deny": ["Read(./private/**)", "Read(./keys/**)"] },
            "disableAllHooks": true,
        }))
    );
}

#[tokio::test]
async fn keeps_canonical_capabilities_when_a_custom_model_collides_with_an_alias() {
    let fake = Fake {
        output: output(json!({ "title": "Improve orchestration flow", "body": "Body" })),
        args_must_contain: Some(format!(
            r#"--model {CAPABLE_MODEL}[expanded] --effort max --settings {{"disableAllHooks":true,"fastMode":true}}"#
        )),
        custom_models: json!([COLLIDING_ALIAS]),
        ..Fake::default()
    };
    let option = |id: &str, value| ProviderOptionSelection {
        id: id.to_string(),
        value,
    };
    let generated = generation(fake)
        .generate_pr_content(
            &current_directory(),
            &ModelSelection {
                options: Some(vec![
                    option("effort", OptionValue::String("max".to_string())),
                    option("fastMode", OptionValue::Bool(true)),
                ]),
                ..selection(CAPABLE_MODEL)
            },
            PrContentPromptInput {
                base_branch: "main".to_string(),
                head_branch: "feature/claude-effect".to_string(),
                commit_summary: "Improve orchestration".to_string(),
                diff_summary: "1 file changed".to_string(),
                diff_patch: "diff --git a/README.md b/README.md".to_string(),
                change_request_template: None,
                thread_context: None,
                produced_by: None,
                policy: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(generated.title, "Improve orchestration flow");
}

#[tokio::test]
async fn generates_titles_outside_the_project_with_tools_skills_and_hooks_disabled() {
    let fake = Fake {
        output: output(json!({
            "title": "  \"Reconnect failures after restart because the session state does not recover\"  ",
        })),
        cwd_must_not_be: Some(current_directory()),
        stdin_must_contain: Some("/call-script"),
        ..Fake::default()
    };
    assert_eq!(
        title_of(fake, title_input("/call-script")).await,
        Ok(sanitize_thread_title(
            "\"Reconnect failures after restart because the session state does not recover\""
        ))
    );
}

#[tokio::test]
async fn sends_thread_title_instructions_to_the_provider_prompt() {
    let fake = Fake {
        output: output(json!({ "title": "Reconnect failures" })),
        stdin_must_contain: Some("Title instructions from the user:\nUse two to four words."),
        ..Fake::default()
    };
    let input = ThreadTitlePromptInput {
        instructions: Some("Use two to four words.".to_string()),
        ..title_input("Investigate reconnect failures")
    };
    assert_eq!(
        title_of(fake, input).await,
        Ok("Reconnect failures".to_string())
    );
}

fn branch_input(attachment_id: &str) -> BranchNamePromptInput {
    BranchNamePromptInput {
        naming: None,
        message: "fix this".to_string(),
        attachments: Some(vec![json!({
            "type": "image",
            "id": attachment_id,
            "name": "screen.png",
            "mimeType": "image/png",
            "sizeBytes": 5,
        })]),
        policy: None,
    }
}

#[tokio::test]
async fn sends_image_attachments_to_claude_not_only_their_metadata() {
    let attachments = tempfile::tempdir().unwrap();
    std::fs::write(
        attachments.path().join("thread-1-claude-attachment.png"),
        "hello",
    )
    .unwrap();
    let fake = Fake {
        output: output(json!({ "branch": "fix/login-button" })),
        stdin_must_contain: Some("aGVsbG8="),
        ..Fake::default()
    };
    generation_in(fake, &text(attachments.path()))
        .generate_branch_name(
            &current_directory(),
            &selection(STANDARD_MODEL),
            branch_input("thread-1-claude-attachment"),
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn still_generates_text_when_images_are_rejected() {
    for (rejection, image_attempts) in [
        // A model that cannot take images is remembered, so later calls go straight to text only.
        ("Image inputs are not supported by this model", 1),
        // A rejection of this request's images says nothing about the model.
        (
            "At least one of the image dimensions exceed max allowed size for many-image requests: 2000 pixels",
            2,
        ),
    ] {
        let attachments = tempfile::tempdir().unwrap();
        let attachment_id = "thread-1-claude-text-only-attachment";
        std::fs::write(
            attachments.path().join(format!("{attachment_id}.png")),
            "hello",
        )
        .unwrap();
        let fake = Fake {
            output: output(json!({ "branch": "fix/login-button" })),
            image_rejection: Some(rejection),
            ..Fake::default()
        };
        let attempts = Arc::clone(&fake.image_attempts);
        let generation = generation_in(fake, &text(attachments.path()));
        for _ in 0..2 {
            let branch = generation
                .generate_branch_name(
                    &current_directory(),
                    &selection(STANDARD_MODEL),
                    branch_input(attachment_id),
                )
                .await;
            assert_eq!(branch, Ok("fix/login-button".to_string()));
        }
        assert_eq!(
            attempts.load(Ordering::SeqCst),
            image_attempts,
            "{rejection}"
        );
    }
}

#[tokio::test]
async fn runs_with_the_configured_claude_config_dir() {
    let config_dir = text(&Path::new(&current_directory()).join(".claude-work-test"));
    let fake = Fake {
        output: output(json!({ "title": "Use Claude home" })),
        config_dir_must_be: Some(config_dir.clone()),
        home_path: config_dir,
        ..Fake::default()
    };
    assert_eq!(
        title_of(fake, title_input("thread title")).await,
        Ok(sanitize_thread_title("Use Claude home"))
    );
}

#[tokio::test]
async fn passes_settings_from_the_instance_launch_args() {
    let fake = Fake {
        output: output(json!({ "title": "Use instance settings" })),
        args_must_contain: Some(
            r#""env":{"ANTHROPIC_VERTEX_PROJECT_ID":"vertex-project-a"}"#.to_string(),
        ),
        launch_args: r#"--settings '{"env":{"ANTHROPIC_VERTEX_PROJECT_ID":"vertex-project-a"}}'"#
            .to_string(),
        ..Fake::default()
    };
    assert_eq!(
        title_of(fake, title_input("thread title")).await,
        Ok(sanitize_thread_title("Use instance settings"))
    );
}

#[tokio::test]
async fn retries_without_no_session_persistence_when_the_cli_rejects_it() {
    let fake = Fake {
        output: output(json!({ "title": "Reconnect failures" })),
        rejects_no_session_persistence: true,
        ..Fake::default()
    };
    assert_eq!(
        title_of(fake, title_input("Investigate reconnect failures")).await,
        Ok("Reconnect failures".to_string())
    );
}

#[tokio::test]
async fn unwraps_a_json_title_in_normal_and_verbose_output() {
    let result = json!({
        "type": "result",
        "structured_output": { "title": r#"{"title": "Refresh ev-stg APP ASG instances"}"# },
    });
    for output in [result.clone(), json!([result])] {
        let fake = Fake {
            output: output.to_string(),
            ..Fake::default()
        };
        assert_eq!(
            title_of(fake, title_input("Refresh ev-stg APP ASG instances")).await,
            Ok("Refresh ev-stg APP ASG instances".to_string())
        );
    }
}

#[tokio::test]
async fn reads_the_result_from_verbose_output_when_generating_and_regenerating_a_title() {
    for previous_title in [None, Some("Old thread title".to_string())] {
        let fake = Fake {
            output: json!([
                { "type": "system", "subtype": "init" },
                { "type": "assistant", "message": { "content": [] } },
                { "type": "user", "message": { "content": [] } },
                { "type": "rate_limit_event" },
                {
                    "type": "result",
                    "subtype": "success",
                    "result": r#"{"title":"Refresh ev-stg APP ASG Instances"}"#,
                    "structured_output": { "title": "Refresh ev-stg APP ASG Instances" },
                },
            ])
            .to_string(),
            ..Fake::default()
        };
        let input = ThreadTitlePromptInput {
            previous_title,
            ..title_input("Refresh ev-stg APP ASG instances")
        };
        assert_eq!(
            title_of(fake, input).await,
            Ok("Refresh ev-stg APP ASG Instances".to_string())
        );
    }
}

#[tokio::test]
async fn rejects_verbose_output_without_a_valid_result() {
    for (label, output) in [
        ("empty message array", json!([])),
        (
            "missing result",
            json!([{ "type": "assistant", "structured_output": { "title": "Not a result" } }]),
        ),
        (
            "invalid title",
            json!([{ "type": "result", "structured_output": { "title": 42 } }]),
        ),
        (
            "final result without structured output",
            json!([
                { "type": "result", "structured_output": { "title": "Earlier result" } },
                { "type": "result", "subtype": "error_max_structured_output_retries" },
            ]),
        ),
    ] {
        let fake = Fake {
            output: output.to_string(),
            ..Fake::default()
        };
        let error = title_of(fake, title_input("Name this thread"))
            .await
            .unwrap_err();
        assert_eq!(
            error.detail, "Claude returned invalid structured output.",
            "{label}"
        );
    }
}

const API_ERROR: &str = "API Error: 400 Model blocked by guardrail: 4 endpoints excluded";
const WRAPPER_NOTICE: &str = "Using the OpenRouter credential from the global credential file.";
const STRUCTURED_OUTPUT_ERROR: &str = "Failed to provide valid structured output after 5 attempts";

fn structured_output_failure() -> Value {
    json!({
        "type": "result",
        "subtype": "error_max_structured_output_retries",
        "is_error": true,
        "errors": [STRUCTURED_OUTPUT_ERROR],
    })
}

async fn failure_detail(output: String, stderr: Option<&'static str>) -> String {
    let fake = Fake {
        output,
        stderr,
        exit_code: 1,
        ..Fake::default()
    };
    title_of(fake, title_input("Name this thread"))
        .await
        .unwrap_err()
        .detail
}

#[tokio::test]
async fn reports_the_best_error_when_the_cli_fails() {
    let init = json!({ "type": "system", "subtype": "init" });
    for (label, output, expected) in [
        (
            "the errors list of a result with no result text",
            structured_output_failure().to_string(),
            STRUCTURED_OUTPUT_ERROR,
        ),
        (
            "the errors list from verbose output",
            json!([init, structured_output_failure()]).to_string(),
            STRUCTURED_OUTPUT_ERROR,
        ),
        (
            "the errors list without CLI diagnostics",
            json!({
                "type": "result",
                "subtype": "error_during_execution",
                "is_error": true,
                "errors": ["[ede_diagnostic] result_type=user last_content_type=n/a", API_ERROR],
            })
            .to_string(),
            API_ERROR,
        ),
        (
            "the stdout error over a stderr notice",
            json!({ "is_error": true, "api_error_status": 400, "result": API_ERROR }).to_string(),
            API_ERROR,
        ),
        (
            "the verbose stdout error over a stderr notice",
            json!([
                init,
                { "type": "result", "is_error": true, "result": API_ERROR },
                { "type": "result", "is_error": true, "result": " " },
            ])
            .to_string(),
            API_ERROR,
        ),
        (
            "stderr when stdout has no error",
            "not json".to_string(),
            WRAPPER_NOTICE,
        ),
        (
            "a stdout error naming --no-session-persistence without retrying",
            json!({
                "is_error": true,
                "result": "error: unknown option '--no-session-persistence'",
            })
            .to_string(),
            "error: unknown option '--no-session-persistence'",
        ),
    ] {
        assert_eq!(
            failure_detail(output, Some(WRAPPER_NOTICE)).await,
            format!("Claude CLI command failed: {expected}"),
            "{label}"
        );
    }
}

#[tokio::test]
async fn does_not_report_the_raw_result_json_when_a_failed_run_writes_nothing_to_stderr() {
    assert_eq!(
        failure_detail(structured_output_failure().to_string(), None).await,
        format!("Claude CLI command failed: {STRUCTURED_OUTPUT_ERROR}")
    );
}

#[test]
fn encodes_base64_with_padding() {
    for (input, expected) in [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v")] {
        assert_eq!(base64_encode(input.as_bytes()), expected);
    }
}

#[tokio::test]
async fn names_a_missing_claude_cli() {
    let cause = json!({
        "reason": { "_tag": "NotFound", "module": "ChildProcess" },
        "message": "NotFound: ChildProcess.spawn (claude -p): missing",
    });
    let error = cli_failure(
        "claude",
        Operation::GenerateThreadTitle,
        process_failure_message("claude", &cause),
        "Failed to spawn Claude CLI process",
    );
    assert_eq!(
        error.detail,
        "Claude CLI (`claude`) is required but not available on PATH."
    );
    let cause = json!({
        "reason": { "_tag": "NotFound", "module": "FileSystem" },
        "message": "NotFound: FileSystem.access (/gone)",
    });
    assert_eq!(
        process_failure_message("claude", &cause),
        "NotFound: FileSystem.access (/gone)"
    );
}

/// A real `claude` executable: it keeps what it reads, prints `reply.json` and runs `end`.
fn write_cli_script(directory: &Path, unix_end: &str, windows_end: &str) -> String {
    let (name, script) = if cfg!(windows) {
        (
            "claude.cmd",
            format!(
                "@echo off\r\nfindstr \"^\" > \"%~dp0stdin.txt\"\r\ntype \"%~dp0reply.json\"\r\n{windows_end}\r\n"
            ),
        )
    } else {
        (
            "claude",
            format!(
                "#!/bin/sh\ndirectory=$(dirname \"$0\")\ncat > \"$directory/stdin.txt\"\ncat \"$directory/reply.json\"\n{unix_end}\n"
            ),
        )
    };
    let path = directory.join(name);
    crate::test_program::write_program(&path, script);
    path.to_string_lossy().into_owned()
}

async fn title_from_script(
    directory: &Path,
    binary_path: String,
) -> Result<String, TextGenerationError> {
    let settings = ClaudeTextGenerationSettings {
        claude: ClaudeSettings {
            binary_path,
            home_path: directory.join("home").to_string_lossy().into_owned(),
        },
        launch_args: String::new(),
        custom_models: Value::Null,
    };
    let services = CliTextGenerationServices {
        spawner: Arc::new(NodeChildProcessSpawner::default()),
        ..services(FakeCli::new(Arc::new(|_, _| None)), "")
    };
    make_claude_text_generation(
        settings,
        None,
        Some(Arc::new(|| Box::pin(async { synthetic_catalog() }))),
        None,
        services,
    )
    .generate_thread_title(
        &current_directory(),
        &selection(STANDARD_MODEL),
        title_input("Name the script run"),
    )
    .await
    .map(|generated| generated.title)
}

#[tokio::test]
async fn generates_a_title_through_a_real_script() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(
        directory.path().join("reply.json"),
        output(json!({ "title": "Real script title" })),
    )
    .unwrap();
    let binary = write_cli_script(directory.path(), "exit 0", "exit /b 0");

    assert_eq!(
        title_from_script(directory.path(), binary).await,
        Ok("Real script title".to_string())
    );
    let prompt = std::fs::read_to_string(directory.path().join("stdin.txt")).unwrap();
    assert!(prompt.contains("Name the script run"), "{prompt}");
}

#[tokio::test]
async fn reports_the_stderr_and_exit_code_of_a_real_script() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(directory.path().join("reply.json"), "not json").unwrap();
    let binary = write_cli_script(
        directory.path(),
        "echo 'script failed' >&2\nexit 3",
        "echo script failed>&2\r\nexit /b 3",
    );

    assert_eq!(
        title_from_script(directory.path(), binary)
            .await
            .unwrap_err()
            .detail,
        "Claude CLI command failed: script failed"
    );
}
