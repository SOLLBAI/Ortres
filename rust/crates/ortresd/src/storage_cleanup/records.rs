//! The database rows and checkpoint refs of deleted threads.

use std::collections::{HashMap, HashSet};

use ortres_fs::read_file::node_realpath;
use ortres_orchestration::sql_client::SqlClient;
use ortres_shared::js_text::js_trim;
use ortres_store::payload_scalars::format_iso_millis;
use rusqlite::params;
use serde_json::Value;

const DAY_MS: i64 = 24 * 60 * 60 * 1000;

use super::inputs::StorageCleanupInputs;
use super::{CleanupError, DELETED_THREAD_TITLE};
use crate::auth_utils::base64_url_encode;
use crate::checkpoint_turn_range::checkpoint_ref_for_scope_ordinal;
use crate::git_execute::GitRun;
use crate::project::project_service::blocking;

fn failed(error: impl std::fmt::Display) -> CleanupError {
    CleanupError::Failed(error.to_string())
}

/// `cleanDeletedThreadHarnessState`. Every statement runs on its own.
pub async fn clean_deleted_thread_harness_state(
    sql: &SqlClient,
    inputs: &dyn StorageCleanupInputs,
) -> Result<(), CleanupError> {
    sql.run(|connection| {
        connection.execute(
            "
      DELETE FROM orchestration_v2_projection_provider_session_bindings
      WHERE thread_id IN (
        SELECT thread_id FROM orchestration_v2_projection_threads WHERE deleted_at IS NOT NULL
      )
    ",
            [],
        )
    })
    .await
    .map_err(failed)?;
    let orphaned_sessions = sql
        .run(|connection| {
            connection
                .prepare(
                    "
      SELECT session.provider_session_id AS \"providerSessionId\"
      FROM orchestration_v2_projection_provider_sessions AS session
      WHERE session.thread_id IN (
        SELECT thread_id FROM orchestration_v2_projection_threads WHERE deleted_at IS NOT NULL
      )
      AND NOT EXISTS (
        SELECT 1 FROM orchestration_v2_projection_provider_session_bindings AS binding
        WHERE binding.provider_session_id = session.provider_session_id
      )
    ",
                )?
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()
        })
        .await
        .map_err(failed)?;
    for provider_session_id in orphaned_sessions {
        // A failed detach can leave a live process; its row keeps the worktree protected.
        if inputs.is_live(&provider_session_id).await {
            continue;
        }
        sql.run(|connection| {
            connection.execute(
                "
        DELETE FROM orchestration_v2_projection_provider_sessions
        WHERE provider_session_id = ?
      ",
                [&provider_session_id],
            )
        })
        .await
        .map_err(failed)?;
    }
    for statement in [
        "
      DELETE FROM provider_session_runtime
      WHERE thread_id IN (
        SELECT thread_id FROM orchestration_v2_projection_threads WHERE deleted_at IS NOT NULL
      )
    ",
        "
      DELETE FROM projection_thread_sessions
      WHERE thread_id IN (
        SELECT thread_id FROM orchestration_v2_projection_threads WHERE deleted_at IS NOT NULL
      )
    ",
    ] {
        sql.run(|connection| connection.execute(statement, []))
            .await
            .map_err(failed)?;
    }
    Ok(())
}

const PURGEABLE_TABLES: [&str; 13] = [
    "orchestration_v2_projection_messages",
    "orchestration_v2_projection_turn_items",
    "orchestration_v2_turn_item_positions",
    "orchestration_v2_projection_turn_item_counts",
    "orchestration_v2_projection_nodes",
    "orchestration_v2_projection_plans",
    "orchestration_v2_projection_runtime_requests",
    "orchestration_v2_projection_context_handoffs",
    "orchestration_v2_projection_runs",
    "orchestration_v2_projection_run_attempts",
    "orchestration_v2_projection_subagents",
    "mcp_app_model_context",
    "projection_thread_messages",
];

