//! What the session asks Codex by itself, each in a task of its own.

use std::sync::{Arc, Weak};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};
use tokio::time::{sleep, timeout};

use super::super::CodexFailure;
use super::super::state::Chore;
use super::{CodexSession, closed};

const INTERRUPT_TIMEOUT: Duration = Duration::from_secs(10);
const CHILD_MODEL_TIMEOUT: Duration = Duration::from_secs(5);
const TERMINALS_TIMEOUT: Duration = Duration::from_secs(10);
const CONTEXT_TIMEOUT: Duration = Duration::from_secs(10);

/// Starts the chores of `session` until it closes or goes.
pub(super) async fn run_chores(
    session: Weak<CodexSession>,
    mut chores: mpsc::UnboundedReceiver<Chore>,
    is_closed: watch::Receiver<bool>,
) {
    let start = async {
        while let Some(chore) = chores.recv().await {
            let run = run_later(Weak::clone(&session), chore);
            let is_closed = is_closed.clone();
            tokio::spawn(async move {
                tokio::select! {
                    () = run => {}
                    () = closed(is_closed) => {}
                }
            });
        }
    };
    tokio::select! {
        () = start => {}
        () = closed(is_closed.clone()) => {}
    }
}

/// A chore that waits first does not keep the session alive meanwhile.
async fn run_later(session: Weak<CodexSession>, chore: Chore) {
    if let Some(delay) = chore.delay() {
        sleep(delay).await;
    }
    if let Some(session) = session.upgrade() {
        session.run_chore(chore).await;
    }
}

/// `restoreAdditionalContext`: the app context as the messages Codex itself makes of it.
fn context_items(context: &Value) -> Vec<Value> {
    let entries = context.as_object().into_iter().flatten();
    entries
        .map(|(key, entry)| {
            let value = entry["value"].as_str().unwrap_or_default();
            let (role, text) = if entry["kind"] == "untrusted" {
                ("user", format!("<external_{key}>{value}</external_{key}>"))
            } else {
                ("developer", format!("<{key}>{value}</{key}>"))
            };
            json!({
                "type": "message",
                "role": role,
                "content": [{ "type": "input_text", "text": text }],
            })
        })
        .collect()
}

fn has_model(thread: &Value) -> bool {
    let model = thread["model"].as_str();
    model.is_some_and(|model| !model.trim().is_empty())
}

impl CodexSession {
    async fn run_chore(self: Arc<Self>, chore: Chore) {
        let (what, limit) = match &chore {
            Chore::InterruptLateChild { .. } => ("interrupt a late child", INTERRUPT_TIMEOUT),
            // A child whose model stays unknown simply shows none.
            Chore::ReadChildModel { native_thread_id } => {
                let read = self.read_child_model(native_thread_id);
                let _ = timeout(CHILD_MODEL_TIMEOUT, read).await;
                return;
            }
            // Older Codex builds lack the list method; their commands stay running.
            Chore::SettleExitedCommands { .. } => ("settle exited commands", TERMINALS_TIMEOUT),
            Chore::RestoreContext { .. } => ("restore app context", CONTEXT_TIMEOUT),
            // These bound themselves.
            Chore::ExpireGoalHold { .. } | Chore::PauseGoalForWake { .. } => {
                ("end a goal run", Duration::MAX)
            }
            Chore::StopOrphanGoalTurn { .. } => ("stop a goal turn without a run", Duration::MAX),
            Chore::FailStalledRetry { .. } => ("stop a stalled turn", INTERRUPT_TIMEOUT),
            Chore::RetryAtCapacity { .. } => ("retry a turn at capacity", Duration::MAX),
            Chore::ReadUsageReset { .. } => ("read a usage limit", Duration::MAX),
            Chore::SamplePromptSuggestion { .. } => ("sample a prompt suggestion", Duration::MAX),
        };
        let failure = match timeout(limit, self.ask_chore(chore)).await {
            Ok(Ok(())) => return,
            Ok(Err(failure)) => failure,
            Err(_) => CodexFailure::TimedOut(limit),
        };
        tracing::warn!(cause = %failure.into_cause(), "Codex session could not {what}.");
    }

    async fn ask_chore(&self, chore: Chore) -> Result<(), CodexFailure> {
        match chore {
            Chore::InterruptLateChild {
                native_thread_id,
                native_turn_id,
            } => {
                let params = json!({ "threadId": native_thread_id, "turnId": native_turn_id });
                self.request("turn/interrupt", &params).await?;
            }
            Chore::ReadChildModel { native_thread_id } => {
                self.read_child_model(&native_thread_id).await?;
            }
            Chore::SettleExitedCommands {
                native_thread_id,
                native_turn_id,
            } => {
                let live = self.live_terminals(&native_thread_id, None).await?;
                self.state().settle_exited_commands(&native_turn_id, &live);
            }
            Chore::ExpireGoalHold {
                native_thread_id,
                hold_id,
            } => self.expire_goal_hold(&native_thread_id, hold_id).await,
            Chore::PauseGoalForWake {
                native_thread_id,
                hold,
            } => {
                self.pause_claimed_goal(&native_thread_id, *hold, true)
                    .await;
            }
            Chore::StopOrphanGoalTurn {
                native_thread_id,
                native_turn_id,
            } => {
                self.stop_orphan_goal_turn(&native_thread_id, &native_turn_id)
                    .await?;
            }
            Chore::RestoreContext {
                native_thread_id,
                context,
            } => {
                let params = json!({
                    "threadId": native_thread_id,
                    "items": context_items(&context),
                });
                self.request("thread/inject_items", &params).await?;
            }
            Chore::FailStalledRetry {
                native_thread_id,
                native_turn_id,
                retry_id,
                ..
            } => {
                let failed = self.state().fail_stalled_retry(&native_turn_id, retry_id);
                if failed {
                    let params = json!({ "threadId": native_thread_id, "turnId": native_turn_id });
                    self.request("turn/interrupt", &params).await?;
                }
            }
            Chore::RetryAtCapacity { failure, .. } => self.retry_at_capacity(*failure).await?,
            Chore::ReadUsageReset { context, terminal } => {
                self.read_usage_reset().await;
                self.state().publish_root_terminal(&context, *terminal);
            }
            Chore::SamplePromptSuggestion { context } => {
                self.sample_prompt_suggestion(&context).await;
            }
        }
        Ok(())
    }

    /// Only resuming a child tells its model on a Codex whose `thread/read` leaves it out.
    async fn read_child_model(&self, native_thread_id: &str) -> Result<(), CodexFailure> {
        let of_child = |answer: &Value| answer["thread"]["id"] == native_thread_id;
        let params = json!({ "threadId": native_thread_id, "includeTurns": false });
        let read = self.request("thread/read", &params).await;
        if let Ok(answer) = read
            && of_child(&answer)
            && has_model(&answer["thread"])
        {
            self.state()
                .child_model_read(native_thread_id, &answer["thread"]);
            return Ok(());
        }
        let params = json!({ "threadId": native_thread_id, "excludeTurns": true });
        let answer = self.request("thread/resume", &params).await?;
        if of_child(&answer) {
            self.state().child_model_read(native_thread_id, &answer);
        }
        Ok(())
    }
}
