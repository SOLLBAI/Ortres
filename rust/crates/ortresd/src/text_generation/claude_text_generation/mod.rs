#![allow(dead_code)]

//! Text generation through `claude -p`, ported from
//! `apps/server/src/textGeneration/ClaudeTextGeneration.ts`.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures::StreamExt as _;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use ortres_provider::claude_catalog_effort::{
    get_claude_catalog_model_capabilities, resolve_claude_catalog_api_model_id,
    resolve_claude_catalog_effort,
};
use ortres_provider::claude_catalog_scope::scope_claude_model_catalog;
use ortres_provider::claude_model_catalog::{
    ClaudeModelCatalog, normalize_claude_catalog_effort, resolve_claude_model_slug,
};
use ortres_provider::claude_query_runner::read_claude_launch_arg_settings;
use ortres_provider::provider_core::server_text_generation_operations::{
    BranchNames, Operation, ProviderTextGeneration, Request, decode_json_reply, from_runner,
};
use ortres_provider::provider_core::server_text_generation_utils::{
    TextGenerationError, normalize_cli_error,
};
use ortres_provider::provider_options::{
    ModelSelection, ProviderOptionDescriptor, get_model_selection_boolean_option_value,
    get_model_selection_string_option_value, get_provider_option_descriptors,
};
use ortres_shared::host_process::home_directory;
use ortres_shared::js_text::js_trim;
use ortres_shared::shell::resolve_command_path::{SpawnCommandOptions, resolve_spawn_command};
use ortres_shared::r#struct::deep_merge;
use serde_json::{Map, Value, json};

use crate::claude_model_options::bundled_claude_model_catalog;
use crate::process_runner::{ChildProcessHandle, ChildProcessSpawner};
use crate::provider::drivers::claude_home::{
    ClaudeSettings, HostEnvironment, has_claude_managed_mcp_config, make_claude_environment,
};
use crate::provider::drivers::claude_skills::resolve_claude_config_dir_path::read_claude_user_settings;
use crate::provider::user_input_attachments::{ChatAttachment, resolve_attachment_path};

const CLAUDE_TIMEOUT_MS: u64 = 180_000;
/// `--tools` takes bare names; patterns go in the allow list.
const CLAUDE_INVESTIGATION_TOOLS: &str = "Read,Grep,Glob,Bash";
/// In dontAsk mode every call outside this list, Bash included, is refused;
/// `investigation_settings` keeps settings from adding to it.
const CLAUDE_INVESTIGATION_ALLOWED: &str =
    "Read,Grep,Glob,Bash(git diff:*),Bash(git log:*),Bash(git show:*)";
/// Denies override allows; block git --output/-o because allowed trailing args can otherwise write
/// anywhere.
const CLAUDE_INVESTIGATION_DENIED: &str = "Bash(git * --output*),Bash(git * -o *)";
const FORCE_KILL_AFTER_MS: u64 = 1_000;

const NO_SESSION_PERSISTENCE: &str = "--no-session-persistence";
/// Claude Code before 2.0.63 exits with this on stderr; those runs retry without the flag.
const NO_SESSION_PERSISTENCE_REJECTED: &str = "error: unknown option '--no-session-persistence'";

/// Settings for an investigation, which runs with `--setting-sources ""`: the user's settings file
/// and the launch argument's settings as Claude Code would merge them, keeping from `permissions`
/// only the deny rules. Allow rules, extra directories and a default mode would approve calls
/// beyond the investigation's own list.
fn investigation_settings(
    user_settings: Option<Map<String, Value>>,
    launch_arg_settings: Option<Map<String, Value>>,
) -> Map<String, Value> {
    let mut deny: Vec<Value> = Vec::new();
    for source in [&user_settings, &launch_arg_settings].into_iter().flatten() {
        let rules = source
            .get("permissions")
            .and_then(|permissions| permissions.get("deny"))
            .and_then(Value::as_array);
        for rule in rules.into_iter().flatten() {
            if !deny.contains(rule) {
                deny.push(rule.clone());
            }
        }
    }
    let merged = deep_merge(
        Value::Object(user_settings.unwrap_or_default()),
        Value::Object(launch_arg_settings.unwrap_or_default()),
    );
    let mut settings = match merged {
        Value::Object(settings) => settings,
        _ => Map::new(),
    };
    settings.shift_remove("permissions");
    if !deny.is_empty() {
        settings.insert("permissions".to_string(), json!({ "deny": deny }));
    }
    settings
}

