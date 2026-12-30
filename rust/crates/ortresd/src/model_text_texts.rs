//! The ops for the text generation that `evals/pr-content`, `thread-titles` and `voice-cleanup`
//! run: they start the user's `codex`, as the server does.

use std::sync::Arc;

use crate::process::node_child_process_spawner::NodeChildProcessSpawner;
use ortres_orchestration::thread_title_regeneration_service::title_context;
use ortres_provider::provider_core::server_text_generation_operations::{
    GitBranchNames, ProviderTextGeneration,
};
use ortres_provider::provider_core::server_text_generation_prompts::prompt_from_message_input::ThreadTitlePromptInput;
use ortres_provider::provider_core::server_text_generation_prompts::{
    ChangeProducer, PrContentPromptInput,
};
use ortres_provider::provider_options::ModelSelection;
use serde_json::{Value, json};
use tokio::sync::OnceCell;

use super::{OpResult, field, optional};
use crate::source_control::source_control_services::{self, SourceControlServices};
use crate::speech::request::Draft;
use crate::text_generation::claude_text_generation::CliTextGenerationServices;
use crate::text_generation::codex_text_generation::{
    CodexTextGenerationSettings, make_codex_text_generation,
};
use crate::text_generation::text_generation_presets::CONVENTIONAL_COMMITS_TEXT_GENERATION_POLICY;
use crate::text_generation::thread_title_links::{
    ResolveThreadTitleLinksInput, resolve_thread_title_links,
};

pub async fn run(op: &str, input: Value) -> OpResult {
    Ok(match op {
        "generatePrContent" => {
            let asked = pr_content(&input)?;
            let generated = codex(&input)?
                .generate_pr_content(&field::<String>(&input, "cwd")?, &selection(&input)?, asked)
                .await
                .map_err(|error| error.to_string())?;
            json!({ "title": generated.title, "body": generated.body })
        }
        "generateThreadTitle" => {
            let asked = ThreadTitlePromptInput {
                linked_context: optional(&input, "linkedContext")?,
                message: field(&input, "message")?,
                project_title: optional(&input, "projectTitle")?,
                previous_title: optional(&input, "previousTitle")?,
                fork_source: None,
                attachments: optional(&input, "attachments")?,
                instructions: optional(&input, "instructions")?,
            };
            let generated = codex(&input)?
                .generate_thread_title(&field::<String>(&input, "cwd")?, &selection(&input)?, asked)
                .await
                .map_err(|error| error.to_string())?;
            let mut result = json!({ "title": generated.title });
            if let Some(needs_refinement) = generated.needs_refinement {
                result["needsRefinement"] = json!(needs_refinement);
            }
            result
        }
        "generateTranscriptionPostProcessing" => {
            let generated = codex(&input)?
                .generate_transcription_post_processing(
                    &field::<String>(&input, "cwd")?,
                    &selection(&input)?,
                    &field::<String>(&input, "prompt")?,
                )
                .await
                .map_err(|error| error.to_string())?;
            json!({ "transcription": generated.transcription })
        }
        "buildTranscriptionPostProcessingPrompt" => {
            let draft: Value = field(&input, "draft")?;
            let at: Value = field(&draft, "selection")?;
            let draft = Draft {
                text: field(&draft, "text")?,
                selection: (field(&at, "start")?, field(&at, "end")?),
            };
            let cue: Option<String> = optional(&input, "correctionCue")?;
            json!(crate::speech::post_processing::prompt(
                &field::<String>(&input, "instructions")?,
                &field::<String>(&input, "transcript")?,
                &draft,
                cue.as_deref().unwrap_or_default(),
            ))
        }
        "formatThreadTitleContext" => {
            let messages: Vec<Value> = field(&input, "messages")?;
            let context = title_context(&messages.iter().collect::<Vec<_>>());
            json!({ "message": context.message, "attachments": context.attachments })
        }
        "resolveThreadTitleLinks" => {
            let asked = ResolveThreadTitleLinksInput {
                cwd: field(&input, "cwd")?,
                message: field(&input, "message")?,
            };
            let providers = &source_control().await?.providers;
            json!(resolve_thread_title_links(providers, asked).await)
        }
        "conventionalCommitsTextGenerationPolicy" => {
            let policy = CONVENTIONAL_COMMITS_TEXT_GENERATION_POLICY;
            let mut result = json!({ "kind": policy.kind });
            for (key, instructions) in [
                ("commitInstructions", policy.commit_instructions),
                (
                    "changeRequestInstructions",
                    policy.change_request_instructions,
                ),
                ("branchInstructions", policy.branch_instructions),
            ] {
                if let Some(instructions) = instructions {
                    result[key] = json!(instructions);
                }
            }
            result["inferRepositoryConventions"] = json!(policy.infer_repository_conventions);
            result
        }
        other => return Err(format!("unknown op: {other}")),
    })
}

