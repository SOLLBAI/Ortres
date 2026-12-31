use std::sync::Arc;

use ortres_client::store::{Row, ShellSnapshot, ShellState, ShellStatus};
use serde_json::{Value, json};

use super::*;
// `gpui_kit::*` brings its own `test` macro.
use core::prelude::v1::test;

fn rows(value: Value) -> Arc<Vec<Row>> {
    let rows = value.as_array().into_iter().flatten().cloned();
    Arc::new(rows.map(Row::from).collect())
}

fn computer(id: &str, projects: Value, threads: Value) -> EnvironmentView {
    EnvironmentView {
        id: id.to_owned(),
        label: None,
        shell: Some(Arc::new(ShellState {
            snapshot: Some(ShellSnapshot {
                projects: rows(projects),
                threads: rows(threads),
                ..ShellSnapshot::default()
            }),
            status: ShellStatus::Live,
            error: None,
        })),
        config: None,
        connected: true,
    }
}

fn project(id: &str, title: &str, updated: &str) -> Value {
    json!({ "id": id, "title": title, "updatedAt": updated })
}

#[test]
fn home_opens_the_project_of_the_latest_message() {
    let projects = json!([
        project("old", "a", "2026-03-01T00:00:00Z"),
        project("talked", "b", "2026-01-01T00:00:00Z"),
    ]);
    let threads = json!([{
        "id": "t",
        "projectId": "talked",
        "latestUserMessageAt": "2026-04-01T00:00:00Z",
    }]);
    assert_eq!(
        draft_path(&[computer("own", projects, threads)]),
        Some("/new?project=talked".to_owned())
    );
}

#[test]
fn a_project_on_another_computer_names_it_and_archived_ones_do_not_count() {
    let archived = json!([{
        "id": "gone",
        "title": "a",
        "updatedAt": "2026-09-01T00:00:00Z",
        "archivedAt": "2026-09-02T00:00:00Z",
    }]);
    let there = json!([project("p", "b", "2026-02-01T00:00:00Z")]);
    let both = [
        computer("own", archived.clone(), json!([])),
        computer("box", there, json!([])),
    ];
    assert_eq!(
        draft_path(&both),
        Some("/new?project=p&environment=box".to_owned())
    );
    assert_eq!(draft_path(&[computer("own", archived, json!([]))]), None);
}

#[test]
fn equally_recent_projects_go_by_name() {
    let projects = json!([
        project("second", "beta", "2026-01-01T00:00:00Z"),
        project("first", "alpha", "2026-01-01T00:00:00Z"),
    ]);
    assert_eq!(
        draft_path(&[computer("own", projects, json!([]))]),
        Some("/new?project=first".to_owned())
    );
}
