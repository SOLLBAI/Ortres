#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::HashSet;
use std::path::Path;

use futures::future::BoxFuture;
use ortres_shared::server_settings::ServerSettings;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use tempfile::TempDir;

use super::*;
use crate::git_execute::{GitFailure, GitResult, execute_git};
use crate::storage_cleanup::BranchPullRequest;
use crate::storage_cleanup::inputs::{Answer, CleanupLease, CleanupProject};
use crate::storage_cleanup::testkit::{AT, NOW_MS, at, database, execute, insert};
use crate::workspace::task_folders::{RemoveTaskFolder, TaskFolderRemoval};
use crate::workspace::workspace_folders::TaskFolder;

#[derive(Default)]
struct Fake {
    live: HashSet<String>,
    settings: ServerSettings,
}

fn unused<'a, T: Send + 'a>() -> Answer<'a, T> {
    Box::pin(async { Err(CleanupError::Failed("not used".into())) })
}

impl StorageCleanupInputs for Fake {
    fn workspace_lease<'a>(&'a self, _path: &'a str) -> Answer<'a, Box<dyn CleanupLease>> {
        unused()
    }
    fn clean_thread_records(&self) -> Answer<'_, ()> {
        unused()
    }
    fn get_settings(&self) -> Answer<'_, ServerSettings> {
        Box::pin(async move { Ok(self.settings.clone()) })
    }
    fn list_shells(&self) -> Answer<'_, Vec<CleanupProject>> {
        unused()
    }
    fn list_projects(&self) -> Answer<'_, Vec<CleanupProject>> {
        unused()
    }
    fn get_shell_snapshot(&self) -> Answer<'_, Vec<Value>> {
        unused()
    }
    fn get_thread_worktree_paths(&self) -> Answer<'_, Vec<(String, String)>> {
        unused()
    }
    fn get_thread_shell<'a>(&'a self, _thread_id: &'a str) -> Answer<'a, Option<Value>> {
        unused()
    }
    fn is_live<'a>(&'a self, provider_session_id: &'a str) -> BoxFuture<'a, bool> {
        Box::pin(async move { self.live.contains(provider_session_id) })
    }
    fn branch_pull_request<'a>(
        &'a self,
        _cwd: &'a str,
        _branch: &'a str,
    ) -> Answer<'a, Option<BranchPullRequest>> {
        unused()
    }
    fn invalidate_status<'a>(&'a self, _cwd: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
    fn current_branch<'a>(&'a self, _cwd: &'a str) -> Answer<'a, Option<String>> {
        unused()
    }
    fn reconcile_branch<'a>(&'a self, _cwd: &'a str, _ref_name: Option<&'a str>) -> Answer<'a, ()> {
        unused()
    }
    fn find_task_folder<'a>(&'a self, _target: &'a str) -> Answer<'a, Option<TaskFolder>> {
        unused()
    }
    fn remove_task_folder<'a>(
        &'a self,
        _root: &'a str,
        _input: RemoveTaskFolder<'a>,
    ) -> Answer<'a, TaskFolderRemoval> {
        unused()
    }
    fn execute<'a>(&'a self, run: GitRun<'a>) -> Answer<'a, GitResult> {
        Box::pin(async move {
            execute_git("git", &run)
                .await
                .map_err(|failure| match failure {
                    GitFailure::Error(error) => CleanupError::Git(error),
                    GitFailure::Deferred => CleanupError::Failed("git did not run".into()),
                })
        })
    }
    fn resolve_commit<'a>(&'a self, _cwd: &'a str, _revision: &'a str) -> Answer<'a, String> {
        unused()
    }
    fn resolve_primary_remote_name<'a>(&'a self, _cwd: &'a str) -> Answer<'a, String> {
        unused()
    }
    fn resolve_default_branch_name<'a>(
        &'a self,
        _cwd: &'a str,
        _remote_name: &'a str,
    ) -> Answer<'a, Option<String>> {
        unused()
    }
    fn fetch_remote_tracking_branch<'a>(
        &'a self,
        _cwd: &'a str,
        _remote_name: &'a str,
        _remote_branch: &'a str,
    ) -> Answer<'a, ()> {
        unused()
    }
    fn list_worktree_paths<'a>(&'a self, _cwd: &'a str) -> Answer<'a, Vec<String>> {
        unused()
    }
    fn remove_linked_worktree<'a>(
        &'a self,
        _repository: &'a str,
        _worktree_path: &'a str,
        _force: bool,
        _lease: &'a dyn CleanupLease,
    ) -> Answer<'a, ()> {
        unused()
    }
}

