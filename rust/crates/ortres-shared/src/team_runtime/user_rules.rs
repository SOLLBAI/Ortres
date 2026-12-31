//! The rules the user set for a team, and changes to them made from the chat (`teamUserRules.ts`).

use serde_json::json;

use super::stamp::Stamp;
use super::state::{Group, Message, Rule, State};
use super::text::{clipped, join_parts, utf16_len};
use super::turn::RuleChange;
use super::words::msg;
use crate::js_text::{collapse_js_spaces, js_trim};

const RULE_LIMIT: usize = 20;
const RULE_MAX_LENGTH: usize = 300;

/// `cleanRuleText`: one line, without the list marker a pasted rule may start with.
pub fn clean(text: &str) -> String {
    let line = collapse_js_spaces(text);
    let line = js_trim(&line);
    line.strip_prefix("- ")
        .or_else(|| line.strip_prefix("* "))
        .unwrap_or(line)
        .to_owned()
}

fn same_rule(left: &str, right: &str) -> bool {
    left.to_lowercase() == right.to_lowercase()
}

/// What a file is about, for members that only see its name: its first heading or line.
fn description(content: &str) -> String {
    let line = without_front_matter(content)
        .split('\n')
        .map(|line| js_trim(line.trim_start_matches('#')))
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    clipped(line, 160)
}

fn without_front_matter(content: &str) -> &str {
    let Some(open) = content
        .strip_prefix("---\n")
        .or_else(|| content.strip_prefix("---\r\n"))
    else {
        return content;
    };
    for (at, mark) in open.match_indices("\n---") {
        let rest = &open[at + mark.len()..];
        if let Some(rest) = rest
            .strip_prefix('\n')
            .or_else(|| rest.strip_prefix("\r\n"))
        {
            return rest;
        }
    }
    content
}

/// `teamUserRulesText`: the user's rules as every member's session gets them.
pub fn rules_text(group: &Group) -> String {
    let rules = group.rules.as_deref().unwrap_or_default();
    let files = group.rule_files.as_deref().unwrap_or_default();
    let numbered: Vec<String> = rules
        .iter()
        .enumerate()
        .map(|(index, rule)| format!("{}. {}", index + 1, rule.text))
        .collect();
    let mut parts = vec![numbered.join("\n")];
    parts.extend(
        files
            .iter()
            .filter(|file| file.sending == "always")
            .map(|file| format!("Rule file {}:\n{}", file.name, js_trim(&file.content))),
    );
    let listed: Vec<String> = files
        .iter()
        .filter(|file| file.sending == "when-needed")
        .map(|file| format!("- {}: {}", file.name, description(&file.content)))
        .collect();
    if !listed.is_empty() {
        parts.push(format!(
            "Rule files to read with team_rule_read before work they cover:\n{}",
            listed.join("\n")
        ));
    }
    join_parts(parts, "\n\n")
}

/// Stands in for the rules in a session's saved snapshot, which would otherwise copy every file.
pub fn rules_key(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    let hash = text.encode_utf16().fold(0x811c_9dc5_u32, |hash, unit| {
        (hash ^ u32::from(unit)).wrapping_mul(0x0100_0193)
    });
    format!("{}:{hash}", utf16_len(text))
}

/// `withRule`: adds a rule unless it is empty, too long, already there or over the limit.
fn add_rule(rules: &mut Vec<Rule>, rule: Rule) -> bool {
    let fits = !rule.text.is_empty()
        && utf16_len(&rule.text) <= RULE_MAX_LENGTH
        && rules.len() < RULE_LIMIT
        && !rules.iter().any(|other| same_rule(&other.text, &rule.text));
    if fits {
        rules.push(rule);
    }
    fits
}

/// `applyRuleChanges`: the rule changes a member was asked for, each with a card in the chat to
/// undo it.
pub fn apply_rule_changes(
    state: &mut State,
    group_id: &str,
    agent_id: &str,
    changes: &[RuleChange],
    stamp: &mut Stamp,
) {
    let Some(name) = state.agent(agent_id).map(|agent| agent.name.clone()) else {
        return;
    };
    let Some(group) = state.groups.iter_mut().find(|group| group.id == group_id) else {
        return;
    };
    if group.rules_from_chat == Some(false) {
        return;
    }
    let mut rules = group.rules.clone().unwrap_or_default();
    let mut cards: Vec<Message> = Vec::new();
    for change in changes {
        let (text, id, was) = match change {
            RuleChange::Add { rule } => {
                let id = stamp.id();
                let new = Rule {
                    id: id.clone(),
                    text: clean(rule),
                    added_by: Some(name.clone()),
                    ..Rule::default()
                };
                if !add_rule(&mut rules, new) {
                    continue;
                }
                let values = [("name", json!(name)), ("rule", json!(rule))];
                (msg("@{name} added a rule: {rule}", &values), id, None)
            }
            RuleChange::Remove { rule } => {
                let Some(at) = rules.iter().position(|other| same_rule(&other.text, rule)) else {
                    continue;
                };
                let old = rules.remove(at);
                let values = [("name", json!(name)), ("rule", json!(old.text))];
                let text = msg("@{name} removed a rule: {rule}", &values);
                (text, old.id, Some(old.text))
            }
            RuleChange::Update { rule, new_rule } => {
                let Some(at) = rules.iter().position(|other| same_rule(&other.text, rule)) else {
                    continue;
                };
                let id = rules[at].id.clone();
                if *new_rule == rules[at].text
                    || utf16_len(new_rule) > RULE_MAX_LENGTH
                    || rules
                        .iter()
                        .any(|other| other.id != id && same_rule(&other.text, new_rule))
                {
                    continue;
                }
                let was = std::mem::replace(&mut rules[at].text, new_rule.clone());
                let values = [
                    ("name", json!(name)),
                    ("rule", json!(new_rule)),
                    ("before", json!(was)),
                ];
                let text = msg("@{name} changed a rule: {rule} (it was: {before})", &values);
                (text, id, Some(was))
            }
        };
        cards.push(Message {
            rule_id: Some(id),
            rule_was: was,
            ..stamp.note(text)
        });
    }
    if cards.is_empty() {
        return;
    }
    group.rules = Some(rules);
    state.log_mut(group_id).extend(cards);
}
