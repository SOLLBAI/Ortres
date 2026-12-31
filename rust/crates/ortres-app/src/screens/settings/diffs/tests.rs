use std::future::Future as _;
use std::sync::{Arc, Mutex};
use std::task::{Context as TaskContext, Poll};

use gpui_kit::TestAppContext;
use gpui_kit::test::TestWindowExt as _;
use serde_json::json;

use core::prelude::v1::test;

use super::*;

fn ready<T: 'static>(task: Task<T>) -> T {
    let mut task = std::pin::pin!(task);
    match task
        .as_mut()
        .poll(&mut TaskContext::from_waker(std::task::Waker::noop()))
    {
        Poll::Ready(output) => output,
        Poll::Pending => panic!("the task has not finished; run the executor first"),
    }
}

fn sink() -> (Arc<Mutex<Vec<Value>>>, OnMutation) {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&sent);
    let on_mutation: OnMutation = Arc::new(move |action| {
        sink.lock().unwrap().push(action.clone());
    });
    (sent, on_mutation)
}

#[test]
fn recorded_fixture_has_diffs_worktrees_and_layout_commands() {
    let model = DiffsModel::recorded();
    assert_eq!(model.state, LoadState::Ready);
    assert!(model.can_mutate());
    assert_eq!(model.diff_layout, "split");
    assert!(model.diff_ignore_whitespace);
    assert!(model.diff_files_collapsed);
    assert!(model.new_worktrees_start_from_origin);
    assert_eq!(model.branch_naming_mode, "static");
    assert_eq!(model.branch_name_prefix, "ortres");
    assert_eq!(model.layout_commands.len(), 2);
    assert!(model.layout_commands[0].approved);
    assert!(!model.layout_commands[1].approved);
    assert!(model.can_approve(&model.layout_commands[0]));
    assert_eq!(DiffsModel::command_title("create"), copy::CREATE_COMMAND);
    assert_eq!(model.diff_layout_label(), copy::SPLIT);
    assert_eq!(model.branch_naming_label(), copy::STATIC_PREFIX);
}

#[test]
fn diff_and_worktree_setting_changes_send_expected_patches() {
    let mut model = DiffsModel::recorded();
    let (sent, on_mutation) = sink();
    model.mutate(
        json!({ "key": "diffLayout", "value": "stacked" }),
        &on_mutation,
    );
    model.mutate(
        json!({ "key": "diffLayout", "value": "nope" }),
        &on_mutation,
    );
    assert_eq!(model.diff_layout, "stacked");
    model.mutate(
        json!({ "key": "diffIgnoreWhitespace", "value": false }),
        &on_mutation,
    );
    model.mutate(
        json!({ "key": "diffFilesCollapsed", "value": false }),
        &on_mutation,
    );
    model.mutate(
        json!({ "key": "newWorktreesStartFromOrigin", "value": false }),
        &on_mutation,
    );
    model.mutate(
        json!({ "key": "branchNamingMode", "value": "custom" }),
        &on_mutation,
    );
    model.mutate(
        json!({ "key": "branchNamePrefix", "value": "  t3/  " }),
        &on_mutation,
    );
    model.mutate(
        json!({ "key": "branchNameInstructions", "value": "  use issue id  " }),
        &on_mutation,
    );
    assert!(!model.diff_ignore_whitespace);
    assert!(!model.diff_files_collapsed);
    assert!(!model.new_worktrees_start_from_origin);
    assert_eq!(model.branch_naming_mode, "custom");
    assert_eq!(model.branch_name_prefix, "t3/");
    assert_eq!(model.branch_name_instructions, "use issue id");
    let sent = sent.lock().unwrap();
    assert_eq!(sent.len(), 7);
    assert_eq!(
        sent[0],
        json!({ "type": "updateSettings", "patch": { "diffLayout": "stacked" } })
    );
    assert_eq!(
        sent[6],
        json!({ "type": "updateSettings", "patch": { "branchNameInstructions": "use issue id" } })
    );
}

#[test]
fn layout_approvals_revoke_and_policy_permission_rules() {
    let mut model = DiffsModel::recorded();
    let (sent, on_mutation) = sink();
    model.mutate(
        json!({ "key": "toggleLayoutApproval", "value": "prepare" }),
        &on_mutation,
    );
    assert!(sent.lock().unwrap().is_empty());
    model.mutate(
        json!({ "key": "toggleLayoutApproval", "value": "remove" }),
        &on_mutation,
    );
    assert!(model.layout_commands[1].approved);
    assert_eq!(
        sent.lock().unwrap()[0],
        json!({ "type": "approveLayoutCommands", "approvals": [{ "kind": "remove", "command": "rm -rf node_modules" }] })
    );
    let denied = DiffsModel::from_fixture(&json!({
        "policyDenial": "Blocked by policy",
        "layoutCommands": [{ "kind": "create", "command": "pnpm install", "approved": false }]
    }));
    assert!(!denied.can_approve(&denied.layout_commands[0]));
    let mut no_scope = DiffsModel::recorded();
    no_scope.can_approve_layout = false;
    assert!(!no_scope.can_approve(&no_scope.layout_commands[0]));
}

