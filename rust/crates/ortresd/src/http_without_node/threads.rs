//! `apps/server/src/orchestration-v2/http.ts`: the shell and the threads as one answer each, which
//! a client loads before it follows them over its socket.

use std::sync::Arc;

use axum::http::StatusCode;
use ortres_orchestration::orchestrator::OrchestratorError;
use ortres_orchestration::runtime_layer::ShellSubscription;
use ortres_orchestration::thread_history_paging::{
    THREAD_HISTORY_PAGE_POLICY, THREAD_HISTORY_SNAPSHOT_ROW_LIMIT, decode_thread_history_cursor,
};
use ortres_orchestration::thread_management_service::ThreadTranscriptError;
use ortres_orchestration::thread_stream::{
    BuildBoundedThreadStreamSnapshotInput, bounded_thread_stream_snapshot_from_wire,
};
use ortres_provider::thread_decode::{encode_history_page, encode_stream_item};
use ortres_store::control_reads::ControlReadError;
use ortres_store::thread_history_page::HistoryWorkMode;
use ortres_store::thread_projection_window::SnapshotWindowOptions;
use ortres_store::thread_projection_wire::project_thread_projection_for_wire_by_value;
use serde_json::{Value, json};

use super::{
    Answer, READ, Refusal, Request, ThreadRead, answer_with, decoded, failed, internal, invalid,
    trimmed, undecodable,
};
use crate::assets::asset_route::request_header;
use crate::auth::environment_auth::http_routes::{Caller, tagged_failure};
use crate::environment::server_environment::ORCHESTRATION_PROTOCOL_VERSION;
use crate::orchestrator_runtime::client_methods;
use crate::orchestrator_runtime::run::{self, RunningThreads};
use crate::server_get_config::parts;

const SHELL_FAILED: &str = "orchestration_snapshot_failed";
const SNAPSHOT_FAILED: &str = "orchestration_thread_snapshot_failed";
const HISTORY_FAILED: &str = "orchestration_thread_history_failed";
const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

/// The caller, once its protocol is the one of these routes.
async fn admitted(request: &Request) -> Result<Caller, Refusal> {
    let caller = request.admit().await?;
    let version = request_header(&request.parts.headers, "x-t3-orchestration-protocol");
    if version != Some(ORCHESTRATION_PROTOCOL_VERSION.to_string()) {
        return Err(undecodable());
    }
    Ok(caller)
}

fn running(reason: &str) -> Result<Arc<RunningThreads>, Refusal> {
    run::running().map_err(|error| internal(reason, &error))
}

/// `Number(resumeFrom)` where that is a sequence. Any other spelling only costs a snapshot.
fn sequence(text: &str) -> Option<i64> {
    let text = text.trim();
    if text.is_empty() {
        return Some(0);
    }
    let sequence = text.parse().ok()?;
    (0..=MAX_SAFE_INTEGER)
        .contains(&sequence)
        .then_some(sequence)
}

pub(super) async fn shell(request: &Request) -> Answer {
    let caller = admitted(request).await?;
    let input = ShellSubscription {
        after_sequence: request
            .parameter("resumeFrom")?
            .as_deref()
            .and_then(sequence),
        omit_idle_subagents: request.is_on("omitIdleSubagents")?,
        omit_older_settled: request.is_on("omitOlderSettled")?,
        ..ShellSubscription::default()
    };
    caller.require(READ)?;
    let threads = running(SHELL_FAILED)?;
    let snapshot = client_methods::shell_snapshot(&threads, input).await;
    let snapshot = snapshot.map_err(|error| internal(SHELL_FAILED, &error.to_string()))?;
    answer_with(move || snapshot).await
}

/// `isThreadNotFound`.
fn is_not_found(error: &OrchestratorError) -> bool {
    let OrchestratorError::Projection {
        cause: Some(cause), ..
    } = error
    else {
        return false;
    };
    matches!(
        cause.downcast_ref::<ControlReadError>(),
        Some(ControlReadError::ThreadNotFound(_))
    )
}

fn unread(reason: &'static str) -> impl Fn(OrchestratorError) -> Refusal {
    move |error| {
        if is_not_found(&error) {
            return Box::new(tagged_failure(
                StatusCode::NOT_FOUND,
                "EnvironmentResourceNotFoundError",
                "not_found",
                "thread_not_found",
            ));
        }
        internal(reason, &error.to_string())
    }
}

fn wire(projection: Value) -> Value {
    project_thread_projection_for_wire_by_value(&projection).unwrap_or(projection)
}

pub(super) async fn thread(request: &Request, id: &str, read: ThreadRead) -> Answer {
    let caller = admitted(request).await?;
    let id = trimmed(&decoded(id).ok_or_else(undecodable)?)?;
    match read {
        ThreadRead::Snapshot => snapshot(&caller, &id).await,
        ThreadRead::Transcript => transcript(&caller, &id).await,
        ThreadRead::Bounded => bounded(request, &caller, &id).await,
        ThreadRead::History => history(request, &caller, &id).await,
    }
}

