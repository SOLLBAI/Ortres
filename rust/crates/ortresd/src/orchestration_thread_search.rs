#![allow(dead_code)]

//! `orchestration.searchThread` and `orchestration.searchThreadStream` of
//! `apps/server/src/ws.ts`. Searching hydrates an imported v1 transcript first, which writes
//! orchestration events, so they can be answered here only once Node stops writing them.

use std::error::Error;
use std::iter;
use std::sync::Arc;

use futures::channel::mpsc;
use futures::future::{self, BoxFuture, FutureExt};
use futures::sink::SinkExt;
use futures::stream::{self, BoxStream, StreamExt};
use ortres_orchestration::orchestrator::{OrchestratorError, OrchestratorV2};
use ortres_orchestration::thread_find::{
    FindIndexRow, OrchestrationV2SearchThreadInput, OrchestrationV2SearchThreadResult, ReadIndex,
    SearchSkill, SearchStart, SearchTheme,
};
use ortres_orchestration::thread_management_service::{ThreadManagement, ThreadManagementService};
use ortres_protocol::message::error_defect;
use ortres_protocol::{ChunkStream, Failure};
use ortres_shared::js_text::js_trim;
use ortres_store::control_reads::{ControlReadError, ReadCause};
use ortres_store::timeline_page::{VisibleIndexRead, read_visible_index};
use serde_json::{Value, json};

use crate::mcp_apps::mcp_app_rpc::cause_defect;
use crate::methods::{Deferred, hand_back_because};

const QUERY_MAX_LENGTH: usize = 200;
const SKILL_NAME_MAX_LENGTH: usize = 200;
const MAX_SKILLS: usize = 1_000;
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

type SearchFrame = Result<OrchestrationV2SearchThreadResult, OrchestratorError>;

/// `ThreadManagementService.searchThread` and `searchThreadStream`.
pub trait ThreadSearches: Send + Sync {
    fn search_thread(&self, input: OrchestrationV2SearchThreadInput) -> BoxFuture<'_, SearchFrame>;

    fn search_thread_stream(
        &self,
        input: OrchestrationV2SearchThreadInput,
    ) -> BoxStream<'_, SearchFrame>;
}

impl ThreadSearches for ThreadManagementService<OrchestratorV2> {
    fn search_thread(&self, input: OrchestrationV2SearchThreadInput) -> BoxFuture<'_, SearchFrame> {
        ThreadManagement::search_thread(self, input).boxed()
    }

    fn search_thread_stream(
        &self,
        input: OrchestrationV2SearchThreadInput,
    ) -> BoxStream<'_, SearchFrame> {
        ThreadManagement::search_thread_stream(self, input)
    }
}

/// `readTimelineIndex(threadId, new Set()).visible`, the index `makeThreadFind` searches.
pub fn read_index() -> ReadIndex {
    Arc::new(|connection, thread_id| {
        let failed = |cause| ControlReadError::read(thread_id, cause);
        let read = read_visible_index(connection, thread_id)
            .map_err(|cause| failed(ReadCause::Sql(cause)))?;
        match read {
            VisibleIndexRead::Rows(rows) => Ok(rows
                .into_iter()
                .map(|row| FindIndexRow {
                    source_thread_id: row.source_thread_id,
                    source_item_id: row.source_item_id,
                    item_type: row.item_type,
                    run_id: row.run_id,
                })
                .collect()),
            VisibleIndexRead::ThreadNotFound(id) => Err(ControlReadError::thread_not_found(&id)),
            VisibleIndexRead::ReadError(_) => Err(failed(ReadCause::Rejected)),
            VisibleIndexRead::Deferred => Err(failed(ReadCause::Deferred)),
        }
    })
}

/// A string no longer than `max` UTF-16 units.
fn within(value: &Value, max: usize) -> Option<&str> {
    let text = value.as_str()?;
    (text.encode_utf16().count() <= max).then_some(text)
}

/// `TrimmedNonEmptyString`.
fn trimmed(value: &Value) -> Option<&str> {
    let text = js_trim(value.as_str()?);
    (!text.is_empty()).then_some(text)
}

/// `Schema.Int`.
fn integer(value: &Value) -> Option<i64> {
    let number = value.as_f64()?;
    // In range, so the cast is exact.
    #[allow(clippy::cast_possible_truncation)]
    (number.fract() == 0.0 && number.abs() <= MAX_SAFE_INTEGER).then_some(number as i64)
}

