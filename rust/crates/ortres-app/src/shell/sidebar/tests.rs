//! The cases of `Sidebar.logic.test.ts`, `Sidebar.teamSessions.test.ts`, `threadSettled.test.ts`
//! and `threadActionMenu.logic.test.ts` for the rules used here, and the view on recorded rows.

use std::collections::HashSet;
use std::sync::Mutex;

use core::prelude::v1::test;
use gpui_kit::test::TestWindowExt as _;
use ortres_client::connection::{RpcError, RpcStream};
use ortres_client::store::{OlderSettled, Row, ShellSnapshot};
use serde_json::{Value, json};

use super::actions::{
    encode, has_local_changes, may_remove_worktree, orphaned_worktree, worktree_name,
};
use super::commands::{Op, can_reorder, plan_reorder, top_of_pinned_order_key};
use super::list::{self, Dot, Entry, Settings, View, build, instance_name};
use super::menu::{Pick, ThreadMenu, thread_entries};
use super::model::{Section, Status};
use super::*;
use crate::data::{Data, EnvironmentTransport};
use crate::live::commands::from_local;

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
        ..Settings::default()
    }
}

/// The list as short text: `# project`, `z snoozed`, `- thread` (`  - thread` in a project).
fn outline(snapshot: &ShellSnapshot, settings: &Settings, view: &View<'_>) -> Vec<String> {
    build(snapshot, "env", settings, view, NOW, "No project")
        .entries
        .iter()
        .map(|entry| match entry {
            Entry::Project { title, .. } => format!("# {title}"),
            Entry::Group { name, count, .. } => format!("g {name} {count}"),
            Entry::Snoozed { count, .. } => format!("z {count}"),
            Entry::Older { count, .. } => format!("+ {count}"),
            Entry::Shelf { shelf, count, .. } => format!("{shelf:?} {count}"),
            Entry::Recent { count } => format!("recent {count}"),
            Entry::More { count, .. } => format!("more {count}"),
            Entry::Thread { row, nested, .. } => {
                format!("{}- {}", if *nested { "  " } else { "" }, row.id)
            }
        })
        .collect()
}

fn status(changes: Value) -> Status {
    model::row_status(&thread("t", "p", changes), None)
}

