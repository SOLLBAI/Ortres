//! What a session's thread says about one turn, and the team tools the turn called
//! (`teamToolName.ts`, `teamSend.ts`, `teamCancel.ts`, `teamReturn.ts`, `teamTaskMark.ts` and the
//! reading part of `taskQueue.ts`).

use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Deserializer};
use serde_json::Value;

use super::state::Ask;
use crate::js_text::js_trim;

fn or_empty<'de, D: Deserializer<'de>>(value: D) -> Result<String, D::Error> {
    Ok(Option::deserialize(value)?.unwrap_or_default())
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Run {
    pub id: String,
    #[serde(deserialize_with = "or_empty")]
    pub user_message_id: String,
    pub status: String,
    pub started_at: Option<String>,
    pub completed_at: Option<String>,
    #[serde(deserialize_with = "is_true")]
    pub queue_held: bool,
}

fn is_true<'de, D: Deserializer<'de>>(value: D) -> Result<bool, D::Error> {
    Ok(Value::deserialize(value)? == Value::Bool(true))
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Said {
    pub run_id: Option<String>,
    pub role: String,
    pub text: String,
    pub streaming: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Item {
    pub run_id: Option<String>,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(deserialize_with = "or_empty")]
    pub status: String,
    #[serde(deserialize_with = "or_empty")]
    pub tool_name: String,
    pub input: Value,
    pub output: Value,
    #[serde(deserialize_with = "or_empty")]
    pub title: String,
    pub failure: Value,
    pub started_at: Option<String>,
}

/// `SessionTurnView`
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct View {
    pub runs: Vec<Run>,
    pub messages: Vec<Said>,
    pub turn_items: Vec<Item>,
}

impl View {
    pub fn items<'a>(&'a self, run_id: &'a str) -> impl DoubleEndedIterator<Item = &'a Item> {
        self.turn_items
            .iter()
            .filter(move |item| item.run_id.as_deref() == Some(run_id))
    }

    /// The team tool calls of a run the server accepted, with their short names.
    fn calls<'a>(
        &'a self,
        run_id: &'a str,
    ) -> impl DoubleEndedIterator<Item = (&'static str, &'a Item)> {
        self.team_calls(run_id)
            .filter(|(_, item)| item.status != "failed")
    }

    fn team_calls<'a>(
        &'a self,
        run_id: &'a str,
    ) -> impl DoubleEndedIterator<Item = (&'static str, &'a Item)> {
        self.items(run_id)
            .filter(move |item| {
                item.kind == "dynamic_tool" && !self.is_of_earlier_run(item, run_id)
            })
            .filter_map(|item| Some((team_tool(&item.tool_name)?, item)))
    }

    /// Whether another run made this call. A harness may report a finished call again in a later
    /// turn, and the thread then files it under that turn: what it asked for is done already.
    fn is_of_earlier_run(&self, item: &Item, run_id: &str) -> bool {
        item.started_at.as_ref().is_some_and(|at| {
            self.runs.iter().any(|run| {
                run.id != run_id
                    && run.started_at.as_ref().is_some_and(|from| from <= at)
                    && run.completed_at.as_ref().is_some_and(|to| at < to)
            })
        })
    }
}

const TEAM_TOOLS: [&str; 12] = [
    "team_queue_add",
    "team_queue_edit",
    "team_queue_remove",
    "team_queue_send",
    "team_queue_move",
    "team_send",
    "team_cancel",
    "team_task_return",
    "team_task_status",
    "team_rule_add",
    "team_rule_update",
    "team_rule_remove",
];

/// `teamToolPattern`: the team tool a call names, whatever its harness puts in front.
pub fn team_tool(name: &str) -> Option<&'static str> {
    let name = name.to_ascii_lowercase();
    TEAM_TOOLS.into_iter().find(|tool| {
        name.strip_suffix(tool)
            .is_some_and(|before| before.is_empty() || names_a_server(before))
    })
}

fn names_a_server(before: &str) -> bool {
    if before.ends_with('.') || before.ends_with("__") {
        return true;
    }
    let Some(before) = before.strip_suffix('_') else {
        return false;
    };
    before.match_indices("t3-code").any(|(at, word)| {
        let rest = &before[at + word.len()..];
        rest.is_empty()
            || rest.strip_prefix('-').is_some_and(|name| {
                !name.is_empty()
                    && name
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
            })
    })
}

fn text(value: &Value) -> Option<String> {
    value
        .as_str()
        .map(js_trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn without_at(name: &str) -> &str {
    js_trim(name.strip_prefix('@').unwrap_or(name))
}

fn names(value: &Value) -> Option<Vec<String>> {
    let list = value.as_array()?;
    Some(
        list.iter()
            .filter_map(|name| {
                let clean = text(name)?;
                let clean = without_at(&clean);
                (!clean.is_empty()).then(|| clean.to_owned())
            })
            .collect(),
    )
}

/// The texts of a list that are not blank, as they were written.
fn written(value: &Value) -> Vec<String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|name| !js_trim(name).is_empty())
        .map(str::to_owned)
        .collect()
}

