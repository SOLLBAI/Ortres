//! The writes of `TeamWorkspaceService` (apps/server/src/team/TeamWorkspaceService.ts), over
//! the tables [`OwnedTables`] writes. `teamWorkspace.get` is `team_workspace`.
//!
//! A save that edits a workflow needs to know which members' sessions are live, which only Node
//! knows. Node is asked with no transaction open; the save then runs only if the stored document
//! is still the one Node judged, and asks again otherwise. A save Node cannot judge is refused.

use crate::methods::is_untrimmed;
use crate::node_calls::NodeCalls;
use crate::owned_tables::{Caller, OwnedTables, Written, now_iso, now_millis};
use crate::provider::drivers::codex_usage::date_parse::date_parse;
use crate::task_input::Source;
use crate::team_move::{TeamMoveOutcome, move_team_between_documents};
use crate::workspace_document::{merged_state, retained_state, workflow_may_differ};
use ortres_protocol::Failure;
use ortres_protocol::message::error_defect;
use ortres_shared::js_json;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Map, Value, json};
use std::sync::Arc;
use std::time::Duration;

/// `TEAM_WORKSPACE_STATE_MAX_LENGTH` in packages/contracts/src/teamWorkspace.ts, in UTF-16 units.
const STATE_MAX_LENGTH: usize = 8_000_000;
const CLIENT_ID_MAX_LENGTH: usize = 200;
const LEASE_MAX_MS: i64 = 86_400_000;
const DEFAULT_REQUEST_LEASE_MS: i64 = 60_000;
/// `workflowWriteRefusal` in Node, over ortresd's calls into it.
const WORKFLOW_WRITE_REFUSAL: &str = "teamWorkflowWriteRefusal";
const WORKFLOW_CHECK_TIMEOUT: Duration = Duration::from_secs(30);
/// Documents Node may judge for one save before its writers are too busy to follow.
const WORKFLOW_CHECKS_MAX: usize = 5;
const NOT_READ: &str = "The team workspace could not be read.";
const NOT_SAVED: &str = "The team workspace could not be saved.";
const NOT_MOVED: &str = "The team could not be moved.";

/// A `TeamWorkspaceError`.
fn failure(message: &str, project_id: &str, cause: Option<String>) -> Failure {
    let mut error = Map::new();
    error.insert("_tag".into(), json!("TeamWorkspaceError"));
    error.insert("message".into(), json!(message));
    error.insert("projectId".into(), json!(project_id));
    if let Some(cause) = cause {
        error.insert("cause".into(), error_defect("Error", &cause));
    }
    Failure::Fail(Value::Object(error))
}

fn caused<E: std::fmt::Display>(
    message: &'static str,
    project_id: &str,
) -> impl Fn(E) -> Failure + Clone + Send + 'static {
    let project_id = project_id.to_string();
    move |cause| failure(message, &project_id, Some(cause.to_string()))
}

#[derive(Clone, Debug)]
pub struct Save {
    project_id: String,
    state: String,
    revision: Option<String>,
    /// `refuseWorkflowEdit` was given: ws.ts gives it for every client's save.
    check_workflow: bool,
}

#[derive(Clone, Debug)]
pub struct ClaimRequest {
    project_id: String,
    request_id: String,
    client_id: String,
    ttl_ms: i64,
}

#[derive(Clone, Debug)]
pub struct ReleaseRequest {
    project_id: String,
    request_id: String,
    client_id: String,
    settled: bool,
}

#[derive(Clone, Debug)]
pub struct MoveTeam {
    from_project_id: String,
    to_project_id: String,
    group_id: String,
}

#[derive(Clone, Debug)]
pub enum WorkspaceWrite {
    Save(Save),
    ClaimRequest(ClaimRequest),
    ReleaseRequest(ReleaseRequest),
    MoveTeam(MoveTeam),
}