async fn texts(sql: &SqlClient, query: &str) -> Vec<String> {
    sql.run(|connection| {
        connection
            .prepare(query)?
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<_>>>()
    })
    .await
    .unwrap()
}

async fn add_row(sql: &SqlClient, id: &str, deleted: bool, payload: &Value) {
    let payload = payload.to_string();
    insert(
        sql,
        "orchestration_v2_projection_threads",
        AT,
        &[
            ("thread_id", Some(id)),
            ("project_id", Some("project-1")),
            ("title", Some(id)),
            ("deleted_at", deleted.then_some(AT)),
            ("payload_json", Some(&payload)),
        ],
    )
    .await;
}

fn forked(source: Option<&str>) -> Value {
    json!({ "forkedFrom": source.map(|id| json!({ "type": "run", "threadId": id })) })
}

async fn add_effect(sql: &SqlClient, thread: &str, status: &str) {
    insert(
        sql,
        "orchestration_v2_effect_outbox",
        &format!("effect:{thread}"),
        &[("thread_id", Some(thread)), ("status", Some(status))],
    )
    .await;
}

// Deleted thread harness session cleanup.

async fn add_session(sql: &SqlClient, session: &str, thread: &str) {
    insert(
        sql,
        "orchestration_v2_projection_provider_sessions",
        "x",
        &[
            ("provider_session_id", Some(session)),
            ("thread_id", Some(thread)),
        ],
    )
    .await;
}

async fn add_binding(sql: &SqlClient, session: &str, thread: &str) {
    insert(
        sql,
        "orchestration_v2_projection_provider_session_bindings",
        "x",
        &[
            ("provider_session_id", Some(session)),
            ("thread_id", Some(thread)),
        ],
    )
    .await;
}

async fn add_thread_state(sql: &SqlClient, thread: &str) {
    for table in ["provider_session_runtime", "projection_thread_sessions"] {
        insert(sql, table, "x", &[("thread_id", Some(thread))]).await;
    }
}

async fn sessions(sql: &SqlClient) -> Vec<String> {
    texts(
        sql,
        "SELECT provider_session_id FROM orchestration_v2_projection_provider_sessions
         ORDER BY provider_session_id",
    )
    .await
}

#[tokio::test]
async fn removes_unshared_provider_sessions_but_keeps_a_session_another_thread_still_uses() {
    let sql = database();
    add_row(&sql, "deleted-thread", true, &json!({})).await;
    add_row(&sql, "live-thread", false, &json!({})).await;
    for (session, thread) in [
        ("deleted-codex", "deleted-thread"),
        ("deleted-claude", "deleted-thread"),
        ("shared", "deleted-thread"),
        ("still-running", "deleted-thread"),
        ("live-only", "live-thread"),
        ("live-unbound", "live-thread"),
    ] {
        add_session(&sql, session, thread).await;
    }
    for (session, thread) in [
        ("deleted-codex", "deleted-thread"),
        ("deleted-claude", "deleted-thread"),
        ("shared", "deleted-thread"),
        ("shared", "live-thread"),
        ("live-only", "live-thread"),
    ] {
        add_binding(&sql, session, thread).await;
    }
    add_thread_state(&sql, "deleted-thread").await;
    add_thread_state(&sql, "live-thread").await;
    let fake = Fake {
        live: HashSet::from(["still-running".to_owned()]),
        ..Fake::default()
    };

    clean_deleted_thread_harness_state(&sql, &fake)
        .await
        .unwrap();

    assert_eq!(
        sessions(&sql).await,
        ["live-only", "live-unbound", "shared", "still-running"]
    );
    assert_eq!(
        texts(
            &sql,
            "SELECT thread_id FROM orchestration_v2_projection_provider_session_bindings"
        )
        .await,
        ["live-thread", "live-thread"]
    );
    for query in [
        "SELECT thread_id FROM provider_session_runtime",
        "SELECT thread_id FROM projection_thread_sessions",
    ] {
        assert_eq!(texts(&sql, query).await, ["live-thread"]);
    }
}

