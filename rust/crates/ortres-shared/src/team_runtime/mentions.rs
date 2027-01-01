//! `@name` mentions of members in a message (`teamChatMentions.ts`).

use super::state::Agent;
use super::text::fences;
use crate::js_text::{is_js_space, js_trim, js_trim_start};

fn is_name_letter(letter: char) -> bool {
    letter.is_alphabetic() || letter.is_numeric() || letter == '_'
}

/// The rest of `text` after `name`, compared without case.
fn after_name<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    let mut rest = text.chars();
    for letter in name.chars() {
        let found = rest.next()?;
        if found != letter && !found.to_lowercase().eq(letter.to_lowercase()) {
            return None;
        }
    }
    let rest = rest.as_str();
    let ends = rest
        .chars()
        .next()
        .is_none_or(|next| !is_name_letter(next) && next != '-');
    ends.then_some(rest)
}

/// Each `@` of a text that may start a mention, with what follows it.
fn at_signs(text: &str) -> impl Iterator<Item = &str> {
    text.match_indices('@').filter_map(|(at, _)| {
        let before = text[..at].chars().next_back();
        before
            .is_none_or(|before| !is_name_letter(before) && before != '@')
            .then(|| &text[at + 1..])
    })
}

/// A text's parts outside code blocks and inline code.
fn outside_code(text: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find('`') {
        let after = &rest[at..];
        let code = if let Some(body) = after.strip_prefix("```") {
            body.find("```").map(|end| end + 6)
        } else {
            None
        };
        let code = code.or_else(|| {
            let end = after[1..].find(['`', '\n'])?;
            after[1 + end..].starts_with('`').then_some(end + 2)
        });
        match code {
            Some(length) => {
                parts.push(&rest[..at]);
                rest = &after[length..];
            }
            None => {
                parts.push(&rest[..=at]);
                rest = &after[1..];
            }
        }
    }
    parts.push(rest);
    parts
}

/// The longest of these names `text` starts with, by its place in the list, and what follows it.
pub fn starting_name<'a>(text: &'a str, names: &[&str]) -> Option<(usize, &'a str)> {
    let mut best: Option<(usize, usize, &str)> = None;
    for (index, name) in names.iter().enumerate() {
        let name = js_trim(name);
        let length = name.encode_utf16().count();
        if length > best.map_or(0, |(length, ..)| length)
            && let Some(rest) = after_name(text, name)
        {
            best = Some((length, index, rest));
        }
    }
    best.map(|(_, index, rest)| (index, rest))
}

/// `mentionedMemberIds`: the members mentioned outside code, in order and once each.
pub fn mentioned_member_ids(text: &str, members: &[&Agent]) -> Vec<String> {
    let names: Vec<&str> = members.iter().map(|member| member.name.as_str()).collect();
    mentioned_names(text, &names)
        .into_iter()
        .map(|index| members[index].id.clone())
        .collect()
}

/// The names mentioned outside code, by their place in the list, in order and once each.
pub fn mentioned_names(text: &str, names: &[&str]) -> Vec<usize> {
    let mut named: Vec<(&str, usize)> = names
        .iter()
        .enumerate()
        .map(|(index, name)| (js_trim(name), index))
        .filter(|(name, _)| !name.is_empty() && !name.contains(['[', ']']))
        .collect();
    // The longest first, so "@Kilo Code 10" is not "@Kilo Code 1".
    named.sort_by_key(|(name, _)| std::cmp::Reverse(name.encode_utf16().count()));
    let mut found_names: Vec<usize> = Vec::new();
    for part in outside_code(text) {
        for after in at_signs(part) {
            let found = named
                .iter()
                .find(|(name, _)| after_name(after, name).is_some());
            if let Some((_, index)) = found
                && !found_names.contains(index)
            {
                found_names.push(*index);
            }
        }
    }
    found_names
}

/// Stands for the user in a message of the team's manager. No new member can be called that.
pub const USER: &str = "user";

/// Whether a message is for the user: `@user` outside code, in a team where no member has that name.
/// `@user/pkg` is the name of a package.
pub fn mentions_user(text: &str, names: &[&str]) -> bool {
    let package = |rest: &str| {
        rest.strip_prefix('/')
            .is_some_and(|name| name.starts_with(is_name_letter))
    };
    outside_code(text)
        .into_iter()
        .flat_map(at_signs)
        .any(|after| {
            after_name(after, USER).is_some_and(|rest| !package(rest))
                && starting_name(after, names).is_none()
        })
}

/// `MENTION_ALL`: `@all`, which the manager writes to reach every member but itself.
pub fn mentions_all(text: &str) -> bool {
    at_signs(text).any(|after| after_name(after, "all").is_some())
}

/// `withoutLeadingMention`: the message without the mention that routed it, when it starts with one.
pub fn without_leading_mention<'a>(text: &'a str, name: &str) -> &'a str {
    let name = js_trim(name);
    let rest = js_trim_start(text)
        .strip_prefix('@')
        .filter(|_| !name.is_empty())
        .and_then(|after| after_name(after, name))
        .map(|rest| rest.trim_start_matches(|c| is_js_space(c) || matches!(c, ',' | ':' | ';')));
    match rest {
        Some(rest) if !rest.is_empty() => rest,
        _ => text,
    }
}

/// `withoutTaskBlocks`: a reply's text without its hand-off blocks, which are posted as messages of
/// their own.
pub fn without_task_blocks(text: &str) -> String {
    let mut out = String::new();
    let mut from = 0;
    for fence in fences(text) {
        let tag = js_trim(fence.lang).to_lowercase();
        let hands_off = matches!(tag.as_str(), "tasks" | "task" | "")
            && fence.body.split('\n').any(has_at_line);
        if hands_off {
            out.push_str(&text[from..fence.start]);
            from = fence.end;
        }
    }
    out.push_str(&text[from..]);
    super::text::few_blank_lines(&out)
}

/// `/^\s*(?:[-*]\s*)?@[^:]+:/`
fn has_at_line(line: &str) -> bool {
    let line = js_trim_start(line);
    let line = line
        .strip_prefix(['-', '*'])
        .map_or(line, |rest| rest.trim_start_matches(is_js_space));
    line.strip_prefix('@')
        .and_then(|name| name.find(':'))
        .is_some_and(|at| at > 0)
}
