//! The adapter's model catalog and what it makes of a model selection.

use std::sync::{Arc, Mutex};

use ortres_orchestration::workflow_agent_answers::{
    WorkflowAgentMetadata, merge_workflow_agent_metadata,
};
use ortres_orchestration::workflow_agent_transcript::{
    WorkflowAgentTranscriptCursor, WorkflowAgentTranscriptReadInput, read_workflow_agent_transcript,
};
use ortres_orchestration::workflow_file_read::WorkflowFileIdentity;
use ortres_provider::claude_catalog_effort::{
    get_claude_catalog_model_capabilities, resolve_claude_catalog_context_window_tokens,
};
use ortres_provider::claude_model_catalog::{
    ClaudeModelCatalog, resolve_claude_model_slug, resolve_claude_reported_model_slug,
};
use ortres_provider::claude_plan_steps::ClaudeTaskList;
use ortres_provider::claude_query_options::CompiledClaudeSelection;
use ortres_provider::claude_session_runtime::{
    ClaudeSessionHost, ClaudeTranscriptCursor, ClaudeTranscriptMetadata, ClaudeTranscriptRead,
};
use ortres_provider::provider_core::server_random_uuid::random_uuid_v4;
use ortres_provider::provider_options::ModelSelection;
use ortres_shared::js_text::js_trim;
use serde::Serialize;
use serde_json::{Map, Value, json};

use super::lock;
use super::settings::{
    claude_config_directory, read_claude_task_list, subagent_transcript_metadata,
};
use crate::claude_model_options::{CompiledClaudeModelSelection, compile_claude_model_selection};
use crate::provider::claude_usage_limits::ClaudeScopedLimitNames;
use crate::provider::drivers::claude_home::{ClaudeSettings, read_claude_settings_env};
use crate::provider::drivers::claude_skills::resolve_claude_config_dir_path::custom_claude_api_endpoint_host;

/// The catalog the adapter reloads at each turn, shared with every session.
pub(super) type SharedCatalog = Arc<Mutex<Arc<ClaudeModelCatalog>>>;

pub(super) fn to_json<T: Serialize>(value: &T) -> Value {
    serde_json::to_value(value).unwrap_or(Value::Null)
}

/// `compileClaudeModelSelection`.
pub(super) fn compile_selection(
    selection: &ModelSelection,
    catalog: &ClaudeModelCatalog,
) -> CompiledClaudeModelSelection {
    compile_claude_model_selection(&to_json(selection), Some(&to_json(catalog)))
}

/// `canApplyClaudeSelectionLive`: thinking requires a new process. Clearing effort also requires
/// one, to reload user settings instead of model defaults.
pub(super) fn can_apply_selection_live(
    live: &CompiledClaudeModelSelection,
    next: &CompiledClaudeModelSelection,
) -> bool {
    live.settings.get("alwaysThinkingEnabled") == next.settings.get("alwaysThinkingEnabled")
        && (next.effort.is_some() || live.effort.is_none())
        && live.pinned_alias == next.pinned_alias
}

/// `claudeLiveSelectionFlagSettings`.
pub(super) fn live_selection_flag_settings(selection: &CompiledClaudeModelSelection) -> Value {
    let mut settings = Map::new();
    if let Some(effort) = &selection.effort {
        settings.insert("effortLevel".to_owned(), json!(effort));
    }
    for name in ["fastMode", "ultracode"] {
        settings.insert(name.to_owned(), json!(selection.settings.get(name)));
    }
    Value::Object(settings)
}

/// The compiled selection as `makeClaudeQueryOptions` reads it.
pub(super) fn options_selection(
    selection: &CompiledClaudeModelSelection,
) -> CompiledClaudeSelection {
    CompiledClaudeSelection {
        api_model_id: selection.api_model_id.clone(),
        effort: selection.effort.clone(),
        settings: selection
            .settings
            .iter()
            .map(|(name, value)| (name.clone(), json!(value)))
            .collect(),
        pinned_alias: selection.pinned_alias.clone(),
    }
}

/// `applyClaudePromptEffortPrefix`.
pub(super) fn apply_prompt_effort_prefix(text: &str, effort: Option<&str>) -> String {
    let trimmed = js_trim(text);
    // Prefixing slash commands prevents Claude invocation; command names allow any token without
    // a second slash.
    let opens_command = trimmed.strip_prefix('/').is_some_and(|rest| {
        let name = rest
            .split(ortres_shared::js_text::is_js_space)
            .next()
            .unwrap_or_default();
        !name.is_empty() && !name.contains('/')
    });
    if trimmed.is_empty()
        || effort != Some("ultrathink")
        || opens_command
        || trimmed.starts_with("Ultrathink:")
    {
        return trimmed.to_owned();
    }
    format!("Ultrathink:\n{trimmed}")
}

/// What the session runtime reads from the adapter.
pub(super) struct ClaudeHost {
    pub clock: super::Clock,
    pub catalog: SharedCatalog,
    pub scoped_limit_names: Arc<Mutex<ClaudeScopedLimitNames>>,
    pub claude_config_dir: Option<String>,
    /// `CLAUDE_CODE_TASK_LIST_ID`.
    pub task_list_id: Option<String>,
    pub home_directory: String,
    pub session_cwd: String,
    pub(super) state: Arc<super::AdapterState>,
}

impl ClaudeHost {
    fn subagent_metadata(
        &self,
        cwd: Option<&str>,
        native_thread_id: &str,
        task_id: &str,
    ) -> Option<WorkflowAgentMetadata> {
        subagent_transcript_metadata(
            self.claude_config_dir.as_deref(),
            &self.home_directory,
            cwd?,
            native_thread_id,
            task_id,
        )
    }