#[tokio::test]
async fn reports_a_failed_harness_cleanup_and_retries_it_on_the_next_sweep() {
    let sql = database();
    add_row(&sql, "deleted-thread", true, &json!({})).await;
    add_thread_state(&sql, "deleted-thread").await;
    execute(
        &sql,
        "CREATE TRIGGER fail_runtime_delete BEFORE DELETE ON provider_session_runtime
         BEGIN SELECT RAISE(ABORT, 'runtime busy'); END",
    )
    .await;
    let remaining = "SELECT thread_id FROM provider_session_runtime";

    let error = clean_deleted_thread_harness_state(&sql, &Fake::default())
        .await
        .unwrap_err();
    assert!(error.reason().contains("runtime busy"), "{error}");
    assert_eq!(texts(&sql, remaining).await, ["deleted-thread"]);

    execute(&sql, "DROP TRIGGER fail_runtime_delete").await;
    clean_deleted_thread_harness_state(&sql, &Fake::default())
        .await
        .unwrap();
    assert!(texts(&sql, remaining).await.is_empty());
}

// Purge of a deleted thread's content.

const CONTENT: [&str; 8] = [
    "orchestration_v2_projection_messages",
    "orchestration_v2_projection_turn_items",
    "orchestration_v2_turn_item_positions",
    "orchestration_v2_projection_turn_item_counts",
    "orchestration_v2_projection_nodes",
    "orchestration_v2_projection_plans",
    "orchestration_v2_projection_runtime_requests",
    "orchestration_v2_projection_context_handoffs",
];

#[tokio::test]
async fn purges_a_deleted_threads_messages_unless_a_live_fork_still_shows_them() {
    let sql = database();
    let kept = [
        "fork",
        "forked-from",
        "grandparent",
        "pending",
        "running",
        "side-source",
        "side",
    ];
    let purged = ["cancelled", "failed", "gone", "succeeded"];
    for id in purged {
        add_row(&sql, id, true, &json!({})).await;
    }
    add_row(&sql, "grandparent", true, &json!({})).await;
    add_row(&sql, "forked-from", true, &forked(Some("grandparent"))).await;
    add_row(&sql, "fork", false, &forked(Some("forked-from"))).await;
    add_row(&sql, "side-source", true, &json!({})).await;
    let side = json!({ "forkedFrom": { "type": "subagent", "threadId": "side-source" } });
    add_row(&sql, "side", false, &side).await;
    for status in ["pending", "running", "succeeded", "failed", "cancelled"] {
        if status == "pending" || status == "running" {
            add_row(&sql, status, true, &json!({})).await;
        }
        add_effect(&sql, status, status).await;
    }
    // Content goes in after the items, whose triggers write the counts themselves.
    for table in CONTENT {
        for id in kept.iter().chain(&purged) {
            insert(
                &sql,
                table,
                &format!("{table}:{id}"),
                &[("thread_id", Some(id))],
            )
            .await;
        }
    }

    purge_deleted_thread_content(&sql).await.unwrap();

    let mut expected: Vec<&str> = kept.to_vec();
    expected.sort_unstable();
    for table in CONTENT {
        let query = format!("SELECT DISTINCT thread_id FROM {table} ORDER BY thread_id");
        assert_eq!(texts(&sql, &query).await, expected, "{table}");
    }
    assert_eq!(
        texts(
            &sql,
            "SELECT thread_id FROM orchestration_v2_projection_threads
             WHERE title = 'Deleted thread'
               AND json_extract(payload_json, '$.title') = 'Deleted thread'
             ORDER BY thread_id"
        )
        .await,
        purged
    );
    assert_eq!(
        texts(
            &sql,
            "SELECT title FROM orchestration_v2_projection_threads
             WHERE thread_id = 'forked-from'"
        )
        .await,
        ["forked-from"]
    );
}