#[test]
fn orders_grouped_threads_together_at_the_first_member() {
    let snapshot = snapshot(
        vec![project("p", "App", json!({}))],
        vec![
            thread(
                "a",
                "p",
                json!({ "latestUserMessageAt": "2026-12-22T11:04:00.000Z" }),
            ),
            thread(
                "b",
                "p",
                json!({
                    "latestUserMessageAt": "2026-12-22T11:03:00.000Z",
                    "group": { "id": "release", "name": "Release" },
                }),
            ),
            thread(
                "c",
                "p",
                json!({ "latestUserMessageAt": "2026-12-22T11:02:00.000Z" }),
            ),
            thread(
                "d",
                "p",
                json!({
                    "latestUserMessageAt": "2026-12-22T11:01:00.000Z",
                    "group": { "id": "release", "name": "Release" },
                }),
            ),
        ],
    );
    let view = View::default();
    assert_eq!(
        outline(&snapshot, &loaded(), &view),
        ["# App", "  - a", "g Release 2", "  - b", "  - d", "  - c"]
    );
    let collapsed: HashSet<String> = ["group:release".to_owned()].into_iter().collect();
    let view = View {
        collapsed: Some(&collapsed),
        ..View::default()
    };
    assert_eq!(
        outline(&snapshot, &loaded(), &view),
        ["# App", "  - a", "g Release 2", "  - c"]
    );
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
fn projects_follow_the_chosen_order() {
    let at = |day: u8| format!("2026-12-{day:02}T00:00:00.000Z");
    let talked = |id: &str, project: &str, made: u8, said: u8| {
        let changes = json!({ "createdAt": at(made), "latestUserMessageAt": at(said) });
        thread(id, project, changes)
    };
    let snapshot = snapshot(
        vec![
            project("a", "A", json!({})),
            project("b", "B", json!({})),
            project("c", "C", json!({})),
        ],
        vec![
            talked("one", "a", 10, 11),
            talked("two", "b", 9, 20),
            talked("three", "c", 12, 13),
        ],
    );
    let order = |value: &str| {
        let preferences = json!({ "sidebarProjectSortOrder": value });
        let settings = Settings {
            loaded: true,
            ..Settings::read(None, &preferences)
        };
        let lines = outline(&snapshot, &settings, &View::default());
        lines
            .into_iter()
            .filter(|line| line.starts_with('#'))
            .collect::<Vec<_>>()
    };
    assert_eq!(order("updated_at"), ["# B", "# C", "# A"]);
    assert_eq!(order("created_at"), ["# C", "# A", "# B"]);
    assert_eq!(order("manual"), ["# A", "# B", "# C"]);
}

#[test]
fn a_folder_on_two_machines_opens_on_the_default_one() {
    let shared = || json!({ "repositoryIdentity": { "canonicalKey": "host/repo" } });
    let snapshot = snapshot(
        vec![
            project("here", "Repo", shared()),
            project("there", "Repo", shared()),
        ],
        vec![thread("t", "here", json!({}))],
    );
    let first = |preferred: &[&str]| {
        let settings = Settings {
            preferred_projects: preferred.iter().map(|id| (*id).to_owned()).collect(),
            ..loaded()
        };
        let list = build(
            &snapshot,
            "env",
            &settings,
            &View::default(),
            NOW,
            "No project",
        );
        list.entries.iter().find_map(|entry| match entry {
            Entry::Project { project_ids, .. } => project_ids.first().cloned(),
            _ => None,
        })
    };
    assert_eq!(first(&[]).as_deref(), Some("here"));
    assert_eq!(first(&["there"]).as_deref(), Some("there"));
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
    let settings = Settings::read(Some(&config), &Value::Null);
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
    let indefinite = thread(
        "t",
        "p",
        json!({ "snoozedIndefinitely": true, "snoozedAt": "2026-12-22T00:00:00.000Z" }),
    );
    assert!(model::snoozed_until(&indefinite, None, NOW).is_some());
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
    let payload = pin.payload("t");
    assert_eq!(payload["type"], "thread.pin");
    assert!(payload["orderKey"].as_str().is_some_and(|key| key < "n"));
    assert_eq!(
        Op::Unpin.payload("t"),
        json!({ "type": "thread.unpin", "threadId": "t" })
    );
    assert_eq!(
        Op::ReorderPin {
            order_key: "m".to_owned(),
        }
        .payload("t"),
        json!({ "type": "thread.pin.reorder", "threadId": "t", "orderKey": "m" })
    );
    assert_eq!(
        Op::ReorderActive {
            order_key: "m".to_owned(),
        }
        .payload("t"),
        json!({ "type": "thread.active.reorder", "threadId": "t", "orderKey": "m" })
    );
    assert_eq!(Op::Archive.payload("t")["type"], "thread.archive");
    let rename = Op::Rename {
        title: "New".to_owned(),
    };
    assert_eq!(
        rename.payload("t"),
        json!({ "type": "thread.metadata.update", "threadId": "t", "title": "New" })
    );
}

#[test]
fn a_drop_between_two_rows_gets_a_key_between_them() {
    let ordered: Vec<String> = ["a", "b", "c"].map(str::to_owned).to_vec();
    let keys = [
        ("a".to_owned(), Some("f".to_owned())),
        ("b".to_owned(), Some("t".to_owned())),
        ("c".to_owned(), Some("z".to_owned())),
    ];
    let assignments = plan_reorder(&ordered, &keys, "c", "b");
    assert_eq!(assignments.len(), 1);
    assert_eq!(assignments[0].id, "c");
    assert!(assignments[0].order_key.as_str() > "f");
    assert!(assignments[0].order_key.as_str() < "t");

    // Search shows matches in rank order; folders' Active rows and the Working shelf are time-ordered.
    assert!(!can_reorder(Section::Pinned, true, true, false));
    assert!(!can_reorder(Section::Active, true, true, false));
    assert!(can_reorder(Section::Pinned, false, true, false));
    assert!(can_reorder(Section::Pinned, false, false, false));
    assert!(can_reorder(Section::Active, false, true, false));
    assert!(!can_reorder(Section::Active, false, false, false));
    assert!(!can_reorder(Section::Active, false, true, true));
    assert!(!can_reorder(Section::Settled, false, true, false));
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
    let now = from_local("2026-12-22T12:00:00.000").unwrap();
    let menu = |config: Option<&Value>| -> Vec<(String, String)> {
        snooze::presets(config, now, false)
            .into_iter()
            .map(|preset| (preset.label, preset.when))
            .collect()
    };
    let pair = |label: &str, when: &str| (label.to_owned(), when.to_owned());
    // It is Tuesday 2026-12-22 12:00.
    assert_eq!(
        menu(None),
        [
            pair("In 1 hour", "13:00"),
            pair("In 3 hours", "15:00"),
            pair("This evening", "18:00"),
            pair("Tomorrow", "09:00"),
            pair("Next week", "Mon 09:00"),
            pair("Until I wake it", ""),
        ]
    );
    let saved = json!({ "settings": { "snoozePresets": [
        { "kind": "after", "minutes": 90 },
        { "kind": "at", "day": "today", "time": "09:00" },
    ] } });
    assert_eq!(
        menu(Some(&saved)),
        [pair("In 90 minutes", "13:30"), pair("Until I wake it", "")]
    );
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
fn the_thread_menu_keeps_the_web_order() {
    let state = ThreadMenu {
        can_operate: true,
        can_rename: true,
        config_loaded: true,
        can_snooze: true,
        branch: Some("main".to_owned()),
        project: Some(("App".to_owned(), false)),
        auto_settle: Some(true),
        has_completed_run: true,
        ..ThreadMenu::default()
    };
    let labels: Vec<String> = thread_entries(&state)
        .into_iter()
        .map(|entry| entry.label)
        .collect();
    assert_eq!(
        labels,
        [
            "New thread on main",
            "Pin thread",
            "Settle thread",
            "Snooze",
            "Rename thread",
            "Open in new window",
            "Regenerate title",
            "Mark unread",
            "Filter by App",
            "Auto-settle behavior",
            "Group",
            "Copy",
            "Project settings",
            "Archive thread",
            "Delete",
        ]
    );
    let denied = thread_entries(&ThreadMenu {
        can_operate: false,
        ..state
    });
    let allowed: Vec<Pick> = denied
        .into_iter()
        .filter(|entry| !entry.disabled)
        .filter_map(|entry| entry.pick)
        .collect();
    assert_eq!(
        allowed,
        [
            Pick::NewThreadOnBranch,
            Pick::MarkUnread,
            Pick::FilterByProject,
            Pick::ProjectSettings,
        ]
    );
}

#[test]
fn a_worktree_goes_only_with_its_last_thread() {
    let on = |id: &str, path: &str| thread(id, "p", json!({ "worktreePath": path }));
    let mut threads = vec![on("a", "/wt/one"), on("b", "/wt/one/"), on("c", "/wt/two")];
    let none = HashSet::new();
    assert_eq!(orphaned_worktree(&threads, "a", &none), None);
    assert_eq!(orphaned_worktree(&threads, "c", &none), Some("/wt/two"));
    let both = HashSet::from(["a".to_owned(), "b".to_owned()]);
    assert_eq!(orphaned_worktree(&threads, "a", &both), Some("/wt/one"));
    // Its side chat is deleted with it.
    threads.push(thread(
        "side",
        "p",
        json!({ "worktreePath": "/wt/two",
            "lineage": { "parentThreadId": "c", "sideChat": true } }),
    ));
    assert_eq!(orphaned_worktree(&threads, "c", &none), Some("/wt/two"));
    assert_eq!(worktree_name("C:\\wt\\feature\\"), "feature");
    assert!(has_local_changes(
        "fatal: '/wt/two' contains modified or untracked files, use --force to delete it"
    ));
    assert_eq!(encode("feat/a b"), "feat%2Fa%20b");
}

#[test]
fn a_worktree_made_by_hand_is_not_offered_for_removal() {
    let going = HashSet::from(["a".to_owned()]);
    // The server says whether Ortres manages the worktree and who else uses it.
    assert!(!may_remove_worktree(
        &json!({ "threadIds": ["a"], "managed": false }),
        "a",
        &going
    ));
    assert!(!may_remove_worktree(
        &json!({ "threadIds": ["a"] }),
        "a",
        &going
    ));
    assert!(may_remove_worktree(
        &json!({ "threadIds": ["a"], "managed": true }),
        "a",
        &going
    ));
    assert!(!may_remove_worktree(
        &json!({ "threadIds": ["a", "b"], "managed": true }),
        "a",
        &going
    ));
}

struct Recorded {
    shell: Arc<ShellState>,
    calls: Mutex<Vec<(String, Value)>>,
}

type Reply<T> = std::pin::Pin<Box<dyn std::future::Future<Output = Result<T, RpcError>> + Send>>;

impl EnvironmentTransport for Recorded {
    fn status(&self) -> ConnectionStatus {
        ConnectionStatus::Connected
    }
    fn shell(&self) -> Option<Arc<ShellState>> {
        Some(Arc::clone(&self.shell))
    }
    fn call(&self, method: String, payload: Value) -> Reply<Value> {
        self.calls.lock().unwrap().push((method, payload));
        Box::pin(async { Ok(json!({ "sequence": 2 })) })
    }
    fn subscribe(&self, _: String, _: Value) -> Reply<RpcStream> {
        Box::pin(async { Err(RpcError::Disconnected) })
    }
}

/// Shows the sidebar with one thread of a server that records what it is asked.
fn open(cx: &mut TestAppContext) -> (Arc<Recorded>, Entity<SidebarView>, &mut VisualTestContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply_to_gpui_kit(&Theme::light(), cx);
    });
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let server = Arc::new(Recorded {
        shell: Arc::new(ShellState {
            snapshot: Some(snapshot(
                vec![project("p", "P", json!({}))],
                vec![thread("a", "p", json!({}))],
            )),
            status: ShellStatus::Live,
            error: None,
        }),
        calls: Mutex::new(Vec::new()),
    });
    let data = Data::new(runtime.handle(), || {});
    data.add_transport(LOCAL_ENVIRONMENT, server.clone(), None);
    cx.update(|cx| cx.set_global(Live::with_data(Arc::new(data))));
    let (view, cx) = cx.add_window_view(|window, cx| SidebarView::live(Theme::light(), window, cx));
    (server, view, cx)
}