/// `NonNegativeInt`.
fn count(value: &Value) -> Option<usize> {
    usize::try_from(integer(value)?).ok()
}

/// `Schema.optionalKey`: an absent key is `Some(None)`, a value `read` refuses is `None`.
fn optional<T>(
    payload: &Value,
    key: &str,
    read: impl FnOnce(&Value) -> Option<T>,
) -> Option<Option<T>> {
    match payload.get(key) {
        None => Some(None),
        Some(value) => read(value).map(Some),
    }
}

fn read_skill(skill: &Value) -> Option<SearchSkill> {
    let name = within(skill.get("name")?, SKILL_NAME_MAX_LENGTH)?;
    let display_name = optional(skill, "displayName", |value| {
        within(value, SKILL_NAME_MAX_LENGTH).map(str::to_owned)
    })?;
    Some(SearchSkill {
        name: name.to_owned(),
        display_name,
    })
}

fn read_skills(value: &Value) -> Option<Vec<SearchSkill>> {
    let skills = value.as_array()?;
    if skills.len() > MAX_SKILLS {
        return None;
    }
    skills.iter().map(read_skill).collect()
}

fn read_start(value: &Value) -> Option<SearchStart> {
    Some(SearchStart {
        entry_id: trimmed(value.get("entryId")?)?.to_owned(),
        occurrence: count(value.get("occurrence")?)?,
    })
}

fn read_theme(value: &Value) -> Option<SearchTheme> {
    match value.as_str()? {
        "dark" => Some(SearchTheme::Dark),
        "light" => Some(SearchTheme::Light),
        _ => None,
    }
}

/// `OrchestrationV2SearchThreadInput`; `None` is a payload Node refuses.
pub fn read_search_thread(payload: &Value) -> Option<OrchestrationV2SearchThreadInput> {
    let query = trimmed(payload.get("query")?)?;
    if query.encode_utf16().count() > QUERY_MAX_LENGTH {
        return None;
    }
    Some(OrchestrationV2SearchThreadInput {
        thread_id: trimmed(payload.get("threadId")?)?.to_owned(),
        theme: optional(payload, "theme", read_theme)?,
        skills: optional(payload, "skills", read_skills)?,
        query: query.to_owned(),
        index: optional(payload, "index", count)?,
        offset: optional(payload, "offset", integer)?,
        start: optional(payload, "start", read_start)?,
    })
}

/// A stored row this port cannot read, though Node may.
fn hands_back(error: &(dyn Error + 'static)) -> bool {
    iter::successors(Some(error), |error| (*error).source()).any(|error| {
        matches!(
            error.downcast_ref(),
            Some(ControlReadError::Read(read)) if matches!(read.cause, ReadCause::Deferred)
        )
    })
}

/// `OrchestrationV2SearchThreadError`, or the request handed back to Node.
fn search_error(error: &OrchestratorError) -> Failure {
    if hands_back(error) && !ortres_fs::collation::alone() {
        return hand_back_because(Deferred::Unsupported);
    }
    Failure::Fail(json!({
        "_tag": "OrchestrationV2SearchThreadError",
        "cause": cause_defect(error),
    }))
}

fn encode(frame: SearchFrame) -> Result<Value, Failure> {
    let result = frame.map_err(|error| search_error(&error))?;
    serde_json::to_value(result)
        .map_err(|error| Failure::Die(error_defect("Error", &error.to_string())))
}

/// `orchestration.searchThread`.
pub async fn search_thread(
    threads: &impl ThreadSearches,
    input: OrchestrationV2SearchThreadInput,
) -> Result<Value, Failure> {
    encode(threads.search_thread(input).await)
}

/// `orchestration.searchThreadStream`. A search that hands back says so as its only chunk.
/// Dropping the stream drops the search.
pub fn search_thread_stream(
    threads: Arc<impl ThreadSearches + 'static>,
    input: OrchestrationV2SearchThreadInput,
) -> ChunkStream {
    let (mut sender, frames) = mpsc::channel(0);
    // The service's stream borrows the service, so one future owns both and hands the frames over.
    let search = async move {
        let mut found = threads.search_thread_stream(input);
        while let Some(frame) = found.next().await {
            let chunk = encode(frame).map(|frame| vec![frame]);
            if sender.send(chunk).await.is_err() {
                break;
            }
        }
    };
    let search = search.into_stream().filter_map(|()| future::ready(None));
    stream::select(frames, search).boxed()
}

#[cfg(test)]
#[path = "orchestration_thread_search_tests.rs"]
mod tests;