#[tokio::test]
async fn a_thread_that_already_has_the_tombstone_title_is_not_written_again() {
    let sql = database();
    add_row(&sql, "gone", true, &json!({ "title": "as stored" })).await;
    execute(
        &sql,
        "UPDATE orchestration_v2_projection_threads SET title = 'Deleted thread'",
    )
    .await;

    purge_deleted_thread_content(&sql).await.unwrap();

    assert_eq!(
        texts(
            &sql,
            "SELECT json_extract(payload_json, '$.title')
             FROM orchestration_v2_projection_threads"
        )
        .await,
        ["as stored"]
    );
}

#[tokio::test]
async fn purges_only_the_deleted_thread_asked_for() {
    let sql = database();
    add_row(&sql, "one", true, &json!({})).await;
    add_row(&sql, "two", true, &json!({})).await;
    for table in CONTENT {
        for id in ["one", "two"] {
            insert(
                &sql,
                table,
                &format!("{table}:{id}"),
                &[("thread_id", Some(id))],
            )
            .await;
        }
    }

    purge_deleted_thread_content_for(&sql, "one").await.unwrap();

    for table in CONTENT {
        let query = format!("SELECT DISTINCT thread_id FROM {table} ORDER BY thread_id");
        assert_eq!(texts(&sql, &query).await, ["two"], "{table}");
    }
    assert_eq!(
        texts(
            &sql,
            "SELECT thread_id FROM orchestration_v2_projection_threads
             WHERE title = 'Deleted thread' ORDER BY thread_id"
        )
        .await,
        ["one"]
    );
}

// Checkpoint ref cleanup.

async fn git(cwd: &str, args: &[&str], stdin: Option<String>) -> String {
    let mut full: Vec<String> = [
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.com",
        "-c",
        "commit.gpgsign=false",
    ]
    .map(str::to_owned)
    .to_vec();
    full.extend(args.iter().map(|arg| (*arg).to_owned()));
    let mut run = GitRun::new("cleanup-test", cwd, full);
    run.stdin = stdin;
    run.max_output = 16 * 1024 * 1024;
    execute_git("git", &run).await.unwrap().stdout
}

fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

async fn repository(folder: &Path, name: &str) -> String {
    let repo = folder.join(name);
    std::fs::create_dir(&repo).unwrap();
    let repo = path_text(&repo);
    git(&repo, &["init", "-b", "main"], None).await;
    git(&repo, &["commit", "--allow-empty", "-m", "initial"], None).await;
    repo
}

fn legacy_ref(thread: &str, turn: i64) -> String {
    format!(
        "refs/t3/checkpoints/{}/turn/{turn}",
        base64_url_encode(thread)
    )
}

async fn update_ref(repo: &str, name: &str) {
    git(repo, &["update-ref", name, "HEAD"], None).await;
}

async fn list_refs(repo: &str) -> Vec<String> {
    let args = ["for-each-ref", "--format=%(refname)", "refs/t3/"];
    let mut refs: Vec<String> = git(repo, &args, None)
        .await
        .lines()
        .map(str::to_owned)
        .collect();
    refs.sort();
    refs
}

fn sorted(mut refs: Vec<String>) -> Vec<String> {
    refs.sort();
    refs
}

/// A repository with a linked worktree, which the threads of `project-1` run in.
struct Checkpoints {
    sql: SqlClient,
    repo: String,
    worktree: String,
    folder: TempDir,
}

async fn add_project(sql: &SqlClient, id: &str, root: &str) {
    insert(
        sql,
        "projection_projects",
        AT,
        &[("project_id", Some(id)), ("workspace_root", Some(root))],
    )
    .await;
}

async fn checkpoints() -> Checkpoints {
    let folder = tempfile::tempdir().unwrap();
    let repo = repository(folder.path(), "repo").await;
    let worktree = path_text(&folder.path().join("worktree"));
    git(&repo, &["worktree", "add", "-b", "work", &worktree], None).await;
    let sql = database();
    add_project(&sql, "project-1", &repo).await;
    Checkpoints {
        sql,
        repo,
        worktree,
        folder,
    }
}

