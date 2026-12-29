//! Headless frames over rows shaped like the server's, plus the cases of `Sidebar.logic.test.ts`,
//! `Sidebar.teamSessions.test.ts` and `threadSettled.test.ts` for the rules used here.

use std::collections::HashSet;

use eframe::egui::{self, Event, Key, Modifiers, PointerButton, Pos2, RawInput, Rect, Shape, Vec2};
use ortres_client::store::{OlderSettled, Row, ShellSnapshot};
use serde_json::{Value, json};

use super::list::{Dot, Entry, Settings, View, build};
use super::model::Status;
use super::rows::PIN_WIDTH;
use super::*;
use crate::views::settings::{COLLAPSED_PROJECTS, CONFIRM_THREAD_ARCHIVE, ClientSettings};
use crate::window_shell::{Theme, tokens};

/// 2026-12-22T12:00:00Z
const NOW: i64 = 1_797_940_800_000;

fn merged(mut base: Value, changes: Value) -> Row {
    if let (Some(base), Value::Object(changes)) = (base.as_object_mut(), changes) {
        base.extend(changes);
    }
    Row::from(base)
}

fn project(id: &str, title: &str, changes: Value) -> Row {
    let base = json!({
        "id": id, "title": title, "workspaceRoot": format!("/work/{id}"),
        "createdAt": "2026-12-01T00:00:00.000Z", "updatedAt": "2026-12-01T00:00:00.000Z",
    });
    merged(base, changes)
}

fn thread(id: &str, project: &str, changes: Value) -> Row {
    let base = json!({
        "id": id, "projectId": project, "title": format!("Thread {id}"), "branch": null,
        "lineage": { "parentThreadId": null, "relationshipToParent": null },
        "archivedAt": null, "latestRunId": null, "status": "idle",
        "createdAt": "2026-12-20T00:00:00.000Z", "updatedAt": "2026-12-20T00:00:00.000Z",
        "latestUserMessageAt": "2026-12-22T11:00:00.000Z", "pendingRuntimeRequest": null,
        "pinnedAt": null, "pinOrderKey": null, "settledOverride": null, "settledAt": null,
        "snoozedUntil": null, "snoozedAt": null,
    });
    merged(base, changes)
}

fn snapshot(projects: Vec<Row>, threads: Vec<Row>) -> ShellSnapshot {
    ShellSnapshot {
        sequence: 1,
        projects: projects.into(),
        threads: threads.into(),
        ..ShellSnapshot::default()
    }
}

fn loaded() -> Settings {
    Settings {
        loaded: true,
        hidden_tags: None,
    }
}

/// The list as short text: `# project`, `z snoozed`, `- thread` (`  - thread` in a project).
fn outline(snapshot: &ShellSnapshot, settings: &Settings, view: &View<'_>) -> Vec<String> {
    build(snapshot, "env", settings, view, NOW, "No project")
        .entries
        .iter()
        .map(|entry| match entry {
            Entry::Project { title, .. } => format!("# {title}"),
            Entry::Snoozed { count, .. } => format!("z {count}"),
            Entry::Older { count, .. } => format!("+ {count}"),
            Entry::Thread { row, nested } => {
                format!("{}- {}", if *nested { "  " } else { "" }, row.id)
            }
        })
        .collect()
}

fn status(changes: Value) -> Status {
    model::row_status(&thread("t", "p", changes), None)
}

