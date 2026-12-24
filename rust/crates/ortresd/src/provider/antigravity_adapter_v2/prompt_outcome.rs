//! Port of `apps/server/src/provider/acp/AntigravityTurnOutcome.ts`: the read of the native
//! session log around `turn_failure`.
//!
//! Antigravity reports an upstream API failure as a chat message and `end_turn`. Its session
//! log ends that turn with an error step, so the check reads only steps the current prompt
//! added, read-only, from this session's own unlinked database. Without that evidence a typed
//! `refusal` still fails the turn.

use std::fs::Metadata;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures::FutureExt;
use ortres_provider::antigravity_turn_outcome::{
    LastStep, MAX_ERROR_PAYLOAD_BYTES, PLANNER_RESPONSE_STEP_TYPE, is_native_session_id,
    turn_failure,
};
use ortres_provider::provider_acp::server_adapter::acp_model_selection_error::AcpPromptOutcomeFailure;
use ortres_provider::provider_acp::server_adapter::node_status::PromptOutcomeCheck;
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::Value;

use crate::antigravity_profile_paths::{antigravity_managed_path, antigravity_profile_root};

type NowMs = Arc<dyn Fn() -> i64 + Send + Sync>;

fn system_now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| i64::try_from(elapsed.as_millis()).ok())
        .unwrap_or_default()
}

/// What `dev` and `ino` name: the same file before and after the prompt.
#[cfg(unix)]
fn file_identity(_: &Path, info: &Metadata) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    Some((info.dev(), info.ino()))
}

#[cfg(windows)]
fn file_identity(path: &Path, _: &Metadata) -> Option<(u64, u64)> {
    let information = winapi_util::file::information(std::fs::File::open(path).ok()?).ok()?;
    Some((information.volume_serial_number(), information.file_index()))
}

#[cfg(not(any(unix, windows)))]
fn file_identity(_: &Path, _: &Metadata) -> Option<(u64, u64)> {
    None
}