impl Checkpoints {
    async fn add_thread(&self, id: &str, deleted: bool, source: Option<&str>) -> Vec<String> {
        let mut payload = forked(source);
        payload["worktreePath"] = json!(self.worktree);
        add_row(&self.sql, id, deleted, &payload).await;
        let scope = format!("scope:{id}");
        let cwd = json!({ "cwd": self.worktree }).to_string();
        insert(
            &self.sql,
            "orchestration_v2_projection_checkpoint_scopes",
            &scope,
            &[
                ("scope_id", Some(&scope)),
                ("thread_id", Some(id)),
                ("payload_json", Some(&cwd)),
            ],
        )
        .await;
        let checkpoint = format!("checkpoint:{id}");
        insert(
            &self.sql,
            "orchestration_v2_projection_checkpoints",
            &checkpoint,
            &[
                ("checkpoint_id", Some(&checkpoint)),
                ("thread_id", Some(id)),
                ("scope_id", Some(&scope)),
                ("node_id", Some("node")),
                ("ordinal_within_scope", Some("0")),
                ("status", Some("ready")),
                ("captured_at", Some(AT)),
            ],
        )
        .await;
        let refs = vec![
            checkpoint_ref_for_scope_ordinal(&scope, 0),
            checkpoint_ref_for_scope_ordinal(&scope, 1),
            legacy_ref(id, 0),
        ];
        for name in &refs {
            update_ref(&self.repo, name).await;
        }
        refs
    }

    async fn clean(&self) {
        clean_checkpoint_refs(&self.sql, &Fake::default(), 0)
            .await
            .unwrap();
    }
}

async fn checkpoint_threads(sql: &SqlClient) -> (Vec<String>, Vec<String>) {
    (
        texts(
            sql,
            "SELECT DISTINCT thread_id FROM orchestration_v2_projection_checkpoints
             ORDER BY thread_id",
        )
        .await,
        texts(
            sql,
            "SELECT DISTINCT thread_id FROM orchestration_v2_projection_checkpoint_scopes
             ORDER BY thread_id",
        )
        .await,
    )
}

#[tokio::test]
async fn removes_a_deleted_threads_checkpoint_rows_once_its_refs_are_gone() {
    let fixture = checkpoints().await;
    fixture.add_thread("deleted", true, None).await;
    fixture.add_thread("deleted-ancestor", true, None).await;
    fixture
        .add_thread("fork", false, Some("deleted-ancestor"))
        .await;
    fixture.add_thread("active", false, None).await;

    fixture.clean().await;

    let kept = ["active", "deleted-ancestor", "fork"];
    let (checkpoints, scopes) = checkpoint_threads(&fixture.sql).await;
    assert_eq!(checkpoints, kept);
    assert_eq!(scopes, kept);
}

#[tokio::test]
async fn prunes_refs_owned_by_deleted_threads_after_their_worktree_is_removed() {
    let fixture = checkpoints().await;
    fixture.add_thread("deleted", true, None).await;
    add_row(&fixture.sql, "imported-deleted", true, &json!({})).await;
    update_ref(&fixture.repo, &legacy_ref("imported-deleted", 0)).await;
    let mut retained = fixture.add_thread("active", false, None).await;
    retained.extend(fixture.add_thread("archived", false, None).await);
    execute(
        &fixture.sql,
        "UPDATE orchestration_v2_projection_threads SET archived_at = 'x'
         WHERE thread_id = 'archived'",
    )
    .await;
    retained.push(legacy_ref("unknown-owner", 0));
    update_ref(&fixture.repo, &legacy_ref("unknown-owner", 0)).await;
    git(&fixture.repo, &["pack-refs", "--all"], None).await;
    git(
        &fixture.repo,
        &["worktree", "remove", &fixture.worktree],
        None,
    )
    .await;

    fixture.clean().await;

    assert_eq!(list_refs(&fixture.repo).await, sorted(retained));
}

