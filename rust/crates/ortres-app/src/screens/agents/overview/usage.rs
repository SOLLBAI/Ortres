//! How much context and tokens a member's sessions have used. A member's usage is the sum of its
//! current session and every earlier session it kept; the team's is the sum of its members.

use std::collections::HashSet;

use ortres_shared::date_parse::date_parse;
use serde_json::Value;

use crate::screens::thread::panel::details::usage_rules::context_tokens;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Usage {
    pub used_tokens: f64,
    pub max_tokens: Option<f64>,
}

impl Usage {
    pub fn add(&mut self, other: Usage) {
        self.used_tokens += other.used_tokens;
        self.max_tokens = match (self.max_tokens, other.max_tokens) {
            (Some(total), Some(max)) => Some(total + max),
            _ => None,
        };
    }

    pub fn percent(&self) -> Option<f64> {
        let max = self.max_tokens.filter(|max| *max > 0.)?;
        Some((self.used_tokens / max * 100.).clamp(0., 100.).round())
    }
}

fn field_str<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn report_from(value: &Value) -> Option<Usage> {
    let used = value.get("usedTokens")?.as_f64()?;
    Some(Usage {
        used_tokens: used.max(0.),
        max_tokens: value.get("maxTokens").and_then(Value::as_f64).filter(|max| *max > 0.),
    })
}

fn report_at(value: &Value) -> Option<i64> {
    date_parse(field_str(value, "updatedAt")?)
}

/// The newest context report of a thread: its active provider thread's `contextUsage`, its
/// provider turn's `tokenUsage`, or a summed field the server sent on the shell.
pub fn thread_usage(thread: &Value) -> Option<Usage> {
    if let Some(usage) = thread
        .get("contextUsage")
        .and_then(|value| value.is_object().then(|| report_from(value)).flatten())
    {
        return Some(usage);
    }
    if let Some(usage) = thread.get("tokenUsage").and_then(report_from) {
        return Some(usage);
    }
    if let Some(provider_threads) = thread["providerThreads"].as_array() {
        let reports: Vec<(Option<&str>, Option<i64>, Usage)> = provider_threads
            .iter()
            .filter_map(|provider| {
                let usage = report_from(&provider["contextUsage"])?;
                let at = report_at(&provider["contextUsage"])
                    .or_else(|| date_parse(field_str(provider, "updatedAt")?));
                Some((field_str(provider, "id"), at, usage))
            })
            .collect();
        let active = field_str(thread, "activeProviderThreadId");
        if let Some((_, _, usage)) = active
            .and_then(|active| reports.iter().find(|(id, _, _)| *id == Some(active)))
        {
            return Some(*usage);
        }
        if let Some((_, _, usage)) = reports.iter().max_by_key(|(_, at, _)| *at) {
            return Some(*usage);
        }
    }
    if let Some(turns) = thread["providerTurns"].as_array() {
        return turns
            .iter()
            .filter_map(|turn| {
                let usage = report_from(&turn["tokenUsage"])?;
                let at = report_at(&turn["tokenUsage"])
                    .or_else(|| date_parse(field_str(turn, "completedAt")?));
                Some((at, usage))
            })
            .max_by_key(|(at, _)| *at)
            .map(|(_, usage)| usage);
    }
    None
}

/// A member's current session and every earlier session it kept, each counted once.
pub fn member_usage<'a>(
    member: &Value,
    thread: impl Fn(&str) -> Option<&'a Value>,
) -> Option<Usage> {
    let mut ids: Vec<&str> = Vec::new();
    if let Some(id) = field_str(member, "threadId") {
        ids.push(id);
    }
    for session in member["pastSessions"].as_array().into_iter().flatten() {
        if let Some(id) = field_str(session, "threadId") {
            ids.push(id);
        }
    }
    let mut seen = HashSet::new();
    let mut total: Option<Usage> = None;
    for id in ids {
        if !seen.insert(id) {
            continue;
        }
        let Some(thread) = thread(id) else {
            continue;
        };
        let Some(usage) = thread_usage(thread) else {
            continue;
        };
        match &mut total {
            Some(total) => total.add(usage),
            None => total = Some(usage),
        }
    }
    total
}

/// Tokens used by the current sessions of a team's members, for its header.
pub fn team_tokens<'a>(
    members: &[&Value],
    thread: impl Fn(&str) -> Option<&'a Value>,
) -> Option<f64> {
    let mut total: Option<f64> = None;
    for member in members {
        let Some(id) = field_str(member, "threadId") else {
            continue;
        };
        let Some(usage) = thread(id).and_then(thread_usage) else {
            continue;
        };
        match &mut total {
            Some(total) => *total += usage.used_tokens,
            None => total = Some(usage.used_tokens),
        }
    }
    total.filter(|total| *total > 0.)
}

pub fn usage_label(usage: Usage) -> String {
    let short = context_tokens(usage.used_tokens);
    match usage.percent() {
        Some(percent) => {
            let max = usage.max_tokens.unwrap_or_default();
            format!(
                "{short} / {} ({percent:.0}%)",
                context_tokens(max)
            )
        }
        None => short,
    }
}

pub fn tokens(count: f64) -> String {
    format!("{} tokens", context_tokens(count))
}
