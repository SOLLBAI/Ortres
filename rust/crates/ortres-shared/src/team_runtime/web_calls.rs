//! Repeats calls that the web app's own tests made of these rules, and expects the web's answers.
//! `web_calls.json` holds the calls; a value used more than once stands in `values`, by its place.

use std::collections::{HashMap, HashSet, VecDeque};

use serde_json::{Value, json};

use super::inbox::{idle_manager_turn, inbox_turn};
use super::recovery::{RecoveryStep, Resume, RunFailure, recovery_step, resume_request};
use super::requests::{Handoff, StartRequest, start_request};
use super::settle::{Settle, settle_request};
use super::stamp::Stamp;
use super::state::State;
use super::taking_back::{apply_cancels, return_cards};
use super::task_cards::number_cards;
use super::task_queue::{QueueChange, apply_queue_ops, queue_dispatch};
use super::turn::{Cancel, CardEdit, Mark, NewCard, QueueOp, Return, Send};

fn whole(value: &Value, values: &[Value]) -> Value {
    match value {
        Value::Array(list) => list.iter().map(|item| whole(item, values)).collect(),
        Value::Object(fields) => match fields.get("$").and_then(Value::as_u64) {
            Some(at) => whole(&values[usize::try_from(at).unwrap()], values),
            None => fields
                .iter()
                .map(|(key, item)| (key.clone(), whole(item, values)))
                .collect(),
        },
        _ => value.clone(),
    }
}

/// The document as it stands, without what `parse` adds to one it opens.
fn state(doc: &Value) -> State {
    let mut doc = doc.clone();
    for key in ["agents", "edges", "groups"] {
        if doc[key].is_null() {
            doc[key] = json!([]);
        }
    }
    serde_json::from_value(doc).unwrap()
}

fn text(value: &Value) -> Option<String> {
    value.as_str().map(str::to_owned)
}

fn string(value: &Value) -> String {
    text(value).unwrap_or_default()
}

fn flag(value: &Value) -> bool {
    value == &Value::Bool(true)
}