/// `IMAGES_UNSUPPORTED`: only a rejection of images as such marks a model text-only, not a size or
/// count limit.
fn images_unsupported(failure: &str) -> bool {
    failure.to_lowercase().split('\n').any(|line| {
        line.contains("image") && (line.contains("not support") || line.contains("unsupported"))
    })
}

/// `decodeClaudeOutput`, then the result's `structured_output`. The outer error is output that is
/// neither an envelope nor a list of messages.
fn decode_claude_output(stdout: &str) -> Result<Option<Value>, String> {
    let unexpected = || "the output is neither a result nor a list of messages".to_string();
    match serde_json::from_str::<Value>(stdout).map_err(|error| error.to_string())? {
        Value::Object(mut envelope) => envelope
            .shift_remove("structured_output")
            .map(Some)
            .ok_or_else(unexpected),
        Value::Array(messages) => {
            let kinds = messages
                .iter()
                .map(|message| message.get("type").and_then(Value::as_str))
                .collect::<Option<Vec<_>>>()
                .ok_or_else(unexpected)?;
            Ok(kinds
                .iter()
                .rposition(|kind| *kind == "result")
                .and_then(|index| messages[index].get("structured_output").cloned()))
        }
        _ => Err(unexpected()),
    }
}

/// A `ClaudeErrorResult`'s text, or `None` for any other message. Only `success` results carry
/// `result`; error subtypes such as error_max_structured_output_retries report through `errors`
/// instead.
fn error_result_text(message: &Value) -> Option<String> {
    if message.get("is_error") != Some(&Value::Bool(true)) {
        return None;
    }
    let result = match message.get("result") {
        None => None,
        Some(result) => Some(result.as_str()?),
    };
    let errors = match message.get("errors") {
        None => None,
        Some(errors) => Some(
            errors
                .as_array()?
                .iter()
                .map(Value::as_str)
                .collect::<Option<Vec<_>>>()?,
        ),
    };
    let text = match (result, errors) {
        (Some(result), _) => result.to_string(),
        // error_during_execution mixes CLI diagnostics into the list.
        (None, Some(errors)) => errors
            .into_iter()
            .filter(|error| !error.starts_with("[ede_diagnostic]"))
            .collect::<Vec<_>>()
            .join("\n"),
        (None, None) => String::new(),
    };
    Some(js_trim(&text).to_string())
}

/// Claude reports JSON errors on stdout; stderr may contain only wrapper notices.
fn claude_error_result(stdout: &str) -> Option<String> {
    let messages = match serde_json::from_str::<Value>(stdout).ok()? {
        Value::Array(messages) => messages,
        output => vec![output],
    };
    messages
        .iter()
        .filter_map(error_result_text)
        .rfind(|result| !result.is_empty())
}

/// A failure of the spawner or the file system, as `normalize_cli_error` reads it.
#[derive(Debug)]
struct CliFailure(String);

impl fmt::Display for CliFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for CliFailure {}

fn cli_failure(
    cli_name: &str,
    operation: Operation,
    message: String,
    fallback: &str,
) -> TextGenerationError {
    normalize_cli_error(
        cli_name,
        operation.as_str(),
        Some(&CliFailure(message)),
        fallback,
    )
}

/// A process failure's message. Node words a missing command as `spawn <command> ENOENT`, which
/// `normalize_cli_error` looks for; the Rust spawner reports it as the tag `NotFound`.
fn process_failure_message(cli_name: &str, cause: &Value) -> String {
    let message = cause
        .get("message")
        .and_then(Value::as_str)
        .map_or_else(|| cause.to_string(), str::to_string);
    let reason = &cause["reason"];
    if reason["_tag"] == "NotFound" && reason["module"] == "ChildProcess" {
        format!("{message}: spawn {cli_name} ENOENT")
    } else {
        message
    }
}

