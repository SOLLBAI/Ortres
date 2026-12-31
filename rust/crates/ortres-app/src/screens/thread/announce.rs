//! What a screen reader is told about the open thread (`ThreadActivityAnnouncer.tsx`,
//! `threadActivityAnnouncement.ts`, `turnDetailAnnouncement.ts`), and the window title that
//! leads with what the thread is doing (`resolveWindowTitle`).

use std::collections::HashMap;

use gpui_kit::component::live_region::LiveRegion;
use gpui_kit::*;
use ortres_client::store::{Row, ShellSnapshot, ThreadProjection};
use ortres_client::thread_requests::pending_thread_requests;
use ortres_client::thread_workflows::{activity_run, is_active_run, run_status};
use serde_json::Value;

use super::page::ThreadContext;
use crate::live::Live;
use crate::shell::sidebar::model::{self, Status};

const WORKING: &str = "Working";
const APPROVAL: &str = "Needs approval";
const INPUT: &str = "Needs your input";
const DONE: &str = "Done";
const FAILED: &str = "Failed";
const STOPPED: &str = "Stopped";
const THINKING: &str = "Thinking";
const MORE: &str = " More in the thread.";
const APP: &str = "Ortres";
const STEP_LENGTH: usize = 120;
const MESSAGE_LENGTH: usize = 2_000;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Turn {
    /// [`WORKING`], [`APPROVAL`], [`INPUT`] or, between turns, `None`.
    status: Option<&'static str>,
    request: Option<String>,
    run: Option<String>,
    run_status: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Under {
    /// A turn whose run has not shown up yet.
    Unknown,
    Run(String),
}

#[derive(Debug)]
struct Memory {
    turn: Turn,
    under_way: Option<Under>,
    /// The run whose ending is already known.
    settled: Option<String>,
    /// The run shown while idle belongs to the last turn.
    idle_run: Option<String>,
}

fn outcome(status: &str) -> Option<&'static str> {
    match status {
        "completed" => Some(DONE),
        "failed" => Some(FAILED),
        "interrupted" | "cancelled" => Some(STOPPED),
        _ => None,
    }
}

/// `nextThreadAnnouncement`. The first look at a thread is a silent baseline.
fn next_status(previous: Option<&Memory>, next: Turn) -> (Memory, Option<&'static str>) {
    let idle = next.status.is_none();
    let starting = matches!(
        next.run_status.as_str(),
        "queued" | "preparing" | "starting"
    );
    let idle_run = if idle && !starting {
        next.run.clone()
    } else {
        previous.and_then(|it| it.idle_run.clone())
    };
    let active = matches!(
        next.run_status.as_str(),
        "preparing" | "starting" | "running" | "waiting"
    );
    let new_run =
        (next.run.clone()).filter(|run| !idle && active && Some(run) != idle_run.as_ref());
    let Some(previous) = previous else {
        let settled = outcome(&next.run_status).and(next.run.clone());
        let under_way = (!idle).then(|| new_run.map_or(Under::Unknown, Under::Run));
        let memory = Memory {
            turn: next,
            under_way,
            settled,
            idle_run,
        };
        return (memory, None);
    };
    let mut memory = Memory {
        turn: next.clone(),
        under_way: previous.under_way.clone(),
        settled: previous.settled.clone(),
        idle_run,
    };
    if let Some(status) = next.status {
        let started = match (&previous.under_way, &new_run) {
            (None, _) => true,
            (Some(Under::Run(held)), Some(run)) => held != run,
            _ => false,
        };
        if started || previous.under_way == Some(Under::Unknown) {
            memory.under_way = Some(new_run.map_or(Under::Unknown, Under::Run));
        }
        let said = if status == WORKING {
            started.then_some(WORKING)
        } else {
            let same = previous.turn.status == next.status && previous.turn.request == next.request;
            (!same).then_some(status)
        };
        return (memory, said);
    }
    let ending = outcome(&next.run_status);
    let Some(under_way) = &previous.under_way else {
        if ending.is_some() {
            memory.settled = next.run;
        }
        return (memory, None);
    };
    if next.run_status != "rolled_back" {
        if ending.is_none() {
            return (memory, None);
        }
        // Work stopped without a new run, such as a send that failed.
        if next.run == previous.settled {
            memory.under_way = None;
            return (memory, None);
        }
        // The last turn's run settling while this one waits for its own is not its ending.
        if *under_way == Under::Unknown && next.run == previous.idle_run {
            memory.settled = next.run;
            return (memory, None);
        }
    }
    memory.under_way = None;
    memory.settled = next.run;
    (memory, ending)
}