#[gpui_kit::test]
fn the_mouse_can_pass_over_every_row(cx: &mut TestAppContext) {
    let (_, _, cx) = open(cx);
    cx.simulate_resize(size(px(260.), px(600.)));
    for y in 0_u8..60 {
        cx.simulate_mouse_move(
            point(px(120.), px(f32::from(y) * 10.)),
            None,
            Modifiers::default(),
        );
        cx.update(|window, cx| window.render_frame(cx));
    }
}

#[gpui_kit::test]
fn picking_from_the_menu_reaches_the_server_and_can_be_taken_back(cx: &mut TestAppContext) {
    let (server, view, cx) = open(cx);
    view.update_in(cx, |view, window, cx| {
        assert_eq!(view.list.entries.len(), 2);
        view.pick("a", Pick::Settle, window, cx);
    });
    cx.run_until_parked();
    view.update_in(cx, |view, window, cx| {
        assert_eq!(view.undo.as_ref().unwrap().word, "Settled");
        view.take_back(window.window_handle(), cx);
    });
    cx.run_until_parked();
    let calls = server.calls.lock().unwrap();
    let types: Vec<&str> = calls
        .iter()
        .map(|(_, payload)| payload["type"].as_str().unwrap())
        .collect();
    assert_eq!(types, ["thread.settle", "thread.unsettle"]);
    assert!(calls.iter().all(|(_, it)| it["commandId"].is_string()));
}

