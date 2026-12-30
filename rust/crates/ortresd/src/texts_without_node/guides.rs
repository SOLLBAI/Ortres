//! The requests of `OrtresdReviewGuides.ts`.

use ortres_provider::provider_core::server_text_generation_prompts::{
    ReviewGuidePromptInput, ReviewGuideStackLayer,
};
use ortres_shared::project_settings::resolve_project_settings;
use ortres_shared::server_settings::{ModelSelection, resolve_review_guide_model_selection};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Answer, Texts, text};
use crate::forge_without_node::not_read;
use crate::pull_request::pull_request_review_guide_service::ReviewGuideGeneration;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Layer {
    number: i64,
    title: Option<String>,
    head_sha: Option<String>,
    state: String,
}

/// `ReviewGuideGenerationInput`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Write {
    cwd: String,
    project_cwd: String,
    project_id: String,
    model_selection: ModelSelection,
    number: i64,
    title: String,
    description: String,
    base_branch: String,
    base_commit: String,
    settled_review: String,
    instructions: Option<String>,
    stack: Option<Vec<Layer>>,
}

impl From<Write> for ReviewGuideGeneration {
    fn from(input: Write) -> Self {
        let layer = |layer: Layer| ReviewGuideStackLayer {
            number: layer.number,
            title: layer.title,
            head_sha: layer.head_sha,
            state: layer.state,
        };
        Self {
            cwd: input.cwd,
            project_cwd: input.project_cwd,
            model_selection: input.model_selection,
            project_id: input.project_id,
            prompt: ReviewGuidePromptInput {
                number: input.number,
                title: input.title,
                description: input.description,
                base_branch: input.base_branch,
                base_commit: input.base_commit,
                settled_review: input.settled_review,
                instructions: input.instructions,
                stack: (input.stack).map(|stack| stack.into_iter().map(layer).collect()),
            },
        }
    }
}

/// Only the pull requests of hosts that ortresd does not read are asked for. No account of this
/// server reads them, and nothing is kept of them.
pub fn pull_request(input: &Value) -> Value {
    if matches!(input["read"].as_str(), Some("account" | "invalidate")) {
        return json!({ "value": null });
    }
    let mut answer = not_read(input);
    if let Some(error) = answer["error"].as_object_mut() {
        error.shift_remove("message");
    }
    answer
}

impl Texts {
    pub(super) async fn guide_plan(&self, input: &Value) -> Answer {
        let project_id = Some(text(input, "projectId")?);
        let settings = self.settings().await;
        let settings = settings.ok_or("The server settings could not be read")?;
        let writer = self.writer().await?;
        let project = resolve_project_settings(&settings, project_id, None, None).settings;
        let selection =
            resolve_review_guide_model_selection(&project, Some(&writer.providers), project_id);
        Ok(json!({
            "enabled": settings.get("reviewGuidesEnabled"),
            "instructions": project.get("reviewGuideInstructions"),
            "modelSelection": selection,
        }))
    }

    pub(super) async fn guide(&self, input: Value) -> Answer {
        // Not why: the text holds what the pull request says.
        let input = Write::deserialize(input).map_err(|_| "Expected a review guide to write")?;
        let writer = self.writer().await?;
        let written = writer.texts.generate_review_guide(input.into()).await;
        Ok(match written {
            Ok(guide) => json!({ "value": guide }),
            Err(error) => json!({ "error": { "detail": error.detail } }),
        })
    }
}
