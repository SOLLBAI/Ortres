use core::prelude::v1::test;

use super::*;
use serde_json::json;

#[derive(Default)]
struct Calls {
    log: Vec<String>,
}

impl Callbacks for Calls {
    fn select_environment(&mut self, id: String) {
        self.log.push(format!("env:{id}"));
    }
    fn select_run(&mut self, id: String) {
        self.log.push(format!("run:{id}"));
    }
    fn load_more_runs(&mut self, cursor: String) {
        self.log.push(format!("more:{cursor}"));
    }
    fn retry(&mut self) {
        self.log.push("retry".into());
    }
    fn save_file(&mut self, file: String, _source: String) {
        self.log.push(format!("save:{file}"));
    }
    fn load_disk(&mut self, file: String) {
        self.log.push(format!("load-disk:{file}"));
    }
    fn create_file(&mut self, name: String) {
        self.log.push(format!("create:{name}"));
    }
    fn delete_file(&mut self, file: String) {
        self.log.push(format!("delete:{file}"));
    }
    fn open_file(&mut self, file: String) {
        self.log.push(format!("open-file:{file}"));
    }
    fn open_reference(&mut self, kind: String, key: String) {
        self.log.push(format!("ref:{kind}:{key}"));
    }
    fn answer_question(&mut self, run: String, value: String) {
        self.log.push(format!("answer:{run}:{value}"));
    }
    fn copy_path(&mut self, path: String) {
        self.log.push(format!("copy:{path}"));
    }
}

#[test]
fn pane_tabs_parse_dedupe_and_cap() {
    let raw: Vec<serde_json::Value> = (0..15)
        .map(|n| json!({"thread": format!("t{n}"), "env": "e1"}))
        .collect();
    let state = read_workflow_pane(raw, json!(3));
    assert_eq!(state.pane.len(), MOST_TABS);
    assert_eq!(state.tab, Some(3));
    let dup = read_workflow_pane(
        vec![
            json!({"kind":"file","key":"a"}),
            json!({"kind":"file","key":"a"}),
        ],
        json!(null),
    );
    assert_eq!(dup.pane.len(), 1);
    assert_eq!(dup.tab, None);
    let bad = read_workflow_pane(
        vec![
            json!({"thread": ""}),
            json!({"thread": "x".repeat(LONGEST + 1)}),
        ],
        json!(null),
    );
    assert!(bad.pane.is_empty());
}

#[test]
fn pane_tabs_open_close_and_toggle() {
    let a = PaneTab::Thread {
        thread: "a".into(),
        env: None,
    };
    let b = PaneTab::Reference {
        kind: "file".into(),
        key: "README.md".into(),
    };
    let state = open_pane_tab(&PaneState::default(), a.clone());
    let state = open_pane_tab(&state, b.clone());
    assert_eq!(active_pane_tab(&state), Some(&b));
    let state = toggle_pane_tab(&state, b.clone());
    assert_eq!(active_pane_tab(&state), Some(&a));
    let state = toggle_pane_tab(&state, a.clone());
    assert_eq!(state.pane.len(), 0);
    let state = open_pane_tab(&PaneState::default(), a.clone());
    let state = close_pane_tab(&state, 9);
    assert_eq!(state.pane.len(), 1);
}

#[test]
fn disk_change_rules_match_web_logic() {
    assert_eq!(
        disk_change("saved", "base", true, Some("saved")),
        DiskChange::Ignore
    );
    assert_eq!(
        disk_change("other", "base", true, Some("saved")),
        DiskChange::Stale
    );
    assert_eq!(disk_change("base", "base", true, None), DiskChange::Ignore);
    assert_eq!(disk_change("new", "base", true, None), DiskChange::Stale);
    assert_eq!(disk_change("new", "base", false, None), DiskChange::Follow);
    assert!(!stale_after_save(Some(&"a"), Some(&"a")));
    assert!(stale_after_save(Some(&"b"), Some(&"a")));
    assert!(stale_after_save(None, Some(&"a")));
}

#[test]
fn views_show_loading_off_environment_and_permission_states() {
    let mut fixture = load_fixture();
    fixture.connection = "loading".into();
    assert_eq!(Screen::new(fixture).view_state(), ViewState::Loading);
    let mut fixture = load_fixture();
    fixture.workflows_enabled = false;
    assert_eq!(Screen::new(fixture).view_state(), ViewState::Off);
    let mut screen = Screen::new(load_fixture());
    screen.can_read = false;
    assert_eq!(screen.view_state(), ViewState::NoPermission);
    screen.can_read = true;
    screen.choose_environment("env-2");
    assert_eq!(screen.view_state(), ViewState::Disconnected);
    screen.choose_environment("env-1");
    assert_eq!(screen.view_state(), ViewState::Ready);
    let mut fixture = load_fixture();
    fixture.environments.clear();
    let mut screen = Screen::new(fixture);
    screen.environment = None;
    assert_eq!(screen.view_state(), ViewState::NoEnvironment);
    let mut fixture = load_fixture();
    fixture.connection = "failed".into();
    assert_eq!(
        Screen::new(fixture).view_state(),
        ViewState::Failed(strings::COULD_NOT_LOAD_RUNS.into())
    );
}

