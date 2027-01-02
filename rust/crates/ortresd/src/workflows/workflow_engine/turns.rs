//! `TurnWatch`, `TurnEnd` and `settleTurn` of `workflowAgent.ts`: one turn of an agent step, seen
//! through to its end.

use std::time::Duration;

use ortres_orchestration::sql_client::Clock;
use serde::{Deserialize, Serialize};

use crate::pull_request::pull_request_service::pull_request_merge_event::Sleep;
use crate::source_control::source_control_repository_service::format_duration;
use crate::workflows::run_references::StepReferences;
use crate::workflows::workflow_agents::{
    AgentResult, AgentTurn, WorkflowAgentError, WorkflowAgents,
};

/// What the engine needs to see one turn of an agent step through to its end.
#[derive(Clone, Serialize, Deserialize)]
pub struct TurnWatch {
    pub agent: AgentWatch,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentWatch {
    pub step: String,
    pub turn: AgentTurn,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_ms: Option<f64>,
    pub owes_output: bool,
    pub on_failure: OnFailure,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OnFailure {
    Pause,
    Return,
}

/// How a watched turn ended: its result, or why it could not be read, which pauses the run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TurnEnd {
    Result(AgentResult),
    Lost(String),
}

fn result_of_nothing(ending: &str, detail: String) -> AgentResult {
    AgentResult {
        ending: ending.to_owned(),
        detail,
        reply: String::new(),
        output: None,
        usage_limited: None,
        reset_at: None,
    }
}

/// The turn's result, or its thread stopped when the step's time is up.
pub async fn settle_turn(
    watch: &AgentWatch,
    agents: &dyn WorkflowAgents,
    references: &StepReferences,
    clock: &Clock,
    sleep: &Sleep,
) -> TurnEnd {
    loop {
        match settled(watch, agents, references, clock, sleep).await {
            Ok(result) => {
                if result.ending == "failed"
                    && result.usage_limited == Some(true)
                    && let Some(reset_at) = result.reset_at.as_deref()
                    && let Some(reset_ms) = ortres_shared::date_parse::date_parse(reset_at)
                {
                    // Hold the step until the limit resets, without spending a retry or sending a
                    // prompt before then.
                    let wait = reset_ms - clock();
                    if wait > 0 {
                        sleep(Duration::from_millis(wait as u64)).await;
                        continue;
                    }
                }
                return TurnEnd::Result(result);
            }
            Err(error) => {
                return TurnEnd::Lost(
                    crate::workflows::workflow_store::detail_cut(&error.reason).to_owned(),
                );
            }
        }
    }
}

async fn settled(
    watch: &AgentWatch,
    agents: &dyn WorkflowAgents,
    references: &StepReferences,
    clock: &Clock,
    sleep: &Sleep,
) -> Result<AgentResult, WorkflowAgentError> {
    let turn = &watch.turn;
    let result_of =
        async |quiet: Option<f64>| match agents.result(turn, quiet, Some(references)).await {
            Err(error) if watch.on_failure == OnFailure::Return => {
                Ok(result_of_nothing("failed", error.reason))
            }
            result => result,
        };
    let (Some(timeout), Some(started_at)) = (watch.timeout_ms, watch.started_at) else {
        return result_of(watch.quiet_ms).await;
    };
    let limit = Duration::from_millis(timeout.max(0.0) as u64);
    let left = (started_at + timeout - clock() as f64).max(0.0);
    tokio::select! {
        biased;
        result = result_of(watch.quiet_ms) => return result,
        () = sleep(Duration::from_millis(left as u64)) => {}
    }
    // A stop that still fails pauses the run, so resuming tries the stop again. A step that
    // returns its failure says the turn may still be running.
    let interrupt = || {
        agents.interrupt(
            &turn.thread_id,
            turn.environment.as_deref(),
            Some(&turn.turn_id),
        )
    };
    let mut stopping = interrupt().await;
    for _ in 0..2 {
        if stopping.is_ok() {
            break;
        }
        stopping = interrupt().await;
    }
    let stop = match stopping {
        Ok(stop) => stop,
        Err(_) if watch.on_failure == OnFailure::Return => "failed".to_owned(),
        Err(error) => return Err(error),
    };
    let late = format!("it was not done after {}", format_duration(limit));
    if stop == "ended" {
        // The turn ended before it could be stopped, maybe long ago, as a run that resumes late
        // finds it. What it left is the answer when it is one.
        let ended = result_of(None).await?;
        if ended.ending != "completed" || !watch.owes_output || ended.output.is_some() {
            return Ok(ended);
        }
        // Stopping the later turn it may answer from could stop someone else's.
        return Ok(result_of_nothing(
            "stopped",
            format!(
                "{late}: its turn ended without its result, and the agent may still be at work on its thread"
            ),
        ));
    }
    let unstopped = if stop == "stopped" {
        ""
    } else {
        ", and its turn could not be stopped"
    };
    Ok(result_of_nothing("stopped", format!("{late}{unstopped}")))
}