#[test]
fn orders_pins_projects_and_the_snoozed_shelf() {
    let snapshot = snapshot(
        vec![
            project("old", "Old", json!({})),
            project("new", "New", json!({})),
            project("empty", "Empty", json!({})),
            project(
                "kept",
                "Kept",
                json!({ "pinnedAt": "2026-12-02T00:00:00.000Z" }),
            ),
        ],
        vec![
            thread(
                "a",
                "old",
                json!({ "latestUserMessageAt": "2026-12-21T00:00:00.000Z" }),
            ),
            thread(
                "b",
                "new",
                json!({ "latestUserMessageAt": "2026-12-21T01:00:00.000Z" }),
            ),
            thread(
                "c",
                "new",
                json!({ "latestUserMessageAt": "2026-12-22T01:00:00.000Z" }),
            ),
            thread(
                "second",
                "old",
                json!({ "pinnedAt": "2026-12-21T00:00:00.000Z", "pinOrderKey": "n" }),
            ),
            thread(
                "first",
                "new",
                json!({ "pinnedAt": "2026-12-20T00:00:00.000Z", "pinOrderKey": "g" }),
            ),
            thread(
                "done",
                "old",
                json!({
                    "settledOverride": "settled", "settledAt": "2026-12-22T02:00:00.000Z",
                }),
            ),
            thread(
                "asleep",
                "old",
                json!({
                    "snoozedUntil": "2026-12-23T00:00:00.000Z", "snoozedAt": "2026-12-22T00:00:00.000Z",
                }),
            ),
        ],
    );
    let view = View::default();
    assert_eq!(
        outline(&snapshot, &loaded(), &view),
        [
            "- first", "- second", "# Kept", "# New", "  - c", "  - b", "# Old", "  - done",
            "  - a", "z 1",
        ]
    );
    let expanded = View {
        snoozed_expanded: true,
        ..View::default()
    };
    assert_eq!(
        outline(&snapshot, &loaded(), &expanded)
            .last()
            .map(String::as_str),
        Some("- asleep")
    );
    // Before the server says what it supports, nothing is snoozed or settled.
    let unloaded = outline(&snapshot, &Settings::default(), &view);
    assert!(unloaded.contains(&"  - asleep".to_owned()));
}

#[test]
fn leaves_out_the_threads_the_web_app_leaves_out() {
    let lineage = |key: &str, value: Value| {
        let mut lineage = json!({ "parentThreadId": "chat", "relationshipToParent": null });
        lineage[key] = value;
        json!({ "lineage": lineage })
    };
    let snapshot = snapshot(
        vec![project("p", "P", json!({}))],
        vec![
            thread("chat", "p", json!({})),
            thread("team", "p", json!({ "tags": ["agents-team-session"] })),
            thread("other", "p", json!({ "tags": ["x"] })),
            thread("private", "p", json!({ "tags": ["private"] })),
            thread(
                "sub",
                "p",
                lineage("relationshipToParent", json!("subagent")),
            ),
            thread("side", "p", lineage("sideChat", json!(true))),
            thread("step", "p", lineage("workflowStep", json!(true))),
            thread(
                "gone",
                "p",
                json!({ "archivedAt": "2026-12-21T00:00:00.000Z" }),
            ),
            thread(
                "task",
                "p",
                json!({
                    "delegatedFrom": { "environmentId": "env", "threadId": "chat" },
                }),
            ),
        ],
    );
    let config =
        json!({ "settings": { "hideTaggedThreads": true, "hiddenThreadTags": [" private "] } });
    let settings = Settings::read(Some(&config));
    assert_eq!(
        outline(&snapshot, &settings, &View::default()),
        ["# P", "  - chat", "  - other"]
    );
}

#[test]
fn a_closed_project_keeps_only_the_open_thread_and_shows_a_dot() {
    let snapshot = snapshot(
        vec![project("p", "P", json!({}))],
        vec![
            thread("open", "p", json!({})),
            thread(
                "asks",
                "p",
                json!({ "pendingRuntimeRequest": { "kind": "command" } }),
            ),
        ],
    );
    let collapsed = HashSet::from(["/work/p".to_owned()]);
    let view = View {
        collapsed: Some(&collapsed),
        open_thread: Some("open"),
        ..View::default()
    };
    let list = build(&snapshot, "env", &loaded(), &view, NOW, "No project");
    assert!(matches!(
        &list.entries[..],
        [Entry::Project { collapsed: true, hidden: 1, dot: Some(Dot::Attention), .. }, Entry::Thread { row, .. }]
            if row.id == "open"
    ));
}

