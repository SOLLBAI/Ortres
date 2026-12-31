//! Why a team's workflow cannot change while the team works (`workflowLock.ts`).

use serde_json::Value;

use super::document::{list, members, text};

const UNNAMED: &str = "The team is running. The workflow can't be changed until it finishes. Try again after the run.";
const ONE: &str = "The team is running ({names} is working). The workflow can't be changed until they finish. Try again after the run.";
const SEVERAL: &str = "The team is running ({names} are working). The workflow can't be changed until they finish. Try again after the run.";

/// `Ada`, `Ada and Leo`, `Ada, Leo, and Kim`.
fn joined(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [one] => (*one).to_owned(),
        [first, second] => format!("{first} and {second}"),
        [first @ .., last] => format!("{}, and {last}", first.join(", ")),
    }
}

/// `teamWorkflowLockReasonForGroup`: who still works, or `None` when the workflow may change.
pub fn lock_reason(doc: &Value, group_id: &str) -> Option<String> {
    let works = |id: &str| {
        list(doc, "groupRequests").iter().any(|request| {
            text(request, "agentId") == id
                && text(request, "status") == "running"
                && request.get("interrupted").is_none()
        }) || list(doc, "tasks").iter().any(|task| {
            text(task, "agentId") == id && matches!(text(task, "status"), "queued" | "running")
        })
    };
    let working: Vec<&Value> = members(doc, group_id)
        .into_iter()
        .filter(|member| {
            matches!(
                text(member, "status"),
                "running" | "planning" | "waiting" | "blocked"
            ) || works(text(member, "id"))
        })
        .collect();
    if working.is_empty() {
        return None;
    }
    let mut names: Vec<&str> = Vec::new();
    for member in working {
        let name = text(member, "name").trim();
        if !name.is_empty() && !names.contains(&name) {
            names.push(name);
        }
    }
    let words = match names.len() {
        0 => UNNAMED,
        1 => ONE,
        _ => SEVERAL,
    };
    Some(words.replace("{names}", &joined(&names)))
}
