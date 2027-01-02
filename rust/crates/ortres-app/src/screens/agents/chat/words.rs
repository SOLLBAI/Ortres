//! What the chat reads in a message: mentions, cards, hand-offs and who it is for
//! (`teamChatMentions.ts`, `workspaceChat.ts`, `groupChat.ts`).

use std::collections::{BTreeMap, HashSet};
use std::ops::Range;

use ortres_shared::branch_names::fold_latin_diacritics;
use ortres_shared::team_workflow::{extract_mermaid_block, parse_workflow_mermaid};
use serde_json::Value;

use super::super::kit::decode_base64;
use super::super::workspace::document::{flag, some_text, text};

/// The addresses that a mention and a card get in the Markdown of a message.
pub const MEMBER_LINK: &str = "t3-context://v1/team-member/";
pub const CARD_LINK: &str = "t3-context://v1/team-card/";

const TOOL_ITEMS: [&str; 5] = [
    "dynamic_tool",
    "command_execution",
    "file_change",
    "file_search",
    "web_search",
];

/// `workspaceMessageText`: replies the app writes itself end in `:` and their encoded options.
pub fn shown_text(stored: &str) -> &str {
    let Some((words, options)) = stored.rsplit_once(':') else {
        return stored;
    };
    let is_encoded = decode_base64(options)
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .is_some_and(|options| options["$_source"].is_string());
    if is_encoded { words } else { stored }
}

/// `isGroupVisibleMessage`: work stays in the session; the group sees the request and its answer.
fn is_visible(message: &Value) -> bool {
    if some_text(message, "visibility") == Some("session") && assignments(message).is_empty() {
        return false;
    }
    let request = some_text(message, "requestId");
    request.is_none()
        || text(message, "role") == "user"
        || flag(message, "final")
        || request == some_text(message, "id")
}

pub(super) fn assignments(message: &Value) -> &[Value] {
    message["teamSendAssignments"]
        .as_array()
        .map_or(&[], Vec::as_slice)
}

/// The messages the chat shows, a manager's answer after the hand-offs it made in it.
///
/// Each comes with its place in the log.
pub fn shown_messages<'a>(messages: &[&'a Value]) -> Vec<(usize, &'a Value)> {
    let grouped: HashSet<_> = messages
        .iter()
        .filter(|message| is_visible(message))
        .flat_map(|message| assignments(message))
        .filter_map(|assignment| some_text(assignment, "taskId"))
        .collect();
    let mut shown: Vec<(usize, &Value)> = messages
        .iter()
        .copied()
        .enumerate()
        .filter(|(_, message)| is_visible(message))
        .filter(|(_, message)| {
            text(message, "role") != "agent"
                || text(message, "kind") == "task"
                || !some_text(message, "handoffTaskId").is_some_and(|id| grouped.contains(id))
                    && (!assignments(message).is_empty()
                        || !without_task_blocks(shown_text(text(message, "text")))
                            .trim()
                            .is_empty())
        })
        .collect();
    let mut index = 0;
    while let Some((_, answer)) = shown.get(index).copied() {
        let sender = some_text(answer, "senderId");
        if text(answer, "role") == "agent" && flag(answer, "final") && sender.is_some() {
            let mut end = index;
            for (next, (_, message)) in shown.iter().enumerate().skip(index + 1) {
                let is_handoff = text(message, "role") == "agent"
                    && !flag(message, "final")
                    && some_text(message, "senderId") == sender
                    && some_text(message, "recipientId").is_some();
                if is_handoff {
                    end = next;
                } else if text(message, "role") != "system" {
                    break;
                }
            }
            if let Some(moved) = shown.get_mut(index..=end) {
                moved.rotate_left(1);
            }
            index = end;
        }
        index += 1;
    }
    shown
}

/// The fenced blocks of a text: where each is, its language and its body.
fn fences(source: &str) -> Vec<(Range<usize>, &str, &str)> {
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(start) = source[from..].find("```").map(|at| at + from) {
        let inside = start + 3;
        let Some(line) = source[inside..].find('\n').map(|at| at + inside) else {
            break;
        };
        let language = &source[inside..line];
        if language.contains('`') {
            from = inside;
            continue;
        }
        let Some(end) = source[line + 1..].find("```").map(|at| at + line + 1) else {
            break;
        };
        found.push((start..end + 3, language, &source[line + 1..end]));
        from = end + 3;
    }
    found
}