impl WorkspaceWrite {
    /// The write `payload` asks for, or `None` when Node's decoder would change or reject it.
    /// `method` is the RPC's name after `teamWorkspace.`. Only Node's own service may say with
    /// `checkWorkflow` that a save needs no check.
    pub fn read(method: &str, payload: &Value, source: Source) -> Option<Self> {
        let text = |key: &str| payload.get(key)?.as_str().map(str::to_string);
        let project = |key: &str| text(key).filter(|id| !id.is_empty() && is_untrimmed(id));
        let client_id =
            || text("clientId").filter(|id| id.encode_utf16().count() <= CLIENT_ID_MAX_LENGTH);
        let flag =
            |key: &str, default: bool| payload.get(key).map_or(Some(default), Value::as_bool);
        Some(match method {
            "save" => Self::Save(Save {
                project_id: project("projectId")?,
                state: text("state").filter(|state| {
                    state.len() <= STATE_MAX_LENGTH
                        || state.encode_utf16().count() <= STATE_MAX_LENGTH
                })?,
                revision: match payload.get("revision") {
                    None => None,
                    Some(revision) => Some(revision.as_str()?.to_string()),
                },
                check_workflow: source == Source::Client || flag("checkWorkflow", true)?,
            }),
            "claimRequest" => Self::ClaimRequest(ClaimRequest {
                project_id: project("projectId")?,
                request_id: text("requestId")?,
                client_id: client_id()?,
                ttl_ms: match payload.get("ttlMs") {
                    None => DEFAULT_REQUEST_LEASE_MS,
                    Some(ttl) => ttl
                        .as_i64()
                        .filter(|ttl| (1..=LEASE_MAX_MS).contains(ttl))?,
                },
            }),
            "releaseRequest" => Self::ReleaseRequest(ReleaseRequest {
                project_id: project("projectId")?,
                request_id: text("requestId")?,
                client_id: client_id()?,
                settled: flag("settled", false)?,
            }),
            "moveTeam" => Self::MoveTeam(MoveTeam {
                from_project_id: project("fromProjectId")?,
                to_project_id: project("toProjectId")?,
                group_id: text("groupId")?,
            }),
            _ => return None,
        })
    }
}

/// Runs one write for `caller`.
pub async fn write(
    tables: &OwnedTables,
    node: &Arc<NodeCalls>,
    caller: Caller,
    write: WorkspaceWrite,
) -> Result<Value, Failure> {
    match write {
        WorkspaceWrite::Save(input) => save(tables, node, caller, input).await,
        WorkspaceWrite::ClaimRequest(input) => {
            let failed = caused("The team request could not be claimed.", &input.project_id);
            let sql_failure = failed.clone();
            tables
                .write(caller, sql_failure, move |connection| {
                    claim_request(connection, &input, now_millis())
                        .map(Written::unchanged)
                        .map_err(failed)
                })
                .await
        }
        WorkspaceWrite::ReleaseRequest(input) => {
            let failed = caused("The team request could not be released.", &input.project_id);
            let sql_failure = failed.clone();
            tables
                .write(caller, sql_failure, move |connection| {
                    release_request(connection, &input, now_millis())
                        .map(Written::unchanged)
                        .map_err(failed)
                })
                .await
        }
        WorkspaceWrite::MoveTeam(input) if input.from_project_id == input.to_project_id => {
            Ok(json!({ "moved": true }))
        }
        WorkspaceWrite::MoveTeam(input) => {
            let sql_failure = caused(NOT_MOVED, &input.from_project_id);
            tables
                .write(caller, sql_failure, move |connection| {
                    move_team(connection, &input, &now_iso()).map(Written::unchanged)
                })
                .await
        }
    }
}

struct Stored {
    state: String,
    updated_at: String,
}

fn stored(connection: &Connection, project_id: &str) -> Result<Option<Stored>, Failure> {
    connection
        .query_row(
            "SELECT state_json, updated_at FROM agent_team_workspaces WHERE project_id = ?1",
            [project_id],
            |row| {
                Ok(Stored {
                    state: row.get(0)?,
                    updated_at: row.get(1)?,
                })
            },
        )
        .optional()
        .map_err(caused(NOT_READ, project_id))
}

fn store(
    connection: &Connection,
    project_id: &str,
    state: String,
    revision: &str,
) -> Result<(), Failure> {
    let state = retained_state(state).map_err(caused(NOT_SAVED, project_id))?;
    connection
        .execute(
            "INSERT INTO agent_team_workspaces (project_id, state_json, updated_at)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(project_id) DO UPDATE SET
               state_json = excluded.state_json, updated_at = excluded.updated_at",
            params![project_id, state, revision],
        )
        .map(|_| ())
        .map_err(caused(NOT_SAVED, project_id))
}