/// A whole number, also one written as `5.0`.
fn whole(value: &Value) -> Option<i64> {
    value.as_i64().or_else(|| {
        value
            .as_f64()
            .filter(|number| number.fract() == 0.0)
            .map(|number| number as i64)
    })
}

fn card_number(value: &Value) -> Option<u64> {
    whole(value)
        .and_then(|card| u64::try_from(card).ok())
        .filter(|card| *card > 0)
}

/// One change the manager made to the queue with a `team_queue_*` tool, in the order made.
#[derive(Clone, Debug, PartialEq)]
pub enum QueueOp {
    Add(NewCard),
    Edit(CardEdit),
    Remove {
        key: String,
    },
    Reorder {
        key: String,
        before: Option<String>,
        position: Option<i64>,
    },
    Send {
        key: String,
        to: String,
    },
    /// A change the server made when the tool was called; nothing is left to do for it.
    Done,
    /// A call whose input arrived cut down, so nothing in it can be applied.
    Unreadable {
        tool: &'static str,
    },
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct NewCard {
    pub key: String,
    pub task: String,
    /// The number the server told the manager this new card gets.
    pub card: Option<u64>,
    pub to: Option<Vec<String>>,
    pub exclude: Option<Vec<String>>,
    pub after: Option<Vec<String>>,
    pub urgent: Option<bool>,
    pub review: Option<bool>,
    pub worktree: Option<bool>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CardEdit {
    pub key: String,
    pub task: Option<String>,
    pub to: Option<Vec<String>>,
    pub exclude: Option<Vec<String>>,
    pub after: Option<Vec<String>>,
    pub urgent: Option<bool>,
    pub review: Option<bool>,
}

/// In the answer of a queue tool whose change is on the board already. Read from the text because
/// harnesses wrap and shorten results differently. Older servers leave the change to this client.
pub const BOARD_UPDATED: &str = "The board is updated now.";

fn is_on_board(tool: &str, item: &Item) -> bool {
    tool.starts_with("team_queue_") && item.output.to_string().contains(BOARD_UPDATED)
}

/// How many of a session's calls changed the board on the server.
pub fn board_updates(view: &View) -> usize {
    view.turn_items
        .iter()
        .filter(|item| {
            item.kind == "dynamic_tool"
                && item.status != "failed"
                && team_tool(&item.tool_name).is_some_and(|tool| is_on_board(tool, item))
        })
        .count()
}

static FIRST_CARD: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?i)(?-u:\b)cards? #([0-9]{1,6})(?-u:\b)").ok());

/// The first card number a `team_queue_add` answer gave out; its tasks follow in order.
fn first_new_card(output: &Value) -> Option<u64> {
    let said = output.to_string();
    FIRST_CARD
        .as_ref()?
        .captures(&said)?
        .get(1)?
        .as_str()
        .parse()
        .ok()
}

/// `runQueueOps`
pub fn queue_ops(view: &View, run_id: &str) -> Vec<QueueOp> {
    let mut out = Vec::new();
    for (tool, item) in view.calls(run_id) {
        if is_on_board(tool, item) {
            out.push(QueueOp::Done);
        } else {
            out.extend(asked_ops(tool, &item.input, &item.output));
        }
    }
    out
}

/// What one call of a queue tool asks for.
pub fn asked_ops(tool: &'static str, input: &Value, output: &Value) -> Vec<QueueOp> {
    let mut out = Vec::new();
    if let Some(kind) = tool.strip_prefix("team_queue_") {
        if input.is_string() || input["truncated"] == Value::Bool(true) {
            return vec![QueueOp::Unreadable { tool }];
        }
        let tasks = input["tasks"].as_array();
        match kind {
            "add" => {
                let first = first_new_card(output);
                for (index, entry) in (0..).zip(tasks.into_iter().flatten()) {
                    let (Some(key), Some(task)) = (text(&entry["key"]), text(&entry["task"]))
                    else {
                        continue;
                    };
                    out.push(QueueOp::Add(NewCard {
                        key,
                        task,
                        card: first.map(|first| first + index),
                        to: names(&entry["to"]),
                        exclude: names(&entry["exclude"]),
                        after: names(&entry["after"]),
                        urgent: entry["urgent"].as_bool(),
                        review: entry["review"].as_bool(),
                        worktree: entry["worktree"].as_bool(),
                    }));
                }
            }
            "move" => {
                let start = whole(&input["position"]).unwrap_or(1);
                let before = whole(&input["before"]).map(|card| format!("card #{card}"));
                let cards = input["cards"].as_array().into_iter().flatten();
                for (index, card) in (0..).zip(cards.filter_map(whole)) {
                    out.push(QueueOp::Reorder {
                        key: format!("card #{card}"),
                        before: before.clone(),
                        position: before.is_none().then_some(start + index),
                    });
                }
            }
            "edit" => {
                if let Some(key) = text(&input["key"]) {
                    out.push(QueueOp::Edit(CardEdit {
                        key,
                        task: text(&input["task"]),
                        to: names(&input["to"]),
                        exclude: names(&input["exclude"]),
                        after: names(&input["after"]),
                        urgent: input["urgent"].as_bool(),
                        review: input["review"].as_bool(),
                    }));
                }
            }
            "remove" => out.extend(
                names(&input["keys"])
                    .unwrap_or_default()
                    .into_iter()
                    .map(|key| QueueOp::Remove { key }),
            ),
            _ => {
                // Older servers send one `{ key, to }` per call.
                let sends = tasks.map_or_else(|| vec![input], |tasks| tasks.iter().collect());
                for entry in sends {
                    let to = text(&entry["to"]).map(|to| without_at(&to).to_owned());
                    if let (Some(key), Some(to)) =
                        (text(&entry["key"]), to.filter(|to| !to.is_empty()))
                    {
                        out.push(QueueOp::Send { key, to });
                    }
                }
            }
        }
    }
    out
}

/// A `team_send` call: a message for the team chat, maybe answering an earlier one.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Send {
    pub message: String,
    /// The short id of the message it answers, as the agent wrote it.
    pub reply: Option<String>,
    /// Board cards it hands out by number, one member each.
    pub tasks: Vec<(u64, String)>,
    /// Where every task it hands out runs; left out, the team's setting decides.
    pub worktree: Option<bool>,
    /// A question to the user, which only the team's manager can ask.
    pub ask: Option<Ask>,
}