pub(super) fn text_generation_error(
    operation: Operation,
    detail: impl Into<String>,
    cause: Option<String>,
) -> TextGenerationError {
    TextGenerationError {
        operation: operation.as_str().to_string(),
        detail: detail.into(),
        cause,
    }
}

/// `readStreamAsString`, with `TextDecoder`'s replacement of bad bytes and dropped BOM.
pub(super) async fn read_stream_as_string(
    mut stream: BoxStream<'static, Result<Vec<u8>, Value>>,
) -> Result<String, Value> {
    let mut bytes = Vec::new();
    while let Some(chunk) = stream.next().await {
        bytes.extend(chunk?);
    }
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
    Ok(String::from_utf8_lossy(bytes).into_owned())
}

/// The command line of one CLI run.
pub(super) struct CliCommand {
    pub binary: String,
    pub args: Vec<String>,
    pub cwd: String,
    /// The environment the binary is looked up in.
    pub lookup_env: HashMap<String, String>,
    pub env: HashMap<String, String>,
}

pub(super) struct CliOutput {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: i32,
}

pub(super) async fn spawn_cli(
    spawner: &Arc<dyn ChildProcessSpawner>,
    command: CliCommand,
) -> Result<Arc<dyn ChildProcessHandle>, Value> {
    let resolved = resolve_spawn_command(
        &command.binary,
        &command.args,
        &SpawnCommandOptions {
            env: Some(command.lookup_env),
            ..SpawnCommandOptions::default()
        },
    );
    spawner
        .spawn(
            resolved.command,
            resolved.args,
            Some(command.cwd),
            Some(command.env),
            false,
            resolved.shell,
            FORCE_KILL_AFTER_MS,
        )
        .await
}

/// Runs a CLI with `stdin` and collects what it prints. Dropping the future ends the process.
pub(super) async fn run_cli(
    spawner: &Arc<dyn ChildProcessSpawner>,
    cli_name: &str,
    operation: Operation,
    command: CliCommand,
    stdin: String,
) -> Result<CliOutput, TextGenerationError> {
    let label = match cli_name {
        "claude" => "Claude",
        _ => "Codex",
    };
    let failed = |cause: Value, fallback: &str| {
        cli_failure(
            cli_name,
            operation,
            process_failure_message(cli_name, &cause),
            fallback,
        )
    };
    let child = spawn_cli(spawner, command)
        .await
        .map_err(|cause| failed(cause, &format!("Failed to spawn {label} CLI process")))?;
    let read = |stream| async {
        read_stream_as_string(stream)
            .await
            .map_err(|cause| failed(cause, "Failed to collect process output"))
    };
    let output = futures::future::try_join3(read(child.stdout()), read(child.stderr()), async {
        child
            .exit_code()
            .await
            .map_err(|cause| failed(cause, &format!("Failed to read {label} CLI exit code")))
    });
    tokio::pin!(output);
    // A CLI may exit without reading its input, so the write neither fails nor outlives the run.
    let write = child.write_stdin(stdin.into_bytes());
    tokio::pin!(write);
    let mut writing = true;
    let (stdout, stderr, exit_code) = loop {
        tokio::select! {
            output = &mut output => break output?,
            _ = &mut write, if writing => writing = false,
        }
    };
    Ok(CliOutput {
        stdout,
        stderr,
        exit_code,
    })
}

/// The `ClaudeSettings` fields text generation reads.
#[derive(Debug, Clone, Default)]
pub struct ClaudeTextGenerationSettings {
    pub claude: ClaudeSettings,
    pub launch_args: String,
    /// The raw `customModels` setting.
    pub custom_models: Value,
}

/// `modelCatalog`.
pub type ClaudeModelCatalogSource =
    Arc<dyn Fn() -> BoxFuture<'static, ClaudeModelCatalog> + Send + Sync>;
