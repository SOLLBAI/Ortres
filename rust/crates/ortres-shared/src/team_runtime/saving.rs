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

/// Like [`keep_last`], but what `stays` names is never dropped, even when that leaves more.
fn keep_last_unless<T>(items: &mut Vec<T>, most: usize, stays: impl Fn(&T) -> bool) {
    let mut over = items.len().saturating_sub(most);
    items.retain(|item| {
        let goes = over > 0 && !stays(item);
        over -= usize::from(goes);
        !goes
    });
}

/// The finished tasks that waiting ones name by id. Without them those would wait forever.
fn awaited_ids(tasks: &[Task]) -> HashSet<String> {
    tasks
        .iter()
        .filter(|task| task.is_open())
        .filter_map(|task| task.queue.as_ref()?.after_ids.clone())
        .flatten()
        .collect()
}

/// `retainWorkspaceState`, except that open work stays however old it is.
pub fn retain(state: &mut State) {
    for log in state.messages.values_mut() {
        keep_last(log, MESSAGE_RETENTION);
    }
    if state.tasks.len() > TASK_RETENTION {
        let awaited = awaited_ids(&state.tasks);
        keep_last_unless(&mut state.tasks, TASK_RETENTION, |task| {
            task.is_open() || awaited.contains(&task.id)
        });
    }
    keep_last_unless(&mut state.group_requests, REQUEST_RETENTION, |request| {
        request.is_running()
    });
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
    let needed = awaited_ids(&state.tasks);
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

#[cfg(test)]
mod tests {
    use super::super::state::{Queue, Request};
    use super::*;

    fn task(id: impl Into<String>, status: &str) -> Task {
        Task {
            id: id.into(),
            status: status.into(),
            ..Task::default()
        }
    }

    fn finished(count: usize) -> impl Iterator<Item = Task> {
        (0..count).map(|index| task(format!("done-{index}"), "completed"))
    }

    fn kept(tasks: Vec<Task>) -> State {
        let mut state = State {
            tasks,
            ..State::default()
        };
        retain(&mut state);
        state
    }

    fn ids(state: &State) -> Vec<&str> {
        state.tasks.iter().map(|task| task.id.as_str()).collect()
    }

    #[test]
    fn open_tasks_outlive_newer_finished_ones() {
        let mut tasks = vec![task("waiting", "queued"), task("working", "running")];
        tasks.extend(finished(TASK_RETENTION));
        let state = kept(tasks);
        assert_eq!(state.tasks.len(), TASK_RETENTION);
        assert_eq!(ids(&state)[..3], ["waiting", "working", "done-2"]);
    }

    #[test]
    fn a_finished_task_stays_while_a_waiting_one_depends_on_it() {
        let mut waiting = task("waiting", "queued");
        waiting.queue = Some(Queue {
            after_ids: Some(vec!["first".into()]),
            ..Queue::default()
        });
        let mut tasks = vec![task("first", "completed"), waiting];
        tasks.extend(finished(TASK_RETENTION));
        let state = kept(tasks);
        assert_eq!(ids(&state)[..3], ["first", "waiting", "done-2"]);
    }

    #[test]
    fn more_open_tasks_than_the_limit_all_stay() {
        let waiting = |index| task(format!("waiting-{index}"), "queued");
        let state = kept((0..TASK_RETENTION + 5).map(waiting).collect());
        assert_eq!(state.tasks.len(), TASK_RETENTION + 5);
    }

    #[test]
    fn a_running_request_outlives_newer_ended_ones() {
        let request = |id: String, status: &str| Request {
            id,
            status: status.into(),
            ..Request::default()
        };
        let mut group_requests = vec![request("running".into(), "running")];
        group_requests.extend(
            (0..REQUEST_RETENTION).map(|index| request(format!("ended-{index}"), "completed")),
        );
        let mut state = State {
            group_requests,
            ..State::default()
        };
        retain(&mut state);
        assert_eq!(state.group_requests.len(), REQUEST_RETENTION);
        assert_eq!(state.group_requests[0].id, "running");
        assert_eq!(state.group_requests[1].id, "ended-1");
    }
}