/// `runSends`
pub fn sends(view: &View, run_id: &str) -> Vec<Send> {
    sent_in(view.calls(run_id))
}

/// The `team_send` calls the server refused: nothing of them went out.
pub fn refused_sends(view: &View, run_id: &str) -> Vec<Send> {
    let calls = view.team_calls(run_id);
    sent_in(calls.filter(|(_, item)| item.status == "failed"))
}

fn sent_in<'a>(calls: impl Iterator<Item = (&'static str, &'a Item)>) -> Vec<Send> {
    calls
        .filter(|(tool, _)| *tool == "team_send")
        .filter_map(|(_, item)| {
            let input = &item.input;
            let tasks: Vec<_> = input["tasks"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|entry| {
                    let to = without_at(entry["to"].as_str()?).to_owned();
                    Some((card_number(&entry["card"])?, to))
                })
                .filter(|(_, to)| !to.is_empty())
                .collect();
            let message = js_trim(input["message"].as_str()?);
            if message.is_empty() && tasks.is_empty() {
                return None;
            }
            Some(Send {
                message: message.to_owned(),
                reply: text(&input["reply"]),
                tasks,
                worktree: input["worktree"].as_bool(),
                ask: asked(&input["ask"]),
            })
        })
        .collect()
}

fn asked(input: &Value) -> Option<Ask> {
    let options = input["options"].as_array().into_iter().flatten();
    Some(Ask {
        question: text(&input["question"])?,
        options: options.filter_map(text).take(MOST_ANSWERS).collect(),
        ..Ask::default()
    })
}

/// How many answers a question to the user suggests.
const MOST_ANSWERS: usize = 4;

/// A manager's `team_cancel` call: members whose runs it ends, and why.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Cancel {
    pub members: Vec<String>,
    pub reason: String,
    /// The chat already says why, as for a card taken back.
    pub quiet: bool,
}

/// `runCancels`
pub fn cancels(view: &View, run_id: &str) -> Vec<Cancel> {
    view.calls(run_id)
        .filter(|(tool, _)| *tool == "team_cancel")
        .map(|(_, item)| Cancel {
            members: written(&item.input["members"]),
            reason: text(&item.input["reason"]).unwrap_or_default(),
            quiet: false,
        })
        .filter(|cancel| !cancel.members.is_empty())
        .collect()
}

/// A `team_task_return` call: board cards to take back to To do, why, and how they wait there.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Return {
    pub cards: Vec<u64>,
    pub reason: String,
    /// The card's new text, when the call takes back one card.
    pub task: Option<String>,
    pub to: Vec<String>,
    /// The first card's place in To do, from 1; left out, the end of the queue.
    pub position: Option<i64>,
}