    fn catalog(&self) -> Arc<ClaudeModelCatalog> {
        Arc::clone(&lock(&self.catalog))
    }
}

impl ClaudeSessionHost for ClaudeHost {
    fn custom_api_endpoint_host(&self, cwd: Option<&str>) -> Option<String> {
        let input = &self.state.input;
        let settings = ClaudeSettings {
            binary_path: input.settings.binary_path.clone(),
            home_path: input.settings.home_path.clone(),
        };
        let variables = input.environment.iter();
        let base_url = read_claude_settings_env(&settings, cwd, &input.environment)
            .anthropic_base_url
            .or_else(|| {
                variables
                    .rev()
                    .find(|(name, _)| name == "ANTHROPIC_BASE_URL")
                    .map(|(_, value)| value.clone())
            });
        custom_claude_api_endpoint_host(base_url.as_deref())
    }

    fn now_ms(&mut self) -> i64 {
        (self.clock)()
    }

    fn overage_included_limit_name(&self) -> Option<String> {
        lock(&self.scoped_limit_names).overage_included.clone()
    }

    fn catalog_context_window(&self, model_selection: &Value) -> Option<u64> {
        let selection: ModelSelection = serde_json::from_value(model_selection.clone()).ok()?;
        resolve_claude_catalog_context_window_tokens(&self.catalog(), Some(&selection))
    }

    fn api_model_id(&self, model_selection: &Value) -> String {
        compile_claude_model_selection(model_selection, Some(&to_json(self.catalog().as_ref())))
            .api_model_id
    }

    fn reported_model_slug(&self, reported: &str) -> String {
        resolve_claude_reported_model_slug(&self.catalog(), reported)
    }

    fn href(&self, url: &str) -> Option<String> {
        ortres_shared::url::parse_url(url, None).map(|url| url.to_string())
    }

    fn random_uuid(&mut self) -> String {
        random_uuid_v4()
    }

    fn model_slug(&self, slug_or_alias: &str) -> String {
        resolve_claude_model_slug(&self.catalog(), slug_or_alias)
    }

    fn offers_effort(&self, model: &str, effort: &str) -> bool {
        let capabilities = to_json(&get_claude_catalog_model_capabilities(
            &self.catalog(),
            Some(model),
        ));
        let descriptors = capabilities.get("optionDescriptors");
        descriptors
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .find(|descriptor| descriptor["id"] == "effort")
            .filter(|descriptor| descriptor["type"] == "select")
            .and_then(|descriptor| descriptor["options"].as_array())
            .is_some_and(|options| options.iter().any(|option| option["id"] == effort))
    }

    fn subagent_transcript_effort(
        &mut self,
        cwd: Option<&str>,
        native_thread_id: &str,
        task_id: &str,
        _completed: bool,
    ) -> Option<String> {
        self.subagent_metadata(cwd, native_thread_id, task_id)?
            .effort
    }

    fn subagent_transcript_awaits_reply(
        &mut self,
        cwd: Option<&str>,
        native_thread_id: &str,
        task_id: &str,
    ) -> bool {
        self.subagent_metadata(cwd, native_thread_id, task_id)
            .is_some_and(|metadata| metadata.message_id.is_none())
    }

    fn read_workflow_transcript(
        &mut self,
        transcript_dir: &str,
        agent_id: &str,
        cursor: &ClaudeTranscriptCursor,
        metadata: &ClaudeTranscriptMetadata,
    ) -> Option<ClaudeTranscriptRead> {
        let read = read_workflow_agent_transcript(
            WorkflowAgentTranscriptReadInput {
                transcript_dir: transcript_dir.to_owned(),
                agent_id: agent_id.to_owned(),
                cursor: WorkflowAgentTranscriptCursor {
                    offset: cursor.offset,
                    identity: cursor
                        .file
                        .map(|(dev, ino)| WorkflowFileIdentity { dev, ino }),
                },
                config_dir: self.claude_config_dir.as_deref().map(|configured| {
                    claude_config_directory(
                        Some(configured),
                        &self.home_directory,
                        &self.session_cwd,
                    )
                    .to_string_lossy()
                    .into_owned()
                }),
            },
            &self.home_directory,
        );
        // The runtime is locked while it handles a frame, so the read may not yield. Its file
        // calls run on tokio's blocking threads, which end without this one.
        let read = futures::executor::block_on(tokio::task::unconstrained(read)).ok()?;
        let merged = merge_workflow_agent_metadata(
            &read.lines,
            WorkflowAgentMetadata {
                effort: metadata.effort.clone(),
                speed: metadata.speed.clone(),
                message_id: metadata.message_id.clone(),
            },
        );
        Some(ClaudeTranscriptRead {
            lines: read.lines,
            cursor: ClaudeTranscriptCursor {
                offset: read.cursor.offset,
                file: read
                    .cursor
                    .identity
                    .map(|identity| (identity.dev, identity.ino)),
            },
            truncated: read.truncated,
            metadata: ClaudeTranscriptMetadata {
                effort: merged.effort,
                speed: merged.speed,
                message_id: merged.message_id,
            },
        })
    }

    fn read_task_list(
        &mut self,
        cwd: Option<&str>,
        native_thread_id: &str,
    ) -> Option<ClaudeTaskList> {
        read_claude_task_list(
            self.claude_config_dir.as_deref(),
            self.task_list_id.as_deref(),
            &self.home_directory,
            cwd,
            native_thread_id,
        )
    }
}