/// `readSteps`: `None` when the database has no `steps` table.
async fn read_steps<A: Send + 'static>(
    file: PathBuf,
    read: impl FnOnce(&Connection) -> rusqlite::Result<A> + Send + 'static,
) -> Result<Option<A>, String> {
    tokio::task::spawn_blocking(move || {
        let database = Connection::open_with_flags(
            file,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        database.busy_timeout(Duration::from_millis(100))?;
        let has_steps = database
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'steps'",
                [],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        has_steps.then(|| read(&database)).transpose()
    })
    .await
    .map_err(|error| error.to_string())?
    .map_err(|error: rusqlite::Error| error.to_string())
}

fn last_step_index(database: &Connection) -> rusqlite::Result<i64> {
    database.query_row("SELECT max(idx) AS idx FROM steps", [], |row| {
        Ok(match row.get_ref(0)? {
            ValueRef::Integer(index) => index,
            ValueRef::Real(index) => index as i64,
            _ => -1,
        })
    })
}

fn last_step_after(database: &Connection, index: i64) -> rusqlite::Result<Option<LastStep>> {
    let limit = i64::try_from(MAX_ERROR_PAYLOAD_BYTES).unwrap_or(i64::MAX);
    let row = database
        .query_row(
            "SELECT step_type AS type, substr(step_payload, 1, ?) AS payload
             FROM steps WHERE idx > ? ORDER BY idx DESC LIMIT 1",
            [limit, index],
            |row| {
                let ValueRef::Integer(step_type) = row.get_ref(0)? else {
                    return Ok(None);
                };
                let payload = match row.get_ref(1)? {
                    ValueRef::Blob(payload) => Some(payload.to_vec()),
                    _ => None,
                };
                Ok(Some((step_type, payload)))
            },
        )
        .optional()?
        .flatten();
    let Some((step_type, payload)) = row else {
        return Ok(None);
    };
    let reached_model = database
        .query_row(
            "SELECT 1 FROM steps WHERE idx > ? AND step_type = ? LIMIT 1",
            [index, PLANNER_RESPONSE_STEP_TYPE],
            |_| Ok(()),
        )
        .optional()?
        .is_some();
    Ok(Some(LastStep {
        step_type,
        payload,
        reached_model,
    }))
}

fn failure(
    result: &Value,
    step: Option<&LastStep>,
    now_ms: Option<i64>,
) -> Option<AcpPromptOutcomeFailure> {
    let stop_reason = result.get("stopReason").and_then(Value::as_str);
    turn_failure(stop_reason.unwrap_or_default(), step, now_ms).map(|outcome| {
        AcpPromptOutcomeFailure {
            failure: outcome.failure,
            thread_disposition: outcome.thread_disposition,
            resume_with: outcome.resume_with,
        }
    })
}

fn typed_only(now: NowMs) -> PromptOutcomeCheck {
    Arc::new(move |result, _retired| {
        let outcome = failure(&result, None, Some(now()));
        async move { outcome }.boxed()
    })
}

/// The log as it was before the prompt.
struct Before {
    root: String,
    /// `None` when the prompt has yet to create the log.
    identity: Option<(u64, u64)>,
}

fn conversation_segments() -> Vec<String> {
    vec!["antigravity-acp".to_owned(), "conversations".to_owned()]
}

async fn inspect_log(profile_directory: &str, segments: &[String]) -> Option<Before> {
    let root = antigravity_profile_root(profile_directory).await?;
    antigravity_managed_path(&root, &conversation_segments(), "directory").await?;
    let Some((path, info)) = antigravity_managed_path(&root, segments, "file").await else {
        // A path that exists but fails the proof is a link or other foreign entry.
        let mut entry = PathBuf::from(&root);
        entry.extend(segments);
        return std::fs::symlink_metadata(entry).is_err().then_some(Before {
            root,
            identity: None,
        });
    };
    let identity = file_identity(Path::new(&path), &info)?;
    Some(Before {
        root,
        identity: Some(identity),
    })
}

/// `watchAntigravityPromptOutcome`.
pub(super) async fn watch_antigravity_prompt_outcome(
    profile_directory: String,
    session_id: String,
) -> PromptOutcomeCheck {
    watch_at(profile_directory, session_id, Arc::new(system_now_ms)).await
}

async fn watch_at(profile_directory: String, session_id: String, now: NowMs) -> PromptOutcomeCheck {
    if !is_native_session_id(&session_id) {
        return typed_only(now);
    }
    let mut segments = conversation_segments();
    segments.push(format!("{session_id}.db"));
    let Some(before) = inspect_log(&profile_directory, &segments).await else {
        tracing::warn!("The Antigravity session log is not this session's own file.");
        return typed_only(now);
    };
    let start_index = if before.identity.is_none() {
        Ok(-1)
    } else {
        let mut file = PathBuf::from(&before.root);
        file.extend(&segments);
        read_steps(file, last_step_index)
            .await
            .map(|index| index.unwrap_or(-1))
    };
    let Ok(start_index) = start_index else {
        tracing::warn!("Could not read the Antigravity session log before the prompt.");
        return typed_only(now);
    };
    let before = Arc::new(before);
    Arc::new(move |result, retired| {
        let before = Arc::clone(&before);
        let segments = segments.clone();
        let now = Arc::clone(&now);
        async move {
            // The same file as before the prompt, or one this prompt created, still unlinked.
            let after = antigravity_managed_path(&before.root, &segments, "file")
                .await
                .filter(|(path, info)| {
                    before.identity.is_none_or(|identity| {
                        file_identity(Path::new(path), info) == Some(identity)
                    })
                });
            let step = match after {
                Some((path, _)) => {
                    let read = move |database: &Connection| last_step_after(database, start_index);
                    match read_steps(PathBuf::from(path), read).await {
                        Ok(step) => step.flatten(),
                        Err(_) => {
                            tracing::warn!(
                                "Could not read the Antigravity session log after the prompt."
                            );
                            None
                        }
                    }
                }
                None => None,
            };
            // A retired prompt's check runs long after the error, so a relative delay has no
            // anchor.
            let now_ms = (!retired).then(|| now());
            failure(&result, step.as_ref(), now_ms)
        }
        .boxed()
    })
}

#[cfg(test)]
#[path = "prompt_outcome_tests.rs"]
mod prompt_outcome_tests;