/// Codex text generation for `input.settings`, a `CodexSettings`.
fn codex(input: &Value) -> Result<ProviderTextGeneration, String> {
    let settings: Value = field(input, "settings")?;
    let text =
        |name: &str| Ok::<_, String>(optional::<String>(&settings, name)?.unwrap_or_default());
    let config = CodexTextGenerationSettings {
        binary_path: text("binaryPath")?,
        home_path: text("homePath")?,
        launch_args: text("launchArgs")?,
        custom_models: settings.get("customModels").cloned().unwrap_or_default(),
    };
    let attachments_dir: Option<String> = optional(input, "attachmentsDir")?;
    let attachments_dir = match attachments_dir {
        Some(directory) => directory,
        None => format!("{}/.attachments", field::<String>(input, "cwd")?),
    };
    let services = CliTextGenerationServices {
        spawner: Arc::new(NodeChildProcessSpawner::default()),
        attachments_dir,
        branch_names: Arc::new(GitBranchNames),
    };
    Ok(make_codex_text_generation(
        config, None, None, None, None, services,
    ))
}

fn selection(input: &Value) -> Result<ModelSelection, String> {
    field(input, "modelSelection")
}

fn pr_content(input: &Value) -> Result<PrContentPromptInput, String> {
    let produced_by: Option<Vec<Value>> = optional(input, "producedBy")?;
    let producer = |producer: &Value| {
        Ok::<_, String>(ChangeProducer {
            model: field(producer, "model")?,
            harness: optional(producer, "harness")?,
        })
    };
    Ok(PrContentPromptInput {
        base_branch: field(input, "baseBranch")?,
        head_branch: field(input, "headBranch")?,
        commit_summary: field(input, "commitSummary")?,
        diff_summary: field(input, "diffSummary")?,
        diff_patch: field(input, "diffPatch")?,
        change_request_template: optional(input, "changeRequestTemplate")?,
        thread_context: optional(input, "threadContext")?,
        produced_by: produced_by
            .map(|all| all.iter().map(producer).collect::<Result<_, _>>())
            .transpose()?,
        policy: optional(input, "policy")?,
    })
}

/// The source control hosts of a server with no settings and nothing stored.
async fn source_control() -> Result<&'static SourceControlServices, String> {
    static SERVICES: OnceCell<SourceControlServices> = OnceCell::const_new();
    SERVICES.get_or_try_init(make_source_control).await
}

async fn make_source_control() -> Result<SourceControlServices, String> {
    use crate::forge::source_control_core::server_discovery::is_vcs_process_spawn_error::HostServices;

    let environment = HostServices::process().environment;
    let platform = ortres_shared::host_process::platform();
    let database = rusqlite::Connection::open_in_memory().map_err(|error| error.to_string())?;
    source_control_services::make(source_control_services::SourceControlInputs {
        node: Arc::default(),
        read_settings: Arc::new(|| Some(json!({}))),
        secrets: Arc::new(crate::auth_server_secret_store::ServerSecretStore::in_memory()),
        secret_resolver: Arc::new(crate::server_secret_resolver::make(
            Vec::new(),
            Default::default,
        )),
        vcs: Arc::new(crate::vcs_driver_registry::layer()),
        processes: Arc::new(
            crate::source_control::server_source_control_host::process::VcsProcess::new(
                platform,
                environment.clone(),
            ),
        ),
        git: "git".to_owned(),
        limits: Arc::new(
            crate::forge::source_control_core::server_source_control_rate_limit::make(),
        ),
        feature_flags: ortres_shared::feature_flags::layer(
            &ortres_shared::host_process::environment(),
        ),
        environment,
        working_directory: std::env::current_dir()
            .map_err(|error| error.to_string())?
            .to_string_lossy()
            .into_owned(),
        projects: Arc::new(crate::issue::issue_service::DatabaseIssueProjects {
            database_path: ":memory:".to_owned(),
        }),
        bindings: Arc::new(
            crate::issue::issue_tracker_connections::SqliteIssueTrackerBindings::new(database),
        ),
        version_base: 0,
    })
    .await
}
