#![allow(dead_code)]
//! Port of `apps/server/src/textGeneration/TextGeneration.ts`: picks the instance and model that
//! write commit messages, titles and the like, and runs them once no update of that instance's
//! installation is under way.

use std::future::Future;
use std::sync::Arc;

use ortres_provider::provider_core::server_text_generation_operations::{
    CommitMessageGenerationResult, GitBranchNames, Operation, PrContentGenerationResult,
    ProviderTextGeneration, ThreadTitleGenerationResult, TranscriptionPostProcessingOutput,
    from_runner,
};
use ortres_provider::provider_core::server_text_generation_prompts::prompt_from_message_input::ThreadTitlePromptInput;
use ortres_provider::provider_core::server_text_generation_prompts::{
    BranchNamePromptInput, CommitMessagePromptInput, PrContentPromptInput,
};
use ortres_provider::provider_core::server_text_generation_utils::TextGenerationError;
use ortres_provider::provider_options;
use ortres_shared::server_settings::{
    FallbackTextGenerationOptions, ModelSelection, ServerProvider, ServerSettings,
    TextGenerationFallback, default_text_generation_model,
    fallback_text_generation_model_selection, is_implicit_text_generation_selection,
    is_provider_available, is_provider_text_generation_capable,
    local_text_generation_model_selection, resolve_project_provider_instance_enabled,
    with_low_reasoning_option,
};
use ortres_shared::usage_limits::exhausted_usage_window;
use serde::Deserialize;
use serde_json::{Map, Value};

use super::text_generators::{GetSettings, TextGenerators};
use super::thread_title_links::{ResolveThreadTitleLinksInput, resolve_thread_title_links};
use crate::provider::provider_instance_registry::{ProviderInstance, ProviderInstanceRegistry};
use crate::provider::provider_registry::carry_saved_antigravity_account::in_order;
use crate::provider_installation_gate::ProviderInstallationGate;
use crate::pull_request::pull_request_review_guide_service::ReviewGuideGeneration;
use crate::source_control::source_control_provider_registry::SourceControlProviderRegistry;

/// `ProviderInstance.textGeneration`.
pub type InstanceTextGeneration =
    Arc<dyn Fn(&ProviderInstance) -> Arc<ProviderTextGeneration> + Send + Sync>;

type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

/// `TextGeneration`, with the services `make` takes from its context.
pub struct TextGeneration {
    pub registry: Arc<dyn ProviderInstanceRegistry>,
    pub text_generation: InstanceTextGeneration,
    pub source_control: Arc<SourceControlProviderRegistry>,
    pub get_settings: GetSettings,
    pub installation_gate: Arc<ProviderInstallationGate>,
    pub text_generators: Arc<TextGenerators>,
    /// Milliseconds since the epoch.
    pub clock: Clock,
}

// Review guides investigate the checkout read-only; the other drivers reject that request.
const INVESTIGATING_DRIVERS: [&str; 2] = ["codex", "claudeAgent"];

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn flag(value: &Value, key: &str) -> Option<bool> {
    value.get(key).and_then(Value::as_bool)
}

fn is_unauthenticated(provider: &ServerProvider) -> bool {
    let auth = provider.get("auth");
    auth.and_then(|auth| text(auth, "status")) == Some("unauthenticated")
}

fn can_investigate(provider: &ServerProvider) -> bool {
    text(provider, "driver").is_some_and(|driver| INVESTIGATING_DRIVERS.contains(&driver))
}

/// A model the snapshot does not list counts as able to.
fn model_generates_text(provider: &ServerProvider, model: &str) -> bool {
    let models = provider.get("models").and_then(Value::as_array);
    let listed = models
        .into_iter()
        .flatten()
        .find(|listed| text(listed, "slug") == Some(model));
    listed.and_then(|listed| flag(listed, "supportsTextGeneration")) != Some(false)
}

fn find<'a>(snapshots: &'a [ServerProvider], instance_id: &str) -> Option<&'a ServerProvider> {
    snapshots
        .iter()
        .find(|provider| text(provider, "instanceId") == Some(instance_id))
}

fn failed(operation: Operation, detail: impl Into<String>) -> TextGenerationError {
    TextGenerationError {
        operation: operation.as_str().to_owned(),
        detail: detail.into(),
        cause: None,
    }
}