/// `nextRevision`: later than `previous` even when the clock did not advance, or two saves in
/// one millisecond would share a revision and a stale writer could pass the check.
fn next_revision(previous: Option<&str>, now: &str) -> String {
    let previous = previous.and_then(date_parse);
    match (previous, date_parse(now)) {
        (Some(previous), Some(at)) if at <= previous => {
            crate::iso::format((previous + 1) as f64).unwrap_or_else(|| now.to_string())
        }
        _ => now.to_string(),
    }
}

/// A stored document and what the save would make of it, for Node to judge.
struct Edit {
    stored: String,
    merged: String,
}

enum Attempt {
    Saved(Value),
    Judge(Edit),
}

/// One try at a save. `allowed` is the stored document Node last allowed the save over.
fn try_save(
    connection: &Connection,
    input: &Save,
    allowed: Option<&str>,
    now: &str,
) -> Result<Attempt, Failure> {
    let existing = stored(connection, &input.project_id)?;
    // No revision means this writer creates the document, so there is nothing to lose.
    // With one, any other committed save must be read and merged before this one runs.
    if input.revision.is_some()
        && input.revision.as_ref() != existing.as_ref().map(|stored| &stored.updated_at)
    {
        return Err(failure(
            "The team workspace changed since this revision was read; refetch and retry. (revision)",
            &input.project_id,
            None,
        ));
    }
    let revision = next_revision(
        existing.as_ref().map(|stored| stored.updated_at.as_str()),
        now,
    );
    let state = match existing {
        None => input.state.clone(),
        Some(existing) => {
            let merged = merged_state(&existing.state, &input.state)
                .map_err(caused(NOT_SAVED, &input.project_id))?;
            if input.check_workflow
                && allowed != Some(existing.state.as_str())
                && workflow_may_differ(&existing.state, &merged)
            {
                return Ok(Attempt::Judge(Edit {
                    stored: existing.state,
                    merged,
                }));
            }
            merged
        }
    };
    store(connection, &input.project_id, state, &revision)?;
    Ok(Attempt::Saved(
        json!({ "updatedAt": revision, "revision": revision }),
    ))
}

async fn save(
    tables: &OwnedTables,
    node: &Arc<NodeCalls>,
    caller: Caller,
    input: Save,
) -> Result<Value, Failure> {
    let input = Arc::new(input);
    let project_id = input.project_id.clone();
    let mut allowed: Option<String> = None;
    for _ in 0..=WORKFLOW_CHECKS_MAX {
        let attempt = {
            let input = input.clone();
            tables
                .write(caller, caused(NOT_SAVED, &project_id), move |connection| {
                    try_save(connection, &input, allowed.as_deref(), &now_iso())
                        .map(Written::unchanged)
                })
                .await?
        };
        let edit = match attempt {
            Attempt::Saved(saved) => return Ok(saved),
            Attempt::Judge(edit) => edit,
        };
        let payload = json!({ "stored": edit.stored, "next": edit.merged });
        let refusal = node
            .call(WORKFLOW_WRITE_REFUSAL, payload, WORKFLOW_CHECK_TIMEOUT)
            .await
            .map_err(|error| {
                let cause = format!("The team's running work could not be checked: {error:?}");
                failure(NOT_SAVED, &project_id, Some(cause))
            })?;
        match refusal {
            Value::Null => allowed = Some(edit.stored),
            Value::String(message) => {
                return Err(Failure::Fail(json!({
                    "_tag": "TeamWorkspaceError",
                    "message": message,
                    "projectId": project_id,
                    "reason": "workflowLocked",
                })));
            }
            other => {
                let cause = format!("Expected a refusal or null, got {other}");
                return Err(failure(NOT_SAVED, &project_id, Some(cause)));
            }
        }
    }
    let cause = "The team workspace kept changing while its running work was checked".to_string();
    Err(failure(NOT_SAVED, &project_id, Some(cause)))
}

struct RequestClaim {
    owner_id: String,
    lease_expires_at: i64,
    settled: bool,
}

fn request_claim(
    connection: &Connection,
    project_id: &str,
    request_id: &str,
) -> rusqlite::Result<Option<RequestClaim>> {
    connection
        .query_row(
            "SELECT owner_id, lease_expires_at, settled_at FROM agent_team_request_claims
             WHERE project_id = ?1 AND request_id = ?2",
            [project_id, request_id],
            |row| {
                Ok(RequestClaim {
                    owner_id: row.get(0)?,
                    lease_expires_at: row.get(1)?,
                    settled: row.get::<_, Option<i64>>(2)?.is_some(),
                })
            },
        )
        .optional()
}

