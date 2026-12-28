//! What the session does by itself when a run fails upstream of Codex, and after one that ends well.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::time::timeout;

use super::super::CodexFailure;
use super::super::params::CODEX_PROMPT_SUGGESTION_PROMPT;
use super::super::state::{CapacityFailure, TurnContext};
use super::CodexSession;

const RESET_READ_TIMEOUT: Duration = Duration::from_secs(10);

/// `isDelegatedAppThread`.
fn is_delegated_app_thread(app_thread: &Value) -> bool {
    app_thread["lineage"]["relationshipToParent"] == "subagent"
        || !app_thread["delegatedFrom"].is_null()
}

impl CodexSession {
    /// `readUsageLimitReset`: a run's first request can 429 before Codex pushes a snapshot. The
    /// run's end waits for this read, so no failure may skip it.
    pub(super) async fn read_usage_reset(&self) {
        let sent = self.state().rate_limits();
        let read = self.request("account/rateLimits/read", &Value::Null);
        let read = timeout(RESET_READ_TIMEOUT, read)
            .await
            .unwrap_or(Err(CodexFailure::TimedOut(RESET_READ_TIMEOUT)));
        match read {
            Ok(answer) => self.state().rate_limits_read(sent.as_ref(), &answer),
            Err(failure) => {
                tracing::warn!(cause = %failure.into_cause(), "Codex did not say when a usage limit resets.");
            }
        }
    }

    /// The next attempt of a turn at capacity: a new native turn without input.
    pub(super) async fn retry_at_capacity(
        &self,
        failure: CapacityFailure,
    ) -> Result<(), CodexFailure> {
        let native_thread_id = failure.native_thread_id.clone();
        let Some(input) = self.state().claim_capacity_retry(failure) else {
            return Ok(());
        };
        match self.start_native_turn(&input, &[]).await {
            Err(failure) if self.state().capacity_retry_failed(&native_thread_id) => Err(failure),
            _ => Ok(()),
        }
    }

    /// `samplePromptSuggestion`. Best effort: older Codex lacks `thread/sample`, and a sample fails
    /// once the user sends again. Delegated threads share this session but have no one typing, so
    /// they never sample.
    pub(super) async fn sample_prompt_suggestion(&self, context: &Arc<TurnContext>) {
        let Some(enabled) = &self.prompt_suggestions else {
            return;
        };
        if is_delegated_app_thread(&context.input.app_thread) || !(enabled.0)().await {
            return;
        }
        let params = json!({
            "threadId": context.native_thread_id(),
            "expectedTurnId": context.native_turn_id,
            "prompt": CODEX_PROMPT_SUGGESTION_PROMPT,
            "effort": "low",
        });
        let answer = match self.request("thread/sample", &params).await {
            Ok(answer) => answer,
            Err(failure) => {
                tracing::debug!(cause = %failure.into_cause(), "Codex sampled no prompt suggestion.");
                return;
            }
        };
        let suggestion = answer["text"].as_str().unwrap_or_default().trim();
        // Delegated completion wakes arrive as user input, so samples can imitate one.
        if suggestion.is_empty() || suggestion.starts_with("Delegated task") {
            return;
        }
        self.state().suggest_prompt(context, suggestion);
    }
}