fn object<'a>(settings: &'a ServerSettings, key: &str) -> Option<&'a Map<String, Value>> {
    settings.get(key).and_then(Value::as_object)
}

/// The selection as provider packages take it. The contract admits only text and booleans as
/// option values, so an option with another value is left out.
fn provider_selection(selection: &ModelSelection) -> provider_options::ModelSelection {
    let option = |option: &ortres_shared::server_settings::ProviderOptionSelection| {
        let value = provider_options::OptionValue::deserialize(&option.value).ok()?;
        Some(provider_options::ProviderOptionSelection {
            id: option.id.clone(),
            value,
        })
    };
    provider_options::ModelSelection {
        instance_id: selection.instance_id.clone(),
        model: selection.model.clone(),
        options: selection
            .options
            .as_ref()
            .map(|options| options.iter().filter_map(option).collect()),
    }
}

/// What the choice of a model depends on.
struct Choice<'a> {
    operation: Operation,
    project_id: Option<&'a str>,
    /// A review guide reaches a text generator only through a fallback; it needs an agent instead.
    text_generator_cannot_run: bool,
    snapshots: &'a [ServerProvider],
    settings: &'a ServerSettings,
    now: i64,
}

impl Choice<'_> {
    fn can_run(&self, provider: &ServerProvider, model: &str) -> bool {
        flag(provider, "enabled") == Some(true)
            && resolve_project_provider_instance_enabled(
                self.settings,
                self.project_id,
                text(provider, "instanceId").unwrap_or_default(),
            )
            && flag(provider, "installed") == Some(true)
            && !is_unauthenticated(provider)
            && text(provider, "status") != Some("error")
            && is_provider_available(provider)
            && is_provider_text_generation_capable(provider)
            && (self.operation != Operation::GenerateReviewGuide || can_investigate(provider))
            && exhausted_usage_window(Some(provider), self.now, Some(model)).is_none()
    }

    fn fallback_policy(&self) -> TextGenerationFallback {
        // Review guides must reach a Codex or Claude agent, so the local-only policy never applies
        // to them.
        if self.operation == Operation::GenerateReviewGuide {
            return TextGenerationFallback::Any;
        }
        let policy = self.settings.get("textGenerationFallback");
        match policy.and_then(Value::as_str) {
            Some("any") => TextGenerationFallback::Any,
            Some("none") => TextGenerationFallback::None,
            _ => TextGenerationFallback::Local,
        }
    }

    fn no_local_model(&self) -> TextGenerationError {
        let detail = if self.operation == Operation::GenerateReviewGuide {
            "Review guides need a Codex or Claude instance, and no local one is ready. Link one to a model server, or allow any provider in Settings, Models."
        } else {
            "No local model is ready for background writing. Set up a local model, or allow any provider in Settings, Models."
        };
        failed(self.operation, detail)
    }

    /// Only a failed probe counts: a pending one is also not installed yet.
    fn is_unusable(&self, selected: Option<&ServerProvider>, model: &str) -> bool {
        if self.text_generator_cannot_run {
            return true;
        }
        let Some(selected) = selected else {
            return false;
        };
        let cannot_generate = || {
            !is_provider_text_generation_capable(selected)
                || !model_generates_text(selected, model)
                || (text(selected, "status") == Some("error")
                    && (flag(selected, "installed") != Some(true) || is_unauthenticated(selected)))
        };
        let enabled = flag(selected, "enabled");
        enabled == Some(false)
            || (enabled == Some(true) && cannot_generate())
            || (self.operation == Operation::GenerateReviewGuide && !can_investigate(selected))
    }

    fn fallback(
        &self,
        selection: &ModelSelection,
        policy: TextGenerationFallback,
    ) -> Option<ModelSelection> {
        if policy == TextGenerationFallback::None {
            return None;
        }
        let usable_elsewhere = |provider: &ServerProvider, model: &str| {
            text(provider, "instanceId") != Some(&selection.instance_id)
                && self.can_run(provider, model)
                && (model.is_empty() || model_generates_text(provider, model))
        };
        local_text_generation_model_selection(self.snapshots, |provider| {
            usable_elsewhere(provider, "")
        })
        .or_else(|| {
            let default_model_selection = self
                .settings
                .get("defaultModelSelection")
                .and_then(|selection| ModelSelection::deserialize(selection).ok());
            fallback_text_generation_model_selection(
                object(self.settings, "providerInstances").unwrap_or(&Map::new()),
                |instance_id, driver, _| {
                    find(self.snapshots, instance_id).is_some_and(|provider| {
                        usable_elsewhere(provider, default_text_generation_model(driver))
                    })
                },
                &FallbackTextGenerationOptions {
                    include_configured_instances: Some(true),
                    default_model_selection: default_model_selection.as_ref(),
                    policy,
                    inference_servers: object(self.settings, "inferenceServers"),
                },
            )
        })
    }

    /// The selection that runs: `requested`, or what stands in for it.
    fn resolve(&self, requested: &ModelSelection) -> Result<ModelSelection, TextGenerationError> {
        let policy = self.fallback_policy();
        // "Local models only" holds even before any instance is marked local.
        let local_policy = policy != TextGenerationFallback::Any;

        let mut selection = requested.clone();
        let mut substituted = false;
        if is_implicit_text_generation_selection(self.settings, &selection) {
            let local = local_text_generation_model_selection(self.snapshots, |provider| {
                self.can_run(provider, "")
            });
            if let Some(local) = local {
                selection = local;
                substituted = true;
            } else if local_policy {
                return Err(self.no_local_model());
            }
        }

        let selected_id = selection.instance_id.clone();
        let selected = find(self.snapshots, &selected_id);
        if self.is_unusable(selected, &selection.model)
            || exhausted_usage_window(selected, self.now, Some(&selection.model)).is_some()
        {
            if let Some(fallback) = self.fallback(&selection, policy) {
                selection = fallback;
                substituted = true;
            } else if local_policy {
                return Err(self.no_local_model());
            }
        }
        // Only a selection made here; one the user picked keeps the options they gave it.
        if substituted {
            let provider = find(self.snapshots, &selection.instance_id);
            if provider.is_some_and(|provider| text(provider, "inference") == Some("local")) {
                selection = with_low_reasoning_option(&selection, provider);
            }
        }
        if self.text_generator_cannot_run && selection.instance_id == requested.instance_id {
            return Err(failed(
                self.operation,
                "Review guides need a coding agent that can read the checkout. None is ready. Pick Codex or Claude as the review guide model in Settings → Source control & issues.",
            ));
        }
        let selected_disabled =
            selected.is_some_and(|selected| flag(selected, "enabled") == Some(false));
        if selected_disabled && selection.instance_id == selected_id {
            return Err(failed(
                self.operation,
                "No text generation provider is available. Enable a provider that can generate text in Settings → Providers.",
            ));
        }
        Ok(selection)
    }
}