#[test]
fn projects_of_one_repository_share_a_folder() {
    let identity = json!({ "repositoryIdentity": {
        "canonicalKey": "github.com/octo/app", "displayName": "octo/app", "name": "app",
    }});
    let snapshot = snapshot(
        vec![
            project("one", "app", identity.clone()),
            project("two", "app copy", identity),
            project("scratch", "scratch", json!({ "isScratch": true })),
        ],
        vec![
            thread("a", "one", json!({})),
            thread(
                "b",
                "two",
                json!({ "latestUserMessageAt": "2026-12-22T11:30:00.000Z" }),
            ),
            thread(
                "s",
                "scratch",
                json!({ "latestUserMessageAt": "2026-12-01T00:00:00.000Z" }),
            ),
        ],
    );
    assert_eq!(
        outline(&snapshot, &loaded(), &View::default()),
        ["# octo/app", "  - b", "  - a", "# No project", "  - s"]
    );
}

#[test]
fn search_lists_matching_threads_from_every_section() {
    let snapshot = snapshot(
        vec![project("p", "P", json!({}))],
        vec![
            thread("login", "p", json!({ "title": "Sửa lỗi đăng nhập" })),
            thread(
                "asleep",
                "p",
                json!({
                    "title": "Lỗi cũ", "snoozedUntil": "2026-12-23T00:00:00.000Z",
                }),
            ),
            thread("other", "p", json!({ "title": "Release" })),
        ],
    );
    let view = View {
        query: "loi",
        ..View::default()
    };
    assert_eq!(
        outline(&snapshot, &loaded(), &view),
        // Equal matches keep the web app's order: active rows before snoozed ones.
        ["- login", "- asleep"]
    );
}

#[test]
fn reads_statuses_like_the_web_row() {
    let run = |status: &str| json!({ "latestRunId": "r", "status": status });
    assert_eq!(status(json!({})), Status::Ready);
    assert_eq!(status(run("running")), Status::Working);
    assert_eq!(status(run("queued")), Status::Working);
    assert_eq!(status(run("preparing")), Status::Preparing);
    assert_eq!(
        status(json!({ "latestRunId": "r", "status": "running", "blockedOnThreadWait": true })),
        Status::Waiting
    );
    assert_eq!(
        status(json!({ "latestRunId": "r", "status": "completed",
            "pendingBackgroundTasks": [{ "kind": "subagent" }] })),
        Status::Waiting
    );
    assert_eq!(
        status(json!({ "pendingRuntimeRequest": { "kind": "command" } })),
        Status::Approval
    );
    assert_eq!(
        status(json!({ "pendingRuntimeRequest": { "kind": "user_input" } })),
        Status::Input
    );
    assert_eq!(
        status(json!({ "pendingRuntimeRequest": { "kind": "auth_refresh" } })),
        Status::Ready
    );
    assert_eq!(
        status(json!({ "pendingGuestMessageCount": 1 })),
        Status::Request
    );
    // A failure reads as failed until the thread has been visited since.
    let failed = |visited: Value| {
        status(json!({ "latestRunId": "r", "status": "failed",
            "latestRunCompletedAt": "2026-12-21T00:00:00.000Z", "lastVisitedAt": visited }))
    };
    assert_eq!(failed(Value::Null), Status::Failed);
    assert_eq!(failed(json!("2026-12-22T00:00:00.000Z")), Status::Ready);
    assert_eq!(
        status(json!({ "latestRunId": "r", "status": "failed", "lastErrorClass": "usage_limit" })),
        Status::Limited
    );
}

#[test]
fn a_subagent_approval_flags_its_parent() {
    let rows = [
        thread("parent", "p", json!({})),
        thread(
            "child",
            "p",
            json!({
                "lineage": { "parentThreadId": "parent", "relationshipToParent": "subagent" },
                "status": "running", "pendingRuntimeRequest": { "kind": "command" },
            }),
        ),
    ];
    let requests = model::subagent_requests(&rows);
    assert_eq!(
        requests.get("parent"),
        Some(&model::SubagentRequest::Approval)
    );
}

#[test]
fn unread_needs_a_completion_after_the_last_visit() {
    let done = |visited: Value| {
        model::has_unseen_completion(&thread(
            "t",
            "p",
            json!({
                "latestRunId": "r", "status": "completed",
                "latestRunCompletedAt": "2026-12-22T10:00:00.000Z", "lastVisitedAt": visited,
            }),
        ))
    };
    assert!(done(json!("2026-12-22T09:00:00.000Z")));
    assert!(!done(json!("2026-12-22T11:00:00.000Z")));
    assert!(!done(Value::Null));
}