#[tokio::test]
async fn prunes_refs_of_deleted_threads_inside_nested_submodules() {
    let fixture = checkpoints().await;
    let library_source = repository(fixture.folder.path(), "library-source").await;
    let nested_source = repository(fixture.folder.path(), "nested-source").await;
    let allow = ["-c", "protocol.file.allow=always", "submodule"];
    git(
        &library_source,
        &[&allow[..], &["add", "-q", nested_source.as_str(), "nested"]].concat(),
        None,
    )
    .await;
    git(&library_source, &["add", "."], None).await;
    git(&library_source, &["commit", "-q", "-m", "add nested"], None).await;
    git(
        &fixture.worktree,
        &[
            &allow[..],
            &["add", "-q", library_source.as_str(), "library"],
        ]
        .concat(),
        None,
    )
    .await;
    git(
        &fixture.worktree,
        &[&allow[..], &["update", "-q", "--init", "--recursive"]].concat(),
        None,
    )
    .await;
    let library = path_text(&fixture.folder.path().join("worktree").join("library"));
    let nested = path_text(
        &fixture
            .folder
            .path()
            .join("worktree")
            .join("library")
            .join("nested"),
    );
    let deleted = fixture.add_thread("deleted", true, None).await;
    let live = fixture.add_thread("live", false, None).await;
    let folders = [&fixture.worktree, &library, &nested];
    for folder in folders {
        for name in deleted.iter().chain(&live) {
            update_ref(folder, name).await;
        }
    }

    fixture.clean().await;

    for folder in folders {
        assert_eq!(list_refs(folder).await, sorted(live.clone()), "{folder}");
    }
}

#[tokio::test]
async fn keeps_deleted_fork_ancestry_while_a_live_or_archived_descendant_needs_it() {
    let fixture = checkpoints().await;
    let mut all = fixture.add_thread("root", true, None).await;
    all.extend(fixture.add_thread("intermediate", true, Some("root")).await);
    all.extend(
        fixture
            .add_thread("child", false, Some("intermediate"))
            .await,
    );
    fixture.clean().await;
    assert_eq!(list_refs(&fixture.repo).await, sorted(all));

    execute(
        &fixture.sql,
        "UPDATE orchestration_v2_projection_threads SET deleted_at = 'deleted'
         WHERE thread_id = 'child'",
    )
    .await;
    fixture.clean().await;
    assert!(list_refs(&fixture.repo).await.is_empty());
}

#[tokio::test]
async fn only_a_fork_from_a_run_keeps_its_source() {
    let fixture = checkpoints().await;
    fixture.add_thread("source", true, None).await;
    let child = fixture.add_thread("child", false, None).await;
    execute(
        &fixture.sql,
        "UPDATE orchestration_v2_projection_threads SET payload_json = json_set(payload_json,
           '$.forkedFrom', json('{\"type\":\"subagent\",\"threadId\":\"source\"}'))
         WHERE thread_id = 'child'",
    )
    .await;

    fixture.clean().await;

    assert_eq!(list_refs(&fixture.repo).await, sorted(child));
}

#[tokio::test]
async fn waits_for_a_deleted_threads_pending_checkpoint_effects() {
    for status in ["pending", "running"] {
        let fixture = checkpoints().await;
        let refs = fixture.add_thread("capturing", true, None).await;
        add_effect(&fixture.sql, "capturing", status).await;
        fixture.clean().await;
        assert_eq!(list_refs(&fixture.repo).await, sorted(refs), "{status}");

        execute(
            &fixture.sql,
            "UPDATE orchestration_v2_effect_outbox SET status = 'succeeded'",
        )
        .await;
        fixture.clean().await;
        assert!(list_refs(&fixture.repo).await.is_empty());
    }
}

#[tokio::test]
async fn deletes_a_symbolic_checkpoint_ref_without_its_target_or_neighbouring_refs() {
    let fixture = checkpoints().await;
    let refs = fixture.add_thread("deleted", true, None).await;
    git(
        &fixture.repo,
        &["symbolic-ref", &refs[0], "refs/heads/main"],
        None,
    )
    .await;
    let stem = refs[1].strip_suffix('1').unwrap();
    let retained = vec![
        "refs/t3/unrelated/0".to_owned(),
        format!("{}-other", refs[1]),
        format!("{stem}2/nested"),
        format!("{stem}03"),
    ];
    for name in &retained {
        update_ref(&fixture.repo, name).await;
    }

    fixture.clean().await;

    assert_eq!(list_refs(&fixture.repo).await, sorted(retained));
    git(
        &fixture.repo,
        &["show-ref", "--verify", "refs/heads/main"],
        None,
    )
    .await;
}

