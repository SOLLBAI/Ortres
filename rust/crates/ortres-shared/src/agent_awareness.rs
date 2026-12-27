#![allow(dead_code)]

//! Port of `packages/shared/src/agentAwareness.ts`.

use serde_json::Value;
use time::OffsetDateTime;
use time::UtcOffset;
use time::format_description::well_known::Rfc3339;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AgentAwarenessPhase {
    Starting,
    Running,
    WaitingForApproval,
    WaitingForInput,
    Completed,
    Failed,
    Stale,
}

impl AgentAwarenessPhase {
    /// The wire name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Running => "running",
            Self::WaitingForApproval => "waiting_for_approval",
            Self::WaitingForInput => "waiting_for_input",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Stale => "stale",
        }
    }
}

/// `SubagentRequestAwareness`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubagentRequestAwareness {
    pub request_id: String,
    /// The child's own update time, which moves whenever its request changes.
    pub updated_at: String,
    /// A card only the user can answer, rather than an approval.
    pub waits_for_input: Option<bool>,
}

/// `turnItemCanChangeUserWait`.
pub fn turn_item_can_change_user_wait(item_type: &str) -> bool {
    item_type == "secret_request" || item_type == "link_request" || item_type == "user_message"
}

fn is_provider_native_subagent_thread(thread: &Value) -> bool {
    let relationship = thread
        .get("lineage")
        .and_then(|lineage| lineage.get("relationshipToParent"))
        .and_then(Value::as_str);
    let creation_source = thread.get("creationSource").and_then(Value::as_str);
    relationship == Some("subagent") && creation_source == Some("provider")
}

/// `subagentAwaitsUser`.
pub fn subagent_awaits_user(thread: &Value) -> bool {
    let Some(pending) = thread
        .get("pendingRuntimeRequest")
        .filter(|pending| !pending.is_null())
    else {
        return false;
    };
    let kind = pending.get("kind").and_then(Value::as_str);
    let Some(kind) = kind else {
        return false;
    };
    let relationship = thread
        .get("lineage")
        .and_then(|lineage| lineage.get("relationshipToParent"))
        .and_then(Value::as_str);
    kind != "auth_refresh"
        && (kind != "user_input" || pending.get("userOnly").and_then(Value::as_bool) == Some(true))
        && relationship == Some("subagent")
        && !is_provider_native_subagent_thread(thread)
        && thread
            .get("activityRunStatus")
            .is_some_and(|status| !status.is_null())
}

/// `AgentAwarenessState`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentAwarenessState {
    pub environment_id: String,
    pub thread_id: String,
    pub project_title: String,
    pub thread_title: String,
    pub phase: AgentAwarenessPhase,
    pub headline: String,
    pub detail: Option<String>,
    pub model_title: String,
    pub updated_at: String,
    pub deep_link: String,
}

fn is_uri_component_unreserved(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
        )
}