#[test]
fn a_raised_hand_wakes_a_snoozed_thread() {
    let sleeping = |extra: Value| {
        let mut changes = json!({
            "snoozedUntil": "2026-12-23T00:00:00.000Z", "snoozedAt": "2026-12-22T00:00:00.000Z",
        });
        if let (Some(changes), Value::Object(extra)) = (changes.as_object_mut(), extra) {
            changes.extend(extra);
        }
        model::snoozed_until(&thread("t", "p", changes), None, NOW).is_some()
    };
    assert!(sleeping(json!({})));
    assert!(!sleeping(
        json!({ "pendingRuntimeRequest": { "kind": "command" } })
    ));
    let question =
        |at: &str| json!({ "pendingRuntimeRequest": { "kind": "user_input", "createdAt": at } });
    assert!(sleeping(question("2026-12-21T00:00:00.000Z")));
    assert!(!sleeping(question("2026-12-22T01:00:00.000Z")));
}

#[test]
fn payloads_match_the_web_commands() {
    let pin = Op::Pin {
        order_key: top_of_pinned_order_key(&[thread(
            "a",
            "p",
            json!({
                "pinnedAt": "2026-12-20T00:00:00.000Z", "pinOrderKey": "n",
            }),
        )]),
    };
    let payload = pin.payload("c", "t");
    assert_eq!(payload["type"], "thread.pin");
    assert!(payload["orderKey"].as_str().is_some_and(|key| key < "n"));
    assert_eq!(
        Op::Unpin.payload("c", "t"),
        json!({ "type": "thread.unpin", "commandId": "c", "threadId": "t" })
    );
    assert_eq!(Op::Archive.payload("c", "t")["type"], "thread.archive");
    let rename = Op::Rename {
        title: "New".to_owned(),
    };
    assert_eq!(
        rename.payload("c", "t"),
        json!({ "type": "thread.metadata.update", "commandId": "c", "threadId": "t", "title": "New" })
    );
}

struct Window {
    ctx: egui::Context,
    sidebar: Sidebar,
    source: Source,
    screen: Screen,
    i18n: I18n,
    preferences: ClientSettings,
    older: Vec<(String, Vec<String>)>,
    commands: Vec<Command>,
    actions: Vec<Action>,
}

impl Window {
    fn new(snapshot: ShellSnapshot) -> Self {
        let shell = ShellState {
            snapshot: Some(snapshot),
            ..ShellState::default()
        };
        let mut window = Self {
            ctx: egui::Context::default(),
            sidebar: Sidebar::default(),
            source: Source {
                shell: Arc::new(shell),
                config: Some(Arc::new(json!({}))),
                environment_id: "env".to_owned(),
                now_ms: NOW,
            },
            screen: Screen::Home,
            i18n: I18n::default(),
            preferences: ClientSettings::default(),
            older: Vec::new(),
            commands: Vec::new(),
            actions: Vec::new(),
        };
        window.frame(Vec::new());
        window.frame(Vec::new());
        window
    }

