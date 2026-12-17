#![allow(dead_code)]

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const CLAUDE_WORKFLOW_TASK_TYPE: &str = "local_workflow";

const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;
const MAX_TIMESTAMP_MS: u64 = 8_640_000_000_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WorkflowAgentState {
    Queued,
    Running,
    Completed,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowPhase {
    pub index: u64,
    pub title: String,
}

/// `OrchestrationV2WorkflowAgent`, fields in contract schema order.
/// Every `Option` field has `#[serde(default, skip_serializing_if = "Option::is_none")]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowAgent {
    pub index: u64,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_thread_id: Option<String>,
    pub state: WorkflowAgentState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase_index: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queued_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
}

/// Same `Option` attributes as above.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowRunHandles {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script_path: Option<String>,
}

/// `OrchestrationV2SubagentWorkflow`; same `Option` attributes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubagentWorkflow {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_handles: Option<WorkflowRunHandles>,
    pub phases: Vec<WorkflowPhase>,
    pub agents: Vec<WorkflowAgent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
}

fn field<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    value.get(key)
}

/// JavaScript `String.prototype.trim`, minus U+0085 and including U+FEFF.
fn trim_js(value: &str) -> &str {
    value.trim_matches(|c: char| (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}')
}

fn text(value: Option<&Value>) -> Option<String> {
    let value = value?.as_str()?;
    let trimmed = trim_js(value);
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// Node's `Number.isSafeInteger(value) && value >= 0`.
fn count(value: Option<&Value>) -> Option<u64> {
    let number = value?.as_number()?;
    if let Some(n) = number.as_u64() {
        return (n <= MAX_SAFE_INTEGER).then_some(n);
    }
    let f = number.as_f64()?;
    if f.is_finite() && f >= 0.0 && f <= MAX_SAFE_INTEGER as f64 && f.fract() == 0.0 {
        Some(f as u64)
    } else {
        None
    }
}

fn timestamp(value: Option<&Value>) -> Option<u64> {
    count(value).filter(|&milliseconds| milliseconds <= MAX_TIMESTAMP_MS)
}

fn preview(value: Option<&Value>) -> Option<String> {
    let value = value?.as_str()?;
    (!value.is_empty()).then(|| value.to_owned())
}

fn parse_phase(entry: &Value) -> Option<WorkflowPhase> {
    let index = count(field(entry, "index"))?;
    let title = text(field(entry, "title"))?;
    Some(WorkflowPhase { index, title })
}

fn parse_agent(entry: &Value) -> Option<WorkflowAgent> {
    let index = count(field(entry, "index"))?;
    let label = text(field(entry, "label"))?;
    let reported_state = text(field(entry, "state")).unwrap_or_default();
    let started_at = timestamp(field(entry, "startedAt"));
    // Claude marks members `start` when scheduled; they only run once a concurrency slot sets startedAt.
    let state = if reported_state == "start" && started_at.is_none() {
        WorkflowAgentState::Queued
    } else {
        match reported_state.as_str() {
            "queued" => WorkflowAgentState::Queued,
            "start" => WorkflowAgentState::Running,
            "done" => WorkflowAgentState::Completed,
            "error" => WorkflowAgentState::Failed,
            _ => WorkflowAgentState::Running,
        }
    };
    let completed_at = match state {
        WorkflowAgentState::Completed | WorkflowAgentState::Failed => {
            // Execution duration excludes startup waits; terminal progress carries the end instant.
            timestamp(field(entry, "lastProgressAt"))
        }
        WorkflowAgentState::Queued | WorkflowAgentState::Running => None,
    };
    Some(WorkflowAgent {
        index,
        label,
        agent_id: text(field(entry, "agentId")),
        child_thread_id: None,
        state,
        phase_index: count(field(entry, "phaseIndex")),
        phase_title: text(field(entry, "phaseTitle")),
        model: text(field(entry, "model")),
        effort: None,
        speed: None,
        attempt: count(field(entry, "attempt")),
        total_tokens: count(field(entry, "tokens")),
        tool_calls: count(field(entry, "toolCalls")),
        duration_ms: count(field(entry, "durationMs")),
        queued_at: timestamp(field(entry, "queuedAt")),
        started_at,
        completed_at,
        prompt: preview(field(entry, "promptPreview")),
        result: preview(field(entry, "resultPreview")),
    })
}

pub fn has_claude_workflow_snapshot(message: &Value) -> bool {
    field(message, "workflow_progress")
        .and_then(Value::as_array)
        .is_some_and(|entries| !entries.is_empty())
}

fn parse_claude_workflow_progress(
    message: &Value,
) -> Option<(Vec<WorkflowPhase>, Vec<WorkflowAgent>)> {
    if !has_claude_workflow_snapshot(message) {
        return None;
    }
    let mut phases = Vec::new();
    let mut agents = Vec::new();
    for entry in field(message, "workflow_progress").and_then(Value::as_array)? {
        match text(field(entry, "type")).as_deref() {
            Some("workflow_phase") => {
                if let Some(phase) = parse_phase(entry) {
                    phases.push(phase);
                }
            }
            Some("workflow_agent") => {
                if let Some(agent) = parse_agent(entry) {
                    agents.push(agent);
                }
            }
            _ => {}
        }
    }
    if phases.is_empty() && agents.is_empty() {
        return None;
    }
    Some((phases, agents))
}

/// The background-launch ACK is the only frame carrying the run's filesystem handles.
pub fn parse_claude_workflow_run_handles(tool_use_result: &Value) -> Option<WorkflowRunHandles> {
    if text(field(tool_use_result, "taskType")).as_deref() != Some(CLAUDE_WORKFLOW_TASK_TYPE) {
        return None;
    }
    let handles = WorkflowRunHandles {
        run_id: text(field(tool_use_result, "runId")),
        transcript_dir: text(field(tool_use_result, "transcriptDir")),
        script_path: text(field(tool_use_result, "scriptPath")),
    };
    if handles.run_id.is_none() && handles.transcript_dir.is_none() && handles.script_path.is_none()
    {
        return None;
    }
    Some(handles)
}

/// JavaScript `{...x, ...y}` over the contract fields: `y` wins where it has a value, and
/// `y`'s index, label and state always win.
fn overlay(x: &WorkflowAgent, y: &WorkflowAgent) -> WorkflowAgent {
    WorkflowAgent {
        index: y.index,
        label: y.label.clone(),
        agent_id: y.agent_id.clone().or_else(|| x.agent_id.clone()),
        child_thread_id: y
            .child_thread_id
            .clone()
            .or_else(|| x.child_thread_id.clone()),
        state: y.state,
        phase_index: y.phase_index.or(x.phase_index),
        phase_title: y.phase_title.clone().or_else(|| x.phase_title.clone()),
        model: y.model.clone().or_else(|| x.model.clone()),
        effort: y.effort.clone().or_else(|| x.effort.clone()),
        speed: y.speed.clone().or_else(|| x.speed.clone()),
        attempt: y.attempt.or(x.attempt),
        total_tokens: y.total_tokens.or(x.total_tokens),
        tool_calls: y.tool_calls.or(x.tool_calls),
        duration_ms: y.duration_ms.or(x.duration_ms),
        queued_at: y.queued_at.or(x.queued_at),
        started_at: y.started_at.or(x.started_at),
        completed_at: y.completed_at.or(x.completed_at),
        prompt: y.prompt.clone().or_else(|| x.prompt.clone()),
        result: y.result.clone().or_else(|| x.result.clone()),
    }
}

fn phase_links_only(agent: &WorkflowAgent) -> WorkflowAgent {
    WorkflowAgent {
        index: agent.index,
        label: agent.label.clone(),
        agent_id: None,
        child_thread_id: None,
        state: agent.state,
        phase_index: agent.phase_index,
        phase_title: agent.phase_title.clone(),
        model: None,
        effort: None,
        speed: None,
        attempt: None,
        total_tokens: None,
        tool_calls: None,
        duration_ms: None,
        queued_at: None,
        started_at: None,
        completed_at: None,
        prompt: None,
        result: None,
    }
}

fn overlay_run_handles(
    previous: Option<&WorkflowRunHandles>,
    next: &WorkflowRunHandles,
) -> WorkflowRunHandles {
    WorkflowRunHandles {
        run_id: next
            .run_id
            .clone()
            .or_else(|| previous.and_then(|handles| handles.run_id.clone())),
        transcript_dir: next
            .transcript_dir
            .clone()
            .or_else(|| previous.and_then(|handles| handles.transcript_dir.clone())),
        script_path: next
            .script_path
            .clone()
            .or_else(|| previous.and_then(|handles| handles.script_path.clone())),
    }
}

/// Returns None without workflow evidence; progress frames omit task_type and ordinary subagents also emit usage.
pub fn merge_claude_workflow_progress(
    previous: Option<&SubagentWorkflow>,
    name: Option<&str>,
    run_handles: Option<&WorkflowRunHandles>,
    message: &Value,
) -> Option<SubagentWorkflow> {
    let snapshot = parse_claude_workflow_progress(message);
    if previous.is_none() && name.is_none() && run_handles.is_none() && snapshot.is_none() {
        return None;
    }

    let reported = field(message, "usage");

    let mut phases_by_index = std::collections::BTreeMap::new();
    if let Some(previous) = previous {
        for phase in &previous.phases {
            phases_by_index.insert(phase.index, phase.clone());
        }
    }
    if let Some((snapshot_phases, _)) = &snapshot {
        for phase in snapshot_phases {
            phases_by_index.insert(phase.index, phase.clone());
        }
    }

    let mut agents_by_index = std::collections::BTreeMap::new();
    if let Some(previous) = previous {
        for agent in &previous.agents {
            agents_by_index.insert(agent.index, agent.clone());
        }
    }
    if let Some((_, snapshot_agents)) = &snapshot {
        for agent in snapshot_agents {
            let prior = agents_by_index.get(&agent.index).cloned();
            let prior_attempt = prior
                .as_ref()
                .and_then(|member| member.attempt)
                .unwrap_or(1);
            let attempt = agent
                .attempt
                .or(prior.as_ref().and_then(|member| member.attempt))
                .unwrap_or(1);
            if prior.is_some() && attempt < prior_attempt {
                continue;
            }
            let restarted = prior.is_some() && attempt > prior_attempt;
            let regressed = !restarted
                && prior.as_ref().is_some_and(|member| {
                    ((member.state == WorkflowAgentState::Completed
                        || member.state == WorkflowAgentState::Failed)
                        && agent.state != member.state)
                        || (member.state == WorkflowAgentState::Running
                            && agent.state == WorkflowAgentState::Queued)
                });
            let merged = if regressed {
                match &prior {
                    Some(member) => overlay(agent, member),
                    None => agent.clone(),
                }
            } else if restarted {
                match &prior {
                    Some(member) => overlay(&phase_links_only(member), agent),
                    None => agent.clone(),
                }
            } else {
                match &prior {
                    Some(member) => overlay(member, agent),
                    None => agent.clone(),
                }
            };
            agents_by_index.insert(agent.index, merged);
        }
    }

    let merged_run_handles = match run_handles {
        None => previous.and_then(|previous| previous.run_handles.clone()),
        Some(next) => Some(overlay_run_handles(
            previous.and_then(|previous| previous.run_handles.as_ref()),
            next,
        )),
    };

    let merged_name = name
        .map(str::to_owned)
        .or_else(|| previous.and_then(|previous| previous.name.clone()));

    Some(SubagentWorkflow {
        name: merged_name,
        run_handles: merged_run_handles,
        phases: phases_by_index.into_values().collect(),
        agents: agents_by_index.into_values().collect(),
        total_tokens: count(reported.and_then(|usage| field(usage, "total_tokens")))
            .or_else(|| previous.and_then(|previous| previous.total_tokens)),
        tool_calls: count(reported.and_then(|usage| field(usage, "tool_uses")))
            .or_else(|| previous.and_then(|previous| previous.tool_calls)),
        duration_ms: count(reported.and_then(|usage| field(usage, "duration_ms")))
            .or_else(|| previous.and_then(|previous| previous.duration_ms)),
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    fn snapshot_frame(entries: Vec<Value>, usage: Option<Value>) -> Value {
        let mut frame = json!({
            "type": "system",
            "subtype": "task_progress",
            "task_id": "w1",
            "description": "Alpha: alpha:one",
            "workflow_progress": entries,
        });
        if let Some(usage) = usage {
            frame
                .as_object_mut()
                .unwrap()
                .insert("usage".to_owned(), usage);
        }
        frame
    }

    fn phase(index: u64, title: &str) -> Value {
        json!({"type": "workflow_phase", "index": index, "title": title})
    }

    fn agent(overrides: Value) -> Value {
        let mut base = json!({
            "type": "workflow_agent",
            "index": 1,
            "label": "alpha:one",
            "state": "start",
            "phaseIndex": 1,
            "phaseTitle": "Alpha",
        });
        if let Some(overrides) = overrides.as_object() {
            let map = base.as_object_mut().unwrap();
            for (key, value) in overrides {
                map.insert(key.clone(), value.clone());
            }
        }
        base
    }

    fn merge(previous: Option<&SubagentWorkflow>, frame: &Value) -> Option<SubagentWorkflow> {
        merge_claude_workflow_progress(previous, None, None, frame)
    }

    #[test]
    fn maps_provider_agent_states_and_per_member_metrics() {
        let workflow = merge(
            None,
            &snapshot_frame(
                vec![
                    phase(1, "Alpha"),
                    agent(json!({
                        "state": "done",
                        "agentId": "a1",
                        "model": "claude-opus-5[1m]",
                        "attempt": 2,
                        "tokens": 71_141,
                        "toolCalls": 3,
                        "durationMs": 1277,
                        "startedAt": 1_700_000_000_000_u64,
                        "lastProgressAt": 1_700_000_004_432_u64,
                        "queuedAt": 1_699_999_999_000_u64,
                        "promptPreview": "Reply with exactly: A1",
                        "resultPreview": "A1",
                    })),
                    agent(json!({
                        "index": 2,
                        "label": "alpha:two",
                        "state": "queued",
                        "lastProgressAt": 1000,
                    })),
                    agent(json!({
                        "index": 3,
                        "state": "progress",
                        "lastProgressAt": 2000,
                    })),
                ],
                None,
            ),
        )
        .unwrap();
        assert_eq!(
            workflow.phases,
            vec![WorkflowPhase {
                index: 1,
                title: "Alpha".to_owned()
            }]
        );
        assert_eq!(
            serde_json::to_value(&workflow.agents[0]).unwrap(),
            json!({
                "index": 1,
                "label": "alpha:one",
                "agentId": "a1",
                "state": "completed",
                "phaseIndex": 1,
                "phaseTitle": "Alpha",
                "model": "claude-opus-5[1m]",
                "attempt": 2,
                "totalTokens": 71_141,
                "toolCalls": 3,
                "durationMs": 1277,
                "queuedAt": 1_699_999_999_000_u64,
                "startedAt": 1_700_000_000_000_u64,
                "completedAt": 1_700_000_004_432_u64,
                "prompt": "Reply with exactly: A1",
                "result": "A1",
            })
        );
        assert_eq!(workflow.agents[1].state, WorkflowAgentState::Queued);
        assert_eq!(workflow.agents[1].completed_at, None);
        assert_eq!(workflow.agents[2].state, WorkflowAgentState::Running);
        assert_eq!(workflow.agents[2].completed_at, None);
    }

    #[test]
    fn keeps_a_started_member_queued_until_the_provider_reports_its_started_at() {
        let scheduled = merge(
            None,
            &snapshot_frame(
                vec![agent(json!({"state": "start", "queuedAt": 1000}))],
                None,
            ),
        )
        .unwrap();
        assert_eq!(scheduled.agents[0].state, WorkflowAgentState::Queued);
        let started = merge(
            Some(&scheduled),
            &snapshot_frame(
                vec![agent(
                    json!({"state": "start", "queuedAt": 1000, "startedAt": 21_000}),
                )],
                None,
            ),
        )
        .unwrap();
        assert_eq!(started.agents[0].state, WorkflowAgentState::Running);
        assert_eq!(started.agents[0].started_at, Some(21_000));
    }

    #[test]
    fn treats_unrecognised_states_as_still_running_rather_than_settled() {
        for state in ["something-new", "toString", "constructor", "__proto__"] {
            let workflow = merge(
                None,
                &snapshot_frame(vec![agent(json!({ "state": state }))], None),
            )
            .unwrap();
            assert_eq!(workflow.agents[0].state, WorkflowAgentState::Running);
        }
    }

    #[test]
    fn keeps_the_roster_through_a_usage_only_frame() {
        let first = merge_claude_workflow_progress(
            None,
            Some("probe-wf"),
            None,
            &snapshot_frame(
                vec![phase(1, "Alpha"), agent(json!({}))],
                Some(json!({"total_tokens": 100, "tool_uses": 1, "duration_ms": 40})),
            ),
        )
        .unwrap();
        let second = merge_claude_workflow_progress(
            Some(&first),
            None,
            None,
            &snapshot_frame(
                vec![],
                Some(json!({"total_tokens": 250, "tool_uses": 2, "duration_ms": 900})),
            ),
        )
        .unwrap();
        assert_eq!(second.agents.len(), 1);
        assert_eq!(second.phases.len(), 1);
        assert_eq!(second.name.as_deref(), Some("probe-wf"));
        assert_eq!(second.total_tokens, Some(250));
    }

    #[test]
    fn keeps_other_members_and_phase_links_when_a_sparse_frame_starts_a_new_attempt() {
        let first = merge(
            None,
            &snapshot_frame(
                vec![
                    phase(1, "Alpha"),
                    agent(json!({
                        "state": "error",
                        "attempt": 1,
                        "promptPreview": "First prompt",
                        "resultPreview": "First result",
                        "tokens": 100,
                        "toolCalls": 2,
                        "durationMs": 50,
                        "queuedAt": 1000,
                        "startedAt": 1010,
                        "lastProgressAt": 2010,
                    })),
                    agent(json!({"index": 2, "state": "done"})),
                ],
                None,
            ),
        )
        .unwrap();
        assert_eq!(first.agents[0].completed_at, Some(2010));
        assert_eq!(first.agents[1].completed_at, None);

        let mut previous = first.clone();
        for member in &mut previous.agents {
            member.effort = Some("max".to_owned());
            member.speed = Some("standard".to_owned());
        }
        let second = merge(
            Some(&previous),
            &snapshot_frame(
                vec![json!({
                    "type": "workflow_agent",
                    "index": 1,
                    "label": "alpha:one",
                    "state": "start",
                    "attempt": 2,
                    "startedAt": 3000,
                })],
                None,
            ),
        )
        .unwrap();
        assert_eq!(
            serde_json::to_value(&second.agents[0]).unwrap(),
            json!({
                "index": 1,
                "label": "alpha:one",
                "state": "running",
                "attempt": 2,
                "startedAt": 3000,
                "phaseIndex": 1,
                "phaseTitle": "Alpha",
            })
        );
        assert_eq!(second.agents[1], previous.agents[1]);
        assert_eq!(second.phases, first.phases);
    }

    #[test]
    fn ignores_an_older_attempt_after_a_retry_completes() {
        let first = merge(
            None,
            &snapshot_frame(
                vec![agent(
                    json!({"state": "done", "attempt": 2, "resultPreview": "New result"}),
                )],
                None,
            ),
        )
        .unwrap();
        let second = merge(
            Some(&first),
            &snapshot_frame(
                vec![agent(
                    json!({"state": "error", "attempt": 1, "resultPreview": "Old result"}),
                )],
                None,
            ),
        )
        .unwrap();
        assert_eq!(second.agents, first.agents);
    }

    #[test]
    fn keeps_member_state_when_the_same_attempt_regresses() {
        for (state, stale_state) in [
            ("done", "start"),
            ("done", "queued"),
            ("error", "start"),
            ("error", "queued"),
            ("start", "queued"),
        ] {
            let first = merge(
                None,
                &snapshot_frame(
                    vec![agent(json!({
                        "state": state,
                        "attempt": 2,
                        "startedAt": 1010,
                        "resultPreview": "Current result",
                    }))],
                    None,
                ),
            )
            .unwrap();
            let second = merge(
                Some(&first),
                &snapshot_frame(
                    vec![agent(json!({
                        "state": stale_state,
                        "attempt": 2,
                        "startedAt": 1010,
                        "resultPreview": "Old result",
                    }))],
                    None,
                ),
            )
            .unwrap();
            assert_eq!(second.agents, first.agents, "{state} -> {stale_state}");
        }
    }

    #[test]
    fn retains_member_fields_omitted_by_a_later_frame_in_the_same_attempt() {
        let first = merge(
            None,
            &snapshot_frame(
                vec![agent(json!({
                    "attempt": 2,
                    "model": "claude-opus-5[1m]",
                    "promptPreview": "Current prompt",
                    "tokens": 100,
                }))],
                None,
            ),
        )
        .unwrap();
        let mut previous = first.clone();
        for member in &mut previous.agents {
            member.effort = Some("xhigh".to_owned());
            member.speed = Some("standard".to_owned());
        }
        let second = merge(
            Some(&previous),
            &snapshot_frame(
                vec![agent(
                    json!({"state": "done", "resultPreview": "Current result"}),
                )],
                None,
            ),
        )
        .unwrap();
        let value = serde_json::to_value(&second.agents[0]).unwrap();
        assert_eq!(
            value,
            json!({
                "index": 1,
                "label": "alpha:one",
                "state": "completed",
                "phaseIndex": 1,
                "phaseTitle": "Alpha",
                "model": "claude-opus-5[1m]",
                "effort": "xhigh",
                "speed": "standard",
                "attempt": 2,
                "totalTokens": 100,
                "prompt": "Current prompt",
                "result": "Current result",
            })
        );
    }

    #[test]
    fn drops_malformed_entries_instead_of_failing_the_frame() {
        let workflow = merge(
            None,
            &snapshot_frame(
                vec![
                    json!({"type": "workflow_phase", "title": "No index"}),
                    json!({"type": "workflow_agent", "index": 4}),
                    json!({"type": "something_else", "index": 1, "title": "Ignored"}),
                    phase(1, "Alpha"),
                ],
                None,
            ),
        )
        .unwrap();
        assert_eq!(
            serde_json::to_string(&workflow).unwrap(),
            r#"{"phases":[{"index":1,"title":"Alpha"}],"agents":[]}"#
        );
    }

    #[test]
    fn reports_nothing_without_workflow_evidence() {
        assert_eq!(
            merge_claude_workflow_progress(
                None,
                None,
                None,
                &json!({"type": "system", "usage": {"total_tokens": 5}}),
            ),
            None
        );
    }

    #[test]
    fn parses_and_merges_run_handles() {
        assert_eq!(
            parse_claude_workflow_run_handles(&json!({
                "taskType": "local_workflow",
                "runId": " r1 ",
                "scriptPath": "/w/s.js",
            })),
            Some(WorkflowRunHandles {
                run_id: Some("r1".to_owned()),
                transcript_dir: None,
                script_path: Some("/w/s.js".to_owned()),
            })
        );
        assert_eq!(
            parse_claude_workflow_run_handles(&json!({"taskType": "local_bash", "runId": "r1"})),
            None
        );
        assert_eq!(
            parse_claude_workflow_run_handles(&json!({"taskType": "local_workflow"})),
            None
        );
        let previous = SubagentWorkflow {
            name: None,
            run_handles: Some(WorkflowRunHandles {
                run_id: Some("r1".to_owned()),
                transcript_dir: Some("/t".to_owned()),
                script_path: None,
            }),
            phases: vec![],
            agents: vec![],
            total_tokens: None,
            tool_calls: None,
            duration_ms: None,
        };
        let merged = merge_claude_workflow_progress(
            Some(&previous),
            None,
            Some(&WorkflowRunHandles {
                script_path: Some("/s".to_owned()),
                ..WorkflowRunHandles::default()
            }),
            &json!({}),
        )
        .unwrap();
        assert_eq!(
            merged.run_handles,
            Some(WorkflowRunHandles {
                run_id: Some("r1".to_owned()),
                transcript_dir: Some("/t".to_owned()),
                script_path: Some("/s".to_owned()),
            })
        );
    }

    #[test]
    fn accepts_only_safe_non_negative_integer_counts() {
        for (value, expected) in [
            (json!(3.0), Some(3)),
            (json!(3.5), None),
            (json!(-1), None),
            (json!(9_007_199_254_740_992_u64), None),
        ] {
            let workflow = merge(
                None,
                &snapshot_frame(vec![agent(json!({"tokens": value}))], None),
            )
            .unwrap();
            assert_eq!(workflow.agents[0].total_tokens, expected);
        }
    }
}
