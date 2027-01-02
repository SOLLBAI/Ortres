//! The items of a thread read, cut to what one result may hold.

use std::collections::HashMap;

use ortres_shared::js_json;
use ortres_shared::js_text::js_trim;
use serde_json::{Map, Value, json};

use super::views::{copy_present, object, or_null};
use super::{OrchestratorMcpError, Result, field, text_of};
use crate::scheduled_tasks::webhook_url_token::{WITHHELD, without_webhook_url_token};

const THREAD_READ_RESULT_MAX_BYTES: usize = 30_000;

/// Messages by the thread they were sent in.
pub(super) type MessagesByThread = HashMap<String, Vec<Value>>;

/// One row to show.
#[derive(Debug, Clone, Copy)]
pub(super) struct ItemInput<'a> {
    pub row: &'a Value,
    pub max_chars: usize,
    pub text_offset: usize,
    pub messages: &'a MessagesByThread,
}

/// `JSON.stringify(value, null, 2)`.
fn pretty(value: &Value, indent: usize, out: &mut String) -> Result<()> {
    let line = |out: &mut String, indent: usize| {
        out.push('\n');
        out.extend(std::iter::repeat_n("  ", indent));
    };
    match value {
        Value::Array(entries) if !entries.is_empty() => {
            out.push('[');
            for (index, entry) in entries.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                line(out, indent + 1);
                pretty(entry, indent + 1, out)?;
            }
            line(out, indent);
            out.push(']');
        }
        Value::Object(entries) if !entries.is_empty() => {
            out.push('{');
            for (index, (key, entry)) in entries.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                line(out, indent + 1);
                out.push_str(&compact(&Value::String(key.clone()))?);
                out.push_str(": ");
                pretty(entry, indent + 1, out)?;
            }
            line(out, indent);
            out.push('}');
        }
        value => out.push_str(&compact(value)?),
    }
    Ok(())
}

fn compact(value: &Value) -> Result<String> {
    js_json::stringify(value).map_err(|error| OrchestratorMcpError::Defect(error.to_string()))
}

fn json_text(value: &Value) -> Result<String> {
    let mut out = String::new();
    pretty(value, 0, &mut out)?;
    Ok(out)
}

/// The keys of `item` that are there, as a new object.
fn picked(item: &Value, keys: &[&str]) -> Value {
    let mut picked = Map::new();
    for key in keys {
        copy_present(&mut picked, item, key);
    }
    Value::Object(picked)
}

fn without_webhook_signing_secret(input: &Value) -> Value {
    let mut input = input.clone();
    if let Some(signature) = input
        .get_mut("schedule")
        .and_then(|schedule| schedule.get_mut("signature"))
        && signature["secret"].is_string()
    {
        signature["secret"] = json!(WITHHELD);
    }
    input
}

/// A template value, as `${value}` writes it.
fn shown(item: &Value, key: &str) -> String {
    match item.get(key) {
        None => "undefined".to_owned(),
        Some(Value::String(text)) => text.clone(),
        Some(value) => value.to_string(),
    }
}

fn lines<const N: usize>(parts: [Option<String>; N]) -> String {
    parts.into_iter().flatten().collect::<Vec<_>>().join("\n")
}

fn owned_field(item: &Value, key: &str) -> Option<String> {
    field(item, key).map(str::to_owned)
}