fn list(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

fn texts(value: &Value) -> Vec<String> {
    list(value).iter().filter_map(text).collect()
}

fn some_texts(value: &Value) -> Option<Vec<String>> {
    value.is_array().then(|| texts(value))
}

fn failure(value: &Value) -> Option<RunFailure> {
    value.is_object().then(|| RunFailure {
        class: string(&value["class"]),
        message: string(&value["message"]),
        code: text(&value["code"]),
    })
}

fn queue_op(op: &Value) -> QueueOp {
    let key = string(&op["key"]);
    let (to, exclude) = (some_texts(&op["to"]), some_texts(&op["exclude"]));
    let (after, urgent) = (some_texts(&op["after"]), op["urgent"].as_bool());
    let review = op["review"].as_bool();
    match op["kind"].as_str().unwrap() {
        "add" => QueueOp::Add(NewCard {
            key,
            task: string(&op["task"]),
            card: op["card"].as_u64(),
            to,
            exclude,
            after,
            urgent,
            review,
            worktree: op["worktree"].as_bool(),
        }),
        "edit" => QueueOp::Edit(CardEdit {
            key,
            task: text(&op["task"]),
            to,
            exclude,
            after,
            urgent,
            review,
        }),
        "remove" => QueueOp::Remove { key },
        "reorder" => QueueOp::Reorder {
            key,
            before: text(&op["before"]),
            position: op["position"].as_i64(),
        },
        "send" => QueueOp::Send {
            key,
            to: string(&op["to"]),
        },
        "unreadable" => QueueOp::Unreadable {
            tool: string(&op["tool"]).leak(),
        },
        other => panic!("unknown change {other}"),
    }
}

fn cancel(value: &Value) -> Cancel {
    Cancel {
        members: texts(&value["members"]),
        reason: string(&value["reason"]),
        quiet: flag(&value["quiet"]),
    }
}

fn step(value: &Value) -> RecoveryStep {
    match value["kind"].as_str().unwrap() {
        "continue" => RecoveryStep::Continue {
            wait_ms: value["waitMs"].as_i64(),
        },
        "compact" => RecoveryStep::Compact,
        "fresh" => RecoveryStep::Fresh,
        "switch" => RecoveryStep::Switch {
            instance_id: string(&value["instanceId"]),
            label: string(&value["label"]),
            model: string(&value["model"]),
            new_session: flag(&value["newSession"]),
        },
        other => panic!("unknown step {other}"),
    }
}

/// Evens out what the web's tests leave open: names of new ids, which are made in a free order,
/// fields that are not there, times from the web's own clock, and what JavaScript writes for a
/// model that a test left out.
fn plain(value: &Value, ids: &HashSet<String>, seen: &mut HashMap<String, String>) -> Value {
    let is_empty = |value: &Value| value.is_null() || value == "" || value == &json!([]);
    match value {
        Value::String(id)
            if ids.contains(id) || id.starts_with("extra-") || id.starts_with("agent-myb6a") =>
        {
            let name = format!("new {}", seen.len());
            json!(seen.entry(id.clone()).or_insert(name))
        }
        Value::String(time) if time.starts_with("2026-12-31T") => json!("now"),
        Value::String(text) => json!(text.replace("undefined", "")),
        Value::Array(list) => list.iter().map(|it| plain(it, ids, seen)).collect(),
        Value::Object(fields) => fields
            .iter()
            .filter(|(_, item)| !is_empty(item))
            .map(|(key, item)| (key.clone(), plain(item, ids, seen)))
            .collect(),
        _ => value.clone(),
    }
}

/// The document with its cards numbered, which this port does after each change.
fn doc(state: &State) -> Value {
    let mut state = state.clone();
    number_cards(&mut state);
    serde_json::to_value(state).unwrap()
}

/// What this port answers and what the web answered.
fn repeat(call: &Value, ids: &[String]) -> (Value, Value) {
    let (args, result) = (&call["args"], &call["result"]);
    let input = &args[1];
    let mut ids: VecDeque<String> = ids.to_vec().into();
    let mut extra = 0;
    let mut new_id = || {
        ids.pop_front().unwrap_or_else(|| {
            extra += 1;
            format!("extra-{extra}")
        })
    };
    let at = string(&input["at"]);
    let mut stamp = Stamp {
        at: &at,
        ids: &mut new_id,
    };
    let group_id = string(&input["groupId"]);
    let manager_id = string(&input["managerId"]);
    match call["fn"].as_str().unwrap() {
        "startGroupRequest" => {
            let mut state = state(&args[0]);
            let start = StartRequest {
                group_id,
                agent_id: string(&input["agentId"]),
                text: string(&input["text"]),
                request_id: string(&input["requestId"]),
                thread_id: text(&input["threadId"])
                    .or_else(|| state.agent(&string(&input["agentId"]))?.thread_id.clone())
                    .unwrap_or_default(),
                new_session: flag(&input["newSession"]),
                turn_message_id: string(&input["turnMessageId"]),
                handoff: input["handoff"].is_object().then(|| Handoff {
                    from_agent_id: string(&input["handoff"]["fromAgentId"]),
                    task_id: string(&input["handoff"]["taskId"]),
                }),
                batched_message_ids: texts(&input["batchedMessageIds"]),
                depth: input["depth"].as_u64(),
                answers_manager: flag(&input["answersManager"]),
                hidden: flag(&input["hidden"]),
                continues_task_id: text(&input["continuesTaskId"]),
                takeover: flag(&input["takeover"]),
                status_wake: flag(&input["statusWake"]),
                supersedes_task_id: text(&input["supersedesTaskId"]),
                resumes_task_id: text(&input["resumesTaskId"]),
                reports_task_ids: texts(&input["reportsTaskIds"]),
                answers_message_id: None,
            };
            start_request(&mut state, start, &mut stamp);
            if input["threadId"].is_null() {
                // The runtime always names the session; some of the web's tests do not.
                for request in &mut state.group_requests {
                    if Some(request.id.as_str()) == input["requestId"].as_str() {
                        request.thread_id = None;
                    }
                }
            }
            (doc(&state), doc(&self::state(result)))
        }
        "settleGroupRequest" => {
            let mut state = state(&args[0]);
            let failed = failure(&input["failure"]);
            let mark = input["mark"].is_object().then(|| Mark {
                status: string(&input["mark"]["status"]),
                note: text(&input["mark"]["note"]),
            });
            let sends: Vec<Send> = list(&input["sends"])
                .iter()
                .map(|send| Send {
                    message: string(&send["message"]),
                    reply: text(&send["reply"]),
                    tasks: list(&send["tasks"])
                        .iter()
                        .map(|task| (task["card"].as_u64().unwrap(), string(&task["to"])))
                        .collect(),
                    worktree: send["worktree"].as_bool(),
                    ask: None,
                })
                .collect();
            let ops: Vec<QueueOp> = list(&input["queueOps"]).iter().map(queue_op).collect();
            let settle = Settle {
                request_id: input["requestId"].as_str().unwrap(),
                succeeded: flag(&input["succeeded"]),
                revive: flag(&input["revive"]),
                failure: failed.as_ref(),
                text: input["text"].as_str().unwrap_or_default(),
                work_so_far: input["workSoFar"].as_str(),
                status: input["status"].as_str(),
                silent: flag(&input["silent"]),
                mark: mark.as_ref(),
                unanswered: flag(&input["unanswered"]),
                sends: &sends,
                refused: &[],
                queue_ops: &ops,
                overstepped: flag(&input["overstepped"]),
                harness: None,
            };
            settle_request(&mut state, &settle, &mut stamp);
            (doc(&state), doc(&self::state(result)))
        }
        "applyQueueOps" => {
            let mut state = state(&args[0]);
            let parent = text(&input["parentTaskId"]);
            let change = QueueChange {
                group_id: &group_id,
                manager_id: &manager_id,
                parent_task_id: parent.as_deref(),
                depth: input["depth"].as_u64().unwrap(),
                handoff_limit: input["handoffLimit"].as_u64(),
                stopped_task_ids: texts(&input["stoppedTaskIds"]).into_iter().collect(),
                by_user: flag(&input["byUser"]),
            };
            let ops: Vec<QueueOp> = list(&input["ops"]).iter().map(queue_op).collect();
            let changed = apply_queue_ops(&mut state, &change, &ops, &mut stamp);
            let mut after = args[0].clone();
            after["tasks"] = result["tasks"].clone();
            (
                json!([json!(state.tasks), changed.notes]),
                json!([json!(self::state(&after).tasks), result["notes"]]),
            )
        }
        "inboxTurn" => {
            let state = state(&args[0]);
            let (agent, group) = (string(&args[1]), string(&args[2]));
            let turn = inbox_turn(&state, &agent, &group, flag(&args[3]["worktrees"]));
            let ours = turn.map(|turn| {
                json!([
                    turn.text,
                    turn.depth,
                    turn.continues_task_id,
                    turn.answers_manager,
                    turn.still_working,
                    turn.reports_task_ids,
                ])
            });
            let theirs = result.is_object().then(|| {
                json!([
                    result["text"],
                    result["depth"],
                    result["continuesTaskId"],
                    flag(&result["answersManager"]),
                    flag(&result["stillWorking"]),
                    texts(&result["reportsTaskIds"]),
                ])
            });
            (json!(ours), json!(theirs))
        }
        "queueDispatch" => {
            let limit = input["handoffLimit"].as_u64().unwrap_or(u64::MAX);
            let starting = texts(&input["starting"]).into_iter().collect();
            let picks = queue_dispatch(&state(&args[0]), &group_id, &manager_id, limit, &starting);
            let theirs: Vec<Value> = list(result)
                .iter()
                .map(|pick| json!([pick["agent"]["id"], pick["task"]["id"]]))
                .collect();
            (json!(picks), json!(theirs))
        }
        "idleManagerTurn" => {
            let mut whole = args[0].clone();
            whole["groups"] = json!([input]);
            let state = state(&whole);
            let turn = idle_manager_turn(&state, &state.groups[0], flag(&args[2]));
            let ours = turn.map(|turn| json!([turn.request_id, turn.agent_id, turn.text]));
            let theirs = result
                .is_object()
                .then(|| json!([result["requestId"], result["agentId"], result["text"]]));
            (json!(ours), json!(theirs))
        }
        "recoveryStep" => {
            let input = &args[0];
            let state = state(&json!({
                "agents": [input["agent"]], "groups": [input["group"]],
                "groupRequests": [input["request"]],
            }));
            let found = recovery_step(
                &state.groups[0],
                &state.agents[0],
                &state.group_requests[0],
                input["status"].as_str().unwrap(),
                failure(&input["failure"]).as_ref(),
                input["canCompact"] != json!(false),
            );
            let theirs = result.is_object().then(|| step(result));
            (json!(format!("{found:?}")), json!(format!("{theirs:?}")))
        }
        "resumeStoppedRequest" => {
            let mut state = state(&args[0]);
            let failed = failure(&input["failure"]);
            let resume = Resume {
                request_id: input["requestId"].as_str().unwrap(),
                step: &step(&input["step"]),
                status: input["status"].as_str().unwrap(),
                turn_message_id: input["turnMessageId"].as_str().unwrap(),
                thread_id: input["threadId"].as_str(),
                failure: failed.as_ref(),
                work_so_far: input["workSoFar"].as_str().unwrap_or_default(),
                by_user: flag(&input["byUser"]),
                process_lost: flag(&input["processLost"]),
            };
            let new_session = resume_request(&mut state, &resume, &mut stamp);
            let after = if result.is_object() {
                &result["state"]
            } else {
                &args[0]
            };
            (
                json!([doc(&state), new_session]),
                json!([doc(&self::state(after)), result["newSession"]]),
            )
        }
        "returnTeamCards" => {
            let mut state = state(&args[0]);
            let returns: Vec<Return> = list(&input["returns"])
                .iter()
                .map(|entry| Return {
                    cards: list(&entry["cards"])
                        .iter()
                        .filter_map(Value::as_u64)
                        .collect(),
                    reason: string(&entry["reason"]),
                    task: text(&entry["task"]),
                    to: texts(&entry["to"]),
                    position: entry["position"].as_i64(),
                })
                .collect();
            let by = input["by"].as_str();
            let ours = return_cards(&mut state, &group_id, &returns, by, &mut stamp);
            let theirs: Vec<Cancel> = list(&result["cancels"]).iter().map(cancel).collect();
            (
                json!([doc(&state), format!("{ours:?}")]),
                json!([doc(&self::state(&result["state"])), format!("{theirs:?}")]),
            )
        }
        "applyTeamCancels" => {
            let mut state = state(&args[0]);
            let cancels: Vec<Cancel> = list(&input["cancels"]).iter().map(cancel).collect();
            let ours = apply_cancels(&mut state, &group_id, &manager_id, &cancels, &mut stamp);
            let stop = list(&result["stop"]).iter().map(|it| &it["id"]);
            let theirs: Vec<&Value> = stop
                .chain(list(&result["held"]).iter().map(|it| &it["id"]))
                .collect();
            let sorted = |mut ids: Vec<String>| {
                ids.sort();
                ids
            };
            (
                json!([doc(&state), sorted(ours)]),
                json!([
                    doc(&self::state(&result["state"])),
                    sorted(texts(&json!(theirs)))
                ]),
            )
        }
        other => panic!("unknown call {other}"),
    }
}

/// Every order of the new ids a call drew.
fn orders(ids: &[String]) -> Vec<Vec<String>> {
    if ids.len() < 2 || ids.len() > 5 {
        return vec![ids.to_vec()];
    }
    let mut all = Vec::new();
    for at in 0..ids.len() {
        let mut rest = ids.to_vec();
        let first = rest.remove(at);
        for mut order in orders(&rest) {
            order.insert(0, first.clone());
            all.push(order);
        }
    }
    all
}

/// How this port's answer differs from the web's. It is free which new id is drawn first, so the
/// order that comes closest counts.
fn compared(call: &Value) -> Vec<String> {
    let ids = texts(&call["ids"]);
    let known: HashSet<String> = ids.iter().cloned().collect();
    let mut closest: Option<Vec<String>> = None;
    for order in orders(&ids) {
        let (ours, theirs) = repeat(call, &order);
        let ours = plain(&ours, &known, &mut HashMap::new());
        let theirs = plain(&theirs, &known, &mut HashMap::new());
        let mut found = Vec::new();
        differences(&ours, &theirs, "", &mut found);
        if found.is_empty() {
            return found;
        }
        if closest.as_ref().is_none_or(|best| found.len() < best.len()) {
            closest = Some(found);
        }
    }
    closest.unwrap_or_default()
}

/// The first few places where two values differ.
fn differences(ours: &Value, theirs: &Value, path: &str, out: &mut Vec<String>) {
    match (ours, theirs) {
        (Value::Object(a), Value::Object(b)) => {
            let keys: Vec<&String> = a
                .keys()
                .chain(b.keys().filter(|key| !a.contains_key(*key)))
                .collect();
            for key in keys {
                differences(&ours[key], &theirs[key], &format!("{path}.{key}"), out);
            }
        }
        (Value::Array(a), Value::Array(b)) if a.len() == b.len() => {
            for (at, (a, b)) in a.iter().zip(b).enumerate() {
                differences(a, b, &format!("{path}[{at}]"), out);
            }
        }
        // The native chat groups handoffs using metadata absent from the recorded web output.
        _ if theirs.is_null()
            && path.starts_with(".messages.")
            && (path.ends_with(".teamSendAssignments") || path.ends_with(".handoffTaskId")) => {}
        // The web's own clock, and `NaN` for the place of an agent that a test gave none.
        _ if theirs == "now" => {}
        _ if theirs.is_null() && (path.ends_with(".x") || path.ends_with(".y")) => {}
        _ if ours != theirs => out.push(format!("{path}\n    ours   {ours}\n    theirs {theirs}")),
        _ => {}
    }
}

/// Answers that are not the web's on purpose, and why.
const CHANGED: [(usize, &str); 3] = [
    (22, "whoever found a member busy is told when it is free"),
    (509, "a member reaches its manager without a link"),
    (561, "a name ends where the member's name does"),
];

#[test]
fn the_rules_answer_as_the_web_app_does() {
    let recorded: Value = serde_json::from_str(include_str!("web_calls.json")).unwrap();
    let values = list(&recorded["values"]);
    let mut wrong = Vec::new();
    for (at, call) in list(&recorded["calls"]).iter().enumerate() {
        let call = whole(call, values);
        let mut found = compared(&call);
        if let Some((_, why)) = CHANGED.iter().find(|(changed, _)| *changed == at) {
            assert!(!found.is_empty(), "{at} is the web's answer again: {why}");
            continue;
        }
        if !found.is_empty() {
            found.truncate(6);
            wrong.push(format!(
                "{at} {} ({}): {}",
                call["fn"],
                call["from"],
                found.join("\n  ")
            ));
        }
    }
    assert!(
        wrong.is_empty(),
        "{} calls differ:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}