fn purgeable(placeholder: Option<&str>) -> String {
    let filter = placeholder
        .map(|placeholder| format!(" AND t.thread_id = {placeholder}"))
        .unwrap_or_default();
    format!(
        "
        WITH RECURSIVE retained(thread_id) AS (
          SELECT thread_id FROM orchestration_v2_projection_threads WHERE deleted_at IS NULL
          UNION
          SELECT json_extract(t.payload_json, '$.forkedFrom.threadId')
          FROM orchestration_v2_projection_threads t
          JOIN retained ON retained.thread_id = t.thread_id
          WHERE json_extract(t.payload_json, '$.forkedFrom.threadId') IS NOT NULL
        )
        SELECT t.thread_id FROM orchestration_v2_projection_threads t
        WHERE t.deleted_at IS NOT NULL
          AND NOT EXISTS (SELECT 1 FROM retained WHERE retained.thread_id = t.thread_id)
          AND NOT EXISTS (
            SELECT 1 FROM orchestration_v2_effect_outbox e
            WHERE e.thread_id = t.thread_id AND e.status IN ('pending', 'running')
          ){filter}
      "
    )
}

const TOOL_OUTPUT_BATCH: i64 = 500;
const TOOL_OUTPUT_RETENTION_KEYS: [&str; 9] = [
    "toolCallsAfterDays",
    "toolCallItemsAfterDays",
    "toolOutputAfterDays",
    "toolOutputsAfterDays",
    "oldToolCallsAfterDays",
    "toolItemsAfterDays",
    "stepsAfterDays",
    "finishedToolCallsAfterDays",
    "toolCallOutputAfterDays",
];

fn tool_output_retention_days(
    settings: &ortres_shared::server_settings::ServerSettings,
) -> Option<i64> {
    let cleanup = settings.get("storageCleanup");
    let configured = TOOL_OUTPUT_RETENTION_KEYS
        .iter()
        .find_map(|key| {
            cleanup
                .and_then(|value| value.get(*key))
                .and_then(Value::as_i64)
        })
        .or_else(|| {
            TOOL_OUTPUT_RETENTION_KEYS
                .iter()
                .find_map(|key| settings.get(*key).and_then(Value::as_i64))
        });
    if let Some(days) = configured {
        return (days > 0).then_some(days);
    }
    cleanup
        .and_then(|value| value.get("deleteOldToolCalls"))
        .and_then(Value::as_bool)
        .or_else(|| settings.get("deleteOldToolCalls").and_then(Value::as_bool))
        .filter(|enabled| *enabled)
        .map(|_| 30)
}

/// Removes the output of tool calls in finished runs older than the retention setting, in batches,
/// keeping the calls and messages so forks that show inherited history still load. The item says
/// its output was omitted so the timeline shows the detail was removed.
pub async fn expire_old_tool_outputs(
    sql: &SqlClient,
    inputs: &dyn StorageCleanupInputs,
    now: i64,
) -> Result<(), CleanupError> {
    let settings = inputs.get_settings().await?;
    let Some(days) = tool_output_retention_days(&settings) else {
        return Ok(());
    };
    let cutoff = format_iso_millis(now.saturating_sub(days.saturating_mul(DAY_MS)));
    let mut expired = 0usize;
    loop {
        let updated = sql
            .run(|connection| {
                connection.execute(
                    "
        UPDATE orchestration_v2_projection_turn_items
        SET payload_json = json_set(
          json_remove(payload_json, '$.output'),
          '$.outputOmitted', json('true')
        )
        WHERE turn_item_id IN (
          SELECT item.turn_item_id
          FROM orchestration_v2_projection_turn_items AS item
          JOIN orchestration_v2_projection_runs AS run ON run.run_id = item.run_id
          WHERE item.type IN ('command_execution', 'dynamic_tool')
            AND item.run_id IS NOT NULL
            AND json_valid(item.payload_json) = 1
            AND json_type(item.payload_json, '$.output') IS NOT NULL
            AND coalesce(json_extract(item.payload_json, '$.outputOmitted'), 0) != 1
            AND coalesce(run.completed_at, item.updated_at) < ?1
            AND run.status IN ('completed', 'failed', 'cancelled', 'rolled_back', 'interrupted')
          ORDER BY item.turn_item_id
          LIMIT ?2
        )
      ",
                    params![cutoff, TOOL_OUTPUT_BATCH],
                )
            })
            .await
            .map_err(failed)?;
        expired += updated;
        if updated < TOOL_OUTPUT_BATCH as usize {
            break;
        }
    }
    if expired > 0 {
        sql.run(|connection| {
            let auto_vacuum =
                connection.query_row("PRAGMA auto_vacuum", [], |row| row.get::<_, i64>(0))?;
            if auto_vacuum == 2 {
                connection.execute("PRAGMA incremental_vacuum", [])?;
            }
            Ok::<(), rusqlite::Error>(())
        })
        .await
        .map_err(failed)?;
    }
    Ok(())
}