#[gpui_kit::test]
fn discarding_a_draft_from_the_sidebar_can_be_undone(cx: &mut TestAppContext) {
    let (_, view, cx) = open(cx);
    let composer = cx.update(|window, cx| {
        let composer = crate::screens::thread::composer::recorded::composer(None, window, cx);
        crate::screens::thread::composer::state::hold(&composer, window, cx);
        crate::screens::thread::composer::recorded::write(&composer, "half a thought", window, cx);
        composer
    });
    view.update_in(cx, |view, window, cx| {
        view.discard_draft("", "", window, cx);
        assert_eq!(view.undo.as_ref().unwrap().word, super::strings::DISCARDED);
        view.take_back(window.window_handle(), cx);
    });
    cx.run_until_parked();
    composer.read_with(cx, |composer, cx| {
        let draft = composer
            .drafts
            .get(&crate::screens::thread::composer::state::BoxId::Thread)
            .unwrap();
        assert_eq!(draft.text(cx), "half a thought");
    });
}

#[test]
fn a_provider_without_a_name_of_its_own_is_named_as_the_web_names_it() {
    let of = |id: &str, driver: &str, own: Option<&str>| {
        instance_name(&json!({ "instanceId": id, "driver": driver, "displayName": own }))
    };
    assert_eq!(
        of("claudeAgent", "claudeAgent", None).as_deref(),
        Some("Claude")
    );
    assert_eq!(
        of("codex_work", "codex", Some("Codex")).as_deref(),
        Some("Codex Work")
    );
    assert_eq!(
        of("kilo", "acpRegistry", Some("Kilo Code")).as_deref(),
        Some("Kilo Code")
    );
    assert_eq!(
        of("newHarness", "newHarness", None).as_deref(),
        Some("New Harness")
    );
}