impl TextGeneration {
    fn resolve_instance(
        &self,
        operation: Operation,
        instance_id: &str,
    ) -> Result<Arc<ProviderTextGeneration>, TextGenerationError> {
        match self.registry.get_instance(instance_id) {
            Some(instance) => Ok((self.text_generation)(&instance)),
            None => Err(failed(
                operation,
                format!("No provider instance registered for id '{instance_id}'."),
            )),
        }
    }

    async fn generate<A, F>(
        &self,
        operation: Operation,
        requested: &ModelSelection,
        project_id: Option<&str>,
        invoke: impl FnOnce(Arc<ProviderTextGeneration>, provider_options::ModelSelection) -> F,
    ) -> Result<A, TextGenerationError>
    where
        F: Future<Output = Result<A, TextGenerationError>>,
    {
        let text_generator = self.text_generators.runner(&requested.instance_id).await;
        let mut snapshots = Vec::new();
        for instance in self.registry.list_instances() {
            snapshots.push((instance.snapshot.get_snapshot)().await);
        }
        let snapshots = in_order(snapshots);
        let Some(Value::Object(settings)) = (self.get_settings)().await else {
            return Err(failed(
                operation,
                "Could not read text generation settings.",
            ));
        };
        let is_review_guide = operation == Operation::GenerateReviewGuide;
        let text_generator_cannot_run = text_generator.is_some() && is_review_guide;
        if let Some(run) = text_generator
            && !is_review_guide
        {
            let service = Arc::new(from_runner(run, Arc::new(GitBranchNames)));
            return invoke(service, provider_selection(requested)).await;
        }
        let choice = Choice {
            operation,
            project_id,
            text_generator_cannot_run,
            snapshots: &snapshots,
            settings: &settings,
            now: (self.clock)(),
        };
        let selection = choice.resolve(requested)?;
        // The registry is asked again inside the gate: an update that held this work back can
        // have replaced or removed the instance.
        let run = async {
            let service = self.resolve_instance(operation, &selection.instance_id)?;
            invoke(service, provider_selection(&selection)).await
        };
        self.installation_gate
            .execute(&selection.instance_id, run)
            .await
    }

