//! `orchestration.getTurnDiff` and `orchestration.getFullThreadDiff` (`CheckpointDiffQuery.ts`),
//! joined from P16 (`checkpoint_diff`), S18 (`checkpoint_context`), S19
//! (`checkpoint_turn_range`) and S20 (`checkpoint_authored_paths`).
//!
//! Every git run here only reads, so `None` (Node answers) is safe at any point. Rust answers:
//!
//! - the empty ranges and every range error, read from the database alone;
//! - a to-checkpoint that is `missing` (the empty thread patch);
//! - `patchBetween` with `retainedFilePaths` (the full `listAuthoredPaths` flow in
//!   `turn_diff_authored`, the numstat filter and path batches);
//! - tracked repositories (`turn_diff_repositories`): `nestedScopePaths` excludes the nested
//!   checkouts from each patch, and `repositoryDiffs` adds the changed repositories' patches,
//!   which share what the thread's own patch left of the byte budget.
//!
//! Node answers the rest: a pending legacy transcript import (a write), a file list Rust cannot
//! sort like Node's collation (`ortres_fs::collation::sortable`), a failing thread patch, a
//! scope folder that is not a plain absolute path, and any git run that times out or cannot
//! start.

use std::time::Duration;

use ortres_fs::collation::alone;
use ortres_protocol::Failure;
use ortres_protocol::message::error_defect;
use rusqlite::Connection;
use serde_json::Value;

use crate::checkpoint_context::read_checkpoint_context;
use crate::checkpoint_diff::{
    PatchBudget, ScopeCheckpoint, batch_file_paths, diff_args, parse_turn_start,
    repository_diff_range, turn_diff_result, turn_start_args,
};
use crate::checkpoint_turn_range::{
    TurnRange, TurnRangeError, error_json, select_turn_range, turn_start_ref,
};
use crate::methods::{Deferred, hand_back_because, is_untrimmed};
use crate::turn_diff_repositories::{RepositoryScope, nested_scope_paths, repository_diffs};

/// `CHECKPOINT_DIFF_MAX_OUTPUT_BYTES`.
pub const CHECKPOINT_DIFF_MAX_OUTPUT_BYTES: usize = 10_000_000;
/// `VcsProcess`'s `DEFAULT_TIMEOUT_MS`.
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
/// `VcsProcess`'s `DEFAULT_MAX_OUTPUT_BYTES`.
const DEFAULT_MAX_OUTPUT_BYTES: usize = 1_000_000;

fn is_thread_id(value: Option<&Value>) -> bool {
    value
        .and_then(Value::as_str)
        .is_some_and(|id| !id.is_empty() && is_untrimmed(id))
}

fn count(value: Option<&Value>) -> Option<u64> {
    value.and_then(Value::as_u64)
}

fn optional_bool(payload: &Value, key: &str) -> bool {
    payload.get(key).is_none_or(Value::is_boolean)
}

/// `OrchestrationGetTurnDiffInput`; anything it would reject goes to Node.
pub fn is_valid_turn_diff_input(payload: &Value) -> bool {
    let (Some(from), Some(to)) = (
        count(payload.get("fromTurnCount")),
        count(payload.get("toTurnCount")),
    ) else {
        return false;
    };
    from <= to
        && is_thread_id(payload.get("threadId"))
        && optional_bool(payload, "ignoreWhitespace")
}

/// `OrchestrationGetFullThreadDiffInput`.
pub fn is_valid_full_thread_diff_input(payload: &Value) -> bool {
    count(payload.get("toTurnCount")).is_some()
        && is_thread_id(payload.get("threadId"))
        && optional_bool(payload, "ignoreWhitespace")
}

/// One diff request, as both methods reach `getTurnDiff`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub thread_id: String,
    pub from_turn_count: i64,
    pub to_turn_count: i64,
    pub ignore_whitespace: bool,
    /// `getFullThreadDiff`: errors use its tag and message.
    pub full_thread: bool,
}

impl Request {
    /// The request of a validated `getTurnDiff` payload.
    pub fn turn(payload: &Value) -> Option<Self> {
        Some(Self {
            thread_id: payload.get("threadId")?.as_str()?.to_string(),
            from_turn_count: i64::try_from(count(payload.get("fromTurnCount"))?).ok()?,
            to_turn_count: i64::try_from(count(payload.get("toTurnCount"))?).ok()?,
            ignore_whitespace: payload.get("ignoreWhitespace") != Some(&Value::Bool(false)),
            full_thread: false,
        })
    }

    /// The request of a validated `getFullThreadDiff` payload: turns `0..=toTurnCount`.
    pub fn full_thread(payload: &Value) -> Option<Self> {
        Some(Self {
            thread_id: payload.get("threadId")?.as_str()?.to_string(),
            from_turn_count: 0,
            to_turn_count: i64::try_from(count(payload.get("toTurnCount"))?).ok()?,
            ignore_whitespace: payload.get("ignoreWhitespace") != Some(&Value::Bool(false)),
            full_thread: true,
        })
    }

    /// The failure of a diff that is not read here, whose cause is Git's own in Node.
    pub fn unread(&self) -> Failure {
        if !alone() {
            return hand_back_because(Deferred::Unsupported);
        }
        let unread = TurnRangeError::ThreadNotFound;
        let mut error = error_json(&unread, &self.thread_id, self.full_thread);
        let message = "Git could not compare the checkpoints of this thread.";
        error["cause"] = error_defect("Error", message);
        Failure::Fail(error)
    }

    fn empty(&self) -> Value {
        turn_diff_result(
            &self.thread_id,
            self.from_turn_count,
            self.to_turn_count,
            "",
            None,
        )
    }
}

/// What the database alone decides.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    /// The result, with no git run.
    Answer(Value),
    /// The typed error the RPC fails with.
    Error(Value),
    /// The thread folder's patch, and the tracked repositories' when there are any.
    Diff(DiffPlan),
}