/// `turnItemText`. `None` is `null`.
fn turn_item_text(item: &Value) -> Result<Option<String>> {
    let own = |key: &str| owned_field(item, key);
    Ok(match text_of(item, "type") {
        "notification" => Some(lines([own("summary"), own("detail")])),
        "user_message" | "assistant_message" | "reasoning" => own("text"),
        "proposed_plan" => own("markdown"),
        "todo_list" => {
            let steps = item["steps"].as_array().into_iter().flatten();
            let steps = steps.map(|step| {
                Some(format!(
                    "[{}] {}",
                    shown(step, "status"),
                    shown(step, "text")
                ))
            });
            Some(
                std::iter::once(own("explanation"))
                    .chain(steps)
                    .flatten()
                    .collect::<Vec<_>>()
                    .join("\n"),
            )
        }
        "user_input_request" => {
            let answer = item
                .get("questionAnswer")
                .filter(|answer| !answer.is_null());
            let Some(answer) = answer else {
                return Ok(Some(json_text(&item["questions"])?));
            };
            let mut attachments = Map::new();
            for (question_id, list) in answer["attachmentsByQuestionId"]
                .as_object()
                .into_iter()
                .flatten()
            {
                let kept: Vec<Value> = list
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|attachment| {
                        picked(attachment, &["type", "id", "name", "mimeType", "sizeBytes"])
                    })
                    .collect();
                if !kept.is_empty() {
                    attachments.insert(question_id.clone(), Value::Array(kept));
                }
            }
            let mut shown = Map::new();
            // Answers lead so a truncated first page still shows them.
            shown.insert("answers".to_owned(), answer["answers"].clone());
            if !attachments.is_empty() {
                shown.insert(
                    "attachmentsByQuestionId".to_owned(),
                    Value::Object(attachments),
                );
            }
            shown.insert("questions".to_owned(), item["questions"].clone());
            Some(json_text(&Value::Object(shown))?)
        }
        "file_change" => {
            let counted = item.get("additions").is_some() || item.get("deletions").is_some();
            let count = |key: &str| {
                item.get(key)
                    .map_or_else(|| "0".to_owned(), Value::to_string)
            };
            let counts =
                counted.then(|| format!("+{} -{}", count("additions"), count("deletions")));
            Some(lines([
                own("fileName"),
                counts,
                own("diffStr").or_else(|| own("newStr")),
            ]))
        }
        "command_execution" => Some(lines([
            Some(format!("$ {}", shown(item, "input"))),
            own("output"),
        ])),
        "file_search" => Some(json_text(&picked(item, &["pattern", "results"]))?),
        "web_search" => Some(json_text(&picked(item, &["patterns", "results"]))?),
        "approval_request" => Some(lines([
            own("prompt").or_else(|| own("requestKind")),
            own("reason"),
        ])),
        "checkpoint" => Some(json_text(&item["files"])?),
        "run_interrupt_request" | "run_interrupt_result" | "system_notice" => own("message"),
        "error" => owned_field(&item["failure"], "message"),
        "compaction" => own("summary"),
        "handoff" => own("summary").or_else(|| {
            Some(format!(
                "{} handoff to {}",
                shown(item, "strategy"),
                shown(item, "toProviderInstanceId")
            ))
        }),
        "fork" => Some(format!(
            "Forked to thread {}.",
            shown(item, "targetThreadId")
        )),
        "thread_created" => Some(format!(
            "Created thread {} with {} ({}).",
            shown(item, "targetThreadId"),
            shown(item, "targetProviderInstanceId"),
            shown(item, "targetModel")
        )),
        "secret_request" => Some(format!(
            "Asked the user for {}: {}.",
            shown(item, "label"),
            shown(item, "secretStatus")
        )),
        "link_request" => Some(if item["linkStatus"] == "linked" {
            format!(
                "Linked {} ({}).",
                own("linkedLabel")
                    .or_else(|| own("url"))
                    .unwrap_or_else(|| "an environment".to_owned()),
                shown(item, "linkedAccess")
            )
        } else {
            format!(
                "Asked the user to link {}: {}.",
                own("url").unwrap_or_else(|| "an environment".to_owned()),
                shown(item, "linkStatus")
            )
        }),
        "subagent" => own("result")
            .or_else(|| own("progress"))
            .or_else(|| own("prompt")),
        "dynamic_tool" => {
            let mut shown = Map::new();
            copy_present(&mut shown, item, "toolName");
            if let Some(input) = item.get("input") {
                shown.insert("input".to_owned(), without_webhook_signing_secret(input));
            }
            copy_present(&mut shown, item, "output");
            Some(json_text(&Value::Object(shown))?)
        }
        _ => None,
    })
}

/// `textPageEnd`, in UTF-16 units: a cut inside a surrogate pair would leave half an emoji on each
/// page.
fn text_page_end(text: &[u16], offset: usize, max_chars: usize) -> usize {
    let end = offset.saturating_add(max_chars);
    if end >= text.len() {
        return end;
    }
    if !(0xd800..=0xdbff).contains(&text[end - 1]) {
        return end;
    }
    if end - 1 > offset { end - 1 } else { end + 1 }
}

fn slice(text: &[u16], start: usize, end: usize) -> String {
    let start = start.min(text.len());
    let end = end.clamp(start, text.len());
    String::from_utf16_lossy(&text[start..end])
}