    /// `generateCommitMessage`.
    pub async fn generate_commit_message(
        &self,
        cwd: &str,
        model_selection: &ModelSelection,
        project_id: Option<&str>,
        input: CommitMessagePromptInput,
    ) -> Result<CommitMessageGenerationResult, TextGenerationError> {
        self.generate(
            Operation::GenerateCommitMessage,
            model_selection,
            project_id,
            |service, selection| async move {
                service
                    .generate_commit_message(cwd, &selection, input)
                    .await
            },
        )
        .await
    }

    /// `generatePrContent`.
    pub async fn generate_pr_content(
        &self,
        cwd: &str,
        model_selection: &ModelSelection,
        project_id: Option<&str>,
        input: PrContentPromptInput,
    ) -> Result<PrContentGenerationResult, TextGenerationError> {
        self.generate(
            Operation::GeneratePrContent,
            model_selection,
            project_id,
            |service, selection| async move {
                service.generate_pr_content(cwd, &selection, input).await
            },
        )
        .await
    }

    /// `generateBranchName`.
    pub async fn generate_branch_name(
        &self,
        cwd: &str,
        model_selection: &ModelSelection,
        project_id: Option<&str>,
        input: BranchNamePromptInput,
    ) -> Result<String, TextGenerationError> {
        self.generate(
            Operation::GenerateBranchName,
            model_selection,
            project_id,
            |service, selection| async move {
                service.generate_branch_name(cwd, &selection, input).await
            },
        )
        .await
    }

    /// `generateReviewGuide`.
    pub async fn generate_review_guide(
        &self,
        input: ReviewGuideGeneration,
    ) -> Result<Value, TextGenerationError> {
        let (cwd, project_cwd, prompt) = (input.cwd, input.project_cwd, input.prompt);
        self.generate(
            Operation::GenerateReviewGuide,
            &input.model_selection,
            Some(&input.project_id),
            |service, selection| async move {
                service
                    .generate_review_guide(&cwd, &project_cwd, &selection, prompt)
                    .await
            },
        )
        .await
    }

    /// `generateTranscriptionPostProcessing`.
    pub async fn generate_transcription_post_processing(
        &self,
        cwd: &str,
        model_selection: &ModelSelection,
        prompt: &str,
    ) -> Result<TranscriptionPostProcessingOutput, TextGenerationError> {
        self.generate(
            Operation::GenerateTranscriptionPostProcessing,
            model_selection,
            None,
            |service, selection| async move {
                service
                    .generate_transcription_post_processing(cwd, &selection, prompt)
                    .await
            },
        )
        .await
    }

    /// `generateThreadTitle`. Links are looked up only when the caller left `linked_context` out.
    pub async fn generate_thread_title(
        &self,
        cwd: &str,
        model_selection: &ModelSelection,
        project_id: Option<&str>,
        mut input: ThreadTitlePromptInput,
    ) -> Result<ThreadTitleGenerationResult, TextGenerationError> {
        self.generate(
            Operation::GenerateThreadTitle,
            model_selection,
            project_id,
            |service, selection| async move {
                if input.linked_context.is_none() {
                    let message = ResolveThreadTitleLinksInput {
                        message: input.message.clone(),
                        cwd: cwd.to_owned(),
                    };
                    input.linked_context =
                        resolve_thread_title_links(&self.source_control, message).await;
                }
                service.generate_thread_title(cwd, &selection, input).await
            },
        )
        .await
    }
}

#[cfg(test)]
#[path = "text_generation_tests.rs"]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;