    fn frame(&mut self, events: Vec<Event>) -> egui::FullOutput {
        let input = RawInput {
            events,
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(260.0, 400.0))),
            ..Default::default()
        };
        let tokens = tokens(Theme::Light);
        let mut output = self.ctx.run_ui(input, |ui| {
            let cx = ViewContext {
                server: None,
                i18n: &self.i18n,
                tokens: &tokens,
                screen: &self.screen,
                preferences: &self.preferences,
            };
            self.commands.extend(self.sidebar.confirm_dialog(ui, &cx));
            let asked = self.sidebar.body(ui, &cx, &self.source);
            self.commands.extend(asked.command);
            self.older.extend(asked.older);
            self.actions.extend(asked.action);
        });
        // As the window does once the frame is drawn.
        for action in &self.actions {
            if let Action::SetPreference { key, value } = action {
                self.preferences.set(key, value.clone()).unwrap();
            }
        }
        output.textures_delta.clear();
        output
    }

    fn texts(&mut self) -> Vec<(String, Rect)> {
        self.frame(Vec::new())
            .shapes
            .iter()
            .filter_map(|clipped| match &clipped.shape {
                Shape::Text(shape) => {
                    Some((shape.galley.text().to_owned(), shape.visual_bounding_rect()))
                }
                _ => None,
            })
            .collect()
    }

    fn position(&mut self, text: &str) -> Pos2 {
        let found = self.texts().into_iter().find(|(shown, _)| shown == text);
        found.expect(text).1.center()
    }

    fn click_at(&mut self, pos: Pos2, button: PointerButton) {
        self.frame(vec![Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            let event = Event::PointerButton {
                pos,
                button,
                pressed,
                modifiers: Modifiers::NONE,
            };
            self.frame(vec![event]);
        }
    }

    fn click(&mut self, text: &str) {
        let pos = self.position(text);
        self.click_at(pos, PointerButton::Primary);
    }

    fn menu(&mut self, row: &str, item: &str) {
        let pos = self.position(row);
        self.click_at(pos, PointerButton::Secondary);
        self.click(item);
    }

    fn key(&mut self, key: Key) {
        for pressed in [true, false] {
            self.frame(vec![Event::Key {
                key,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers: Modifiers::NONE,
            }]);
        }
    }
}

fn two_threads() -> ShellSnapshot {
    snapshot(
        vec![project("p", "Project", json!({}))],
        vec![
            thread("a", "p", json!({})),
            thread(
                "b",
                "p",
                json!({
                    "pinnedAt": "2026-12-20T00:00:00.000Z", "pinOrderKey": "n",
                }),
            ),
        ],
    )
}

#[test]
fn clicks_open_threads_and_collapse_projects() {
    let mut window = Window::new(two_threads());
    window.click("Thread a");
    assert_eq!(
        window.actions,
        [Action::Open(Screen::Thread {
            environment_id: "env".to_owned(),
            thread_id: "a".to_owned(),
        })]
    );
    assert_eq!(window.sidebar.thread_ids().collect::<Vec<_>>(), ["b", "a"]);
    window.click("Project");
    let saved: Vec<&str> = window.preferences.strings(COLLAPSED_PROJECTS).collect();
    assert_eq!(saved, ["/work/p"]);
    assert!(!window.texts().iter().any(|(text, _)| text == "Thread a"));
    assert_eq!(window.sidebar.thread_ids().collect::<Vec<_>>(), ["b"]);
    window.click("Project");
    window.position("Thread a");
}

#[test]
fn an_empty_list_leads_to_the_first_project() {
    let mut window = Window::new(snapshot(Vec::new(), Vec::new()));
    window.position("No projects yet");
    window.click("Add project");
    assert_eq!(window.actions, [Action::Open(Screen::NewThread)]);
    let mut window = Window::new(two_threads());
    assert!(!window.texts().iter().any(|(text, _)| text == "Add project"));
}

#[test]
fn the_row_menu_pins_unpins_and_archives() {
    let mut window = Window::new(two_threads());
    window.menu("Thread a", "Pin thread");
    window.menu("Thread b", "Unpin thread");
    window.menu("Thread a", "Archive thread");
    assert_eq!(
        sent(&window),
        [
            ("thread.pin".to_owned(), "a"),
            ("thread.unpin".to_owned(), "b"),
            ("thread.archive".to_owned(), "a")
        ]
    );
}

fn sent(window: &Window) -> Vec<(String, &str)> {
    window
        .commands
        .iter()
        .map(|command| {
            let payload = command.op.payload("c", &command.thread_id);
            let kind = payload["type"].as_str().unwrap().to_owned();
            (kind, command.thread_id.as_str())
        })
        .collect()
}