/// `idleCompactionOf(message) !== undefined`.
fn is_idle_compaction(message: &Value) -> bool {
    message["role"] == "user"
        && js_trim(text_of(message, "text")).to_lowercase() == "/compact"
        && message["attachments"].as_array().is_none_or(Vec::is_empty)
        && (message.get("idleCompaction").is_some()
            // Servers before `idleCompaction` marked their own as agent-created.
            || (message["createdBy"] == "agent" && message["creationSource"] == "server"))
}

fn shows_message(item: &Value) -> bool {
    item["type"] == "user_message" || item["type"] == "assistant_message"
}

/// A row with its text ready to cut.
struct Row<'a> {
    input: ItemInput<'a>,
    text: Option<Vec<u16>>,
    message: Option<&'a Value>,
}

impl<'a> Row<'a> {
    fn new(input: ItemInput<'a>) -> Result<Self> {
        let item = &input.row["item"];
        let text = turn_item_text(item)?
            .map(|text| without_webhook_url_token(&text).encode_utf16().collect());
        let message = field(item, "messageId")
            .filter(|_| shows_message(item))
            .and_then(|id| {
                let sent = input.messages.get(text_of(input.row, "sourceThreadId"))?;
                sent.iter().find(|message| field(message, "id") == Some(id))
            });
        Ok(Self {
            input,
            text,
            message,
        })
    }

    /// `timelineItem`.
    fn item(&self, max_chars: usize) -> Map<String, Value> {
        let row = self.input.row;
        let item = &row["item"];
        let offset = self.input.text_offset;
        let cut = self.text.as_ref().map(|text| {
            let end = text_page_end(text, offset, max_chars);
            (slice(text, offset, end), (text.len() > end).then_some(end))
        });
        let (text, next_offset) = match cut {
            None => (Value::Null, None),
            Some((text, next_offset)) => (json!(text), next_offset),
        };
        let mut shown = object([
            ("position", or_null(row, "position")),
            ("visibility", or_null(row, "visibility")),
            ("sourceThreadId", or_null(row, "sourceThreadId")),
            ("itemId", or_null(row, "sourceItemId")),
        ]);
        if item["type"] == "subagent" {
            copy_present(&mut shown, item, "subagentId");
        }
        shown.insert("runId".to_owned(), or_null(item, "runId"));
        let message_id = if shows_message(item) {
            or_null(item, "messageId")
        } else {
            Value::Null
        };
        shown.insert("messageId".to_owned(), message_id);
        let created_by = match self.message {
            None => Value::Null,
            Some(message) if is_idle_compaction(message) => json!("system"),
            Some(message) => or_null(message, "createdBy"),
        };
        shown.insert("createdBy".to_owned(), created_by);
        let source = self
            .message
            .map_or(Value::Null, |message| or_null(message, "creationSource"));
        shown.insert("creationSource".to_owned(), source);
        if let Some(message) = self.message {
            copy_present(&mut shown, message, "senderThreadId");
        }
        shown.insert("type".to_owned(), or_null(item, "type"));
        shown.insert("status".to_owned(), or_null(item, "status"));
        shown.insert("title".to_owned(), or_null(item, "title"));
        shown.insert("text".to_owned(), text);
        shown.insert("textTruncated".to_owned(), json!(next_offset.is_some()));
        shown.insert("nextTextOffset".to_owned(), json!(next_offset));
        shown.insert("updatedAt".to_owned(), or_null(item, "updatedAt"));
        shown
    }
}

fn json_bytes(value: &Value) -> Result<usize> {
    Ok(compact(value)?.len())
}

/// The longest length in `low..=high` that `fits`, or `low - 1`.
fn longest_fitting(
    mut low: usize,
    mut high: usize,
    mut fits: impl FnMut(usize) -> Result<bool>,
) -> Result<usize> {
    let mut best = low.saturating_sub(1);
    while low <= high {
        let mid = (low + high) / 2;
        if fits(mid)? {
            best = mid;
            low = mid + 1;
        } else {
            high = mid.saturating_sub(1);
        }
    }
    Ok(best)
}