/// `routeModelCatalog`: the catalog for one working directory, `None` without one, as the
/// launch's own settings (`None` when the launch names none) leave it.
pub type RouteClaudeModelCatalog = Arc<
    dyn Fn(
            ClaudeModelCatalog,
            Option<String>,
            Option<Value>,
        ) -> BoxFuture<'static, ClaudeModelCatalog>
        + Send
        + Sync,
>;

/// The services a CLI text generator uses.
#[derive(Clone)]
pub struct CliTextGenerationServices {
    pub spawner: Arc<dyn ChildProcessSpawner>,
    /// `ServerConfig.attachmentsDir`.
    pub attachments_dir: String,
    pub branch_names: Arc<dyn BranchNames>,
}

struct ClaudeTextGeneration {
    settings: ClaudeTextGenerationSettings,
    environment: HashMap<String, String>,
    model_catalog: Option<ClaudeModelCatalogSource>,
    route_model_catalog: Option<RouteClaudeModelCatalog>,
    services: CliTextGenerationServices,
    /// Models that failed with images and then succeeded without them; later runs skip the image
    /// attempt.
    text_only_models: Mutex<HashSet<String>>,
}

/// One prepared `claude -p` run; attempts differ only in `--no-session-persistence` and images.
struct ClaudeRun {
    operation: Operation,
    prompt: String,
    image_stdin: Option<String>,
    working_directory: String,
    json_schema: String,
    api_model_id: String,
    effort: Option<String>,
    settings_argument: String,
    investigate: bool,
}

/// The server's own environment.
pub(super) fn host_environment() -> HostEnvironment {
    std::env::vars_os()
        .map(|(name, value)| {
            (
                name.to_string_lossy().into_owned(),
                value.to_string_lossy().into_owned(),
            )
        })
        .collect()
}

/// `makeClaudeTextGeneration`. Without a `model_catalog` it uses the bundled one, and without an
/// `environment` the server's own.
pub fn make_claude_text_generation(
    settings: ClaudeTextGenerationSettings,
    environment: Option<HostEnvironment>,
    model_catalog: Option<ClaudeModelCatalogSource>,
    route_model_catalog: Option<RouteClaudeModelCatalog>,
    services: CliTextGenerationServices,
) -> ProviderTextGeneration {
    let environment = environment.unwrap_or_else(host_environment);
    let branch_names = Arc::clone(&services.branch_names);
    let generation = Arc::new(ClaudeTextGeneration {
        environment: make_claude_environment(&settings.claude, &environment)
            .into_iter()
            .collect(),
        settings,
        model_catalog,
        route_model_catalog,
        services,
        text_only_models: Mutex::new(HashSet::new()),
    });
    from_runner(
        Arc::new(move |request| {
            let generation = Arc::clone(&generation);
            Box::pin(async move { generation.run_claude_json(request).await })
        }),
        branch_names,
    )
}

fn base64_encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut encoded = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let group = (0..3).fold(0_u32, |group, index| {
            group << 8 | u32::from(chunk.get(index).copied().unwrap_or(0))
        });
        for index in 0..4 {
            encoded.push(if index <= chunk.len() {
                char::from(ALPHABET[(group >> (18 - 6 * index) & 63) as usize])
            } else {
                '='
            });
        }
    }
    encoded
}

/// The request's image attachments that are on disk, as attachment and path.
pub(super) fn image_attachment_paths(
    attachments_dir: &str,
    attachments: Option<&[Value]>,
) -> Vec<(ChatAttachment, String)> {
    attachments
        .unwrap_or_default()
        .iter()
        .filter_map(|attachment| serde_json::from_value::<ChatAttachment>(attachment.clone()).ok())
        .filter(|attachment| attachment.attachment_type == "image")
        .filter_map(|attachment| {
            let path = resolve_attachment_path(attachments_dir, &attachment)?;
            Some((attachment, path))
        })
        .collect()
}