#[tokio::test]
async fn cleans_more_checkpoint_refs_than_default_git_output_holds() {
    let fixture = checkpoints().await;
    let refs = fixture.add_thread("many-checkpoints", true, None).await;
    let prefix = refs[0].strip_suffix('0').unwrap();
    let updates: String = (0..12_283)
        .map(|ordinal| format!("update {prefix}{ordinal} HEAD\n"))
        .collect();
    git(&fixture.repo, &["update-ref", "--stdin"], Some(updates)).await;

    fixture.clean().await;

    assert!(list_refs(&fixture.repo).await.is_empty());
}

/// A deleted thread of its own project, with one ref in that project's folder.
async fn add_elsewhere(sql: &SqlClient, id: &str, root: &str) {
    add_project(sql, id, root).await;
    add_row(sql, id, true, &json!({})).await;
    let update = format!(
        "UPDATE orchestration_v2_projection_threads SET project_id = '{id}'
         WHERE thread_id = '{id}'"
    );
    execute(sql, &update).await;
}

#[tokio::test]
async fn a_folder_that_cannot_be_inspected_does_not_stop_the_others() {
    let fixture = checkpoints().await;
    let file = fixture.folder.path().join("file");
    std::fs::write(&file, "not a folder").unwrap();
    add_elsewhere(&fixture.sql, "in-a-file", &path_text(&file)).await;
    let plain = fixture.folder.path().join("plain");
    std::fs::create_dir(&plain).unwrap();
    add_elsewhere(&fixture.sql, "no-repository", &path_text(&plain)).await;
    fixture.add_thread("deleted", true, None).await;

    fixture.clean().await;

    assert!(list_refs(&fixture.repo).await.is_empty());
}

#[tokio::test]
async fn a_repository_that_cannot_delete_does_not_stop_the_next() {
    let folder = tempfile::tempdir().unwrap();
    let sql = database();
    let locked = repository(folder.path(), "locked").await;
    let open = repository(folder.path(), "open").await;
    for (id, repo) in [("locked", &locked), ("open", &open)] {
        add_elsewhere(&sql, id, repo).await;
        update_ref(repo, &legacy_ref(id, 0)).await;
    }
    let lock = Path::new(&locked)
        .join(".git")
        .join(format!("{}.lock", legacy_ref("locked", 0)));
    std::fs::write(&lock, "").unwrap();

    clean_checkpoint_refs(&sql, &Fake::default(), 0)
        .await
        .unwrap();

    assert_eq!(list_refs(&locked).await, [legacy_ref("locked", 0)]);
    assert!(list_refs(&open).await.is_empty());
}

async fn commit_at(repo: &str, seconds: i64) -> String {
    let date = format!("{seconds} +0000");
    let output = std::process::Command::new("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args([
            "-c",
            "commit.gpgsign=false",
            "commit-tree",
            "HEAD^{tree}",
            "-m",
            "at",
        ])
        .current_dir(repo)
        .env("GIT_AUTHOR_DATE", &date)
        .env("GIT_COMMITTER_DATE", &date)
        .output()
        .unwrap();
    assert!(output.status.success());
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

