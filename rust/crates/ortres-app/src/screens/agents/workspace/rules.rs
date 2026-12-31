//! The rules every member of a team follows: short lines and Markdown files (`teamUserRules.ts`,
//! `TeamRulesPanel.tsx`).

use serde_json::{Value, json};

use super::document::{group, list, text};
use super::edits::update_group;

pub const RULE_LIMIT: usize = 20;
pub const RULE_MAX: usize = 300;
pub const FILE_LIMIT: usize = 10;
/// The team document is saved whole on every change, so its files stay small.
pub const FILE_MAX: usize = 30_000;
/// Longer files start as "Read when needed": an always-sent file costs every member's context.
const ALWAYS_SENT_DEFAULT: usize = 2_000;
const ALWAYS_SENT_MAX: usize = 8_000;

pub const RULES: &str = "rules";
pub const FILES: &str = "ruleFiles";

/// The length as the web app counts it.
pub fn length(text: &str) -> usize {
    text.encode_utf16().count()
}

/// Cuts a typed text at a length the web app allows.
pub fn cut(text: &str, most: usize) -> String {
    let mut left = most;
    text.chars()
        .take_while(|letter| {
            let fits = letter.len_utf16() <= left;
            left = left.saturating_sub(letter.len_utf16());
            fits
        })
        .collect()
}

/// `cleanRuleText`: one line, without the list marker a pasted rule may start with.
pub fn clean(text: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.strip_prefix("- ").or_else(|| line.strip_prefix("* ")) {
        Some(rest) => rest.to_owned(),
        None => line,
    }
}

pub fn same(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

pub fn too_long_to_send(content: &str) -> bool {
    length(content) > ALWAYS_SENT_MAX
}

/// `newRuleFile`
pub fn new_file(id: &str, name: &str, content: &str) -> Value {
    let sending = if length(content) <= ALWAYS_SENT_DEFAULT {
        "always"
    } else {
        "when-needed"
    };
    json!({ "id": id, "name": name, "content": content, "sending": sending })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileProblem {
    NotMarkdown,
    Empty,
    TooLong,
    TooMany,
    NameTaken,
}

/// `ruleFileProblem`
pub fn file_problem(name: &str, content: &str, others: &[&Value]) -> Option<FileProblem> {
    let lower = name.to_lowercase();
    if !lower.ends_with(".md") && !lower.ends_with(".markdown") {
        Some(FileProblem::NotMarkdown)
    } else if content.trim().is_empty() {
        Some(FileProblem::Empty)
    } else if length(content) > FILE_MAX {
        Some(FileProblem::TooLong)
    } else if others.len() >= FILE_LIMIT {
        Some(FileProblem::TooMany)
    } else {
        others
            .iter()
            .any(|other| same(text(other, "name"), name))
            .then_some(FileProblem::NameTaken)
    }
}

fn change(doc: &mut Value, team: &str, key: &str, edit: impl FnOnce(&mut Vec<Value>)) {
    let Some(before) = group(doc, team).map(|group| list(group, key).to_vec()) else {
        return;
    };
    let mut after = before.clone();
    edit(&mut after);
    if after != before {
        update_group(doc, team, &json!({ key: after }));
    }
}

/// `withRule`: nothing for a rule that is empty, too long, already there or over the limit.
pub fn add_rule(doc: &mut Value, team: &str, id: &str, rule: &str) {
    let rule = clean(rule);
    change(doc, team, RULES, |rules| {
        let refused = rule.is_empty()
            || length(&rule) > RULE_MAX
            || rules.len() >= RULE_LIMIT
            || rules.iter().any(|held| same(text(held, "text"), &rule));
        if !refused {
            rules.push(json!({ "id": id, "text": rule }));
        }
    });
}

/// `restoreRule`: a rule put back as it was, whether it was changed or removed since.
pub fn restore_rule(doc: &mut Value, team: &str, id: &str, was: &str) {
    let held = group(doc, team)
        .is_some_and(|group| list(group, RULES).iter().any(|rule| text(rule, "id") == id));
    if held {
        patch(doc, team, RULES, id, &json!({ "text": was }));
    } else {
        add_rule(doc, team, id, was);
    }
}

/// Changes one rule or one file.
pub fn patch(doc: &mut Value, team: &str, key: &str, id: &str, patch: &Value) {
    change(doc, team, key, |items| {
        for item in items.iter_mut().filter(|item| text(item, "id") == id) {
            for (field, value) in patch.as_object().into_iter().flatten() {
                item[field.as_str()] = value.clone();
            }
        }
    });
}

pub fn remove(doc: &mut Value, team: &str, key: &str, id: &str) {
    change(doc, team, key, |items| {
        items.retain(|item| text(item, "id") != id);
    });
}

/// `insertedAt`: puts a rule or a file back, or a new file at the end.
pub fn insert(doc: &mut Value, team: &str, key: &str, item: &Value, index: usize) {
    change(doc, team, key, |items| {
        if !items
            .iter()
            .any(|held| text(held, "id") == text(item, "id"))
        {
            items.insert(index.min(items.len()), item.clone());
        }
    });
}