/// What `getTurnDiff` diffs once the database has been read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffPlan {
    /// The to-scope's folder: where the thread patch runs, and what `relativePath` starts from.
    pub cwd: String,
    pub to_scope_id: String,
    /// `(from, to)` checkpoint refs; `None` when the to-checkpoint is `missing` (patch `""`).
    pub refs: Option<(String, String)>,
    /// Set when some scope has a `repositoryPath`.
    pub repositories: Option<Repositories>,
}

/// The inputs of `nestedScopePaths` and `repositoryDiffs`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repositories {
    /// `(id, cwd)` of the to-scope and the repositories recorded up to the range's end.
    pub nested_scopes: Vec<(String, String)>,
    /// Every scope with a `repositoryPath`, in projection order.
    pub scopes: Vec<RepositoryScope>,
}

fn pending_legacy_transcript(connection: &Connection, thread_id: &str) -> Option<bool> {
    let mut statement = connection
        .prepare(
            "SELECT 1 FROM orchestration_v2_legacy_imports
             WHERE thread_id = ?1 AND transcript_imported_at IS NULL",
        )
        .ok()?;
    statement.exists([thread_id]).ok()
}

/// The plan for `request`, or `None` for Node to answer.
pub fn plan(connection: &Connection, request: &Request) -> Option<Plan> {
    // `getFullThreadDiff` with no turns and equal counts answer before any read.
    if request.from_turn_count == request.to_turn_count {
        return Some(Plan::Answer(request.empty()));
    }
    // Node imports a migrated v1 transcript first, which writes.
    if pending_legacy_transcript(connection, &request.thread_id)? {
        return None;
    }
    let error = |error: TurnRangeError| {
        Some(Plan::Error(error_json(
            &error,
            &request.thread_id,
            request.full_thread,
        )))
    };
    let Some(context) = read_checkpoint_context(connection, &request.thread_id)? else {
        return error(TurnRangeError::ThreadNotFound);
    };
    let plan = match select_turn_range(&context, request.from_turn_count, request.to_turn_count) {
        Ok(TurnRange::Empty) => return Some(Plan::Answer(request.empty())),
        Ok(TurnRange::Plan(plan)) => plan,
        Err(range_error) => return error(range_error),
    };
    let repositories = plan.nested_scopes.map(|nested_scopes| Repositories {
        nested_scopes,
        scopes: context
            .checkpoint_scopes
            .iter()
            .filter_map(|scope| {
                let repository_path = scope.repository_path.clone()?;
                let checkpoints: Vec<ScopeCheckpoint> = context
                    .checkpoints
                    .iter()
                    .filter(|checkpoint| checkpoint.scope_id == scope.id)
                    .map(|checkpoint| ScopeCheckpoint {
                        status: checkpoint.status.clone(),
                        ordinal_within_scope: checkpoint.ordinal_within_scope,
                        checkpoint_ref: checkpoint.checkpoint_ref.clone(),
                    })
                    .collect();
                let range = repository_diff_range(
                    &checkpoints,
                    request.from_turn_count,
                    request.to_turn_count,
                )
                .map(|(from, to)| (from.checkpoint_ref, to.checkpoint_ref));
                Some(RepositoryScope {
                    id: scope.id.clone(),
                    cwd: scope.cwd.clone(),
                    label: scope.label.clone(),
                    repository_path,
                    range,
                })
            })
            .collect(),
    });
    let refs = plan
        .from_checkpoint_ref
        .map(|from| (from, plan.to_checkpoint_ref));
    if refs.is_none() && repositories.is_none() {
        // The to-checkpoint is `missing`: the thread folder is not a Git repository.
        return Some(Plan::Answer(request.empty()));
    }
    Some(Plan::Diff(DiffPlan {
        cwd: plan.to_scope_cwd,
        to_scope_id: plan.to_scope_id,
        refs,
        repositories,
    }))
}

/// `VcsProcess.run`: `None` when git could not start, timed out or reported no exit code.
async fn run(
    git: &str,
    cwd: &str,
    args: &[String],
    max_output: usize,
) -> Option<(i32, String, bool)> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let exited = crate::git::exited(git, &args, cwd, None, DEFAULT_TIMEOUT, max_output).await?;
    let code = exited.code?;
    Some((
        code,
        String::from_utf8_lossy(&exited.stdout).into_owned(),
        exited.stdout_truncated,
    ))
}

/// Whether `rev` names a commit in this folder.
async fn ref_exists(git: &str, cwd: &str, rev: &str) -> bool {
    let args = [
        "rev-parse".to_owned(),
        "--verify".to_owned(),
        "--quiet".to_owned(),
        format!("{rev}^{{commit}}"),
    ];
    matches!(
        run(git, cwd, &args, DEFAULT_MAX_OUTPUT_BYTES).await,
        Some((0, _, _))
    )
}

/// `resolveTurnStart`.
pub(crate) async fn resolve_turn_start(
    git: &str,
    cwd: &str,
    from: &str,
    to: &str,
) -> Option<String> {
    let (code, stdout, _) = run(
        git,
        cwd,
        &turn_start_args(from, to),
        DEFAULT_MAX_OUTPUT_BYTES,
    )
    .await?;
    Some(parse_turn_start(code, &stdout, from))
}

/// `patchBetween` within `max_bytes`: `Some(Some(patch))`, `Some(None)` when a `git diff` failed
/// (Node's typed error), or `None` for Node.
pub(crate) async fn patch(
    git: &str,
    cwd: &str,
    from: &str,
    to: &str,
    ignore_whitespace: bool,
    exclude_paths: &[String],
    max_bytes: usize,
) -> Option<Option<String>> {
    let turn_start = resolve_turn_start(git, cwd, from, to).await?;
    let retained = crate::turn_diff_authored::retained_files(
        git,
        cwd,
        &turn_start,
        to,
        ignore_whitespace,
        exclude_paths,
    )
    .await?;
    let batches: Vec<Option<Vec<String>>> = match retained {
        None => vec![None],
        Some(files) => batch_file_paths(&files).into_iter().map(Some).collect(),
    };
    let mut budget = PatchBudget::new(max_bytes);
    for file_paths in batches {
        let args = diff_args(
            &turn_start,
            to,
            false,
            ignore_whitespace,
            file_paths.as_deref(),
            exclude_paths,
        )?;
        let (code, stdout, _) = run(git, cwd, &args, budget.next_max_output_bytes()).await?;
        if code != 0 {
            return Some(None);
        }
        if !budget.push(&stdout) {
            break;
        }
    }
    Some(Some(budget.into_diff()))
}