#[test]
fn states_and_read_only_block_mutations() {
    for (fixture, state) in [
        (json!({ "connection": "loading" }), LoadState::Loading),
        (json!({ "connection": "failed" }), LoadState::Failed),
        (
            json!({ "connection": "disconnected" }),
            LoadState::Disconnected,
        ),
        (json!({ "canWriteAll": false }), LoadState::NoPermission),
    ] {
        let mut model = DiffsModel::from_fixture(&fixture);
        assert_eq!(model.state, state);
        let (sent, on_mutation) = sink();
        model.mutate(
            json!({ "key": "diffLayout", "value": "stacked" }),
            &on_mutation,
        );
        assert!(sent.lock().unwrap().is_empty());
    }
}

#[test]
fn source_copy_exists_in_the_web_diffs_files() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let mut sources = String::new();
    for file in [
        "apps/web/src/components/settings/SettingsPanels.tsx",
        "apps/web/src/components/settings/WorktreesSettings.tsx",
        "apps/web/src/components/settings/BranchNamingSettings.tsx",
        "apps/web/src/components/settings/StorageSettings.tsx",
        "apps/web/src/components/settings/ProjectWorktreeLayoutSettings.tsx",
    ] {
        sources.push_str(&std::fs::read_to_string(root.join(file)).unwrap_or_default());
    }
    let squash = |text: &str| text.split_whitespace().collect::<String>();
    let sources = squash(&sources);
    for text in [
        copy::DIFFS,
        copy::DIFF_LAYOUT_DESCRIPTION,
        copy::DIFF_LAYOUT,
        copy::RESET_DIFF_LAYOUT,
        copy::HIDE_WHITESPACE_DESCRIPTION,
        copy::RESET_DIFF_WHITESPACE,
        copy::HIDE_WHITESPACE,
        copy::DEFAULT_DIFF_FILE_STATE_DESCRIPTION,
        copy::RESET_DEFAULT_DIFF_FILE_STATE,
        copy::DEFAULT_DIFF_FILE_STATE,
        copy::COLLAPSED,
        copy::EXPANDED,
        copy::PULL_REQUESTS,
        copy::CREATION,
        copy::BRANCHES,
        copy::START_FROM_REMOTE,
        copy::START_FROM_REMOTE_DESCRIPTION,
        copy::RESET_START_FROM_REMOTE,
        copy::BRANCH_NAMING_DESCRIPTION,
        copy::WORKTREE_BRANCH_NAMING,
        copy::STATIC_PREFIX,
        copy::SEMANTIC_PREFIX,
        copy::CUSTOM_INSTRUCTIONS,
        copy::SEMANTIC_DESCRIPTION,
        copy::RESET_BRANCH_NAMING,
        copy::BRANCH_PREFIX,
        copy::BRANCH_PREFIX_DESCRIPTION,
        copy::RESET_BRANCH_PREFIX,
        copy::NO_PREFIX,
        copy::BRANCH_INSTRUCTIONS,
        copy::BRANCH_INSTRUCTIONS_DESCRIPTION,
        copy::RESET_BRANCH_INSTRUCTIONS,
        copy::BRANCH_INSTRUCTIONS_PLACEHOLDER,
        copy::WORKTREE_LAYOUT,
        copy::COULD_NOT_LOAD_LAYOUT,
        copy::RETRY,
        copy::CREATE_COMMAND,
        copy::REMOVE_COMMAND,
        copy::OFFLINE_APPROVAL,
        copy::APPROVED,
        copy::NEEDS_APPROVAL,
        copy::OFF,
        copy::APPROVE,
        copy::REVOKE,
        copy::CANNOT_APPROVE,
        copy::COULD_NOT_APPROVE,
        copy::COULD_NOT_REVOKE,
    ] {
        assert!(
            sources.contains(&squash(text)),
            "copy is not from the web app: {text}"
        );
    }
}

#[gpui_kit::test]
fn renders_diffs_and_worktrees_light_and_dark(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    for theme in [Theme::light(), Theme::dark()] {
        cx.update(|cx| crate::theme::apply_to_gpui_kit(&theme, cx));
        let opening =
            cx.update(|cx| open_screen(cx, theme, DiffsModel::recorded(), Arc::new(|_| {})));
        cx.run_until_parked();
        let (window, _) = ready(opening).expect("the diffs window opens");
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.remove_window();
        })
        .expect("the diffs screen draws");
        cx.run_until_parked();
    }
    assert!(cx.update(|cx| cx.windows().is_empty()));
}