#[test]
fn the_row_menu_settles_wakes_and_marks_unread() {
    let mut window = Window::new(snapshot(
        vec![project("p", "Project", json!({}))],
        vec![
            thread(
                "a",
                "p",
                json!({ "latestRunId": "r", "status": "completed",
                    "latestRunCompletedAt": "2026-12-22T10:00:00.000Z" }),
            ),
            thread(
                "s",
                "p",
                json!({ "settledOverride": "settled", "settledAt": "2026-12-22T02:00:00.000Z" }),
            ),
            thread(
                "z",
                "p",
                json!({ "snoozedUntil": "2026-12-23T00:00:00.000Z" }),
            ),
        ],
    ));
    window.menu("Thread a", "Settle thread");
    window.menu("Thread a", "Mark unread");
    window.menu("Thread s", "Un-settle thread");
    window.click("Snoozed");
    window.menu("Thread z", "Wake thread");
    assert_eq!(
        sent(&window),
        [
            ("thread.settle".to_owned(), "a"),
            ("thread.mark-unread".to_owned(), "a"),
            ("thread.unsettle".to_owned(), "s"),
            ("thread.unsnooze".to_owned(), "z"),
        ]
    );
}

#[test]
fn snoozing_sends_the_picked_presets_wake_time() {
    let mut window = Window::new(two_threads());
    window.menu("Thread a", "Snooze");
    window.frame(Vec::new());
    window.click("In 1 hour");
    assert_eq!(
        window.commands,
        [Command {
            op: Op::Snooze {
                until: "2026-12-22T13:00:00.000Z".to_owned()
            },
            thread_id: "a".to_owned()
        }]
    );
}

#[test]
fn delete_and_archive_ask_first_when_the_preferences_say_so() {
    let mut window = Window::new(two_threads());
    window.menu("Thread a", "Delete");
    window.frame(Vec::new());
    assert!(window.commands.is_empty());
    window.click("Cancel");
    assert!(window.commands.is_empty());
    assert!(window.sidebar.confirm.is_none());
    window.menu("Thread a", "Delete");
    window.frame(Vec::new());
    window.position("Delete thread \"Thread a\"?");
    window.click("Confirm");
    assert_eq!(sent(&window), [("thread.delete".to_owned(), "a")]);
    window.commands.clear();
    window
        .preferences
        .set(CONFIRM_THREAD_ARCHIVE.key, true.into())
        .unwrap();
    window.menu("Thread a", "Archive thread");
    window.frame(Vec::new());
    window.key(Key::Escape);
    window.frame(Vec::new());
    assert!(window.commands.is_empty() && window.sidebar.confirm.is_none());
    window.menu("Thread a", "Archive thread");
    window.frame(Vec::new());
    window.click("Confirm");
    assert_eq!(sent(&window), [("thread.archive".to_owned(), "a")]);
}

fn with_older(mut snapshot: ShellSnapshot, counts: &[(&str, u64)]) -> ShellSnapshot {
    snapshot.older_settled = Some(Arc::new(OlderSettled {
        before: "2026-12-10T00:00:00.000Z".to_owned(),
        as_of_sequence: 1,
        counts: counts
            .iter()
            .map(|&(project, count)| (project.to_owned(), count))
            .collect(),
        ..OlderSettled::default()
    }));
    snapshot
}

#[test]
fn folders_count_and_ask_for_the_older_threads_the_shell_left_out() {
    let settled = json!({ "settledOverride": "settled", "settledAt": "2026-12-01T00:00:00.000Z",
        "createdAt": "2026-11-01T00:00:00.000Z" });
    let snapshot = with_older(
        snapshot(
            vec![
                project("p", "Project", json!({})),
                project("q", "Only old", json!({})),
            ],
            vec![thread("a", "p", json!({})), thread("held", "p", settled)],
        ),
        &[("p", 3), ("q", 1)],
    );
    let count = |snapshot: &ShellSnapshot| -> Vec<u64> {
        build(
            snapshot,
            "env",
            &loaded(),
            &View::default(),
            NOW,
            "No project",
        )
        .entries
        .iter()
        .filter_map(|entry| match entry {
            Entry::Older { count, .. } => Some(*count),
            _ => None,
        })
        .collect()
    };
    // The held older row comes off the server's count; a folder of only older threads stays.
    assert_eq!(count(&snapshot), [2, 1]);
    let key = |snapshot: &ShellSnapshot| {
        build(
            snapshot,
            "env",
            &loaded(),
            &View::default(),
            NOW,
            "No project",
        )
        .older_key
    };
    let mut removed = snapshot.clone();
    removed.removals += 1;
    assert_ne!(key(&snapshot), key(&removed));

    let mut window = Window::new(snapshot);
    window.click("2 older threads");
    assert_eq!(window.older, [("p".to_owned(), vec!["p".to_owned()])]);
    window.position("1 older thread");
}