async fn snapshot(caller: &Caller, id: &str) -> Answer {
    caller.require(READ)?;
    let threads = running(SNAPSHOT_FAILED)?;
    let snapshot = threads.runtime.threads.get_thread_snapshot(id).await;
    let mut snapshot = snapshot.map_err(unread(SNAPSHOT_FAILED))?;
    answer_with(move || {
        json!({
            "snapshotSequence": snapshot["snapshotSequence"],
            "projection": wire(snapshot["projection"].take()),
        })
    })
    .await
}

async fn transcript(caller: &Caller, id: &str) -> Answer {
    caller.require(READ)?;
    let parts = parts().await.ok_or_else(failed)?;
    let environment = parts.environment().await.ok_or_else(failed)?;
    let environment = environment["environmentId"].as_str().ok_or_else(failed)?;
    let threads = running(SNAPSHOT_FAILED)?;
    let transcript = threads
        .runtime
        .threads
        .get_thread_transcript(id, environment);
    let transcript = transcript.await.map_err(|error| match error {
        ThreadTranscriptError::TooLarge { .. } => invalid("thread_transcript_too_large"),
        ThreadTranscriptError::Orchestrator(error) => unread(SNAPSHOT_FAILED)(error),
    })?;
    answer_with(move || transcript).await
}

async fn bounded(request: &Request, caller: &Caller, id: &str) -> Answer {
    let limit = |limit: usize| u32::try_from(limit).unwrap_or(u32::MAX);
    let options = SnapshotWindowOptions {
        row_limit: limit(THREAD_HISTORY_SNAPSHOT_ROW_LIMIT),
        user_turn_limit: THREAD_HISTORY_PAGE_POLICY.max_user_turns.map(limit),
        defer_work: request.is_on("deferWork")?,
        ..SnapshotWindowOptions::default()
    };
    let compact_turn_items = request.is_on("compactTurnItems")?;
    let dedupe_bodies = request.is_on("dedupeBodies")?;
    let compact_ids = request.is_on("compactIds")?;
    caller.require(READ)?;
    let threads = running(HISTORY_FAILED)?;
    let window = threads
        .runtime
        .threads
        .get_thread_snapshot_window(id, &options);
    let window = window.await.map_err(unread(HISTORY_FAILED))?;
    answer_with(move || {
        let input = BuildBoundedThreadStreamSnapshotInput {
            snapshot_sequence: window.snapshot_sequence,
            projection: wire(window.projection),
            compact_turn_items: Some(compact_turn_items),
            dedupe_bodies: Some(dedupe_bodies),
            compact_ids: Some(compact_ids),
        };
        let mut item = bounded_thread_stream_snapshot_from_wire(input);
        encode_stream_item(&mut item);
        if let Some(item) = item.as_object_mut() {
            item.shift_remove("kind");
        }
        item
    })
    .await
}

async fn history(request: &Request, caller: &Caller, id: &str) -> Answer {
    let cursor = request.parameter("cursor")?.ok_or_else(undecodable)?;
    let cursor = trimmed(&cursor)?;
    let through = request.parameter("throughEntryId")?;
    let through = through.as_deref().map(trimmed).transpose()?;
    let defers_work = request.is_on("deferWork")?;
    let has_id_table = request.is_on("compactIds")?;
    let (is_conversation, work_mode) = match request.parameter("view")?.as_deref() {
        Some("work") => (false, Some(HistoryWorkMode::Work)),
        view @ (None | Some("conversation" | "activity")) => (
            view == Some("conversation"),
            defers_work.then_some(HistoryWorkMode::Deferred),
        ),
        Some(_) => return Err(undecodable()),
    };
    caller.require(READ)?;
    if decode_thread_history_cursor(&cursor).is_err() {
        return Err(invalid("invalid_history_cursor"));
    }
    let threads = running(HISTORY_FAILED)?;
    let page = threads.runtime.threads.get_thread_history_page(
        id,
        &cursor,
        through.as_deref(),
        is_conversation,
        work_mode,
    );
    let mut page = page.await.map_err(unread(HISTORY_FAILED))?;
    answer_with(move || {
        if has_id_table {
            page["idTable"] = json!(true);
        }
        encode_history_page(&mut page);
        page
    })
    .await
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn a_thread_that_is_not_there_is_no_failure_of_the_server() {
        let projection = |cause: ControlReadError| OrchestratorError::Projection {
            thread_id: "thread:a".to_owned(),
            cause: Some(Box::new(cause)),
        };
        let missing = projection(ControlReadError::thread_not_found("thread:a"));
        assert_eq!(
            unread(SNAPSHOT_FAILED)(missing).status(),
            StatusCode::NOT_FOUND
        );
        let unknown = OrchestratorError::Projection {
            thread_id: "thread:a".to_owned(),
            cause: None,
        };
        let refusal = unread(SNAPSHOT_FAILED)(unknown);
        assert_eq!(refusal.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[test]
    fn resumes_only_from_a_sequence() {
        let sequences = ["12", " 7 ", "", "-1", "1.5", "9007199254740992", "x"].map(sequence);
        assert_eq!(
            sequences,
            [Some(12), Some(7), Some(0), None, None, None, None]
        );
    }
}
