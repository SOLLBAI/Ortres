//! What a save uploads, and when (`workspaceSave.ts`, `workspaceRetention.ts`).

use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, BuildHasherDefault, DefaultHasher};

use super::state::{Message, State, Task};
use super::text::{head, utf16_len};

/// Quiet time a change waits for before it is saved.
pub const SAVE_WAIT_MS: i64 = 1_500;
/// Longest a pending change can wait while the document keeps changing, so a run still saves.
pub const SAVE_MAX_WAIT_MS: i64 = 5_000;
/// The server refuses longer documents.
pub const SAVE_MAX_LENGTH: usize = 8_000_000;

const MESSAGE_RETENTION: usize = 1_000;
const TASK_RETENTION: usize = 500;
const REQUEST_RETENTION: usize = 200;
const EVENT_RETENTION: usize = 200;
/// Only this many latest messages per conversation go out; the server keeps older ones.
const SAVED_MESSAGE_PAGE: usize = 200;
/// What a settled task or request keeps of its long text when a save has to shrink.
const SHRUNK_TEXT_LENGTH: usize = 1_000;

fn keep_last<T>(items: &mut Vec<T>, most: usize) {
    if items.len() > most {
        items.drain(..items.len() - most);
    }
}

/// `retainWorkspaceState`
pub fn retain(state: &mut State) {
    for log in state.messages.values_mut() {
        keep_last(log, MESSAGE_RETENTION);
    }
    keep_last(&mut state.tasks, TASK_RETENTION);
    keep_last(&mut state.group_requests, REQUEST_RETENTION);
    keep_last(&mut state.events, EVENT_RETENTION);
}

/// `workOutIds`: the requests still running and the tasks still queued or running. When one leaves
/// this set, the change is saved at once: the server refuses a hand-off to a member it still sees
/// as busy.
pub fn work_out_ids(state: &State) -> HashSet<String> {
    let requests = state
        .group_requests
        .iter()
        .filter(|request| request.is_running())
        .map(|request| request.id.clone());
    let tasks = state
        .tasks
        .iter()
        .filter(|task| task.is_open())
        .map(|task| task.id.clone());
    requests.chain(tasks).collect()
}

/// What tells whether a conversation changed since the server last took it.
pub type LogMarks = HashMap<String, u64>;

pub fn log_marks(state: &State) -> LogMarks {
    let hasher = BuildHasherDefault::<DefaultHasher>::default();
    state
        .messages
        .iter()
        .filter_map(|(id, log)| {
            Some((
                id.clone(),
                hasher.hash_one(serde_json::to_string(log).ok()?),
            ))
        })
        .collect()
}

fn page(log: &[Message]) -> &[Message] {
    log.get(log.len().saturating_sub(SAVED_MESSAGE_PAGE)..)
        .unwrap_or(log)
}

/// `workspaceSaveJson`. A conversation that is as the server last took it is left out, since the
/// server keeps what a save omits.
fn save_json(state: &State, confirmed: &LogMarks) -> Option<String> {
    let marks = log_marks(state);
    let mut saved = state.clone();
    saved.messages.retain(|id, _| {
        !confirmed
            .get(id)
            .is_some_and(|mark| marks.get(id) == Some(mark))
    });
    for log in saved.messages.values_mut() {
        *log = page(log).to_vec();
    }
    retain(&mut saved);
    serde_json::to_string(&saved).ok()
}

/// `fitWorkspaceSaveJson`: the document under `most` UTF-16 units, or as close as it gets: settled
/// work's long text is cut, then the oldest settled tasks are left out. Unsettled work, members and
/// chat stay whole.
pub fn fit_save_json(state: &State, confirmed: &LogMarks, most: usize) -> Option<String> {
    let whole = save_json(state, confirmed)?;
    if utf16_len(&whole) <= most {
        return Some(whole);
    }
    let mut shrunk = state.clone();
    for task in shrunk.tasks.iter_mut().filter(|task| !task.is_open()) {
        task.title = shrink(&task.title);
        task.result = shrink(&task.result);
    }
    for request in &mut shrunk.group_requests {
        if !request.is_running() {
            request.text = shrink(&request.text);
        }
    }
    // A waiting task names the finished tasks it waits for by id; those stay, or it waits forever.
    let needed: HashSet<String> = state
        .tasks
        .iter()
        .filter(|task| task.is_open())
        .filter_map(|task| task.queue.as_ref()?.after_ids.clone())
        .flatten()
        .collect();
    let may_go = |task: &Task| !task.is_open() && !needed.contains(&task.id);
    let mut json = save_json(&shrunk, confirmed)?;
    while utf16_len(&json) > most {
        let settled = shrunk.tasks.iter().filter(|task| may_go(task)).count();
        if settled == 0 {
            break;
        }
        let mut drop = settled.div_ceil(10);
        shrunk.tasks.retain(|task| {
            let goes = drop > 0 && may_go(task);
            drop -= usize::from(goes);
            !goes
        });
        json = save_json(&shrunk, confirmed)?;
    }
    Some(json)
}

fn shrink(text: &str) -> String {
    if utf16_len(text) > SHRUNK_TEXT_LENGTH {
        format!("{}…", head(text, SHRUNK_TEXT_LENGTH))
    } else {
        text.to_owned()
    }
}