#[test]
fn an_older_page_starts_at_the_cut_and_then_follows_the_cursor() {
    let older = with_older(snapshot(vec![], vec![]), &[])
        .older_settled
        .unwrap();
    let ids = ["p".to_owned()];
    assert_eq!(
        older::page_request(&older, "p", &ids),
        json!({ "before": { "settledAt": older.before }, "projectIds": ["p"], "limit": 25 })
    );
    let mut read = OlderSettled::clone(&older);
    let cursor = json!({ "settledAt": "2026-12-01T00:00:00.000Z", "threadId": "t" });
    read.cursors.insert("p".to_owned(), Some(cursor.clone()));
    assert_eq!(older::page_request(&read, "p", &ids)["before"], cursor);
}

#[test]
fn search_forgives_typos_and_joined_words() {
    let snapshot = snapshot(
        vec![project("p", "P", json!({}))],
        vec![
            thread("login", "p", json!({ "title": "Fix the login screen" })),
            thread("other", "p", json!({ "title": "Release" })),
        ],
    );
    for query in ["logni", "loginscreen"] {
        let view = View {
            query,
            ..View::default()
        };
        assert_eq!(outline(&snapshot, &loaded(), &view), ["- login"], "{query}");
    }
}

#[test]
fn snooze_presets_follow_the_web_menu() {
    let i18n = I18n::default();
    let utc = jiff::tz::TimeZone::UTC;
    let menu = |config: Option<&Value>| -> Vec<(String, String)> {
        snooze::presets(&i18n, config, NOW, &utc, false)
            .into_iter()
            .map(|preset| (preset.label, preset.when))
            .collect()
    };
    let pair = |label: &str, when: &str| (label.to_owned(), when.to_owned());
    // NOW is Tuesday 2026-12-22 12:00.
    assert_eq!(
        menu(None),
        [
            pair("In 1 hour", "13:00"),
            pair("In 3 hours", "15:00"),
            pair("This evening", "18:00"),
            pair("Tomorrow", "09:00"),
            pair("Next week", "Mon 09:00"),
        ]
    );
    let saved = json!({ "settings": { "snoozePresets": [
        { "kind": "after", "minutes": 90 },
        { "kind": "at", "day": "today", "time": "09:00" },
    ] } });
    assert_eq!(menu(Some(&saved)), [pair("In 90 minutes", "13:30")]);
}

#[test]
fn only_a_thread_nothing_would_wake_can_be_snoozed() {
    let can = |changes: Value| model::can_snooze(&thread("t", "p", changes), None, NOW);
    assert!(can(json!({})));
    assert!(can(
        json!({ "pendingRuntimeRequest": { "kind": "user_input" } })
    ));
    assert!(!can(
        json!({ "pendingRuntimeRequest": { "kind": "command" } })
    ));
    assert!(!can(json!({ "pendingGuestMessageCount": 1 })));
    assert!(!can(json!({ "latestRunId": "r", "status": "queued" })));
    // Sent a moment ago and no run has taken it yet.
    assert!(!can(
        json!({ "latestUserMessageAt": "2026-12-22T11:59:00.000Z" })
    ));
}

#[test]
fn the_pin_button_unpins() {
    let mut window = Window::new(two_threads());
    let row = window.position("Thread b");
    let time = window
        .texts()
        .into_iter()
        .find(|(text, rect)| text == "1h" && (rect.center().y - row.y).abs() < 4.0);
    let time = time.expect("time").1;
    window.click_at(
        Pos2::new(time.left() - 6.0 - PIN_WIDTH / 2.0, row.y),
        PointerButton::Primary,
    );
    assert_eq!(
        window.commands,
        [Command {
            op: Op::Unpin,
            thread_id: "b".to_owned()
        }]
    );
    assert!(window.actions.is_empty());
}