impl ClaudeTextGeneration {
    async fn catalog(&self, working_directory: &str) -> ClaudeModelCatalog {
        let catalog = match &self.model_catalog {
            Some(model_catalog) => model_catalog().await,
            None => serde_json::from_value(bundled_claude_model_catalog())
                .unwrap_or_else(|_| ClaudeModelCatalog { models: Vec::new() }),
        };
        let scoped = scope_claude_model_catalog(&catalog, &self.settings.custom_models);
        match &self.route_model_catalog {
            Some(route) => route(scoped, Some(working_directory.to_string()), None).await,
            None => scoped,
        }
    }

    async fn read_image_blocks(&self, attachments: Option<&[Value]>) -> Vec<Value> {
        let mut blocks = Vec::new();
        for (attachment, path) in
            image_attachment_paths(&self.services.attachments_dir, attachments)
        {
            let Ok(bytes) = tokio::fs::read(&path).await else {
                continue;
            };
            blocks.push(json!({
                "type": "image",
                "source": {
                    "type": "base64",
                    "media_type": attachment.mime_type,
                    "data": base64_encode(&bytes),
                },
            }));
        }
        blocks
    }

    async fn run_claude_command(
        &self,
        run: &ClaudeRun,
        no_session_persistence: bool,
        with_images: bool,
    ) -> Result<CliOutput, TextGenerationError> {
        let image_stdin = run.image_stdin.as_ref().filter(|_| with_images);
        let stream_json = image_stdin.is_some();
        let mut args: Vec<&str> = vec!["-p"];
        if stream_json {
            args.extend([
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--verbose",
            ]);
        } else {
            args.extend(["--output-format", "json"]);
        }
        args.extend([
            "--json-schema",
            &run.json_schema,
            "--model",
            &run.api_model_id,
        ]);
        if let Some(effort) = &run.effort {
            args.extend(["--effort", effort]);
        }
        args.extend(["--settings", &run.settings_argument]);
        if run.investigate {
            args.extend([
                "--tools",
                CLAUDE_INVESTIGATION_TOOLS,
                "--allowedTools",
                CLAUDE_INVESTIGATION_ALLOWED,
                "--disallowedTools",
                CLAUDE_INVESTIGATION_DENIED,
                "--setting-sources",
                "",
            ]);
        } else {
            args.extend(["--tools", ""]);
        }
        args.push("--disable-slash-commands");
        if no_session_persistence {
            args.push(NO_SESSION_PERSISTENCE);
        }
        // managed-mcp.json already isolates servers and makes Claude reject this flag.
        if !has_claude_managed_mcp_config() {
            args.push("--strict-mcp-config");
        }
        args.extend(["--permission-mode", "dontAsk"]);

        let binary = match self.settings.claude.binary_path.as_str() {
            "" => "claude",
            binary => binary,
        };
        let mut output = run_cli(
            &self.services.spawner,
            "claude",
            run.operation,
            CliCommand {
                binary: binary.to_string(),
                args: args.into_iter().map(str::to_string).collect(),
                cwd: run.working_directory.clone(),
                lookup_env: self.environment.clone(),
                env: self.environment.clone(),
            },
            image_stdin.unwrap_or(&run.prompt).clone(),
        )
        .await?;
        if stream_json {
            // stream-json prints one message per line and ends with the result message.
            output.stdout = js_trim(&output.stdout)
                .rsplit('\n')
                .next()
                .unwrap_or_default()
                .to_string();
        }
        Ok(output)
    }

    async fn run_claude_attempt(
        &self,
        run: &ClaudeRun,
        with_images: bool,
    ) -> Result<CliOutput, TextGenerationError> {
        let output = self.run_claude_command(run, true, with_images).await?;
        if output.exit_code == 0 || !output.stderr.contains(NO_SESSION_PERSISTENCE_REJECTED) {
            return Ok(output);
        }
        self.run_claude_command(run, false, with_images).await
    }

