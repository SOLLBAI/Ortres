//! `orchestration.getTurnDiff` and `orchestration.getFullThreadDiff` (`CheckpointDiffQuery.ts`),
//! joined from P16 (`checkpoint_diff`), S18 (`checkpoint_context`), S19
//! (`checkpoint_turn_range`) and S20 (`checkpoint_authored_paths`).
//!
//! Every git run here only reads, so `None` (Node answers) is safe at any point. Rust answers:
//!
//! - the empty ranges and every range error, read from the database alone;
//! - a thread without tracked repositories (no scope has a `repositoryPath`) whose to-checkpoint
//!   is `missing` (the empty patch);
//! - a thread without tracked repositories: `patchBetween` with `retainedFilePaths` (the full
//!   `listAuthoredPaths` flow in `turn_diff_authored`, the numstat filter and path batches).
//!
//! Node answers the rest: tracked repositories (`nestedScopePaths`, `repositoryDiffs`), a pending
//! legacy transcript import (a write), a file list Rust cannot sort with Node's English collator,
//! a failing thread patch, and any git run that times out or cannot start.

use std::time::Duration;

use rusqlite::Connection;
use serde_json::Value;

use crate::checkpoint_context::read_checkpoint_context;
use crate::checkpoint_diff::{
    PatchBudget, batch_file_paths, diff_args, parse_turn_start, turn_diff_result, turn_start_args,
};
use crate::checkpoint_turn_range::{TurnRange, TurnRangeError, error_json, select_turn_range};
use crate::methods::is_untrimmed;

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
    /// One patch of the thread folder between two checkpoints.
    Patch {
        cwd: String,
        from_checkpoint_ref: String,
        to_checkpoint_ref: String,
    },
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
    // Tracked repositories need `nestedScopePaths` and `repositoryDiffs`: Node's.
    if context
        .checkpoint_scopes
        .iter()
        .any(|scope| scope.repository_path.is_some())
    {
        return None;
    }
    let plan = match select_turn_range(&context, request.from_turn_count, request.to_turn_count) {
        Ok(TurnRange::Empty) => return Some(Plan::Answer(request.empty())),
        Ok(TurnRange::Plan(plan)) => plan,
        Err(range_error) => return error(range_error),
    };
    if plan.nested_scopes.is_some() {
        return None;
    }
    match plan.from_checkpoint_ref {
        // The to-checkpoint is `missing`: the thread folder is not a Git repository.
        None => Some(Plan::Answer(request.empty())),
        Some(from_checkpoint_ref) => Some(Plan::Patch {
            cwd: plan.to_scope_cwd,
            from_checkpoint_ref,
            to_checkpoint_ref: plan.to_checkpoint_ref,
        }),
    }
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

/// `resolveTurnStart`.
async fn resolve_turn_start(git: &str, cwd: &str, from: &str, to: &str) -> Option<String> {
    let (code, stdout, _) = run(
        git,
        cwd,
        &turn_start_args(from, to),
        DEFAULT_MAX_OUTPUT_BYTES,
    )
    .await?;
    Some(parse_turn_start(code, &stdout, from))
}

/// The thread folder's patch (`patchBetween`), or `None` for Node.
async fn patch(
    git: &str,
    cwd: &str,
    from: &str,
    to: &str,
    ignore_whitespace: bool,
) -> Option<String> {
    let turn_start = resolve_turn_start(git, cwd, from, to).await?;
    let retained =
        crate::turn_diff_authored::retained_files(git, cwd, &turn_start, to, ignore_whitespace)
            .await?;
    let batches: Vec<Option<Vec<String>>> = match retained {
        None => vec![None],
        Some(files) => batch_file_paths(&files).into_iter().map(Some).collect(),
    };
    let mut budget = PatchBudget::new(CHECKPOINT_DIFF_MAX_OUTPUT_BYTES);
    for file_paths in batches {
        let args = diff_args(
            &turn_start,
            to,
            false,
            ignore_whitespace,
            file_paths.as_deref(),
            &[],
        )?;
        let (code, stdout, _) = run(git, cwd, &args, budget.next_max_output_bytes()).await?;
        if code != 0 {
            // A failed thread patch fails the RPC with git's stderr in its cause: Node's.
            return None;
        }
        if !budget.push(&stdout) {
            break;
        }
    }
    Some(budget.into_diff())
}

/// The answer for `request`: `Ok` result, `Err` typed error, `None` for Node.
pub async fn answer(git: &str, request: &Request, plan: Plan) -> Option<Result<Value, Value>> {
    match plan {
        Plan::Answer(value) => Some(Ok(value)),
        Plan::Error(error) => Some(Err(error)),
        Plan::Patch {
            cwd,
            from_checkpoint_ref,
            to_checkpoint_ref,
        } => {
            let diff = patch(
                git,
                &cwd,
                &from_checkpoint_ref,
                &to_checkpoint_ref,
                request.ignore_whitespace,
            )
            .await?;
            Some(Ok(turn_diff_result(
                &request.thread_id,
                request.from_turn_count,
                request.to_turn_count,
                &diff,
                None,
            )))
        }
    }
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

        let tracked = database(
            &repo.cwd,
            r#"INSERT INTO orchestration_v2_projection_checkpoint_scopes VALUES ('s-repo','t1',NULL,'n1',NULL,NULL,'manual',1,0,'2026-01-01T00:00:00.000Z','{"cwd":"/w/api","repositoryPath":"/w/api"}');"#,
        );
        assert_eq!(plan(&tracked, &turn(1, 2)), None);

        // The checkpoint ref is gone: git diff fails, which Node reports with git's stderr.
        let connection = database(&repo.cwd, "");
        git(Path::new(&repo.cwd), &["update-ref", "-d", "refs/t3/x/2"]);
        assert_eq!(answer_for(&connection, &turn(1, 2)).await, None);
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