/// `withoutTaskBlocks`: each hand-off is a message of its own, so its block would show it twice.
pub fn without_task_blocks(source: &str) -> String {
    let mut kept = String::with_capacity(source.len());
    let mut from = 0;
    for (range, language, body) in fences(source) {
        let hands_off = matches!(
            language.trim().to_lowercase().as_str(),
            "tasks" | "task" | ""
        ) && body.lines().any(|line| {
            let line = line.trim_start();
            let line = line.strip_prefix(['-', '*']).map_or(line, str::trim_start);
            line.strip_prefix('@')
                .and_then(|rest| rest.find(':'))
                .is_some_and(|colon| colon > 0)
        });
        if hands_off {
            kept.push_str(&source[from..range.start]);
            from = range.end;
        }
    }
    kept.push_str(&source[from..]);
    while kept.contains("\n\n\n") {
        kept = kept.replace("\n\n\n", "\n\n");
    }
    kept.trim().to_owned()
}

/// The parts of a text outside its code, changed by `change`.
fn outside_code(source: &str, change: impl Fn(&str) -> String) -> String {
    let mut out = String::with_capacity(source.len());
    let mut rest = source;
    while let Some(tick) = rest.find('`') {
        let code = &rest[tick..];
        let length = if let Some(body) = code.strip_prefix("```") {
            body.find("```").map(|end| end + 6)
        } else {
            let end = code[1..].find(['`', '\n']);
            end.filter(|end| code.as_bytes().get(*end + 1) == Some(&b'`'))
                .map(|end| end + 2)
        };
        let Some(length) = length else {
            // A tick that closes nothing is text.
            out.push_str(&change(&rest[..tick]));
            let ticks = code.len() - code.trim_start_matches('`').len();
            out.push_str(&code[..ticks]);
            rest = &code[ticks..];
            continue;
        };
        out.push_str(&change(&rest[..tick]));
        out.push_str(&code[..length]);
        rest = &code[length..];
    }
    out.push_str(&change(rest));
    out
}

fn is_word(letter: char) -> bool {
    letter.is_alphanumeric() || letter == '_'
}

/// How much of the start of `source` is `name`, whatever its case.
fn starts_with_name(source: &str, name: &str) -> Option<usize> {
    let mut letters = source.char_indices();
    for wanted in name.chars() {
        let (_, letter) = letters.next()?;
        if !letter.to_lowercase().eq(wanted.to_lowercase()) {
            return None;
        }
    }
    Some(letters.next().map_or(source.len(), |(at, _)| at))
}

/// The `@name`s in a text: the longest name wins, and `preferred` among members of one name.
fn mentions<'a>(
    source: &str,
    members: &[&'a Value],
    preferred: Option<&str>,
) -> Vec<(Range<usize>, &'a Value)> {
    let mut found: Vec<(Range<usize>, &Value)> = Vec::new();
    for (at, _) in source.match_indices('@') {
        let before = source[..at].chars().next_back();
        if before.is_some_and(is_word) || found.last().is_some_and(|(range, _)| at < range.end) {
            continue;
        }
        let start = at + 1;
        let named = members
            .iter()
            .filter_map(|member| {
                let name = text(member, "name").trim();
                let length = starts_with_name(&source[start..], name)?;
                let after = source[start + length..].chars().next();
                (!name.is_empty() && !after.is_some_and(is_word)).then_some((length, *member))
            })
            .rev()
            .max_by_key(|(length, member)| (*length, some_text(member, "id") == preferred));
        if let Some((length, member)) = named {
            found.push((at..start + length, member));
        }
    }
    found
}

/// A user's text in its parts, with the member that a part mentions.
pub fn split_mentions(source: &str, members: &[&Value]) -> Vec<(Range<usize>, bool)> {
    let mut parts = Vec::new();
    let mut from = 0;
    for (range, _) in mentions(source, members, None) {
        if range.start > from {
            parts.push((from..range.start, false));
        }
        from = range.end;
        parts.push((range, true));
    }
    if from < source.len() {
        parts.push((from..source.len(), false));
    }
    parts
}

/// The Markdown of an answer, with its mentions and the cards it names as links.
pub fn linked(source: &str, members: &[&Value], cards: &BTreeMap<u64, &str>) -> String {
    outside_code(source, |part| {
        let mut out = String::with_capacity(part.len());
        let mut from = 0;
        for (range, member) in mentions(part, members, None) {
            out.push_str(&part[from..range.start]);
            out.push_str(&format!(
                "[@{}]({MEMBER_LINK}{})",
                text(member, "name"),
                text(member, "id")
            ));
            from = range.end;
        }
        out.push_str(&part[from..]);
        link_cards(&out, cards)
    })
}

