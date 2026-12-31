//! `@login`, `#123` and `!123` as they are typed
//! (`packages/shared/src/pullRequestComposerTrigger.ts`).

use std::ops::Range;

use serde_json::Value;

/// What the host can complete.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Completes {
    pub project_id: String,
    pub mentions: bool,
    pub sigils: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Trigger {
    pub sigil: char,
    pub query: String,
    pub range: Range<usize>,
}

/// The token the caret sits at the end of, when the host completes its sigil.
pub fn detect(text: &str, caret: usize, completes: &Completes) -> Option<Trigger> {
    let before = text.get(..caret)?;
    let after = text.get(caret..)?;
    if after.chars().next().is_some_and(|c| !c.is_whitespace()) {
        return None;
    }
    let start = before
        .char_indices()
        .rev()
        .find(|(_, c)| c.is_whitespace())
        .map_or(0, |(index, c)| index + c.len_utf8());
    let mut token = before[start..].chars();
    let sigil = token.next()?;
    let query = token.as_str();
    let offered = match sigil {
        '@' => {
            let first = query
                .chars()
                .next()
                .is_none_or(|c| c.is_alphanumeric() || c == '_');
            let rest = query
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '_' | '.' | '-'));
            completes.mentions && first && rest
        }
        '#' | '!' => {
            let word = query
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-'));
            word && completes.sigils.iter().any(|it| it.starts_with(sigil))
        }
        _ => false,
    };
    offered.then(|| Trigger {
        sigil,
        query: query.to_owned(),
        range: start..caret,
    })
}

/// The text with `token` in place of the trigger, and the caret past the space after it.
pub fn insert(text: &str, trigger: &Trigger, token: &str) -> (String, usize) {
    let (before, after) = (&text[..trigger.range.start], &text[trigger.range.end..]);
    let space = if after.starts_with([' ', '\t']) {
        ""
    } else {
        " "
    };
    (
        format!("{before}{token}{space}{after}"),
        before.len() + token.len() + 1,
    )
}

#[derive(Clone, Debug, PartialEq)]
pub struct Candidate {
    /// What is written into the text.
    pub token: String,
    pub label: String,
    pub detail: Option<String>,
}

const LIMIT: usize = 8;

/// The host's options for the trigger, narrowed to what is typed now.
pub fn candidates(trigger: &Trigger, options: &Value) -> Vec<Candidate> {
    let needle = trigger.query.to_lowercase();
    let text = |value: &Value, key: &str| value.get(key)?.as_str().map(str::to_owned);
    let list = |key: &str| {
        options
            .get(key)
            .and_then(Value::as_array)
            .map_or(&[] as &[Value], Vec::as_slice)
    };
    if trigger.sigil == '@' {
        return list("authors")
            .iter()
            .filter_map(|actor| Some((text(actor, "login")?, text(actor, "name"))))
            .filter(|(login, name)| {
                login.to_lowercase().contains(&needle)
                    || name
                        .as_ref()
                        .is_some_and(|name| name.to_lowercase().contains(&needle))
            })
            .take(LIMIT)
            .map(|(login, name)| Candidate {
                token: format!("@{login}"),
                detail: name.filter(|name| *name != login),
                label: login,
            })
            .collect();
    }
    list("references")
        .iter()
        .filter_map(|entry| {
            Some((
                text(entry, "reference")?,
                entry.get("number")?.as_u64()?,
                text(entry, "title")?,
            ))
        })
        .filter(|(reference, number, title)| {
            reference.starts_with(trigger.sigil)
                && (number.to_string().starts_with(&needle)
                    || title.to_lowercase().contains(&needle))
        })
        .take(LIMIT)
        .map(|(reference, _, title)| Candidate {
            token: reference.clone(),
            label: reference,
            detail: Some(title),
        })
        .collect()
}