fn cut(text: &str, length: usize) -> Option<&str> {
    let (at, _) = text.char_indices().nth(length)?;
    text.get(..at)
}

/// The words for one step, `None` for a row that is not one.
fn step(item: &Row) -> Option<String> {
    let kind = item.str("type")?;
    if kind == "reasoning" {
        return Some(THINKING.to_owned());
    }
    if matches!(item.str("status"), Some("failed" | "declined" | "stopped")) {
        return None;
    }
    let label = match kind {
        "command_execution" => item.str("input")?.to_owned(),
        "file_change" => format!("Editing {}", item.str("fileName")?),
        "file_search" | "web_search" | "dynamic_tool" => item.str("title")?.to_owned(),
        _ => return None,
    };
    let label = label.split_whitespace().collect::<Vec<_>>().join(" ");
    Some(match cut(&label, STEP_LENGTH) {
        Some(start) => format!("{start}…"),
        None => label,
    })
}

/// The messages of `run` that the agent has finished and worked on after, and the step it is on.
/// A turn's closing reply is left to the reader.
fn detail<'a>(
    items: impl DoubleEndedIterator<Item = &'a Row>,
    run: &str,
) -> (Vec<&'a Row>, Option<String>) {
    let mut messages = Vec::new();
    let mut step_now = None;
    let mut worked_after = false;
    for item in items.rev().filter(|item| item.str("runId") == Some(run)) {
        if item.str("type") == Some("assistant_message") {
            let streaming = item.get("streaming") == Some(&Value::Bool(true));
            let said = item.str("text").is_some_and(|text| !text.is_empty());
            if worked_after && !streaming && said {
                messages.push(item);
            }
            worked_after = true;
        } else if !worked_after && let Some(label) = step(item) {
            // Only the newest step is told; older ones are not worded at all.
            step_now = Some(label);
            worked_after = true;
        }
    }
    messages.reverse();
    (messages, step_now)
}

fn spoken(message: &Row) -> String {
    let text = message.str("text").unwrap_or_default();
    match cut(text, MESSAGE_LENGTH) {
        Some(start) => format!("{APP}: {start}{MORE}"),
        None => format!("{APP}: {text}"),
    }
}

/// `screenReaderAnnouncements`
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Level {
    /// Only what the turn is doing: its messages and steps are not looked at.
    Status,
    Messages,
    Everything,
}

fn turn_of(projection: &ThreadProjection) -> Turn {
    let requests = pending_thread_requests(projection);
    let approval = requests.approvals.first().map(|it| &it.request_id);
    let input = requests.user_inputs.first().map(|it| &it.request_id);
    let run = activity_run(projection);
    let status = if approval.is_some() {
        Some(APPROVAL)
    } else if input.is_some() {
        Some(INPUT)
    } else {
        run.is_some_and(is_active_run).then_some(WORKING)
    };
    Turn {
        status,
        request: approval.or(input).cloned(),
        run: run.map(|run| run.id().to_owned()),
        run_status: run.map(run_status).unwrap_or_default().to_owned(),
    }
}

/// The hidden live regions of the open thread.
pub struct Announcer {
    context: Entity<ThreadContext>,
    memory: Option<Memory>,
    /// The messages of the turn already seen.
    heard: Vec<String>,
    /// Whether the last look was at a level that reads them.
    listening: bool,
    step: Option<String>,
    status_text: SharedString,
    detail_text: SharedString,
    _context: Subscription,
}

impl Announcer {
    pub fn new(context: Entity<ThreadContext>, cx: &mut Context<Self>) -> Self {
        let changed = cx.observe(&context, |this: &mut Self, _, cx| this.follow(cx));
        let mut this = Self {
            context,
            memory: None,
            heard: Vec::new(),
            listening: false,
            step: None,
            status_text: SharedString::default(),
            detail_text: SharedString::default(),
            _context: changed,
        };
        this.follow(cx);
        this
    }