    /// The stdout of the run that succeeded.
    async fn run_claude(&self, run: &ClaudeRun) -> Result<String, TextGenerationError> {
        let mut output = self.run_claude_attempt(run, true).await?;
        if output.exit_code != 0 && run.image_stdin.is_some() {
            // Text-only models (custom models behind Anthropic-compatible endpoints) reject image
            // blocks.
            let image_failure = format!("{}\n{}", output.stdout, output.stderr);
            output = self.run_claude_attempt(run, false).await?;
            if output.exit_code == 0 && images_unsupported(&image_failure) {
                self.text_only_models
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(run.api_model_id.clone());
            }
        }
        if output.exit_code == 0 {
            return Ok(output.stdout);
        }
        let stderr = js_trim(&output.stderr);
        let stdout = js_trim(&output.stdout);
        let detail = claude_error_result(stdout)
            .unwrap_or_else(|| if stderr.is_empty() { stdout } else { stderr }.to_string());
        Err(text_generation_error(
            run.operation,
            if detail.is_empty() {
                format!("Claude CLI command failed with code {}.", output.exit_code)
            } else {
                format!("Claude CLI command failed: {detail}")
            },
            None,
        ))
    }

    /// The `--settings` value's object.
    fn cli_settings(
        &self,
        request: &Request,
        working_directory: &str,
        model_selection: &ModelSelection,
        descriptors: &[ProviderOptionDescriptor],
    ) -> Result<Map<String, Value>, TextGenerationError> {
        let boolean_option = |id: &str| {
            descriptors
                .iter()
                .find(|descriptor| descriptor.id() == id)
                .and_then(|descriptor| match descriptor {
                    ProviderOptionDescriptor::Boolean(descriptor) => Some(descriptor),
                    ProviderOptionDescriptor::Select(_) => None,
                })
        };
        let home = home_directory();
        // The investigated checkout holds the change under review, not the user's files.
        let settings_cwd = request
            .investigate
            .as_ref()
            .map_or(&request.cwd, |investigate| &investigate.project_cwd);
        let launch_arg_settings = read_claude_launch_arg_settings(
            Some(&self.settings.launch_args),
            Some(settings_cwd),
            &home,
        )
        .map_err(|cause| {
            text_generation_error(
                request.operation,
                cause.to_string(),
                Some(cause.to_string()),
            )
        })?;
        let mut settings = if request.investigate.is_some() {
            investigation_settings(
                read_claude_user_settings(
                    &self.settings.claude.home_path,
                    Some(working_directory),
                    &self.environment,
                    &home,
                ),
                launch_arg_settings,
            )
        } else {
            launch_arg_settings.unwrap_or_default()
        };
        settings.insert("disableAllHooks".to_string(), Value::Bool(true));
        // Only a chosen value; otherwise Claude Code's own default applies, as in chat turns.
        if boolean_option("thinking").is_some()
            && let Some(thinking) =
                get_model_selection_boolean_option_value(Some(model_selection), "thinking")
        {
            settings.insert("alwaysThinkingEnabled".to_string(), Value::Bool(thinking));
        }
        if boolean_option("fastMode").and_then(|descriptor| descriptor.current_value) == Some(true)
        {
            settings.insert("fastMode".to_string(), Value::Bool(true));
        }
        if let Some(ultracode) =
            boolean_option("ultracode").and_then(|descriptor| descriptor.current_value)
        {
            settings.insert("ultracode".to_string(), Value::Bool(ultracode));
        }
        Ok(settings)
    }