/// The list without project folders, as short text.
fn flat(threads: Vec<Row>, flat: list::Flat<'_>) -> Vec<String> {
    let settings = Settings {
        flat: true,
        ..loaded()
    };
    let view = View {
        flat,
        ..View::default()
    };
    let projects = vec![project("p", "P", json!({}))];
    outline(&snapshot(projects, threads), &settings, &view)
}

fn made(id: &str, day: u8, changes: Value) -> Row {
    let mut fields = json!({
        "createdAt": format!("2026-12-{day:02}T00:00:00.000Z"),
        "latestUserMessageAt": format!("2026-12-{day:02}T00:00:00.000Z"),
    });
    if let (Some(fields), Some(changes)) = (fields.as_object_mut(), changes.as_object()) {
        fields.extend(changes.clone());
    }
    thread(id, "p", fields)
}

#[test]
fn without_folders_the_last_threads_are_recent_and_the_shelves_fold() {
    let running = json!({ "latestRunId": "r", "status": "running" });
    let done = |day: u8| {
        json!({
            "settledOverride": "settled",
            "settledAt": format!("2026-12-{day:02}T00:00:00.000Z"),
        })
    };
    let mut threads = vec![
        made("pin", 1, json!({ "pinnedAt": "2026-12-01T00:00:00.000Z" })),
        made("busy", 2, running),
        made("idle", 3, json!({})),
    ];
    for day in 4..11 {
        threads.push(made(&format!("s{day}"), day, done(day)));
    }
    let shelves = list::Flat {
        working_shelf: true,
        ..list::Flat::default()
    };
    assert_eq!(
        flat(threads.clone(), shelves),
        [
            "recent 5",
            "- s10",
            "- s9",
            "- s8",
            "- s7",
            "- s6",
            "- pin",
            "- idle",
            "Working 1",
            "Settled 2",
        ]
    );
    let open = list::Flat {
        working_shelf: true,
        working_expanded: true,
        settled_expanded: true,
        settled_count: 30,
        ..list::Flat::default()
    };
    let shown = flat(threads, open);
    assert_eq!(
        &shown[shown.len() - 5..],
        ["Working 1", "- busy", "Settled 2", "- s5", "- s4"]
    );
}