    fn follow(&mut self, cx: &mut Context<Self>) {
        let preference = Live::get(cx)
            .and_then(|live| live.preferences().values()["screenReaderAnnouncements"].as_str());
        let level = match preference {
            Some("messages") => Level::Messages,
            Some("everything") => Level::Everything,
            _ => Level::Status,
        };
        let context = self.context.read(cx);
        let Some(state) = context.timeline().map(|timeline| timeline.state()) else {
            return;
        };
        let Some(projection) = &state.projection else {
            return;
        };
        let items = projection.visible_turn_items.iter().map(|row| &row.item);
        if self.hear(turn_of(projection), items, level) {
            cx.notify();
        }
    }

    /// Takes in the thread as it is now; `true` when there is something new to say.
    fn hear<'a>(
        &mut self,
        turn: Turn,
        items: impl DoubleEndedIterator<Item = &'a Row>,
        level: Level,
    ) -> bool {
        let first = self.memory.is_none();
        let working = turn.status == Some(WORKING);
        let idle = turn.status.is_none();
        let run = turn.run.clone();
        let (memory, said) = next_status(self.memory.as_ref(), turn);
        self.memory = Some(memory);
        let listened = self.listening;
        self.listening = level != Level::Status;
        let mut detail_text = None;
        if let Some(run) = run.filter(|_| self.listening) {
            let (messages, step) = detail(items, &run);
            let step = step.filter(|_| working);
            // What a thread already held when it was opened or the level was raised, and a turn
            // that ended, are history.
            let speaks = !first && !idle && listened;
            if speaks {
                let new: Vec<String> = (messages.iter())
                    .filter(|message| !self.heard.iter().any(|id| id == message.id()))
                    .map(|message| spoken(message))
                    .collect();
                if !new.is_empty() {
                    detail_text = Some(new.join(" "));
                } else if level == Level::Everything && step != self.step {
                    detail_text.clone_from(&step);
                }
            }
            let held = self.heard.iter().map(String::as_str);
            if !held.eq(messages.iter().map(|message| message.id())) {
                let ids = messages.iter().map(|message| message.id().to_owned());
                self.heard = ids.collect();
            }
            self.step = step;
        }
        let changed = said.is_some() || detail_text.is_some();
        if let Some(said) = said {
            self.status_text = said.into();
        }
        if let Some(text) = detail_text {
            self.detail_text = text.into();
        }
        changed
    }
}

impl Render for Announcer {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .absolute()
            .size_0()
            .overflow_hidden()
            .child(LiveRegion::new("thread-step", self.detail_text.clone()).size_0())
            .child(LiveRegion::new("thread-status", self.status_text.clone()).size_0())
    }
}

/// What the window title says the open thread is doing (`resolveWindowTitleThreadStatus`).
fn title_status(thread: &Row) -> Option<&'static str> {
    match model::row_status(thread, None) {
        Status::Approval => Some(APPROVAL),
        Status::Input => Some(INPUT),
        Status::Preparing | Status::Working => Some(WORKING),
        _ => None,
    }
}

fn title_of(snapshot: Option<&ShellSnapshot>, thread_id: Option<&str>) -> String {
    let found = snapshot.zip(thread_id).and_then(|(snapshot, id)| {
        let thread = snapshot.threads.iter().find(|row| row.id() == id)?;
        let project = snapshot
            .projects
            .iter()
            .find(|row| Some(row.id()) == thread.str("projectId"));
        Some((thread, project.and_then(|row| row.str("title"))))
    });
    let Some((thread, project)) = found else {
        return APP.to_owned();
    };
    let status = title_status(thread);
    let title = thread.str("title").unwrap_or_default().trim();
    let context = match (title, project.map(str::trim).filter(|it| !it.is_empty())) {
        ("", _) => APP.to_owned(),
        (title, Some(project)) => format!("{title} - {project}"),
        (title, None) => title.to_owned(),
    };
    match status {
        Some(status) => format!("{status}: {context}"),
        None => context,
    }
}

/// The titles given to the windows, so that one is set only when it changes.
#[derive(Default)]
struct Titles(HashMap<WindowId, String>);

impl Global for Titles {}