#[test]
fn renaming_sends_the_typed_title_and_escape_drops_it() {
    let mut window = Window::new(two_threads());
    window.menu("Thread a", "Rename thread");
    window.frame(Vec::new());
    window.frame(vec![Event::Text("  Tên mới  ".to_owned())]);
    window.key(Key::Enter);
    assert_eq!(
        window.commands,
        [Command {
            op: Op::Rename {
                title: "Tên mới".to_owned()
            },
            thread_id: "a".to_owned()
        }]
    );
    window.commands.clear();
    window.menu("Thread a", "Rename thread");
    window.frame(Vec::new());
    window.frame(vec![Event::Text("x".to_owned())]);
    window.key(Key::Escape);
    assert!(window.commands.is_empty());
    assert!(window.sidebar.rename.is_none());
}

#[test]
fn clicking_elsewhere_sends_the_rename() {
    let mut window = Window::new(two_threads());
    window.menu("Thread a", "Rename thread");
    window.frame(Vec::new());
    window.frame(vec![Event::Text("Other".to_owned())]);
    window.click("Project");
    assert_eq!(
        window.commands,
        [Command {
            op: Op::Rename {
                title: "Other".to_owned()
            },
            thread_id: "a".to_owned()
        }]
    );
}

#[test]
fn a_failed_rename_keeps_the_typed_title() {
    let mut window = Window::new(two_threads());
    let command = Command {
        op: Op::Rename {
            title: "Typed".to_owned(),
        },
        thread_id: "a".to_owned(),
    };
    window.sidebar.fail(&I18n::default(), command, "nope");
    assert_eq!(
        window.sidebar.error.as_deref(),
        Some("Failed to rename thread: nope")
    );
    window.position("Typed");
}

#[test]
fn typing_in_the_search_box_filters_and_enter_opens() {
    let mut window = Window::new(two_threads());
    window.click("Search");
    window.frame(vec![Event::Text("thread b".to_owned())]);
    let shown: Vec<String> = window.texts().into_iter().map(|(text, _)| text).collect();
    assert!(shown.contains(&"Thread b".to_owned()));
    assert!(!shown.contains(&"Thread a".to_owned()));
    window.key(Key::Enter);
    assert!(matches!(
        window.actions.last(),
        Some(Action::Open(Screen::Thread { thread_id, .. })) if thread_id == "b"
    ));
}

#[test]
fn draws_only_the_rows_on_screen_and_cuts_long_titles() {
    let title = "Một tiêu đề tiếng Việt rất dài không bao giờ được xuống dòng hay tràn ra ngoài";
    let threads = (0..500)
        .map(|index| thread(&format!("t{index:03}"), "p", json!({ "title": title })))
        .collect();
    let mut window = Window::new(snapshot(vec![project("p", "Project", json!({}))], threads));
    let rows: Vec<Rect> = window
        .frame(Vec::new())
        .shapes
        .iter()
        .filter_map(|clipped| match &clipped.shape {
            Shape::Text(shape) if shape.galley.text() == title => {
                assert_eq!(shape.galley.rows.len(), 1);
                assert!(shape.galley.elided);
                Some(shape.visual_bounding_rect())
            }
            _ => None,
        })
        .collect();
    assert!(!rows.is_empty() && rows.len() < 20, "{}", rows.len());
    assert!(rows.iter().all(|row| row.right() <= 260.0));
}

#[test]
fn rebuilds_only_when_something_shown_changes() {
    let mut window = Window::new(two_threads());
    let built = |window: &Window| {
        window
            .sidebar
            .built
            .as_ref()
            .map(|built| built.list.entries.as_ptr())
    };
    let first = built(&window);
    window.source.now_ms = NOW + 30_000;
    window.frame(Vec::new());
    assert_eq!(built(&window), first);
    window.source.now_ms = NOW + MINUTE_MS;
    window.frame(Vec::new());
    assert_eq!(
        window.sidebar.built.as_ref().map(|b| b.minute),
        Some((NOW + MINUTE_MS) / MINUTE_MS)
    );
}