#[test]
fn a_thread_that_stops_stays_working_for_a_moment() {
    let at = |status: &str| {
        let updated = "2026-12-22T12:00:00.000Z";
        let run = json!({ "latestRunId": "r", "status": status, "updatedAt": updated });
        snapshot(Vec::new(), vec![thread("t", "p", run)])
    };
    let mut inbox = super::flat::Inbox::default();
    inbox.observe(&at("running").threads, NOW);
    assert_eq!(inbox.is_working("t"), Some(true));
    inbox.observe(&at("completed").threads, NOW + 1);
    assert_eq!(inbox.is_working("t"), Some(true));
    assert_eq!(inbox.next_deadline(), Some(NOW + 2_001));
    inbox.observe(&at("completed").threads, NOW + 2_001);
    assert_eq!(inbox.is_working("t"), Some(false));
}

#[test]
fn only_terminals_with_something_running_are_marked() {
    let terminal = |id: &str, busy: bool| json!({ "threadId": "t", "terminalId": id, "hasRunningSubprocess": busy });
    let mut running = HashSet::new();
    let snapshot = json!({
        "type": "snapshot",
        "terminals": [terminal("a", true), terminal("b", false)],
    });
    super::extras::apply_terminals(&mut running, &snapshot);
    assert_eq!(running.len(), 1);
    let upsert = json!({ "type": "upsert", "terminal": terminal("b", true) });
    super::extras::apply_terminals(&mut running, &upsert);
    assert_eq!(running.len(), 2);
    let remove = json!({ "type": "remove", "threadId": "t", "terminalId": "a" });
    super::extras::apply_terminals(&mut running, &remove);
    let idle = json!({ "type": "upsert", "terminal": terminal("b", false) });
    super::extras::apply_terminals(&mut running, &idle);
    assert!(running.is_empty());
}

#[test]
fn the_pull_request_badge_counts_and_names_as_the_web_does() {
    use super::marks::{PrState, pull_request_badge};
    let link = |number: u64, state: &str, head: &str, base: &str| {
        json!({
            "number": number,
            "url": format!("https://example.com/pull/{number}"),
            "snapshot": {
                "state": state,
                "isDraft": false,
                "title": "Fix",
                "headBranch": head,
                "baseBranch": base,
            },
        })
    };
    assert_eq!(pull_request_badge(&[]), None);
    let one = pull_request_badge(&[link(7, "merged", "a", "main")]).unwrap();
    assert_eq!((one.text.as_str(), one.state), ("7", PrState::Merged));
    assert_eq!(one.label, "PR #7: Fix");
    assert!(one.url.is_some());
    let two = [link(1, "open", "a", "main"), link(2, "closed", "b", "main")];
    let two = pull_request_badge(&two).unwrap();
    assert_eq!(
        (two.text.as_str(), two.state, two.is_stack),
        ("+2", PrState::Open, false)
    );
    let chain = [link(1, "open", "a", "main"), link(2, "open", "b", "a")];
    let chain = pull_request_badge(&chain).unwrap();
    assert_eq!((chain.text.as_str(), chain.is_stack), ("2", true));
}

#[test]
fn a_working_time_is_written_as_the_web_writes_it() {
    use super::cards::working_duration;
    assert_eq!(working_duration(-5), "0s");
    assert_eq!(working_duration(59_000), "59s");
    assert_eq!(working_duration(61_000), "1m");
    assert_eq!(working_duration(3_780_000), "1h 3m");
}