/// `cleanThreadRecords`, for the process that owns the threads.
pub async fn clean_thread_records(
    sql: &SqlClient,
    inputs: &dyn StorageCleanupInputs,
) -> Result<(), CleanupError> {
    if let Err(error) = clean_deleted_thread_harness_state(sql, inputs).await {
        tracing::warn!(%error, "deleted thread harness cleanup failed");
    }
    purge_deleted_thread_content(sql).await
}

/// `purgeDeletedThreadContent`.
pub async fn purge_deleted_thread_content(sql: &SqlClient) -> Result<(), CleanupError> {
    purge_deleted_thread_content_where(sql, None).await
}

/// `purgeDeletedThread`: purges a deleted thread that no live fork still shows.
pub async fn purge_deleted_thread_content_for(
    sql: &SqlClient,
    thread_id: &str,
) -> Result<(), CleanupError> {
    purge_deleted_thread_content_where(sql, Some(thread_id)).await
}

async fn purge_deleted_thread_content_where(
    sql: &SqlClient,
    thread_id: Option<&str>,
) -> Result<(), CleanupError> {
    // Each statement is safe to repeat; the title changes last, so a failed sweep retries.
    let purgeable_sql = purgeable(thread_id.map(|_| "?1"));
    for table in PURGEABLE_TABLES {
        let statement = format!("DELETE FROM {table} WHERE thread_id IN ({purgeable_sql})");
        sql.run(|connection| match thread_id {
            Some(id) => connection.execute(&statement, [id]),
            None => connection.execute(&statement, []),
        })
        .await
        .map_err(failed)?;
    }
    let purgeable_sql = purgeable(thread_id.map(|_| "?2"));
    let statement = format!(
        "
        UPDATE orchestration_v2_projection_threads
        SET title = ?1,
          payload_json = json_set(payload_json, '$.title', ?1)
        WHERE thread_id IN ({purgeable_sql}) AND title IS NOT ?1
      "
    );
    sql.run(|connection| match thread_id {
        Some(id) => connection.execute(&statement, params![DELETED_THREAD_TITLE, id]),
        None => connection.execute(&statement, params![DELETED_THREAD_TITLE]),
    })
    .await
    .map_err(failed)?;
    Ok(())
}

struct CheckpointRow {
    thread_id: String,
    worktree_path: Option<String>,
    workspace_root: Option<String>,
    scope_id: Option<String>,
    cwd: Option<String>,
    repository_scope: Option<i64>,
}

/// Ref prefixes by directory or repository, in the order first seen.
type Targets = Vec<(String, String, HashSet<String>)>;

struct ScopeCheckout {
    scope_id: String,
    removed_worktree: Option<String>,
}

struct RepositoryTarget {
    cwd: String,
    prefixes: HashSet<String>,
    scope_ids: HashSet<String>,
}

const CHECKPOINT_ROW_BATCH_SIZE: usize = 50;

fn add_target(targets: &mut Targets, key: String, cwd: &str, prefixes: &HashSet<String>) {
    match targets.iter_mut().find(|(known, _, _)| *known == key) {
        Some((_, _, owned)) => owned.extend(prefixes.iter().cloned()),
        None => targets.push((key, cwd.to_owned(), prefixes.clone())),
    }
}