/// `timelineItemWithin`: the item with its text cut, and an oversized title too.
fn item_within(row: &Row<'_>, max_bytes: usize) -> Result<Value> {
    let longest_text = |title: &Value| -> Result<Value> {
        let with_text = |max_chars: usize| {
            let mut item = row.item(max_chars);
            item.insert("title".to_owned(), title.clone());
            Value::Object(item)
        };
        let most = row.input.max_chars.saturating_sub(1);
        let chars = longest_fitting(2, most, |chars| {
            Ok(json_bytes(&with_text(chars))? <= max_bytes)
        })?;
        Ok(with_text(chars.max(1)))
    };
    let full = or_null(&row.input.row["item"], "title");
    let item = longest_text(&full)?;
    let Some(title) = full.as_str() else {
        return Ok(item);
    };
    if json_bytes(&item)? <= max_bytes {
        return Ok(item);
    }
    // Half the budget for the title keeps `textOffset` pages of the text useful.
    let title: Vec<u16> = title.encode_utf16().collect();
    let cut_title = |chars: usize| {
        let end = if chars == 0 {
            0
        } else {
            text_page_end(&title, 0, chars)
        };
        json!(slice(&title, 0, end))
    };
    let title_chars = longest_fitting(1, title.len().saturating_sub(1), |chars| {
        let mut cut = item.clone();
        cut["title"] = cut_title(chars);
        Ok(json_bytes(&cut)? <= max_bytes / 2)
    })?;
    longest_text(&cut_title(title_chars))
}

/// `timelineItemsWithinBudget`: the items, read from the end the caller pages toward, whose result
/// fits, and the index of the first one kept. `envelope` is the result with no items. Never empty
/// for a non-empty page.
pub(super) fn items_within_budget(
    envelope: &Value,
    inputs: &[ItemInput<'_>],
    newest_first: bool,
) -> Result<(Vec<Value>, usize)> {
    // An oversized envelope (say, a huge thread title) must not starve items to one char per read.
    let budget = THREAD_READ_RESULT_MAX_BYTES
        .saturating_sub(json_bytes(envelope)?)
        .max(THREAD_READ_RESULT_MAX_BYTES / 2);
    let mut items = Vec::new();
    let mut bytes = 0;
    for index in 0..inputs.len() {
        let at = if newest_first {
            inputs.len() - 1 - index
        } else {
            index
        };
        let row = Row::new(inputs[at])?;
        let item = Value::Object(row.item(row.input.max_chars));
        bytes += json_bytes(&item)? + usize::from(!items.is_empty());
        if bytes <= budget {
            items.push(item);
            continue;
        }
        if items.is_empty() {
            items.push(item_within(&row, budget)?);
        }
        break;
    }
    if !newest_first {
        return Ok((items, 0));
    }
    let start = inputs.len() - items.len();
    items.reverse();
    Ok((items, start))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

    use super::*;

    #[test]
    fn user_input_request_shows_pending_and_answered_questions() {
        let questions = json!([{
            "id": "choice",
            "header": "Choice",
            "question": "Choose a color",
            "options": [{ "label": "Blue", "description": "Use blue" }],
        }]);
        let pending = json!({ "type": "user_input_request", "questions": questions });
        assert_eq!(
            turn_item_text(&pending).unwrap(),
            Some(json_text(&questions).unwrap())
        );

        let answered = json!({
            "type": "user_input_request",
            "questions": questions,
            "questionAnswer": {
                "requestId": "request-1",
                "answers": { "choice": "blue" },
                "attachmentsByQuestionId": {
                    "choice": [{
                        "type": "file",
                        "id": "attachment-1",
                        "name": "notes.txt",
                        "mimeType": "text/plain",
                        "sizeBytes": 12,
                        "source": { "_tag": "pasted-text" },
                    }],
                },
                "questionTextById": { "choice": "Choose a color" },
            },
        });
        let Some(text) = turn_item_text(&answered).unwrap() else {
            panic!("an answered request has text");
        };
        assert!(text.starts_with("{\n  \"answers\":"), "{text}");
        let shown: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(
            shown,
            json!({
                "answers": { "choice": "blue" },
                "attachmentsByQuestionId": {
                    "choice": [{
                        "type": "file",
                        "id": "attachment-1",
                        "name": "notes.txt",
                        "mimeType": "text/plain",
                        "sizeBytes": 12,
                    }],
                },
                "questions": questions,
            })
        );

        let empty = json!({
            "type": "user_input_request",
            "questions": questions,
            "questionAnswer": {
                "requestId": "request-2",
                "answers": { "choice": "red" },
                "attachmentsByQuestionId": {},
            },
        });
        let text = turn_item_text(&empty).unwrap().unwrap();
        let shown: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(
            shown,
            json!({
                "answers": { "choice": "red" },
                "questions": questions,
            })
        );
    }
}
