#![allow(dead_code)]
#![allow(clippy::too_many_arguments)]

//! Workflow agents service contract, ported from
//! `apps/server/src/workflows/WorkflowAgents.ts`.

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::run_references::StepReferences;

/// `WorkflowAgentError` (`Schema.TaggedError` "WorkflowAgentError").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowAgentError {
    pub reason: String,
}

impl fmt::Display for WorkflowAgentError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.reason)
    }
}

impl std::error::Error for WorkflowAgentError {}

/// `AgentModel`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentModel {
    pub instance_id: String,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<Vec<Value>>,
}

/// `AgentLaunch`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AgentLaunch {
    /// An `OrchestrationV2ThreadLaunchWorkspaceStrategy`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interaction_mode: Option<String>,
}

/// `AgentTurn`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentTurn {
    pub thread_id: String,
    pub turn_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed: Option<String>,
}

/// `AgentResult`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentResult {
    pub ending: String,
    pub detail: String,
    pub reply: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<Value>,
    /// `usageLimited`: the turn failed because the provider usage limit was reached.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "usageLimited"
    )]
    pub usage_limited: Option<bool>,
    /// The time the provider says the limit resets.
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "resetAt")]
    pub reset_at: Option<String>,
}

/// `launchOnContinue` — what a continued thread says to options that only shape a new one.
#[allow(non_upper_case_globals)]
pub static launchOnContinue: LazyLock<WorkflowAgentError> = LazyLock::new(|| {
    WorkflowAgentError {
    reason: "`workspace`, `runtimeMode` and `interactionMode` shape a new thread. A continued `thread` keeps how it started.".to_string(),
}
});

/// `isProjectPath`.
pub fn is_project_path(project: &str) -> bool {
    project.starts_with('/') || ortres_paths::is_windows_drive_path(project)
}

type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// `WorkflowAgents` service — the server implements it with threads; tests stand in for it.
/// `references` is what the step calling `result` touches.
pub trait WorkflowAgents: Send + Sync {
    fn start<'a>(
        &'a self,
        key: &'a str,
        run_id: &'a str,
        workflow: &'a str,
        step: &'a str,
        title: &'a str,
        prompt: &'a str,
        output_schema: Option<&'a Value>,
        model: Option<&'a AgentModel>,
        project: Option<&'a str>,
        environment: Option<&'a str>,
        thread: Option<&'a str>,
        issue: Option<&'a Value>,
        launch: Option<&'a AgentLaunch>,
    ) -> BoxFuture<'a, Result<AgentTurn, WorkflowAgentError>>;

    fn result<'a>(
        &'a self,
        turn: &'a AgentTurn,
        quiet_ms: Option<f64>,
        references: Option<&'a StepReferences>,
    ) -> BoxFuture<'a, Result<AgentResult, WorkflowAgentError>>;

    fn interrupt<'a>(
        &'a self,
        thread_id: &'a str,
        environment: Option<&'a str>,
        turn_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<String, WorkflowAgentError>>;
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn workflow_agent_error_uses_its_reason_as_message() {
        let error = WorkflowAgentError {
            reason: "`workspace`, `runtimeMode` and `interactionMode` shape a new thread. A continued `thread` keeps how it started.".to_string(),
        };
        assert_eq!(error.to_string(), error.reason);
    }

    #[test]
    fn continues_launch_keeps_the_same_reason() {
        assert_eq!(
            launchOnContinue.reason,
            "`workspace`, `runtimeMode` and `interactionMode` shape a new thread. A continued `thread` keeps how it started."
        );
    }

    #[test]
    fn project_paths_are_posix_absolute_or_windows_drive_paths() {
        assert!(is_project_path("/Users/ada/repo"));
        assert!(is_project_path("C:\\Users\\ada\\repo"));
        assert!(!is_project_path("relative/repo"));
        assert!(!is_project_path(""));
    }

    #[test]
    fn agent_turn_and_result_round_trip_json_fields() {
        let turn = AgentTurn {
            thread_id: "threadId".to_string(),
            turn_id: "turnId".to_string(),
            environment: None,
            started_at: Some(1_700_000_000_000.0),
            failed: None,
        };
        let encoded = serde_json::to_value(&turn).expect("serialize turn");
        assert_eq!(
            encoded,
            json!({"threadId": "threadId", "turnId": "turnId", "startedAt": 1_700_000_000_000.0})
        );
        let result: AgentResult = serde_json::from_value(json!({
            "ending": "completed",
            "detail": "detail",
            "reply": "reply",
            "output": {"ok": true},
        }))
        .expect("deserialize result");
        assert_eq!(result.ending, "completed");
        assert_eq!(result.output, Some(json!({"ok": true})));
        for ending in ["completed", "failed", "stopped"] {
            let result: AgentResult = serde_json::from_value(json!({
                "ending": ending,
                "detail": "",
                "reply": "",
            }))
            .expect("ending literal");
            assert_eq!(result.ending, ending);
        }
    }
}