/// `cleanCheckpointRefs`. Refuses of settled threads older than the optional
/// `storageCleanup.checkpointRefsAfterDays` limit are removed too; their skipped files stay in the
/// folder because restore reads the ref's commit message first.
pub async fn clean_checkpoint_refs(
    sql: &SqlClient,
    inputs: &dyn StorageCleanupInputs,
    now: i64,
) -> Result<(), CleanupError> {
    let settings = inputs.get_settings().await?;
    let retention_days = settings
        .get("storageCleanup")
        .and_then(|cleanup| cleanup.get("checkpointRefsAfterDays"))
        .and_then(Value::as_i64)
        .filter(|days| *days > 0);
    // Forks display their source history even after its thread is deleted. Keep
    // that ancestry, including deleted intermediate forks and archived children.
    let rows = sql
        .read(|connection| {
            connection
                .prepare(
                    "
      WITH RECURSIVE retained_checkpoint_threads(thread_id) AS (
        SELECT thread_id FROM orchestration_v2_projection_threads WHERE deleted_at IS NULL
        UNION
        SELECT json_extract(t.payload_json, '$.forkedFrom.threadId')
        FROM orchestration_v2_projection_threads t
        JOIN retained_checkpoint_threads retained ON retained.thread_id = t.thread_id
        WHERE json_extract(t.payload_json, '$.forkedFrom.type') = 'run'
      )
      SELECT t.thread_id AS \"threadId\",
        json_extract(t.payload_json, '$.worktreePath') AS \"worktreePath\",
        p.workspace_root AS \"workspaceRoot\", s.scope_id AS \"scopeId\",
        json_extract(s.payload_json, '$.cwd') AS cwd,
        json_type(s.payload_json, '$.repositoryPath') = 'text' AS \"repositoryScope\"
      FROM orchestration_v2_projection_threads t
      LEFT JOIN projection_projects p ON p.project_id = t.project_id
      LEFT JOIN orchestration_v2_projection_checkpoint_scopes s ON s.thread_id = t.thread_id
      WHERE t.deleted_at IS NOT NULL
        AND NOT EXISTS (SELECT 1 FROM retained_checkpoint_threads WHERE thread_id = t.thread_id)
        AND NOT EXISTS (
          SELECT 1 FROM orchestration_v2_effect_outbox e
          WHERE e.thread_id = t.thread_id AND e.status IN ('pending', 'running')
        )
    ",
                )?
                .query_map([], |row| {
                    Ok(CheckpointRow {
                        thread_id: row.get(0)?,
                        worktree_path: row.get(1)?,
                        workspace_root: row.get(2)?,
                        scope_id: row.get(3)?,
                        cwd: row.get(4)?,
                        repository_scope: row.get(5)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()
        })
        .await
        .map_err(failed)?;
    let mut targets = Targets::new();
    let mut scope_id_by_prefix: HashMap<String, String> = HashMap::new();
    let mut checkouts: HashMap<String, Vec<ScopeCheckout>> = HashMap::new();
    let mut cleaned_scope_ids: HashSet<String> = HashSet::new();
    for row in rows {
        record_checkpoint_scope(&mut scope_id_by_prefix, &mut checkouts, &row);
        add_checkpoint_target(&mut targets, row);
    }
    let mut repositories: Vec<(String, RepositoryTarget)> = Vec::new();
    for (cwd_key, cwd, prefixes) in &targets {
        match common_dir(inputs, cwd).await {
            Ok(Some(common_dir)) => {
                let scope_ids = match checkouts.get(cwd_key) {
                    Some(scopes) => checkout_scope_ids(inputs, cwd, scopes).await,
                    None => Vec::new(),
                };
                match repositories
                    .iter_mut()
                    .find(|(known, _)| *known == common_dir)
                {
                    Some((_, repository)) => {
                        repository.prefixes.extend(prefixes.iter().cloned());
                        repository.scope_ids.extend(scope_ids);
                    }
                    None => repositories.push((
                        common_dir,
                        RepositoryTarget {
                            cwd: cwd.clone(),
                            prefixes: prefixes.clone(),
                            scope_ids: scope_ids.into_iter().collect(),
                        },
                    )),
                }
            }
            Ok(None) => {}
            Err(cause) => tracing::warn!(%cause, "checkpoint repository inspection failed"),
        }
    }
    for (_, repository) in &repositories {
        let Some(refs) =
            delete_refs_with_submodules(inputs, &repository.cwd, &repository.prefixes, None).await
        else {
            continue;
        };
        cleaned_scope_ids.extend(repository.scope_ids.iter().cloned());
        for name in refs {
            let prefix_end = name.rfind('/').map_or(0, |slash| slash + 1);
            if let Some(scope_id) = scope_id_by_prefix.get(&name[..prefix_end]) {
                cleaned_scope_ids.insert(scope_id.clone());
            }
        }
    }
    let mut cleaned: Vec<String> = cleaned_scope_ids.into_iter().collect();
    cleaned.sort();
    for batch in cleaned.chunks(CHECKPOINT_ROW_BATCH_SIZE) {
        let batch = batch.to_vec();
        sql.with_transaction::<(), rusqlite::Error>(async {
            delete_checkpoint_rows_for_scopes(sql, &batch).await
        })
        .await
        .map_err(failed)?;
        tokio::task::yield_now().await;
    }
    let Some(days) = retention_days else {
        return Ok(());
    };
    let cutoff_ms = now.saturating_sub(days.saturating_mul(DAY_MS));
    let cutoff = format_iso_millis(cutoff_ms);
    let settled = sql
        .read(|connection| {
            connection
                .prepare(
                    "
      SELECT t.thread_id AS \"threadId\",
        json_extract(t.payload_json, '$.worktreePath') AS \"worktreePath\",
        p.workspace_root AS \"workspaceRoot\", s.scope_id AS \"scopeId\",
        json_extract(s.payload_json, '$.cwd') AS cwd
      FROM orchestration_v2_projection_threads t
      LEFT JOIN projection_projects p ON p.project_id = t.project_id
      LEFT JOIN orchestration_v2_projection_checkpoint_scopes s ON s.thread_id = t.thread_id
      WHERE t.deleted_at IS NULL
        AND json_extract(t.payload_json, '$.settledAt') IS NOT NULL
        AND json_extract(t.payload_json, '$.settledAt') < ?1
        AND NOT EXISTS (
          SELECT 1 FROM orchestration_v2_effect_outbox e
          WHERE e.thread_id = t.thread_id AND e.status IN ('pending', 'running')
        )
    ",
                )?
                .query_map(params![cutoff], |row| {
                    Ok(CheckpointRow {
                        thread_id: row.get(0)?,
                        worktree_path: row.get(1)?,
                        workspace_root: row.get(2)?,
                        scope_id: row.get(3)?,
                        cwd: row.get(4)?,
                        repository_scope: None,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()
        })
        .await
        .map_err(failed)?;
    let mut aged = Targets::new();
    for row in settled {
        add_checkpoint_target(&mut aged, row);
    }
    let mut aged_repositories = Targets::new();
    for (_, cwd, prefixes) in &aged {
        match common_dir(inputs, cwd).await {
            Ok(Some(common_dir)) => add_target(&mut aged_repositories, common_dir, cwd, prefixes),
            Ok(None) => {}
            Err(cause) => tracing::warn!(%cause, "checkpoint repository inspection failed"),
        }
    }
    for (_, cwd, prefixes) in &aged_repositories {
        delete_refs_with_submodules(inputs, cwd, prefixes, Some(cutoff_ms)).await;
    }
    Ok(())
}

fn record_checkpoint_scope(
    scope_id_by_prefix: &mut HashMap<String, String>,
    checkouts: &mut HashMap<String, Vec<ScopeCheckout>>,
    row: &CheckpointRow,
) {
    let Some(scope_id) = &row.scope_id else {
        return;
    };
    let mut prefix = checkpoint_ref_for_scope_ordinal(scope_id, 0);
    prefix.pop();
    scope_id_by_prefix.insert(prefix, scope_id.clone());
    let Some(cwd) = row
        .cwd
        .as_deref()
        .filter(|cwd| !ortres_paths::is_wsl_share_path(cwd))
    else {
        return;
    };
    let scope_cwd = super::resolve(cwd);
    checkouts
        .entry(scope_cwd.clone())
        .or_default()
        .push(ScopeCheckout {
            scope_id: scope_id.clone(),
            removed_worktree: None,
        });
    if row.repository_scope.unwrap_or(0) == 0
        && let (Some(worktree), Some(root)) =
            (row.worktree_path.as_deref(), row.workspace_root.as_deref())
        && !ortres_paths::is_wsl_share_path(root)
        && super::resolve(worktree) == scope_cwd
    {
        checkouts
            .entry(super::resolve(root))
            .or_default()
            .push(ScopeCheckout {
                scope_id: scope_id.clone(),
                removed_worktree: Some(scope_cwd),
            });
    }
}

async fn checkout_scope_ids(
    inputs: &dyn StorageCleanupInputs,
    cwd: &str,
    scopes: &[ScopeCheckout],
) -> Vec<String> {
    let args = ["rev-parse", "--path-format=absolute", "--show-toplevel"];
    let mut run = GitRun::new(
        "StorageCleanup.checkpointCheckoutRoot",
        cwd,
        args.map(str::to_owned).to_vec(),
    );
    run.allow_non_zero_exit = true;
    let Ok(result) = inputs.execute(run).await else {
        return Vec::new();
    };
    if result.exit_code != Some(0) || result.stdout_truncated {
        return Vec::new();
    }
    let root = js_trim(&result.stdout).to_owned();
    let (Ok(root), Ok(cwd)) = (
        super::git_checks::real_path(&root).await,
        super::git_checks::real_path(cwd).await,
    ) else {
        return Vec::new();
    };
    if root != cwd {
        return Vec::new();
    }
    let mut scope_ids = Vec::new();
    for scope in scopes {
        let removed_gone = match &scope.removed_worktree {
            None => true,
            Some(removed) => tokio::fs::try_exists(removed)
                .await
                .is_ok_and(|exists| !exists),
        };
        if removed_gone {
            scope_ids.push(scope.scope_id.clone());
        }
    }
    scope_ids
}

async fn delete_checkpoint_rows_for_scopes(
    sql: &SqlClient,
    scope_ids: &[String],
) -> rusqlite::Result<()> {
    let placeholders = vec!["?"; scope_ids.len()].join(", ");
    for table in [
        "orchestration_v2_projection_checkpoints",
        "orchestration_v2_projection_checkpoint_scopes",
    ] {
        let statement = format!(
            "DELETE FROM {table}
             WHERE scope_id IN ({placeholders})
               AND thread_id IN (
                 SELECT thread_id FROM orchestration_v2_projection_threads
                 WHERE deleted_at IS NOT NULL
               )"
        );
        sql.run(|connection| {
            connection.execute(
                &statement,
                rusqlite::params_from_iter(scope_ids.iter().map(String::as_str)),
            )
        })
        .await?;
    }
    Ok(())
}

fn add_checkpoint_target(targets: &mut Targets, row: CheckpointRow) {
    // Derive ownership from tombstones, never from absence in this database:
    // another T3 home can own refs in the same Git repository.
    let mut prefixes = HashSet::from([format!(
        "refs/t3/checkpoints/{}/turn/",
        base64_url_encode(&row.thread_id)
    )]);
    if let Some(scope_id) = &row.scope_id {
        let mut first = checkpoint_ref_for_scope_ordinal(scope_id, 0);
        first.pop();
        prefixes.insert(first);
    }
    // A worktree may already be gone; its refs live in the shared repository.
    for cwd in [row.cwd, row.worktree_path, row.workspace_root]
        .into_iter()
        .flatten()
    {
        let key = super::resolve(&cwd);
        add_target(targets, key.clone(), &key, &prefixes);
    }
}

pub(super) async fn common_dir(
    inputs: &dyn StorageCleanupInputs,
    cwd: &str,
) -> Result<Option<String>, CleanupError> {
    let exists = tokio::fs::try_exists(cwd)
        .await
        .map_err(|error| CleanupError::file("access", cwd, &error))?;
    if !exists {
        return Ok(None);
    }
    let args = ["rev-parse", "--path-format=absolute", "--git-common-dir"];
    let mut run = GitRun::new(
        "StorageCleanup.checkpointRepository",
        cwd,
        args.map(str::to_owned).to_vec(),
    );
    run.allow_non_zero_exit = true;
    let result = inputs.execute(run).await?;
    if result.exit_code != Some(0) {
        return Ok(None);
    }
    let directory = js_trim(&result.stdout).to_owned();
    let path = directory.clone();
    blocking(move || node_realpath(&path))
        .await
        .map(Some)
        .map_err(|error| CleanupError::file("realPath", &directory, &error))
}

/// `^(0|[1-9]\d*)$`.
fn is_ordinal(text: &str) -> bool {
    !text.is_empty()
        && text.bytes().all(|byte| byte.is_ascii_digit())
        && (text == "0" || !text.starts_with('0'))
}

/// Folders of the repository's registered submodules, nested ones included.
async fn submodule_paths(
    inputs: &dyn StorageCleanupInputs,
    cwd: &str,
) -> Result<Vec<String>, CleanupError> {
    let mut run = GitRun::new(
        "StorageCleanup.submodules",
        cwd,
        super::measure::SUBMODULE_FOREACH
            .iter()
            .map(|arg| (*arg).to_owned())
            .collect(),
    );
    run.max_output = 16 * 1024 * 1024;
    run.allow_non_zero_exit = true;
    let result = inputs.execute(run).await?;
    let mut paths: Vec<&str> = result
        .stdout
        .split('\0')
        .filter(|path| !path.is_empty())
        .collect();
    if result.stdout_truncated {
        // The last entry may be cut mid-path and name no folder.
        paths.pop();
        tracing::warn!(cwd, "checkpoint submodule listing was truncated");
    }
    Ok(paths.into_iter().map(super::resolve).collect())
}

/// The refs deleted, or `None` when some may be left, so their records must stay.
async fn delete_refs_with_submodules(
    inputs: &dyn StorageCleanupInputs,
    cwd: &str,
    prefixes: &HashSet<String>,
    before_ms: Option<i64>,
) -> Option<Vec<String>> {
    let mut folders = vec![cwd.to_owned()];
    let mut complete = true;
    match submodule_paths(inputs, cwd).await {
        Ok(submodules) => folders.extend(submodules),
        Err(cause) => {
            tracing::warn!(%cause, "checkpoint submodule inspection failed");
            complete = false;
        }
    }
    let mut deleted = Vec::new();
    for folder in folders {
        match delete_refs(inputs, &folder, prefixes, before_ms).await {
            Ok(Some(refs)) => deleted.extend(refs),
            Ok(None) => complete = false,
            Err(cause) => {
                tracing::warn!(%cause, "checkpoint ref cleanup failed");
                complete = false;
            }
        }
    }
    complete.then_some(deleted)
}

async fn delete_refs(
    inputs: &dyn StorageCleanupInputs,
    cwd: &str,
    prefixes: &HashSet<String>,
    before_ms: Option<i64>,
) -> Result<Option<Vec<String>>, CleanupError> {
    let format = match before_ms {
        Some(_) => "--format=%(refname) %(committerdate:unix)",
        None => "--format=%(refname)",
    };
    let args = [
        "for-each-ref",
        format,
        "refs/t3/checkpoints/",
        "refs/t3/orchestration-v2/checkpoints/",
    ];
    let mut run = GitRun::new(
        "StorageCleanup.listCheckpointRefs",
        cwd,
        args.map(str::to_owned).to_vec(),
    );
    run.max_output = 16 * 1024 * 1024;
    let result = inputs.execute(run).await?;
    let truncated = result.stdout_truncated;
    let refs: Vec<String> = result
        .stdout
        .split('\n')
        .filter_map(|line| {
            let (name, committed_ms) = match before_ms {
                Some(_) => {
                    let (name, at) = line.split_once(' ')?;
                    (
                        name,
                        Some(at.trim().parse::<i64>().unwrap_or(0).saturating_mul(1000)),
                    )
                }
                None => (line, None),
            };
            if let (Some(cutoff), Some(committed_ms)) = (before_ms, committed_ms)
                && committed_ms >= cutoff
            {
                return None;
            }
            let ordinal_start = name.rfind('/').map_or(0, |slash| slash + 1);
            let (prefix, ordinal) = name.split_at(ordinal_start);
            (prefixes.contains(prefix) && is_ordinal(ordinal)).then(|| name.to_owned())
        })
        .collect();
    if !refs.is_empty() {
        // Remove a symbolic checkpoint itself, never its branch/tag target.
        let args = ["update-ref", "--no-deref", "-z", "--stdin"];
        let mut run = GitRun::new(
            "StorageCleanup.deleteCheckpointRefs",
            cwd,
            args.map(str::to_owned).to_vec(),
        );
        run.stdin = Some(
            refs.iter()
                .map(|name| format!("delete {name}\0\0"))
                .collect(),
        );
        inputs.execute(run).await?;
        tracing::info!(
            ref_count = refs.len(),
            "storage cleanup removed checkpoint refs"
        );
    }
    Ok((!truncated).then_some(refs))
}

#[cfg(test)]
#[path = "records_tests.rs"]
mod tests;