/// The answer for `request`: `Ok` result, `Err` typed error, `None` for Node.
pub async fn answer(git: &str, request: &Request, plan: Plan) -> Option<Result<Value, Value>> {
    let mut plan = match plan {
        Plan::Answer(value) => return Some(Ok(value)),
        Plan::Error(error) => return Some(Err(error)),
        Plan::Diff(plan) => plan,
    };
    // A single turn diffs from the checkout it started from, when a between-turns change made
    // that differ from the previous turn's checkpoint.
    if request.from_turn_count > 0 && request.to_turn_count == request.from_turn_count + 1 {
        if let Some((from, to)) = plan.refs.take() {
            let start = turn_start_ref(&to);
            let chosen = if ref_exists(git, &plan.cwd, &start).await {
                start
            } else {
                from
            };
            plan.refs = Some((chosen, to));
        }
        if let Some(repositories) = &mut plan.repositories {
            for scope in &mut repositories.scopes {
                if let Some((from, to)) = scope.range.take() {
                    let start = turn_start_ref(&to);
                    let chosen = if ref_exists(git, &scope.cwd, &start).await {
                        start
                    } else {
                        from
                    };
                    scope.range = Some((chosen, to));
                }
            }
        }
    }
    let nested = match &plan.repositories {
        Some(repositories) => Some(nested_scope_paths(&repositories.nested_scopes)?),
        None => None,
    };
    let no_exclusions = Vec::new();
    let exclude_paths = nested
        .as_ref()
        .and_then(|nested| nested.get(&plan.to_scope_id))
        .unwrap_or(&no_exclusions);
    let diff = match &plan.refs {
        None => String::new(),
        // A failed thread patch fails the RPC with git's stderr in its cause: Node's.
        Some((from, to)) => {
            patch(
                git,
                &plan.cwd,
                from,
                to,
                request.ignore_whitespace,
                exclude_paths,
                CHECKPOINT_DIFF_MAX_OUTPUT_BYTES,
            )
            .await??
        }
    };
    let repositories = match (&plan.repositories, &nested) {
        (Some(repositories), Some(nested)) => Some(
            repository_diffs(
                git,
                &repositories.scopes,
                nested,
                &plan.cwd,
                request.ignore_whitespace,
                CHECKPOINT_DIFF_MAX_OUTPUT_BYTES.saturating_sub(diff.len()),
            )
            .await?,
        ),
        _ => None,
    };
    Some(Ok(turn_diff_result(
        &request.thread_id,
        request.from_turn_count,
        request.to_turn_count,
        &diff,
        repositories,
    )))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::checkpoint_turn_range::checkpoint_ref_for_scope_ordinal;
    use pretty_assertions::assert_eq;
    use serde_json::json;
    use std::path::Path;
    use std::process::Command;

    fn git(cwd: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(args)
            .current_dir(cwd)
            .output()
            .expect("run git");
        assert!(output.status.success(), "git {args:?} failed");
        String::from_utf8(output.stdout)
            .expect("utf-8")
            .trim()
            .to_string()
    }

    /// A repository with HEAD `h1` (and `h2` after it) and checkpoint commits on top of them:
    /// `c0` (a.txt = "a"), `c1` (a.txt = "b") and `moved` (a.txt = "b", HEAD `h2`).
    struct Repo {
        _dir: tempfile::TempDir,
        cwd: String,
    }

    fn checkpoint(cwd: &Path, parent: &str, contents: &str, reference: &str) {
        std::fs::write(cwd.join("a.txt"), contents).expect("write a.txt");
        git(cwd, &["add", "a.txt"]);
        let tree = git(cwd, &["write-tree"]);
        let commit = git(
            cwd,
            &["commit-tree", &tree, "-p", parent, "-m", "checkpoint"],
        );
        git(cwd, &["update-ref", reference, &commit]);
    }

    fn repo() -> Repo {
        let dir = tempfile::tempdir().expect("tempdir");
        let cwd = dir.path();
        git(cwd, &["init", "-q", "-b", "main"]);
        git(cwd, &["config", "user.name", "T"]);
        git(cwd, &["config", "user.email", "t@example.test"]);
        git(cwd, &["config", "commit.gpgsign", "false"]);
        std::fs::write(cwd.join("a.txt"), "a\n").expect("write");
        git(cwd, &["add", "."]);
        git(cwd, &["commit", "-q", "-m", "h1"]);
        let h1 = git(cwd, &["rev-parse", "HEAD"]);
        checkpoint(
            cwd,
            &h1,
            "a\n",
            &checkpoint_ref_for_scope_ordinal("s-root", 0),
        );
        checkpoint(cwd, &h1, "a\n", "refs/t3/x/1");
        checkpoint(cwd, &h1, "b\n", "refs/t3/x/2");
        std::fs::write(cwd.join("a.txt"), "a\n").expect("reset");
        git(cwd, &["add", "a.txt"]);
        git(cwd, &["commit", "-q", "--allow-empty", "-m", "h2"]);
        let h2 = git(cwd, &["rev-parse", "HEAD"]);
        checkpoint(cwd, &h2, "b\n", "refs/t3/x/3");
        Repo {
            cwd: cwd.to_string_lossy().into_owned(),
            _dir: dir,
        }
    }

    fn database(cwd: &str, extra: &str) -> Connection {
        let connection = Connection::open_in_memory().expect("open");
        let scope = json!({ "cwd": cwd }).to_string();
        connection
            .execute_batch(&format!(
                r#"CREATE TABLE orchestration_v2_projection_threads (thread_id TEXT PRIMARY KEY, project_id TEXT NOT NULL, title TEXT NOT NULL, default_provider TEXT NOT NULL, runtime_mode TEXT NOT NULL, interaction_mode TEXT NOT NULL, active_provider_thread_id TEXT, created_at TEXT NOT NULL, updated_at TEXT NOT NULL, archived_at TEXT, deleted_at TEXT, payload_json TEXT NOT NULL, provider_instance_id TEXT);
CREATE TABLE orchestration_v2_projection_runs (run_id TEXT PRIMARY KEY, thread_id TEXT NOT NULL, ordinal INTEGER NOT NULL, provider TEXT NOT NULL, provider_thread_id TEXT, status TEXT NOT NULL, requested_at TEXT NOT NULL, completed_at TEXT, payload_json TEXT NOT NULL, provider_instance_id TEXT);
CREATE TABLE orchestration_v2_projection_checkpoint_scopes (scope_id TEXT PRIMARY KEY, thread_id TEXT NOT NULL, run_id TEXT, node_id TEXT NOT NULL, parent_scope_id TEXT, provider_thread_id TEXT, kind TEXT NOT NULL, ordinal_within_parent INTEGER NOT NULL, advances_app_run_count INTEGER NOT NULL, created_at TEXT NOT NULL, payload_json TEXT NOT NULL);
CREATE TABLE orchestration_v2_projection_checkpoints (checkpoint_id TEXT PRIMARY KEY, thread_id TEXT NOT NULL, scope_id TEXT NOT NULL, run_id TEXT, node_id TEXT NOT NULL, parent_checkpoint_id TEXT, ordinal_within_scope INTEGER NOT NULL, app_run_ordinal INTEGER, status TEXT NOT NULL, captured_at TEXT NOT NULL, payload_json TEXT NOT NULL);
CREATE TABLE orchestration_v2_legacy_imports (thread_id TEXT PRIMARY KEY, transcript_imported_at TEXT);
INSERT INTO orchestration_v2_projection_threads VALUES ('t1','p1','T','codex','full-access','default',NULL,'2026-01-01T00:00:00.000Z','2026-01-01T00:00:00.000Z',NULL,NULL,'{{}}',NULL);
INSERT INTO orchestration_v2_projection_runs VALUES ('r1','t1',1,'codex',NULL,'completed','2026-01-01T00:00:00.000Z',NULL,'{{}}',NULL);
INSERT INTO orchestration_v2_projection_runs VALUES ('r2','t1',2,'codex',NULL,'completed','2026-01-01T00:00:00.000Z',NULL,'{{}}',NULL);
INSERT INTO orchestration_v2_projection_runs VALUES ('r3','t1',3,'codex',NULL,'completed','2026-01-01T00:00:00.000Z',NULL,'{{}}',NULL);
INSERT INTO orchestration_v2_projection_runs VALUES ('r4','t1',4,'codex',NULL,'completed','2026-01-01T00:00:00.000Z',NULL,'{{}}',NULL);
INSERT INTO orchestration_v2_projection_checkpoint_scopes VALUES ('s-root','t1','r1','n1',NULL,NULL,'root_run',0,1,'2026-01-01T00:00:00.000Z','{scope}');
INSERT INTO orchestration_v2_projection_checkpoints VALUES ('c1','t1','s-root','r1','n1',NULL,1,1,'ready','2026-01-01T00:00:00.000Z','{{"ref":"refs/t3/x/1"}}');
INSERT INTO orchestration_v2_projection_checkpoints VALUES ('c2','t1','s-root','r2','n1',NULL,2,2,'ready','2026-01-01T00:00:00.000Z','{{"ref":"refs/t3/x/2"}}');
INSERT INTO orchestration_v2_projection_checkpoints VALUES ('c3','t1','s-root','r3','n1',NULL,3,3,'ready','2026-01-01T00:00:00.000Z','{{"ref":"refs/t3/x/3"}}');
INSERT INTO orchestration_v2_projection_checkpoints VALUES ('c4','t1','s-root','r4','n1',NULL,4,4,'missing','2026-01-01T00:00:00.000Z','{{"ref":"refs/t3/x/4"}}');
{extra}"#
            ))
            .expect("fixture");
        connection
    }

    fn turn(from: i64, to: i64) -> Request {
        Request::turn(&json!({ "threadId": "t1", "fromTurnCount": from, "toTurnCount": to }))
            .expect("request")
    }

    async fn answer_for(
        connection: &Connection,
        request: &Request,
    ) -> Option<Result<Value, Value>> {
        let plan = plan(connection, request)?;
        answer("git", request, plan).await
    }

    const PATCH: &str = "diff --git a/a.txt b/a.txt\n";

    #[tokio::test]
    async fn answers_a_turn_patch_when_head_did_not_move() {
        let repo = repo();
        let connection = database(&repo.cwd, "");
        let result = answer_for(&connection, &turn(1, 2))
            .await
            .expect("answered")
            .expect("ok");
        let diff = result["diff"].as_str().expect("diff").to_string();
        assert!(diff.starts_with(PATCH), "{diff}");
        assert!(diff.contains("\n-a\n+b\n"), "{diff}");
        assert_eq!(
            result,
            json!({ "fromTurnCount": 1, "toTurnCount": 2, "threadId": "t1", "diff": diff })
        );

        // The full thread diff starts at the root scope's ordinal-0 ref.
        let full =
            Request::full_thread(&json!({ "threadId": "t1", "toTurnCount": 2 })).expect("request");
        let result = answer_for(&connection, &full)
            .await
            .expect("answered")
            .expect("ok");
        assert_eq!(result["diff"], diff);
        assert_eq!(result["fromTurnCount"], 0);

        // Without --ignore-all-space the same content change gives the same patch.
        let mut no_ignore = turn(1, 2);
        no_ignore.ignore_whitespace = false;
        let result = answer_for(&connection, &no_ignore)
            .await
            .expect("answered")
            .expect("ok");
        assert_eq!(result["diff"], diff);
    }

    #[tokio::test]
    async fn answers_when_head_moved_during_the_range() {
        // HEAD moved by an empty local commit: the range changes nothing.
        let repo = repo();
        let connection = database(&repo.cwd, "");
        assert_eq!(
            answer_for(&connection, &turn(2, 3)).await,
            Some(Ok(
                json!({ "fromTurnCount": 2, "toTurnCount": 3, "threadId": "t1", "diff": "" })
            ))
        );

        // A pull brought `up.txt` during the turn: Node's patch keeps only the turn's files.
        use crate::turn_diff_authored::tests::{FROM, TO, scenario};
        let dir = tempfile::tempdir().expect("tempdir");
        let work = scenario(dir.path(), "imported");
        let connection = database(
            &work.to_string_lossy(),
            &format!(
                r#"UPDATE orchestration_v2_projection_checkpoints SET payload_json = '{{"ref":"{FROM}"}}' WHERE checkpoint_id = 'c1';
UPDATE orchestration_v2_projection_checkpoints SET payload_json = '{{"ref":"{TO}"}}' WHERE checkpoint_id = 'c2';"#
            ),
        );
        // Node's `diffCheckpoints` with `filePaths: ["mine.txt", "wip.txt"]` on this scenario.
        let node = "diff --git a/mine.txt b/mine.txt\nnew file mode 100644\nindex 0000000..351be5b\n--- /dev/null\n+++ b/mine.txt\n@@ -0,0 +1 @@\n+mine\ndiff --git a/wip.txt b/wip.txt\nnew file mode 100644\nindex 0000000..e712304\n--- /dev/null\n+++ b/wip.txt\n@@ -0,0 +1 @@\n+wip\n";
        assert_eq!(
            answer_for(&connection, &turn(1, 2)).await,
            Some(Ok(
                json!({ "fromTurnCount": 1, "toTurnCount": 2, "threadId": "t1", "diff": node })
            ))
        );
    }

    #[tokio::test]
    async fn answers_empty_ranges_missing_checkpoints_and_range_errors() {
        let repo = repo();
        let connection = database(&repo.cwd, "");
        assert_eq!(
            answer_for(&connection, &turn(2, 2)).await,
            Some(Ok(
                json!({ "fromTurnCount": 2, "toTurnCount": 2, "threadId": "t1", "diff": "" })
            ))
        );
        let zero = Request::full_thread(&json!({ "threadId": "gone", "toTurnCount": 0 }))
            .expect("request");
        assert_eq!(
            answer_for(&connection, &zero).await,
            Some(Ok(
                json!({ "fromTurnCount": 0, "toTurnCount": 0, "threadId": "gone", "diff": "" })
            ))
        );
        assert_eq!(
            answer_for(&connection, &turn(3, 4)).await,
            Some(Ok(
                json!({ "fromTurnCount": 3, "toTurnCount": 4, "threadId": "t1", "diff": "" })
            ))
        );
        assert_eq!(
            answer_for(&connection, &turn(1, 9)).await,
            Some(Err(json!({
                "_tag": "OrchestrationGetTurnDiffError",
                "message": "Failed to load turn diff",
                "cause": {
                    "name": "CheckpointTurnRangeUnavailableError",
                    "message": "Checkpoint unavailable for thread t1 turn 9: Turn diff range exceeds current turn count: requested 9, current 4."
                }
            })))
        );
        let missing = Request::full_thread(&json!({ "threadId": "nope", "toTurnCount": 1 }))
            .expect("request");
        assert_eq!(
            answer_for(&connection, &missing).await,
            Some(Err(json!({
                "_tag": "OrchestrationGetFullThreadDiffError",
                "message": "Failed to load full thread diff",
                "cause": {
                    "name": "CheckpointThreadNotFoundError",
                    "message": "Checkpoint invariant violation in CheckpointDiffQuery.getTurnDiff: Thread 'nope' not found."
                }
            })))
        );
    }

    #[tokio::test]
    async fn hands_back_repositories_legacy_imports_and_failed_patches() {
        let repo = repo();
        let pending = database(
            &repo.cwd,
            "INSERT INTO orchestration_v2_legacy_imports VALUES ('t1', NULL);",
        );
        assert_eq!(plan(&pending, &turn(1, 2)), None);

        // A tracked repository whose folder `path.resolve` would read from the process cwd.
        let tracked = database(
            &repo.cwd,
            r#"INSERT INTO orchestration_v2_projection_checkpoint_scopes VALUES ('s-repo','t1',NULL,'n1',NULL,NULL,'manual',1,0,'2026-01-01T00:00:00.000Z','{"cwd":"w/api","repositoryPath":"w/api"}');
INSERT INTO orchestration_v2_projection_checkpoints VALUES ('k1','t1','s-repo',NULL,'n1',NULL,1,NULL,'ready','2026-01-01T00:00:00.000Z','{"ref":"refs/t3/repo/1"}');"#,
        );
        let tracked_plan = plan(&tracked, &turn(1, 2)).expect("planned");
        assert_eq!(answer("git", &turn(1, 2), tracked_plan).await, None);

        // The checkpoint ref is gone: git diff fails, which Node reports with git's stderr.
        let connection = database(&repo.cwd, "");
        git(Path::new(&repo.cwd), &["update-ref", "-d", "refs/t3/x/2"]);
        assert_eq!(answer_for(&connection, &turn(1, 2)).await, None);
    }

    /// The pathspecs of 500 such files are over `MAX_PATHSPEC_CHARS`, so the patch takes two runs.
    #[tokio::test]
    async fn preserves_an_exact_fit_filtered_patch_across_batches_without_a_marker() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cwd = dir.path();
        let h1 = init_repo(cwd);
        let base = git(cwd, &["write-tree"]);
        let base = git(cwd, &["commit-tree", &base, "-p", &h1, "-m", "checkpoint"]);
        git(cwd, &["update-ref", "refs/t3/x/1", &base]);
        // A pull after the baseline: a commit dated before it, which the patch must leave out.
        std::fs::write(cwd.join("upstream.ts"), "imported\n").expect("write");
        git(cwd, &["add", "upstream.ts"]);
        let imported = Command::new("git")
            .args(["commit", "-q", "-m", "imported"])
            .env("GIT_COMMITTER_DATE", "2000-01-01T00:00:00Z")
            .current_dir(cwd)
            .status()
            .expect("run git");
        assert!(imported.success());
        let own = cwd.join("source-folder-of-the-turns-own-modules");
        std::fs::create_dir(&own).expect("mkdir");
        for index in 0..500 {
            std::fs::write(own.join(format!("module-{index:04}.ts")), "é\n").expect("write");
        }
        git(cwd, &["add", "-A"]);
        let tree = git(cwd, &["write-tree"]);
        let after = git(
            cwd,
            &["commit-tree", &tree, "-p", "HEAD", "-m", "checkpoint"],
        );
        git(cwd, &["update-ref", "refs/t3/x/2", &after]);

        let folder = cwd.to_string_lossy();
        let patch_within = |max_bytes| {
            patch(
                "git",
                &folder,
                "refs/t3/x/1",
                "refs/t3/x/2",
                true,
                &[],
                max_bytes,
            )
        };
        let full = patch_within(CHECKPOINT_DIFF_MAX_OUTPUT_BYTES)
            .await
            .expect("answered")
            .expect("patch");
        assert_eq!(full.matches("diff --git ").count(), 500);
        assert!(!full.contains("upstream.ts"));
        assert_eq!(patch_within(full.len()).await, Some(Some(full.clone())));
        // One byte less overflows in the second batch: the marker fits in the budget.
        let cut = patch_within(full.len() - 1)
            .await
            .expect("answered")
            .expect("patch");
        assert!(cut.ends_with("\n\n[truncated]"));
        assert!(cut.len() < full.len());
    }

    /// Commits `files` as one tree (parent `parent`) and points `reference` at it.
    fn tree_commit(cwd: &Path, files: &[(&str, &str)], parent: &str, reference: &str) {
        let index = cwd.join(".git").join("ortres-test-index");
        let _ = std::fs::remove_file(&index);
        let run = |args: &[&str], stdin: Option<&str>| -> String {
            use std::io::Write;
            let mut child = Command::new("git")
                .args(args)
                .current_dir(cwd)
                .env("GIT_INDEX_FILE", &index)
                .env("GIT_AUTHOR_NAME", "T")
                .env("GIT_AUTHOR_EMAIL", "t@example.test")
                .env("GIT_COMMITTER_NAME", "T")
                .env("GIT_COMMITTER_EMAIL", "t@example.test")
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .spawn()
                .expect("spawn git");
            let mut input = child.stdin.take().expect("stdin");
            input
                .write_all(stdin.unwrap_or("").as_bytes())
                .expect("write stdin");
            drop(input);
            let output = child.wait_with_output().expect("git");
            assert!(output.status.success(), "git {args:?} failed");
            String::from_utf8(output.stdout)
                .expect("utf-8")
                .trim()
                .to_string()
        };
        for (path, contents) in files {
            let blob = run(&["hash-object", "-w", "--stdin"], Some(contents));
            run(
                &[
                    "update-index",
                    "--add",
                    "--cacheinfo",
                    &format!("100644,{blob},{path}"),
                ],
                None,
            );
        }
        let tree = run(&["write-tree"], None);
        let commit = run(
            &["commit-tree", &tree, "-p", parent, "-m", "checkpoint"],
            None,
        );
        run(&["update-ref", reference, &commit], None);
        let _ = std::fs::remove_file(&index);
    }

    /// A repository with one commit; returns its HEAD.
    fn init_repo(cwd: &Path) -> String {
        std::fs::create_dir_all(cwd).expect("mkdir");
        git(cwd, &["init", "-q", "-b", "main"]);
        git(cwd, &["config", "user.name", "T"]);
        git(cwd, &["config", "user.email", "t@example.test"]);
        git(cwd, &["config", "commit.gpgsign", "false"]);
        std::fs::write(cwd.join("README"), "r\n").expect("write");
        git(cwd, &["add", "README"]);
        git(cwd, &["commit", "-q", "-m", "h1"]);
        git(cwd, &["rev-parse", "HEAD"])
    }

    /// The tracked-repository scenario under `root` (`/`-separated): the thread folder `app` with
    /// the nested repository `app/api` (excluded from the thread patch), the submodule `app/sub`
    /// (kept), and the sibling repositories `lib` (unchanged) and `docs` (changed), plus a scope
    /// whose folder is gone. Returns Node's `ProjectionCheckpointContext` for it.
    pub(crate) fn tracked_scenario(root: &str) -> Value {
        let at = |relative: &str| format!("{root}/{relative}");
        let app = Path::new(root).join("app");
        let h1 = init_repo(&app);
        std::fs::write(
            app.join(".gitmodules"),
            "[submodule \"sub\"]\n\tpath = sub\n",
        )
        .expect("gitmodules");
        let root_zero = checkpoint_ref_for_scope_ordinal("s-root", 0);
        tree_commit(&app, &[("a.txt", "a\n")], &h1, &root_zero);
        tree_commit(&app, &[("a.txt", "a\n")], &h1, "refs/t3/x/1");
        tree_commit(
            &app,
            &[
                ("a.txt", "b\n"),
                ("api/stray.txt", "nested\n"),
                ("sub/mod.txt", "module\n"),
            ],
            &h1,
            "refs/t3/x/2",
        );
        for (name, before, after) in [
            ("app/api", "1\n", "2\n"),
            ("app/sub", "1\n", "2\n"),
            ("lib", "same\n", "same\n"),
            ("docs", "old\n", "new\n"),
        ] {
            let cwd = Path::new(root).join(name);
            let head = init_repo(&cwd);
            tree_commit(&cwd, &[("x.txt", before)], &head, "refs/t3/repo/1");
            tree_commit(&cwd, &[("x.txt", after)], &head, "refs/t3/repo/2");
        }
        let scope = |id: &str, run: Value, kind: &str, cwd: &str, label: Value, tracked: bool| {
            let mut scope = json!({ "id": id, "runId": run, "kind": kind, "cwd": at(cwd) });
            if !label.is_null() {
                scope["label"] = label;
            }
            if tracked {
                scope["repositoryPath"] = json!(at(cwd));
            }
            scope
        };
        let checkpoint = |scope: &str,
                          run: Value,
                          ordinal: i64,
                          app: Value,
                          status: &str,
                          r: &str| {
            json!({ "scopeId": scope, "runId": run, "ordinalWithinScope": ordinal, "appRunOrdinal": app, "status": status, "ref": r })
        };
        let mut checkpoints = Vec::new();
        for id in ["s-api", "s-docs", "s-gone", "s-lib"] {
            for ordinal in [1, 2] {
                checkpoints.push(checkpoint(
                    id,
                    Value::Null,
                    ordinal,
                    Value::Null,
                    "ready",
                    &format!("refs/t3/repo/{ordinal}"),
                ));
            }
        }
        for (ordinal, status) in [(1, "ready"), (2, "ready"), (3, "ready"), (4, "missing")] {
            checkpoints.push(checkpoint(
                "s-root",
                json!(format!("r{ordinal}")),
                ordinal,
                json!(ordinal),
                status,
                &format!("refs/t3/x/{ordinal}"),
            ));
        }
        // Only the second turn changed the submodule: no range.
        checkpoints.push(checkpoint(
            "s-sub",
            Value::Null,
            2,
            Value::Null,
            "ready",
            "refs/t3/repo/2",
        ));
        json!({
            "runs": (1..=4).map(|ordinal| json!({ "id": format!("r{ordinal}"), "ordinal": ordinal, "status": "completed" })).collect::<Vec<_>>(),
            "checkpointScopes": [
                scope("s-root", json!("r1"), "root_run", "app", Value::Null, false),
                scope("s-api", Value::Null, "manual", "app/api", Value::Null, true),
                scope("s-sub", Value::Null, "manual", "app/sub", json!("Sub"), true),
                scope("s-lib", Value::Null, "manual", "lib", json!("Lib"), true),
                scope("s-docs", Value::Null, "manual", "docs", json!("Docs"), true),
                scope("s-gone", Value::Null, "manual", "gone", Value::Null, true),
            ],
            "checkpoints": checkpoints,
        })
    }

    /// The database holding `projection` for thread `t1`.
    fn projection_database(projection: &Value) -> Connection {
        let connection = database("/unused", "");
        connection
            .execute_batch(
                "DELETE FROM orchestration_v2_projection_checkpoint_scopes;
                 DELETE FROM orchestration_v2_projection_checkpoints;",
            )
            .expect("clear");
        for (ordinal, scope) in projection["checkpointScopes"]
            .as_array()
            .expect("scopes")
            .iter()
            .enumerate()
        {
            let mut payload = json!({ "cwd": scope["cwd"] });
            for key in ["label", "repositoryPath"] {
                if let Some(value) = scope.get(key) {
                    payload[key] = value.clone();
                }
            }
            connection
                .execute(
                    "INSERT INTO orchestration_v2_projection_checkpoint_scopes VALUES (?1,'t1',?2,'n1',NULL,NULL,?3,?4,0,'2026-01-01T00:00:00.000Z',?5)",
                    rusqlite::params![
                        scope["id"].as_str(),
                        scope["runId"].as_str(),
                        scope["kind"].as_str(),
                        i64::try_from(ordinal).expect("ordinal"),
                        payload.to_string()
                    ],
                )
                .expect("scope");
        }
        for (index, checkpoint) in projection["checkpoints"]
            .as_array()
            .expect("checkpoints")
            .iter()
            .enumerate()
        {
            connection
                .execute(
                    "INSERT INTO orchestration_v2_projection_checkpoints VALUES (?1,'t1',?2,?3,'n1',NULL,?4,?5,?6,'2026-01-01T00:00:00.000Z',?7)",
                    rusqlite::params![
                        format!("k{index}"),
                        checkpoint["scopeId"].as_str(),
                        checkpoint["runId"].as_str(),
                        checkpoint["ordinalWithinScope"].as_i64(),
                        checkpoint["appRunOrdinal"].as_i64(),
                        checkpoint["status"].as_str(),
                        json!({ "ref": checkpoint["ref"] }).to_string()
                    ],
                )
                .expect("checkpoint");
        }
        connection
    }

    /// The requests `record.mts` also sends to Node, in the same order.
    fn tracked_requests() -> Vec<(String, Request)> {
        vec![
            ("turn 1..2".to_string(), turn(1, 2)),
            (
                "full thread to 2".to_string(),
                Request::full_thread(&json!({ "threadId": "t1", "toTurnCount": 2 }))
                    .expect("request"),
            ),
            ("turn 3..4 (missing)".to_string(), turn(3, 4)),
        ]
    }

    fn scenario_root(dir: &Path) -> String {
        ortres_fs::read_file::node_realpath(&dir.to_string_lossy())
            .expect("realpath")
            .replace('\\', "/")
    }

    #[tokio::test]
    async fn answers_tracked_repositories_like_node() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = scenario_root(dir.path());
        let projection = tracked_scenario(&root);
        let connection = projection_database(&projection);
        let node = include_str!(
            "../../../fixtures/golden/checkpoint.getTurnDiff.repositories/node.ndjson"
        );
        let expected: Vec<Value> = node
            .lines()
            .map(|line| serde_json::from_str(line).expect("golden line"))
            .collect();
        let escaped_root = serde_json::to_string(&root).expect("root");
        let escaped_root = &escaped_root[1..escaped_root.len() - 1];
        let mut actual = Vec::new();
        for (name, request) in tracked_requests() {
            let result = answer_for(&connection, &request)
                .await
                .expect("answered")
                .expect("ok");
            let text = result.to_string().replace(escaped_root, "<root>");
            actual.push(json!({ "name": name, "result": serde_json::from_str::<Value>(&text).expect("json") }));
        }
        assert_eq!(actual, expected);
    }

    #[tokio::test]
    async fn repositories_share_the_byte_budget() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = scenario_root(dir.path());
        let projection = tracked_scenario(&root);
        let connection = projection_database(&projection);
        let diff_plan = match plan(&connection, &turn(1, 2)) {
            Some(Plan::Diff(diff_plan)) => Some(diff_plan),
            _ => None,
        }
        .expect("a diff plan");
        let cwd = diff_plan.cwd.clone();
        let repositories = diff_plan.repositories.expect("repositories");
        let nested = nested_scope_paths(&repositories.nested_scopes).expect("nested");
        let diffs = |max_bytes: usize| {
            let (repositories, nested, cwd) = (&repositories, &nested, &cwd);
            async move {
                repository_diffs("git", &repositories.scopes, nested, cwd, true, max_bytes)
                    .await
                    .expect("answered")
                    .into_iter()
                    .map(|repository| repository["diff"].as_str().expect("diff").to_string())
                    .collect::<Vec<_>>()
            }
        };
        let full = diffs(CHECKPOINT_DIFF_MAX_OUTPUT_BYTES).await;
        assert_eq!(full.len(), 2);
        // The first patch takes the whole budget; the second gets 0 bytes, and Node's
        // `patchBetween(comparison, 0)` still reports the marker alone.
        let first = full[0].len();
        let tight = diffs(first).await;
        assert_eq!(tight, vec![full[0].clone(), "\n\n[truncated]".to_string()]);
        let tiny = diffs(4).await;
        assert_eq!(
            tiny,
            vec!["\n\n[truncated]".to_string(), "\n\n[truncated]".to_string()]
        );
    }

    /// The cases of `orchestration.getTurnDiff/`, recorded from a running Node server.
    #[tokio::test]
    async fn answers_like_node_for_every_recorded_case() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = scenario_root(dir.path());
        let connection = projection_database(&tracked_scenario(&root));
        let cases: Vec<Value> = serde_json::from_str(include_str!(
            "../../../fixtures/golden/orchestration.getTurnDiff/cases.json"
        ))
        .expect("cases");
        let node = include_str!("../../../fixtures/golden/orchestration.getTurnDiff/node.ndjson");
        let expected: Vec<Value> = node
            .lines()
            .map(|line| serde_json::from_str(line).expect("golden line"))
            .collect();
        assert_eq!(cases.len(), expected.len());
        let escaped_root = serde_json::to_string(&root).expect("root");
        let escaped_root = &escaped_root[1..escaped_root.len() - 1];
        for (case, expected) in cases.iter().zip(expected) {
            let payload = &case["payload"];
            let request = if case["method"] == "orchestration.getFullThreadDiff" {
                assert!(is_valid_full_thread_diff_input(payload));
                Request::full_thread(payload)
            } else {
                assert!(is_valid_turn_diff_input(payload));
                Request::turn(payload)
            }
            .expect("request");
            let exit = match answer_for(&connection, &request).await.expect("answered") {
                Ok(value) => json!({ "ok": value }),
                Err(error) => {
                    json!({ "err": { "_id": "Cause", "reasons": [{ "_tag": "Fail", "error": error }] } })
                }
            };
            let text = exit.to_string().replace(escaped_root, "<root>");
            let actual: Value = serde_json::from_str(&text).expect("json");
            assert_eq!(actual, expected["exit"], "{}", case["name"]);
        }
    }

    /// Builds the tracked scenario in `ORTRES_TRACKED_RECORD_DIR` and writes `projection.json`
    /// for `record.mts`.
    #[test]
    #[ignore = "recording helper"]
    fn build_tracked_scenario_for_recording() {
        let dir = std::env::var("ORTRES_TRACKED_RECORD_DIR").expect("ORTRES_TRACKED_RECORD_DIR");
        std::fs::create_dir_all(&dir).expect("mkdir");
        let root = scenario_root(Path::new(&dir));
        let projection = tracked_scenario(&root);
        let requests: Vec<Value> = tracked_requests()
            .into_iter()
            .map(|(name, request)| {
                json!({
                    "name": name,
                    "fullThread": request.full_thread,
                    "fromTurnCount": request.from_turn_count,
                    "toTurnCount": request.to_turn_count,
                })
            })
            .collect();
        std::fs::write(
            Path::new(&dir).join("projection.json"),
            json!({ "root": root, "projection": projection, "requests": requests }).to_string(),
        )
        .expect("write projection");
    }

    #[test]
    fn validates_payloads_like_the_contract() {
        assert!(is_valid_turn_diff_input(
            &json!({ "threadId": "t", "fromTurnCount": 0, "toTurnCount": 1 })
        ));
        assert!(!is_valid_turn_diff_input(
            &json!({ "threadId": "t", "fromTurnCount": 2, "toTurnCount": 1 })
        ));
        assert!(!is_valid_turn_diff_input(
            &json!({ "threadId": " t", "fromTurnCount": 0, "toTurnCount": 1 })
        ));
        assert!(!is_valid_turn_diff_input(
            &json!({ "threadId": "t", "fromTurnCount": -1, "toTurnCount": 1 })
        ));
        assert!(!is_valid_turn_diff_input(&json!({
            "threadId": "t", "fromTurnCount": 0, "toTurnCount": 1, "ignoreWhitespace": "no"
        })));
        assert!(is_valid_full_thread_diff_input(
            &json!({ "threadId": "t", "toTurnCount": 0, "ignoreWhitespace": false })
        ));
        assert!(!is_valid_full_thread_diff_input(
            &json!({ "threadId": "t" })
        ));
    }
}