/// Names the open thread in the window title while `screenReaderWindowTitle` is on.
pub fn write_window_title(thread_id: Option<&str>, window: &mut Window, cx: &mut App) {
    let title = Live::get(cx)
        .filter(|live| live.preferences().values()["screenReaderWindowTitle"] == true)
        .map(|live| {
            let shell = live.shell();
            let snapshot = shell.as_ref().and_then(|shell| shell.snapshot.as_ref());
            title_of(snapshot, thread_id)
        });
    let id = window.window_handle().window_id();
    let held = cx
        .try_global::<Titles>()
        .and_then(|titles| titles.0.get(&id));
    // Off and never on: the window keeps the name it was opened with.
    let title = match (title, held) {
        (Some(title), held) if held != Some(&title) => title,
        (None, Some(held)) if held != APP => APP.to_owned(),
        _ => return,
    };
    window.set_window_title(&title);
    cx.default_global::<Titles>().0.insert(id, title);
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;
    use serde_json::json;

    use super::*;

    fn turn(status: Option<&'static str>, run: &str, run_status: &str) -> Turn {
        Turn {
            status,
            request: None,
            run: Some(run.to_owned()),
            run_status: run_status.to_owned(),
        }
    }

    #[test]
    fn a_turn_is_announced_when_it_starts_waits_and_ends() {
        let mut memory = None;
        let mut said = |next: Turn| {
            let (held, said) = next_status(memory.as_ref(), next);
            memory = Some(held);
            said
        };
        // Opening a thread says nothing of what already happened.
        assert_eq!(said(turn(None, "one", "completed")), None);
        assert_eq!(said(turn(Some(WORKING), "two", "running")), Some(WORKING));
        assert_eq!(said(turn(Some(WORKING), "two", "running")), None);
        assert_eq!(said(turn(Some(APPROVAL), "two", "waiting")), Some(APPROVAL));
        assert_eq!(said(turn(Some(WORKING), "two", "running")), None);
        assert_eq!(said(turn(None, "two", "running")), None);
        assert_eq!(said(turn(None, "two", "failed")), Some(FAILED));
        assert_eq!(said(turn(None, "two", "failed")), None);
    }

    #[test]
    fn a_message_the_agent_worked_on_after_and_its_step_are_read() {
        let row = |value: Value| Row::from(value);
        let message = row(json!({
            "id": "m", "type": "assistant_message", "runId": "one", "text": "Looking.",
        }));
        let command = row(json!({
            "id": "c", "type": "command_execution", "runId": "one", "input": "ls  -a",
        }));
        let (messages, step) = detail([&message].into_iter(), "one");
        assert_eq!((messages.len(), step), (0, None));
        let (messages, step) = detail([&message, &command].into_iter(), "one");
        let messages: Vec<String> = messages.into_iter().map(spoken).collect();
        assert_eq!(messages, ["Ortres: Looking."]);
        assert_eq!(step.as_deref(), Some("ls -a"));
    }

    #[gpui_kit::test]
    fn messages_are_read_only_at_a_level_that_asks_for_them(cx: &mut TestAppContext) {
        let message = |id: &str| {
            Row::from(json!({
                "id": id, "type": "assistant_message", "runId": "one", "text": id,
            }))
        };
        let command = Row::from(json!({
            "id": "c", "type": "command_execution", "runId": "one", "input": "ls",
        }));
        let (first, second) = (message("First."), message("Second."));
        let route = crate::shell::route::Route::parse("/");
        let context = cx.new(|cx| ThreadContext::new(&route, cx));
        let announcer = cx.new(|cx| Announcer::new(context, cx));
        announcer.update(cx, |this, _| {
            let mut hear = |items: &[&Row], level| {
                let turn = turn(Some(WORKING), "one", "running");
                this.hear(turn, items.iter().copied(), level);
                (this.detail_text.to_string(), this.heard.len())
            };
            let held = [&first, &command];
            assert_eq!(hear(&held, Level::Status), (String::new(), 0));
            // Raising the level mid-turn does not replay what the turn already holds.
            assert_eq!(hear(&held, Level::Messages), (String::new(), 1));
            let more = [&first, &command, &second, &command];
            assert_eq!(
                hear(&more, Level::Messages),
                ("Ortres: Second.".to_owned(), 2)
            );
        });
    }

    #[test]
    fn the_window_title_leads_with_the_status_of_the_thread() {
        let snapshot = ShellSnapshot {
            projects: vec![Row::from(json!({ "id": "p", "title": "Shop" }))].into(),
            threads: vec![Row::from(json!({
                "id": "t", "projectId": "p", "title": "Fix it", "status": "running",
                "pendingRuntimeRequest": { "kind": "approval" },
            }))]
            .into(),
            ..ShellSnapshot::default()
        };
        let title = title_of(Some(&snapshot), Some("t"));
        assert_eq!(title, "Needs approval: Fix it - Shop");
        assert_eq!(title_of(Some(&snapshot), None), "Ortres");
    }
}