/// `runReturns`
pub fn returns(view: &View, run_id: &str) -> Vec<Return> {
    view.calls(run_id)
        .filter(|(tool, _)| *tool == "team_task_return")
        .filter_map(|(_, item)| {
            let input = &item.input;
            let cards: Vec<u64> = input["cards"]
                .as_array()?
                .iter()
                .filter_map(card_number)
                .collect();
            (!cards.is_empty()).then(|| Return {
                task: text(&input["task"]).filter(|_| cards.len() == 1),
                cards,
                reason: text(&input["reason"]).unwrap_or_default(),
                to: written(&input["to"]),
                position: whole(&input["position"]),
            })
        })
        .collect()
}

/// Where a member said its task stands when its turn ended (`team_task_status`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Mark {
    /// `done`, `blocked` or `working`.
    pub status: String,
    pub note: Option<String>,
}

/// `runTaskMark`: the last one the server accepted in the run.
pub fn task_mark(view: &View, run_id: &str) -> Option<Mark> {
    let (_, item) = view
        .calls(run_id)
        .rfind(|(tool, _)| *tool == "team_task_status")?;
    let status = item.input["status"].as_str()?;
    matches!(status, "done" | "blocked" | "working").then(|| Mark {
        status: status.to_owned(),
        note: text(&item.input["note"]),
    })
}

/// A change to the team's rules a member was asked for; `rule` is a rule's text as it stands.
#[derive(Clone, Debug, PartialEq)]
pub enum RuleChange {
    Add { rule: String },
    Update { rule: String, new_rule: String },
    Remove { rule: String },
}

/// `runRules`
pub fn rule_changes(view: &View, run_id: &str) -> Vec<RuleChange> {
    let cleaned = |value: &Value| {
        let rule = super::user_rules::clean(value.as_str().unwrap_or_default());
        (!rule.is_empty()).then_some(rule)
    };
    let mut out = Vec::new();
    for (tool, item) in view.calls(run_id) {
        let input = &item.input;
        match tool {
            "team_rule_remove" => out.extend(
                input["rules"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(cleaned)
                    .map(|rule| RuleChange::Remove { rule }),
            ),
            "team_rule_add" => {
                out.extend(cleaned(&input["rule"]).map(|rule| RuleChange::Add { rule }));
            }
            "team_rule_update" => {
                if let (Some(rule), Some(new_rule)) =
                    (cleaned(&input["rule"]), cleaned(&input["newRule"]))
                {
                    out.push(RuleChange::Update { rule, new_rule });
                }
            }
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn view(calls: Value) -> View {
        serde_json::from_value(json!({
            "runs": [
                { "id": "one", "startedAt": "2026-12-29T22:40:00.000Z", "completedAt": "2026-12-29T22:44:00.000Z" },
                { "id": "two", "startedAt": "2026-12-30T02:50:00.000Z", "completedAt": null },
            ],
            "turnItems": calls,
        }))
        .unwrap_or_default()
    }

    fn call(run: &str, started_at: Value) -> Value {
        json!({
            "runId": run, "type": "dynamic_tool", "status": "completed", "startedAt": started_at,
            "toolName": "t3-code_team_send", "input": { "message": "@Leo: fix the login" },
        })
    }

    #[test]
    fn a_call_reported_again_in_a_later_turn_is_not_sent_again() {
        let moved = view(json!([call("two", json!("2026-12-29T22:43:00.000Z"))]));
        assert!(sends(&moved, "two").is_empty());
        let meant = view(json!([
            call("one", json!("2026-12-29T22:43:00.000Z")),
            call("two", json!("2026-12-30T02:53:00.000Z")),
        ]));
        assert_eq!(sends(&meant, "one").len(), 1);
        assert_eq!(sends(&meant, "two").len(), 1);
        assert_eq!(
            sends(&view(json!([call("two", Value::Null)])), "two").len(),
            1
        );
    }

    #[test]
    fn a_send_of_board_cards_can_have_no_chat_text() {
        let mut cards = call("two", Value::Null);
        cards["input"] = json!({
            "message": " ",
            "tasks": [{ "card": 3, "to": "Leo" }],
        });
        let blank = {
            let mut call = cards.clone();
            call["input"]["tasks"] = json!([]);
            call
        };
        let sends = sends(&view(json!([cards, blank])), "two");
        assert_eq!(sends.len(), 1);
        assert!(sends[0].message.is_empty());
        assert_eq!(sends[0].tasks, [(3, "Leo".into())]);
    }

    #[test]
    fn a_refused_call_is_read_on_its_own() {
        let mut refused = call("two", Value::Null);
        refused["status"] = json!("failed");
        let view = view(json!([refused]));
        assert!(sends(&view, "two").is_empty());
        assert_eq!(refused_sends(&view, "two").len(), 1);
    }
}