/// `linkCardMentions`: `card #7` shows where that card stands on the board.
fn link_cards(source: &str, cards: &BTreeMap<u64, &str>) -> String {
    let lower = source.to_ascii_lowercase();
    let mut out = String::with_capacity(source.len());
    let mut from = 0;
    for (at, _) in lower.match_indices("card") {
        let before = source[..at].chars().next_back();
        let rest = lower[at + 4..].trim_start();
        let (Some(digits), false) = (
            rest.strip_prefix('#'),
            before.is_some_and(|letter| is_word(letter) || letter == '['),
        ) else {
            continue;
        };
        let count = digits.bytes().take_while(u8::is_ascii_digit).count();
        let after = digits[count..].chars().next();
        let number = digits[..count].parse::<u64>().ok();
        let Some((number, stage)) = number
            .filter(|_| count <= 6 && !after.is_some_and(is_word))
            .and_then(|number| Some((number, cards.get(&number)?)))
        else {
            continue;
        };
        let end = lower.len() - digits.len() + count;
        out.push_str(&source[from..at]);
        out.push_str(&format!(
            "[{} · {stage}]({CARD_LINK}{number})",
            &source[at..end]
        ));
        from = end;
    }
    out.push_str(&source[from..]);
    out
}

/// `appliableMermaid`: the diagram of an answer, unless a line of it cannot be read.
pub fn appliable_mermaid(source: &str) -> Option<String> {
    let code = extract_mermaid_block(source)?;
    parse_workflow_mermaid(&code)
        .errors
        .is_empty()
        .then_some(code)
}

/// `routeMention`: the member that a message mentions first.
pub fn route<'a>(
    source: &str,
    members: &[&'a Value],
    preferred: Option<&str>,
) -> Option<&'a Value> {
    mentions(source, members, preferred)
        .into_iter()
        .next()
        .map(|(_, member)| member)
}

/// `withoutLeadingMention`: the member reads what the user asked, not its own name.
pub fn without_leading_mention(source: &str, name: &str) -> String {
    let rest = source
        .trim_start()
        .strip_prefix('@')
        .and_then(|rest| {
            let length = starts_with_name(rest, name.trim()).filter(|length| *length > 0)?;
            let rest = &rest[length..];
            let after = rest.chars().next();
            (!after.is_some_and(|letter| is_word(letter) || letter == '-')).then_some(rest)
        })
        .map(|rest| {
            rest.trim_start_matches(|letter: char| {
                letter.is_whitespace() || matches!(letter, ',' | ':' | ';')
            })
        });
    match rest {
        Some(rest) if !rest.is_empty() => rest.to_owned(),
        _ => source.to_owned(),
    }
}

/// `activeMention`: the `@…` being typed right before the caret, from its `@`.
pub fn typed_mention(source: &str, caret: usize) -> Option<Range<usize>> {
    let before = source.get(..caret)?;
    let at = before.rfind('@')?;
    let query = &before[at + 1..];
    let starts = before[..at]
        .chars()
        .next_back()
        .is_none_or(char::is_whitespace);
    (starts && !query.contains('\n') && query.chars().count() <= 40).then_some(at..caret)
}

/// `mentionCandidates`: the members that match what was typed, those by name first.
pub fn candidates<'a>(members: &[&'a Value], query: &str) -> Vec<&'a Value> {
    let fold = |words: &str| fold_latin_diacritics(words).to_lowercase();
    let query = fold(query.trim());
    let mut found: Vec<(u8, &Value)> = members
        .iter()
        .filter_map(|member| {
            let name = fold(text(member, "name"));
            let rest = ["role", "harness", "providerLabel", "model"]
                .map(|key| fold(text(member, key)))
                .join(" ");
            let rank = if name.starts_with(&query) {
                0
            } else if name.contains(&query) {
                1
            } else if rest.contains(&query) {
                2
            } else {
                return None;
            };
            Some((if query.is_empty() { 0 } else { rank }, *member))
        })
        .collect();
    found.sort_by_key(|(rank, _)| *rank);
    found.into_iter().map(|(_, member)| member).collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    pub label: String,
    pub count: usize,
}

