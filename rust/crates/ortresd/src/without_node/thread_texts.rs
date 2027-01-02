//! The titles and branch names of the threads, written with the providers of this process
//! (OrtresdThreadTitles.ts).

use std::sync::Arc;

use futures::FutureExt as _;
use ortres_provider::provider_core::server_text_generation_operations::{
    GitBranchNames, Runner, from_runner,
};
use ortres_provider::provider_core::server_text_generation_prompts::BranchNamePromptInput;
use ortres_provider::provider_core::server_text_generation_prompts::prompt_from_message_input::{
    ThreadTitleForkSource, ThreadTitlePromptInput,
};
use ortres_provider::provider_core::server_text_generation_utils::TextGenerationError;
use ortres_shared::server_settings::ModelSelection;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::OnceCell;

use super::provider_answers::Providers;
use crate::git_without_node::ReadSettings;
use crate::orchestrator_runtime::run;
use crate::owned_tables::now_millis;
use crate::policy::managed_policy;
use crate::provider::built_in_drivers::BuiltInDriverMembers;
use crate::provider::provider_instance_registry::ProviderInstance;
use crate::secrets::secret_host::SECRETS;
use crate::text_generation::text_generation::{InstanceTextGeneration, TextGeneration};
use crate::text_generation::text_generators::{self, GetSettings};

/// `ThreadTitleGenerationInput`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TitleRequest {
    cwd: String,
    model_selection: ModelSelection,
    project_id: String,
    message: String,
    linked_context: Option<String>,
    project_title: Option<String>,
    previous_title: Option<String>,
    fork_source: Option<ForkSource>,
    attachments: Option<Vec<Value>>,
    instructions: Option<String>,
}

#[derive(Deserialize)]
struct ForkSource {
    title: String,
    history: String,
}

/// `BranchNameGenerationInput`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BranchNameRequest {
    naming: Value,
    cwd: String,
    message: String,
    attachments: Vec<Value>,
    model_selection: ModelSelection,
    project_id: String,
}

/// Made for the first text, over the providers and the forges that have started by then.
pub struct ThreadTexts {
    settings: ReadSettings,
    generation: OnceCell<Arc<TextGeneration>>,
}

/// Every instance of this process has one; what does not is refused in words.
fn of_instances() -> InstanceTextGeneration {
    Arc::new(|instance: &ProviderInstance| {
        let members = instance
            .driver_members
            .downcast_ref::<BuiltInDriverMembers>();
        if let Some(members) = members {
            return Arc::clone(&members.text_generation);
        }
        let refused: Runner = Arc::new(|_| {
            Box::pin(std::future::ready(Err(TextGenerationError {
                operation: "generate".to_owned(),
                detail: "This provider cannot write texts.".to_owned(),
                cause: None,
            })))
        });
        Arc::new(from_runner(refused, Arc::new(GitBranchNames)))
    })
}

fn answered(written: Result<Value, TextGenerationError>) -> Value {
    match written {
        Ok(value) => json!({ "value": value }),
        Err(failure) => json!({ "error": { "detail": failure.detail } }),
    }
}

impl ThreadTexts {
    pub fn new(settings: ReadSettings) -> Self {
        Self {
            settings,
            generation: OnceCell::new(),
        }
    }

    /// `Err` until the hosts and the secrets are there.
    pub async fn generation(&self, providers: &Providers) -> Result<Arc<TextGeneration>, String> {
        let made = self.generation.get_or_try_init(|| async {
            let services = run::made_services();
            let services = services.ok_or("The text generation is not registered yet")?;
            let secrets = SECRETS.get().ok_or("The secrets cannot be read yet")?;
            let read = Arc::clone(&self.settings);
            let get_settings: GetSettings = Arc::new(move || {
                let settings = read();
                async move { settings.await.map(|settings| Value::clone(&settings)) }.boxed()
            });
            let resolver = secrets.resolver();
            let policy = managed_policy::in_force().and_then(|policy| policy.summary.as_ref());
            let generators =
                text_generators::make(Arc::clone(&get_settings), policy, (*resolver).clone());
            Ok::<_, String>(Arc::new(TextGeneration {
                registry: Arc::clone(&providers.instances),
                text_generation: of_instances(),
                source_control: Arc::clone(&services.source_control.providers),
                get_settings,
                installation_gate: Arc::clone(&providers.upkeep.installation_gate),
                text_generators: Arc::new(generators),
                clock: Arc::new(now_millis),
            }))
        });
        made.await.cloned()
    }

    /// `orchestrationTitle`. `Err` is a defect.
    pub async fn title(&self, providers: &Providers, payload: &Value) -> Result<Value, String> {
        let request = TitleRequest::deserialize(payload);
        let request = request.map_err(|_| "Invalid request for a title")?;
        let input = ThreadTitlePromptInput {
            linked_context: request.linked_context,
            message: request.message,
            project_title: request.project_title,
            previous_title: request.previous_title,
            fork_source: request.fork_source.map(|fork| ThreadTitleForkSource {
                title: fork.title,
                history: fork.history,
            }),
            attachments: request.attachments,
            instructions: request.instructions,
        };
        let generation = self.generation(providers).await?;
        let written = generation.generate_thread_title(
            &request.cwd,
            &request.model_selection,
            Some(&request.project_id),
            input,
        );
        Ok(answered(written.await.map(|written| {
            json!({ "title": written.title, "needsRefinement": written.needs_refinement })
        })))
    }

    /// `orchestrationBranchName`. `Err` is a defect.
    pub async fn branch(&self, providers: &Providers, payload: &Value) -> Result<Value, String> {
        let request = BranchNameRequest::deserialize(payload);
        let request = request.map_err(|_| "Invalid request for a branch name")?;
        let input = BranchNamePromptInput {
            naming: Some(request.naming),
            message: request.message,
            attachments: Some(request.attachments),
            policy: None,
        };
        let generation = self.generation(providers).await?;
        let written = generation.generate_branch_name(
            &request.cwd,
            &request.model_selection,
            Some(&request.project_id),
            input,
        );
        Ok(answered(
            written.await.map(|branch| json!({ "branch": branch })),
        ))
    }
}
