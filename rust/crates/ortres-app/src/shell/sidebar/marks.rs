//! The pull request a row shows, from the links of the shell record
//! (`resolveThreadPullRequestBadge`).

use serde_json::Value;

use super::model::field;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrState {
    Open,
    Draft,
    Closed,
    Merged,
    /// Linked, with nothing read about it yet.
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrBadge {
    /// Several pull requests stacked on each other.
    pub is_stack: bool,
    pub state: PrState,
    pub text: String,
    pub label: String,
    /// Where a single pull request lives.
    pub url: Option<String>,
}

fn snapshot<'a>(link: &'a Value, key: &str) -> Option<&'a str> {
    link.get("snapshot")?.get(key)?.as_str()
}

fn state_of(link: &Value) -> PrState {
    match snapshot(link, "state") {
        Some("open") if link["snapshot"]["isDraft"] == true => PrState::Draft,
        Some("open") => PrState::Open,
        Some("closed") => PrState::Closed,
        Some("merged") => PrState::Merged,
        _ => PrState::Unknown,
    }
}

/// One chain: the same native stack, or each branch built on another of them but the first.
fn is_stack(links: &[&Value]) -> bool {
    let native = |link: &Value| link.get("stack")?.get("id").cloned();
    if let Some(first) = links.first().and_then(|link| native(link))
        && links
            .iter()
            .all(|link| native(link).as_ref() == Some(&first))
    {
        return true;
    }
    let heads: Vec<&str> = links
        .iter()
        .filter_map(|link| snapshot(link, "headBranch"))
        .collect();
    let based = links
        .iter()
        .filter(|link| snapshot(link, "baseBranch").is_some_and(|base| heads.contains(&base)))
        .count();
    heads.len() == links.len() && based + 1 == links.len()
}

pub fn pull_request_badge(links: &[Value]) -> Option<PrBadge> {
    let visible: Vec<&Value> = links
        .iter()
        .filter(|link| field(link, "source") != Some("stack-dismissed"))
        .collect();
    let open = |link: &&&Value| matches!(state_of(link), PrState::Open | PrState::Draft);
    let current = visible.iter().find(open).or_else(|| visible.last())?;
    let states: Vec<PrState> = visible.iter().map(|link| state_of(link)).collect();
    let state = if states.iter().all(|state| *state == PrState::Draft) {
        PrState::Draft
    } else if states
        .iter()
        .any(|state| matches!(state, PrState::Open | PrState::Draft))
    {
        PrState::Open
    } else if states.iter().all(|state| *state == PrState::Merged) {
        PrState::Merged
    } else if states.iter().all(|state| *state == PrState::Unknown) {
        PrState::Unknown
    } else {
        PrState::Closed
    };
    let number = current["number"].as_u64().unwrap_or_default();
    let label = match snapshot(current, "title") {
        Some(title) => format!("PR #{number}: {title}"),
        None => format!("PR #{number}, status pending"),
    };
    let count = visible.len();
    let is_stack = count > 1 && is_stack(&visible);
    let single = count == 1;
    Some(PrBadge {
        is_stack,
        state,
        text: if is_stack {
            count.to_string()
        } else if single {
            number.to_string()
        } else {
            format!("+{count}")
        },
        label,
        url: single
            .then(|| field(current, "url").map(str::to_owned))
            .flatten(),
    })
}