#[test]
fn run_tabs_picker_filters_and_empty_copy() {
    let mut screen = Screen::new(load_fixture());
    assert_eq!(screen.filtered_runs().len(), 1);
    assert_eq!(screen.filtered_runs()[0].id, "run-1");
    assert_eq!(screen.workflow_choices()[0].1, "All workflows");
    screen.set_run_tab("running");
    assert_eq!(screen.filtered_runs()[0].id, "run-2");
    assert_eq!(screen.hidden_skipped_count(), 2);
    screen.show_skipped = true;
    assert_eq!(screen.hidden_skipped_count(), 0);
    screen.set_run_tab("all");
    screen.workflow_filter = "release".into();
    assert_eq!(screen.filtered_runs().len(), 2);
    screen.question_kind = "approval".into();
    assert_eq!(screen.filtered_runs().len(), 1);
    screen.question_kind.clear();
    screen.workflow_filter.clear();
    screen.run_search = "hotfix".into();
    assert_eq!(filtered_ids(&screen), vec!["run-2"]);
    screen.run_search = "missing".into();
    assert_eq!(screen.run_empty_copy(), Some("No runs yet."));
    screen.set_run_tab("needs-you");
    screen.run_search.clear();
    screen.workflow_filter.clear();
    screen.fixture.runs.retain(|r| r.status != "needs-you");
    assert_eq!(screen.run_empty_copy(), Some("Nothing waits on you."));
}

fn filtered_ids(screen: &Screen) -> Vec<String> {
    screen
        .filtered_runs()
        .into_iter()
        .map(|r| r.id.clone())
        .collect()
}

#[test]
fn long_run_list_only_draws_visible_window() {
    let mut fixture = load_fixture();
    let base = fixture.runs[0].clone();
    for n in 0..3000 {
        let mut run = base.clone();
        run.id = format!("run-{n}");
        fixture.runs.push(run);
    }
    let screen = Screen::new(fixture);
    assert_eq!(screen.visible_runs().len(), VISIBLE_RUNS);
    let mut calls = Calls::default();
    let mut screen = screen;
    screen.load_more_runs(&mut calls);
    assert!(
        calls.log.is_empty(),
        "loaded runs show before asking for more"
    );
    assert_eq!(screen.visible_runs, VISIBLE_RUNS * 2);
}

#[test]
fn editor_state_dirty_save_and_failure() {
    let mut screen = Screen::new(load_fixture());
    assert_eq!(screen.editor_save_state(), EditorSaveState::SavedAndRunning);
    screen.edit("changed".into());
    assert_eq!(screen.editor_save_state(), EditorSaveState::Unsaved);
    let file = screen.save_started().unwrap();
    assert_eq!(file, "workflows/release.ts");
    assert_eq!(screen.editor_save_state(), EditorSaveState::Saving);
    screen.save_completed(true, None);
    assert_eq!(screen.editor_save_state(), EditorSaveState::SavedAndRunning);
    assert_eq!(screen.fixture.editor.baseline, "changed");
    screen.edit("again".into());
    screen.save_started();
    screen.save_completed(false, None);
    assert_eq!(screen.editor_save_state(), EditorSaveState::Unsaved);
    assert!(screen.fixture.editor.failure.is_some());
    screen.fixture.can_edit = false;
    assert_eq!(screen.editor_save_state(), EditorSaveState::ReadOnly);
    screen.fixture.connection = "offline".into();
    assert_eq!(screen.editor_save_state(), EditorSaveState::Offline);
    assert!(screen.save_started().is_none());
}

#[test]
fn editor_disk_change_follows_or_masks_stale() {
    let mut screen = Screen::new(load_fixture());
    assert_eq!(
        screen.disk_changed("new on disk".into()),
        DiskChange::Follow
    );
    assert_eq!(screen.fixture.editor.source, "new on disk");
    screen.edit("local".into());
    assert_eq!(
        screen.disk_changed("newer on disk".into()),
        DiskChange::Stale
    );
    assert!(screen.fixture.editor.stale);
    assert_eq!(screen.fixture.editor.source, "local");
    screen.load_disk_overwrite();
    assert!(!screen.fixture.editor.stale);
    assert_eq!(screen.fixture.editor.source, "newer on disk");
}

#[test]
fn files_references_and_delete_copy() {
    let mut screen = Screen::new(load_fixture());
    assert_eq!(
        screen.file_status(&screen.fixture.files[1]),
        strings::DOES_NOT_LOAD
    );
    assert_eq!(
        screen.file_status(&screen.fixture.files[2]),
        strings::DEFINES_NO_WORKFLOWS
    );
    assert_eq!(screen.file_status(&screen.fixture.files[0]), "");
    assert_eq!(
        Screen::delete_prompt("a.ts"),
        "Delete a.ts? The workflows it defines can no longer be started."
    );
    screen.open_reference("file", "README.md");
    assert_eq!(screen.pane.pane.len(), 1);
    screen.open_reference("file", "README.md");
    assert_eq!(screen.pane.pane.len(), 1);
    screen.select_file("missing");
    assert_eq!(
        screen.selected_file.as_deref(),
        Some("workflows/release.ts")
    );
}

#[test]
fn strings_match_web_sources() {
    let checks = [
        ("WorkflowsPage.tsx", "Loading the editor…"),
        ("WorkflowRunsView.tsx", "Nothing waits on you."),
        ("WorkflowDefinitionEditor.tsx", "Saved and running"),
        (
            "WorkflowDefinitionEditor.tsx",
            "Leave without saving? Your changes to this file are lost.",
        ),
        ("WorkflowDefinitionEditor.tsx", "Defines no workflows"),
        ("WorkflowReferences.tsx", "Open"),
    ];
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../../apps/web/src/components/workflows");
    if !root.join("WorkflowsPage.tsx").exists() {
        return;
    }
    for (file, text) in checks {
        let source = std::fs::read_to_string(root.join(file)).unwrap();
        assert!(source.contains(text), "string no longer matches {file}");
    }
}