/// `encodeURIComponent`.
pub fn encode_uri_component(value: &str) -> String {
    let mut encoded = String::new();
    for &byte in value.as_bytes() {
        if is_uri_component_unreserved(byte) {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

/// `buildAgentAwarenessDeepLink`.
pub fn build_agent_awareness_deep_link(environment_id: &str, thread_id: &str) -> String {
    format!(
        "/threads/{}/{}",
        encode_uri_component(environment_id),
        encode_uri_component(thread_id)
    )
}

/// `ProjectThreadAwarenessV2Input` as JSON (contract thread/project types are not generated yet).
pub type ProjectThreadAwarenessV2Input = Value;

/// `isListedThreadLineage`.
pub fn is_listed_thread_lineage(lineage: Option<&Value>) -> bool {
    let Some(lineage) = lineage else {
        return true;
    };
    let relationship = lineage.get("relationshipToParent").and_then(Value::as_str);
    let side_chat = lineage.get("sideChat").and_then(Value::as_bool);
    let workflow_step = lineage.get("workflowStep").and_then(Value::as_bool);
    relationship != Some("subagent") && side_chat != Some(true) && workflow_step != Some(true)
}

fn pending_background_tasks(thread: &Value) -> Vec<Value> {
    thread
        .get("pendingBackgroundTasks")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

fn background_work_kind_holds_completion(kind: Option<&str>) -> bool {
    matches!(kind, Some("subagent" | "background_task"))
}

/// `backgroundWorkHoldsCompletion`.
pub fn background_work_holds_completion(tasks: &[Value]) -> bool {
    tasks.iter().any(|task| {
        task.get("awaited").and_then(Value::as_bool) == Some(true)
            || background_work_kind_holds_completion(task.get("kind").and_then(Value::as_str))
    })
}

/// `isPullRequestWatchTask`.
pub fn is_pull_request_watch_task(task: &Value) -> bool {
    task.get("taskId")
        .and_then(Value::as_str)
        .is_some_and(|task_id| task_id.starts_with("pull-request-watch:"))
}

fn monitor_holds_wake_completion(thread: &Value) -> bool {
    thread
        .get("latestRunBackgroundWake")
        .and_then(Value::as_bool)
        == Some(true)
        && pending_background_tasks(thread).iter().any(|task| {
            task.get("kind").and_then(Value::as_str) == Some("monitor")
                && !is_pull_request_watch_task(task)
        })
}

fn parse_utc(value: &str) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(value, &Rfc3339).ok()
}

fn format_iso(value: OffsetDateTime) -> String {
    let value = value.to_offset(UtcOffset::UTC);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        value.year(),
        u8::from(value.month()),
        value.day(),
        value.hour(),
        value.minute(),
        value.second(),
        value.millisecond()
    )
}

fn parse_subagent_request(input: &Value) -> Option<SubagentRequestAwareness> {
    let request = input.get("pendingSubagentRequest")?;
    if request.is_null() {
        return None;
    }
    Some(SubagentRequestAwareness {
        request_id: request
            .get("requestId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        updated_at: request
            .get("updatedAt")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        waits_for_input: request.get("waitsForInput").and_then(Value::as_bool),
    })
}

/// `resolveThreadAwarenessPhaseV2`.
pub fn resolve_thread_awareness_phase_v2(
    thread: &Value,
    subagent_request: Option<&SubagentRequestAwareness>,
) -> Option<AgentAwarenessPhase> {
    let pending = thread
        .get("pendingRuntimeRequest")
        .filter(|pending| !pending.is_null());
    let pending_kind = pending
        .and_then(|pending| pending.get("kind"))
        .and_then(Value::as_str);
    if pending_kind == Some("user_input") {
        return Some(AgentAwarenessPhase::WaitingForInput);
    }
    if pending.is_some() && pending_kind != Some("auth_refresh") {
        return Some(AgentAwarenessPhase::WaitingForApproval);
    }
    if let Some(subagent_request) = subagent_request {
        return Some(if subagent_request.waits_for_input == Some(true) {
            AgentAwarenessPhase::WaitingForInput
        } else {
            AgentAwarenessPhase::WaitingForApproval
        });
    }
    let run_status = thread
        .get("activityRunStatus")
        .filter(|status| !status.is_null())
        .or_else(|| thread.get("status"))
        .and_then(Value::as_str);
    match run_status? {
        "preparing" | "starting" => Some(AgentAwarenessPhase::Starting),
        "running" | "waiting" => Some(AgentAwarenessPhase::Running),
        "completed" => Some(
            if background_work_holds_completion(&pending_background_tasks(thread))
                || monitor_holds_wake_completion(thread)
            {
                AgentAwarenessPhase::Running
            } else {
                AgentAwarenessPhase::Completed
            },
        ),
        "failed" => Some(AgentAwarenessPhase::Failed),
        "idle" | "queued" | "interrupted" | "cancelled" | "rolled_back" => None,
        _ => None,
    }
}

/// `headlineForPhase`.
pub fn headline_for_phase(phase: AgentAwarenessPhase) -> &'static str {
    match phase {
        AgentAwarenessPhase::Starting => "Starting agent",
        AgentAwarenessPhase::Running => "Agent is working",
        AgentAwarenessPhase::WaitingForApproval => "Approval needed",
        AgentAwarenessPhase::WaitingForInput => "Waiting for input",
        AgentAwarenessPhase::Completed => "Agent finished",
        AgentAwarenessPhase::Failed => "Agent failed",
        AgentAwarenessPhase::Stale => "Update delayed",
    }
}

/// `projectThreadAwarenessV2`.
pub fn project_thread_awareness_v2(
    input: &ProjectThreadAwarenessV2Input,
) -> Option<AgentAwarenessState> {
    let environment_id = input.get("environmentId")?.as_str()?.to_string();
    let project_title = input.get("project")?.get("title")?.as_str()?.to_string();
    let thread = input.get("thread")?;
    if !is_listed_thread_lineage(thread.get("lineage")) {
        return None;
    }
    let subagent_request = parse_subagent_request(input);
    let phase = resolve_thread_awareness_phase_v2(thread, subagent_request.as_ref())?;
    if phase == AgentAwarenessPhase::Completed
        && thread
            .get("latestRunStopRequested")
            .and_then(Value::as_bool)
            == Some(true)
    {
        return None;
    }
    let run_status = thread
        .get("activityRunStatus")
        .filter(|status| !status.is_null())
        .or_else(|| thread.get("status"))
        .and_then(Value::as_str);
    if thread.get("settledOverride").and_then(Value::as_str) == Some("settled")
        && (phase == AgentAwarenessPhase::Completed
            || phase == AgentAwarenessPhase::Failed
            || (phase == AgentAwarenessPhase::Running && run_status == Some("completed")))
        && !background_work_holds_completion(&pending_background_tasks(thread))
    {
        return None;
    }
    let detail = match phase {
        AgentAwarenessPhase::Completed => Some("Review the completed task.".to_string()),
        AgentAwarenessPhase::Failed => Some("The agent run failed.".to_string()),
        _ => None,
    };
    let thread_id = thread.get("id")?.as_str()?.to_string();
    let thread_updated_at = parse_utc(thread.get("updatedAt")?.as_str()?)?;
    let updated_at = match &subagent_request {
        None => format_iso(thread_updated_at),
        Some(request) => {
            let child_updated_at = parse_utc(&request.updated_at)?;
            format_iso(thread_updated_at.max(child_updated_at))
        }
    };
    let model_title = thread
        .get("modelSelection")
        .and_then(|selection| selection.get("model"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    Some(AgentAwarenessState {
        environment_id: environment_id.clone(),
        thread_id: thread_id.clone(),
        project_title,
        thread_title: thread
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        phase,
        headline: headline_for_phase(phase).to_string(),
        detail,
        model_title,
        updated_at,
        deep_link: build_agent_awareness_deep_link(&environment_id, &thread_id),
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    const NOW: &str = "2026-05-22T12:00:00.000Z";

    fn v2_thread(overrides: Value) -> Value {
        let mut base = json!({
            "id": "thread-2",
            "lineage": {
                "rootThreadId": "thread-2",
                "parentThreadId": null,
                "relationshipToParent": null
            },
            "title": "Integrate orchestration",
            "modelSelection": {"instanceId": "codex", "model": "gpt-5.4"},
            "status": "running",
            "pendingRuntimeRequest": null,
            "settledOverride": null,
            "updatedAt": NOW
        });
        let base_object = base.as_object_mut().expect("base object");
        for (key, value) in overrides.as_object().expect("overrides object") {
            base_object.insert(key.clone(), value.clone());
        }
        base
    }

    fn input(thread: Value) -> Value {
        json!({
            "environmentId": "env-1",
            "project": {"title": "t3code"},
            "thread": thread
        })
    }

    fn phase_name(phase: AgentAwarenessPhase) -> &'static str {
        match phase {
            AgentAwarenessPhase::Starting => "starting",
            AgentAwarenessPhase::Running => "running",
            AgentAwarenessPhase::WaitingForApproval => "waiting_for_approval",
            AgentAwarenessPhase::WaitingForInput => "waiting_for_input",
            AgentAwarenessPhase::Completed => "completed",
            AgentAwarenessPhase::Failed => "failed",
            AgentAwarenessPhase::Stale => "stale",
        }
    }

    fn phase_of(input: &Value) -> Option<&'static str> {
        project_thread_awareness_v2(input).map(|state| phase_name(state.phase))
    }

    #[test]
    fn does_not_announce_completion_after_a_manual_stop() {
        let base = input(v2_thread(json!({"status": "completed"})));
        assert_eq!(phase_of(&base), Some("completed"));
        let stopped = input(v2_thread(
            json!({"status": "completed", "latestRunStopRequested": true}),
        ));
        assert_eq!(project_thread_awareness_v2(&stopped), None);
    }

    #[test]
    fn wake_run_monitor_cases() {
        let cases = [
            (
                "holds a wake run",
                true,
                json!([{"taskId": "watch", "kind": "monitor"}]),
                "running",
            ),
            (
                "completes a wake run once its monitor ends",
                true,
                json!([]),
                "completed",
            ),
            (
                "holds a wake run while a monitor remains beside other work",
                true,
                json!([
                    {"taskId": "build", "kind": "command"},
                    {"taskId": "watch", "kind": "monitor"}
                ]),
                "running",
            ),
            (
                "completes a wake run with only a command pending",
                true,
                json!([{"taskId": "build", "kind": "command"}]),
                "completed",
            ),
            (
                "completes a run the user started",
                false,
                json!([{"taskId": "watch", "kind": "monitor"}]),
                "completed",
            ),
        ];
        for (label, latest_run_background_wake, tasks, expected) in cases {
            let value = input(v2_thread(json!({
                "status": "completed",
                "latestRunBackgroundWake": latest_run_background_wake,
                "pendingBackgroundTasks": tasks
            })));
            assert_eq!(phase_of(&value), Some(expected), "{label}");
        }
    }

    #[test]
    fn does_not_publish_subagent_or_side_chat_activity() {
        let cases = [
            ("running", "subagent"),
            ("completed", "subagent"),
            ("failed", "subagent"),
            ("running", "side chat"),
        ];
        for (status, kind) in cases {
            let lineage = if kind == "subagent" {
                json!({"rootThreadId": "parent", "parentThreadId": "parent", "relationshipToParent": "subagent"})
            } else {
                json!({"rootThreadId": "parent", "parentThreadId": "parent", "relationshipToParent": "fork", "sideChat": true})
            };
            let value = input(v2_thread(json!({"status": status, "lineage": lineage})));
            assert_eq!(project_thread_awareness_v2(&value), None, "{status} {kind}");
        }
    }

    #[test]
    fn keeps_an_older_activity_run_visible_over_a_newer_cancelled_run() {
        let value = input(v2_thread(
            json!({"status": "cancelled", "activityRunStatus": "running"}),
        ));
        let awareness = project_thread_awareness_v2(&value).expect("awareness");
        assert_eq!(phase_name(awareness.phase), "running");
        assert_eq!(awareness.headline, "Agent is working");
    }

    #[test]
    fn removes_settled_work() {
        let cases = [
            ("completed", "completed", false),
            ("failed", "failed", false),
            ("monitor-held", "completed", true),
        ];
        for (label, status, latest_run_background_wake) in cases {
            let value = input(v2_thread(json!({
                "status": status,
                "settledOverride": "settled",
                "latestRunBackgroundWake": latest_run_background_wake,
                "pendingBackgroundTasks": [{"taskId": "watch", "kind": "monitor"}]
            })));
            assert_eq!(project_thread_awareness_v2(&value), None, "{label}");
        }
    }

    #[test]
    fn keeps_settled_active_work_visible() {
        for status in ["starting", "running", "waiting"] {
            let value = input(v2_thread(
                json!({"status": status, "settledOverride": "settled"}),
            ));
            let awareness = project_thread_awareness_v2(&value).expect("awareness");
            assert_eq!(
                phase_name(awareness.phase),
                if status == "starting" {
                    "starting"
                } else {
                    "running"
                }
            );
        }
    }

    #[test]
    fn keeps_a_settled_terminal_thread_with_a_pending_request() {
        for kind in ["user_input", "command"] {
            let value = input(v2_thread(json!({
                "status": "completed",
                "settledOverride": "settled",
                "pendingRuntimeRequest": {
                    "id": "request-settled",
                    "kind": kind,
                    "createdAt": NOW
                }
            })));
            let awareness = project_thread_awareness_v2(&value).expect("awareness");
            assert_eq!(
                phase_name(awareness.phase),
                if kind == "user_input" {
                    "waiting_for_input"
                } else {
                    "waiting_for_approval"
                }
            );
        }
    }

    #[test]
    fn keeps_settled_work_held_open_by_an_awaited_monitor() {
        let value = input(v2_thread(json!({
            "status": "completed",
            "settledOverride": "settled",
            "pendingBackgroundTasks": [{"taskId": "watch", "kind": "monitor", "awaited": true}]
        })));
        assert_eq!(phase_of(&value), Some("running"));
    }

    #[test]
    fn reports_a_completed_run_waiting_on_background_work() {
        let cases = [
            (
                "only a dev server",
                "completed",
                json!([{"taskId": "dev", "kind": "command"}]),
            ),
            (
                "a dev server's watchdog monitor",
                "completed",
                json!([{"taskId": "watch", "kind": "monitor"}]),
            ),
            (
                "a command the agent waits on",
                "running",
                json!([{"taskId": "tests", "kind": "command", "awaited": true}]),
            ),
            (
                "a dev server and a subagent",
                "running",
                json!([
                    {"taskId": "dev", "kind": "command"},
                    {"taskId": "review", "kind": "subagent"}
                ]),
            ),
        ];
        for (label, expected, tasks) in cases {
            let value = input(v2_thread(json!({
                "status": "completed",
                "pendingBackgroundTasks": tasks
            })));
            assert_eq!(phase_of(&value), Some(expected), "{label}");
        }
    }

    #[test]
    fn reports_an_async_question_as_input_while_the_run_keeps_working() {
        let value = input(v2_thread(json!({
            "pendingRuntimeRequest": {
                "id": "request-async",
                "kind": "user_input",
                "createdAt": NOW,
                "blocking": false
            }
        })));
        let awareness = project_thread_awareness_v2(&value).expect("awareness");
        assert_eq!(phase_name(awareness.phase), "waiting_for_input");
        assert_eq!(awareness.headline, "Waiting for input");
    }

    #[test]
    fn does_not_present_authentication_refreshes_as_user_approvals() {
        let value = input(v2_thread(json!({
            "pendingRuntimeRequest": {
                "id": "request-auth-refresh",
                "kind": "auth_refresh",
                "createdAt": NOW
            }
        })));
        let awareness = project_thread_awareness_v2(&value).expect("awareness");
        assert_eq!(phase_name(awareness.phase), "running");
        assert_eq!(awareness.headline, "Agent is working");
    }

    #[test]
    fn helper_branches_and_deep_link() {
        for item_type in ["secret_request", "link_request", "user_message"] {
            assert!(turn_item_can_change_user_wait(item_type));
        }
        assert!(!turn_item_can_change_user_wait("command_execution"));

        let native = json!({
            "lineage": {"relationshipToParent": "subagent"},
            "creationSource": "provider",
            "activityRunStatus": "running",
            "pendingRuntimeRequest": {"kind": "user_input", "userOnly": true}
        });
        assert!(!subagent_awaits_user(&native));
        let app_owned = json!({
            "lineage": {"relationshipToParent": "subagent"},
            "creationSource": "user",
            "activityRunStatus": "running",
            "pendingRuntimeRequest": {"kind": "link_request"}
        });
        assert!(subagent_awaits_user(&app_owned));
        assert_eq!(
            build_agent_awareness_deep_link("env 1/é", "thread:2"),
            "/threads/env%201%2F%C3%A9/thread%3A2"
        );

        let mut parent = input(v2_thread(json!({})));
        parent
            .as_object_mut()
            .expect("parent object")
            .insert(
                "pendingSubagentRequest".to_string(),
                json!({"requestId": "r1", "updatedAt": "2026-05-22T12:00:05.000Z", "waitsForInput": true}),
            );
        let awareness = project_thread_awareness_v2(&parent).expect("parent awareness");
        assert_eq!(phase_name(awareness.phase), "waiting_for_input");
        assert_eq!(awareness.updated_at, "2026-05-22T12:00:05.000Z");
        assert_eq!(awareness.detail, None);
        assert_eq!(awareness.deep_link, "/threads/env-1/thread-2");

        // Lineage filtering and completed/failed detail.
        let hidden_step = input(v2_thread(json!({
            "status": "completed",
            "lineage": {"rootThreadId": "thread-2", "parentThreadId": null, "relationshipToParent": null, "workflowStep": true}
        })));
        assert_eq!(project_thread_awareness_v2(&hidden_step), None);
        let failed = input(v2_thread(json!({"status": "failed"})));
        let awareness = project_thread_awareness_v2(&failed).expect("failed awareness");
        assert_eq!(awareness.detail.as_deref(), Some("The agent run failed."));
        assert_eq!(
            headline_for_phase(AgentAwarenessPhase::Stale),
            "Update delayed"
        );
    }
}