    async fn run_claude_json(&self, request: Request) -> Result<Value, TextGenerationError> {
        let operation = request.operation;
        let title_directory = if operation == Operation::GenerateThreadTitle {
            let directory = tempfile::Builder::new()
                .prefix("ortres-claude-title-")
                .tempdir()
                .map_err(|cause| {
                    cli_failure(
                        "claude",
                        operation,
                        cause.to_string(),
                        "Failed to create title directory",
                    )
                })?;
            Some(directory)
        } else {
            None
        };
        let working_directory = title_directory.as_ref().map_or_else(
            || request.cwd.clone(),
            |directory| directory.path().to_string_lossy().into_owned(),
        );
        let catalog = self.catalog(&working_directory).await;
        let model_selection = ModelSelection {
            model: resolve_claude_model_slug(&catalog, &request.model_selection.model),
            ..request.model_selection.clone()
        };
        let model = Some(model_selection.model.as_str());
        let descriptors = get_provider_option_descriptors(
            &get_claude_catalog_model_capabilities(&catalog, model),
            model_selection.options.as_deref(),
        );
        let raw_effort = get_model_selection_string_option_value(Some(&model_selection), "effort");
        let effort = resolve_claude_catalog_effort(&catalog, model, raw_effort.as_deref());
        let settings_json = Value::Object(self.cli_settings(
            &request,
            &working_directory,
            &model_selection,
            &descriptors,
        )?)
        .to_string();
        // The user's settings can hold credentials; a file keeps them out of the process list.
        let settings_file = if request.investigate.is_some() {
            Some(write_settings_file(&settings_json).map_err(|cause| {
                cli_failure(
                    "claude",
                    operation,
                    cause.to_string(),
                    "Failed to write Claude CLI settings",
                )
            })?)
        } else {
            None
        };

        // `claude -p` accepts images only as content blocks of a stream-json user message.
        let api_model_id = resolve_claude_catalog_api_model_id(&catalog, &model_selection);
        let text_only = self
            .text_only_models
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(&api_model_id);
        let image_blocks = if text_only {
            Vec::new()
        } else {
            self.read_image_blocks(request.attachments.as_deref()).await
        };
        let image_stdin = (!image_blocks.is_empty()).then(|| {
            let mut content = vec![json!({ "type": "text", "text": request.prompt })];
            content.extend(image_blocks);
            let message = json!({
                "type": "user",
                "message": { "role": "user", "content": content },
            });
            format!("{message}\n")
        });

        let run = ClaudeRun {
            operation,
            prompt: request.prompt,
            image_stdin,
            working_directory,
            json_schema: request.output_schema.to_string(),
            api_model_id,
            effort: normalize_claude_catalog_effort(&catalog, effort.as_deref(), model)
                .filter(|effort| !effort.is_empty()),
            settings_argument: settings_file
                .as_ref()
                .map_or(settings_json, |file| file.to_string_lossy().into_owned()),
            investigate: request.investigate.is_some(),
        };
        let timeout_ms = request
            .investigate
            .as_ref()
            .map_or(CLAUDE_TIMEOUT_MS, |investigate| investigate.timeout_ms);
        let stdout = tokio::time::timeout(Duration::from_millis(timeout_ms), self.run_claude(&run))
            .await
            .map_err(|_| {
                text_generation_error(operation, "Claude CLI request timed out.", None)
            })??;

        let structured_output = decode_claude_output(&stdout).map_err(|cause| {
            text_generation_error(
                operation,
                "Claude CLI returned unexpected output format.",
                Some(cause),
            )
        })?;
        decode_structured_output(
            operation,
            &request.output_schema,
            "Claude",
            structured_output.as_ref(),
        )
    }
}

fn write_settings_file(settings_json: &str) -> std::io::Result<tempfile::TempPath> {
    use std::io::Write as _;

    let mut file = tempfile::Builder::new()
        .prefix("ortres-claude-settings-")
        .suffix(".json")
        .tempfile()?;
    file.write_all(settings_json.as_bytes())?;
    Ok(file.into_temp_path())
}

/// Decodes an already parsed reply. `decode_json_reply` also looks for an object inside prose,
/// which these CLIs' replies must not contain, so anything but an object is refused first.
pub(super) fn decode_structured_output(
    operation: Operation,
    output_schema: &Value,
    provider: &str,
    output: Option<&Value>,
) -> Result<Value, TextGenerationError> {
    match output {
        Some(output @ Value::Object(_)) => {
            decode_json_reply(operation, output_schema, provider, &output.to_string())
        }
        _ => Err(text_generation_error(
            operation,
            format!("{provider} returned invalid structured output."),
            Some("the reply is not an object".to_string()),
        )),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
pub(super) mod fake_cli;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;