fn claim_request(
    connection: &Connection,
    input: &ClaimRequest,
    now: i64,
) -> rusqlite::Result<Value> {
    let claim = request_claim(connection, &input.project_id, &input.request_id)?;
    let free = claim.as_ref().is_none_or(|claim| {
        // An answered request has exactly one final answer already: never claim it again.
        !claim.settled && (claim.owner_id == input.client_id || claim.lease_expires_at <= now)
    });
    if let Some(claim) = claim.filter(|_| !free) {
        return Ok(json!({ "claimed": false, "ownerId": claim.owner_id }));
    }
    connection.execute(
        "INSERT INTO agent_team_request_claims
           (project_id, request_id, owner_id, lease_expires_at, settled_at)
         VALUES (?1, ?2, ?3, ?4, NULL)
         ON CONFLICT(project_id, request_id) DO UPDATE SET
           owner_id = excluded.owner_id, lease_expires_at = excluded.lease_expires_at",
        params![
            input.project_id,
            input.request_id,
            input.client_id,
            now + input.ttl_ms
        ],
    )?;
    Ok(json!({ "claimed": true, "ownerId": input.client_id }))
}

fn release_request(
    connection: &Connection,
    input: &ReleaseRequest,
    now: i64,
) -> rusqlite::Result<Value> {
    let held = request_claim(connection, &input.project_id, &input.request_id)?
        .is_some_and(|claim| claim.owner_id == input.client_id);
    // Only the holder may release; a settle explains why a later claim is refused.
    if !held {
        return Ok(json!({ "released": false }));
    }
    if input.settled {
        connection.execute(
            "UPDATE agent_team_request_claims SET settled_at = ?3, lease_expires_at = 0
             WHERE project_id = ?1 AND request_id = ?2",
            params![input.project_id, input.request_id, now],
        )?;
    } else {
        connection.execute(
            "DELETE FROM agent_team_request_claims WHERE project_id = ?1 AND request_id = ?2",
            [&input.project_id, &input.request_id],
        )?;
    }
    Ok(json!({ "released": true }))
}

fn move_team(connection: &Connection, input: &MoveTeam, now: &str) -> Result<Value, Failure> {
    let (from_id, to_id) = (&input.from_project_id, &input.to_project_id);
    let missing = || Ok(json!({ "moved": false, "reason": "missing-team" }));
    let Some(from_row) = stored(connection, from_id)? else {
        return missing();
    };
    let to_row = stored(connection, to_id)?;
    let to_text = to_row.as_ref().map_or("null", |row| row.state.as_str());
    let unreadable = || {
        let cause = "The team's document could not be read exactly".to_string();
        failure(NOT_MOVED, from_id, Some(cause))
    };
    let hidden = js_json::hide([from_row.state.as_str(), to_text]).ok_or_else(unreadable)?;
    let [from_text, to_text] = &hidden.texts;
    // Text JavaScript could read but this cannot must not count as a missing team.
    let from = match serde_json::from_str::<Value>(from_text) {
        Ok(Value::Object(from)) => from,
        Ok(_) => return missing(),
        Err(_) if serde_json::from_str::<serde::de::IgnoredAny>(from_text).is_err() => {
            return missing();
        }
        Err(_) => return Err(unreadable()),
    };
    let to = match (&to_row, serde_json::from_str::<Value>(to_text)) {
        (None, _) => None,
        (Some(_), Ok(Value::Object(to))) => Some(to),
        (Some(_), _) => {
            return Err(failure(
                "The target project's team workspace could not be read.",
                to_id,
                None,
            ));
        }
    };
    match move_team_between_documents(&from, to.as_ref(), &input.group_id, to_id, now) {
        TeamMoveOutcome::Failure(reason) => {
            Ok(json!({ "moved": false, "reason": reason.as_str() }))
        }
        TeamMoveOutcome::Moved { from, to } => {
            let text = |doc| hidden.show(Value::Object(doc).to_string());
            let from_revision = next_revision(Some(&from_row.updated_at), now);
            let to_revision =
                next_revision(to_row.as_ref().map(|row| row.updated_at.as_str()), now);
            store(connection, from_id, text(from), &from_revision)?;
            store(connection, to_id, text(to), &to_revision)?;
            Ok(json!({ "moved": true }))
        }
    }
}

#[cfg(test)]
#[path = "team_workspace_service_tests.rs"]
mod tests;