#[tokio::test]
async fn expires_old_tool_outputs_only_with_the_retention_setting() {
    let sql = database();
    let old = at(-10 * DAY_MS);
    let recent = at(-DAY_MS);
    add_row(&sql, "thread-1", false, &json!({})).await;
    for (run, ordinal, completed) in [
        ("run-old", "1", old.as_str()),
        ("run-recent", "2", recent.as_str()),
    ] {
        insert(
            &sql,
            "orchestration_v2_projection_runs",
            run,
            &[
                ("run_id", Some(run)),
                ("thread_id", Some("thread-1")),
                ("ordinal", Some(ordinal)),
                ("provider", Some("codex")),
                ("status", Some("completed")),
                ("requested_at", Some(completed)),
                ("completed_at", Some(completed)),
                ("payload_json", Some("{}")),
            ],
        )
        .await;
    }
    let old_payload =
        json!({ "type": "command_execution", "input": "make", "output": "old log" }).to_string();
    let recent_payload =
        json!({ "type": "dynamic_tool", "toolName": "read", "input": {}, "output": "recent log" })
            .to_string();
    for (item, run, kind, updated, payload) in [
        (
            "old-tool",
            "run-old",
            "command_execution",
            old.as_str(),
            old_payload.as_str(),
        ),
        (
            "recent-tool",
            "run-recent",
            "dynamic_tool",
            recent.as_str(),
            recent_payload.as_str(),
        ),
    ] {
        insert(
            &sql,
            "orchestration_v2_projection_turn_items",
            item,
            &[
                ("turn_item_id", Some(item)),
                ("thread_id", Some("thread-1")),
                ("run_id", Some(run)),
                ("ordinal", Some(if run == "run-old" { "1" } else { "2" })),
                ("type", Some(kind)),
                ("status", Some("completed")),
                ("updated_at", Some(updated)),
                ("payload_json", Some(payload)),
            ],
        )
        .await;
    }
    insert(
        &sql,
        "orchestration_v2_projection_messages",
        "message-1",
        &[
            ("message_id", Some("message-1")),
            ("thread_id", Some("thread-1")),
            ("role", Some("assistant")),
            ("streaming", Some("0")),
            ("created_at", Some(&old)),
            ("updated_at", Some(&old)),
            ("payload_json", Some("{}")),
        ],
    )
    .await;

    super::records::expire_old_tool_outputs(&sql, &Fake::default(), NOW_MS)
        .await
        .unwrap();
    assert_eq!(
        texts(
            &sql,
            "SELECT json_extract(payload_json, '$.output')
             FROM orchestration_v2_projection_turn_items WHERE turn_item_id = 'old-tool'"
        )
        .await,
        ["old log"]
    );

    let settings = json!({ "storageCleanup": { "toolCallsAfterDays": 7 } })
        .as_object()
        .unwrap()
        .clone();
    super::records::expire_old_tool_outputs(
        &sql,
        &Fake {
            settings,
            ..Fake::default()
        },
        NOW_MS,
    )
    .await
    .unwrap();
    assert_eq!(
        texts(
            &sql,
            "SELECT coalesce(json_extract(payload_json, '$.output'), '<removed>')
             FROM orchestration_v2_projection_turn_items WHERE turn_item_id = 'old-tool'"
        )
        .await,
        ["<removed>"]
    );
    assert_eq!(
        texts(
            &sql,
            "SELECT CAST(json_extract(payload_json, '$.outputOmitted') AS TEXT)
             FROM orchestration_v2_projection_turn_items WHERE turn_item_id = 'old-tool'"
        )
        .await,
        ["1"]
    );
    assert_eq!(
        texts(
            &sql,
            "SELECT json_extract(payload_json, '$.output')
             FROM orchestration_v2_projection_turn_items WHERE turn_item_id = 'recent-tool'"
        )
        .await,
        ["recent log"]
    );
    assert_eq!(
        texts(
            &sql,
            "SELECT message_id FROM orchestration_v2_projection_messages
             WHERE message_id = 'message-1'"
        )
        .await,
        ["message-1"]
    );
}

#[tokio::test]
async fn prunes_old_refs_of_settled_threads_only_when_the_option_is_set() {
    let fixture = checkpoints().await;
    let settled = fixture.add_thread("settled", false, None).await;
    let active = fixture.add_thread("active", false, None).await;
    let old = commit_at(&fixture.repo, 1_700_000_000).await;
    let recent = commit_at(&fixture.repo, 1_780_900_000).await;
    git(&fixture.repo, &["update-ref", &settled[1], &old], None).await;
    git(&fixture.repo, &["update-ref", &settled[0], &recent], None).await;
    git(&fixture.repo, &["update-ref", &settled[2], &recent], None).await;
    for name in &active {
        git(&fixture.repo, &["update-ref", name, &old], None).await;
    }
    execute(
        &fixture.sql,
        "UPDATE orchestration_v2_projection_threads SET payload_json = json_set(payload_json,
           '$.settledAt', '2026-01-01T00:00:00.000Z')
         WHERE thread_id = 'settled'",
    )
    .await;
    let settings = json!({ "storageCleanup": { "checkpointRefsAfterDays": 7 } })
        .as_object()
        .unwrap()
        .clone();

    clean_checkpoint_refs(
        &fixture.sql,
        &Fake {
            settings,
            ..Fake::default()
        },
        crate::storage_cleanup::testkit::NOW_MS,
    )
    .await
    .unwrap();

    let mut kept = vec![settled[0].clone(), settled[2].clone()];
    kept.extend(active);
    assert_eq!(list_refs(&fixture.repo).await, sorted(kept));
}