/// `latestSessionStep`: the newest tool step of a session, and how many its run has taken.
pub fn latest_step<'a>(items: impl DoubleEndedIterator<Item = &'a Value> + Clone) -> Option<Step> {
    let is_step = |item: &&Value| TOOL_ITEMS.contains(&text(item, "type"));
    let last = items.clone().rev().find(is_step)?;
    let run = some_text(last, "runId");
    let title = text(last, "title").trim();
    let tool = text(last, "toolName");
    let tool = tool.rsplit("__").next().unwrap_or(tool);
    let tool = tool.rsplit('.').next().unwrap_or(tool);
    let label = if !title.is_empty() {
        title.split_whitespace().collect::<Vec<_>>().join(" ")
    } else if !tool.is_empty() {
        tool.to_owned()
    } else {
        text(last, "type").replace('_', " ")
    };
    Some(Step {
        label,
        count: items
            .filter(is_step)
            .filter(|item| some_text(item, "runId") == run)
            .count(),
    })
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use serde_json::json;

    use super::*;

    #[test]
    fn grouped_sends_replace_only_their_own_handoffs() {
        let messages = [
            serde_json::json!({"id": "send", "role": "agent", "text": "",
                "visibility": "session", "teamSendAssignments": [{"taskId": "task-one"}]}),
            serde_json::json!({"id": "opening", "role": "agent", "text": "@Leo card #1",
                "handoffTaskId": "task-one"}),
            serde_json::json!({"id": "legacy", "role": "agent", "text": "@Leo card #2"}),
            serde_json::json!({"id": "task-card", "role": "agent", "kind": "task",
                "handoffTaskId": "task-one", "text": "Existing task card"}),
        ];
        let shown_ids = |messages: &[Value]| {
            shown_messages(&messages.iter().collect::<Vec<_>>())
                .into_iter()
                .map(|(_, message)| text(message, "id").to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(shown_ids(&messages), ["send", "legacy", "task-card"]);
        assert_eq!(
            shown_ids(&messages[1..]),
            ["opening", "legacy", "task-card"]
        );
    }

    fn team() -> [Value; 3] {
        [
            json!({ "id": "a", "name": "Leo" }),
            json!({ "id": "b", "name": "Leo Two" }),
            json!({ "id": "c", "name": "Công nhân", "model": "gpt" }),
        ]
    }

    #[test]
    fn the_longest_name_is_mentioned_and_code_is_left_alone() {
        let team = team();
        let team: Vec<&Value> = team.iter().collect();
        let cards = BTreeMap::from([(7, "Working")]);
        assert_eq!(
            linked("@leo two: see card #7, `@Leo` a@Leo card #9", &team, &cards),
            format!(
                "[@Leo Two]({MEMBER_LINK}b): see [card #7 · Working]({CARD_LINK}7), `@Leo` a@Leo card #9"
            )
        );
    }

    #[test]
    fn a_message_goes_to_the_member_it_mentions() {
        let team = team();
        let team: Vec<&Value> = team.iter().collect();
        let to = |source: &str| route(source, &team, None).map(|member| text(member, "id"));
        assert_eq!(to("please @Leo two, go"), Some("b"));
        assert_eq!(to("mail leo@leo.test"), None);
        assert_eq!(without_leading_mention("@Leo: fix it", "Leo"), "fix it");
        assert_eq!(
            without_leading_mention("@Leonard fix", "Leo"),
            "@Leonard fix"
        );
    }

    #[test]
    fn accents_do_not_matter_when_a_name_is_typed() {
        let team = team();
        let team: Vec<&Value> = team.iter().collect();
        let found = |query| -> Vec<&str> {
            candidates(&team, query)
                .into_iter()
                .map(|member| text(member, "id"))
                .collect()
        };
        assert_eq!(found("cong"), ["c"]);
        assert_eq!(found("two"), ["b"]);
        assert_eq!(found("").len(), 3);
        assert_eq!(typed_mention("hi @le", 6), Some(3..6));
        assert_eq!(typed_mention("hi@le", 5), None);
    }

    #[test]
    fn hand_off_blocks_leave_the_answer() {
        assert_eq!(
            without_task_blocks("Go.\n\n```tasks\n- @Leo: fix\n```\n\nThanks."),
            "Go.\n\nThanks."
        );
        assert_eq!(
            without_task_blocks("```rust\n@a: b\n```"),
            "```rust\n@a: b\n```"
        );
    }

    #[test]
    fn an_answer_comes_after_the_work_it_handed_out() {
        let messages = [
            json!({ "id": "1", "role": "user", "text": "Hi" }),
            json!({ "id": "2", "role": "agent", "text": "Done", "senderId": "a", "final": true, "requestId": "1" }),
            json!({ "id": "3", "role": "agent", "text": "@Leo go", "senderId": "a", "recipientId": "b", "requestId": "3" }),
            json!({ "id": "4", "role": "agent", "text": "secret", "senderId": "b", "visibility": "session" }),
        ];
        let shown = shown_messages(&messages.iter().collect::<Vec<_>>());
        let ids: Vec<&str> = shown
            .iter()
            .map(|(_, message)| text(message, "id"))
            .collect();
        assert_eq!(ids, ["1", "3", "2"]);
    }

    #[test]
    fn words_of_the_app_lose_their_options() {
        // {"$_source":"Hi"}
        assert_eq!(shown_text("Hi there:eyIkX3NvdXJjZSI6IkhpIn0="), "Hi there");
        assert_eq!(shown_text("note: this"), "note: this");
    }
}
