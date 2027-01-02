//! The reads of the service: each hydrates an imported v1 transcript first.

use ortres_shared::date_parse::date_parse;
use ortres_shared::js_text::locale_compare;
use ortres_shared::thread_transcript::thread_transcript_header;
use ortres_store::active_threads::ActiveThread;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::{Value, json};

use super::errors::{ThreadManagementError, ThreadTranscriptError};
use super::{ThreadManagement, ThreadManagementOrchestrator, ThreadRecords};
use crate::legacy_legacy_v1_thread_importer::LegacyV1ThreadImportError;
use crate::orchestrator::OrchestratorError;
use crate::orchestrator::prelude::{projection_error, required};
use crate::thread_history_paging::bytes_of_json;

/// `PROVIDER_SEND_TURN_MAX_FILE_BYTES`.
const PROVIDER_SEND_TURN_MAX_FILE_BYTES: usize = 50 * 1024 * 1024;

/// A thread as a caller names it: the project it must belong to, and its id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProjectThread<'a> {
    pub project_id: &'a str,
    pub thread_id: &'a str,
}

impl ProjectThread<'_> {
    /// `ThreadManagementProjectionLoadError`, for `map_err`.
    pub(super) fn load_error(self, cause: OrchestratorError) -> ThreadManagementError {
        ThreadManagementError::ProjectionLoad {
            project_id: self.project_id.to_owned(),
            thread_id: self.thread_id.to_owned(),
            cause: cause.into(),
        }
    }
}

/// `isListedThreadLineage(thread.lineage) && !isDelegatedAppThread(thread)`.
fn is_listed(thread: &ActiveThread) -> bool {
    thread.lineage.relationship_to_parent.as_deref() != Some("subagent")
        && thread.lineage.side_chat != Some(true)
        && !thread.lineage.workflow_step
        && thread.delegated_from.is_none()
}

impl<O: ThreadManagementOrchestrator> ThreadManagement<O> {
    /// `ensureLegacyTranscript`.
    pub async fn ensure_legacy_transcript(
        &self,
        thread_id: &str,
    ) -> Result<(), LegacyV1ThreadImportError> {
        let hydrated = self.services.legacy_importer.ensure_transcript(thread_id);
        let hydrated = hydrated.await;
        if let Err(cause) = &hydrated {
            tracing::warn!(thread_id, %cause, "Unable to hydrate migrated v1 thread transcript");
        }
        hydrated
    }

    /// `ensureProjectionTranscript`.
    pub(super) async fn ensure_projection_transcript(
        &self,
        thread_id: &str,
    ) -> Result<(), OrchestratorError> {
        let hydrated = self.ensure_legacy_transcript(thread_id).await;
        hydrated.map_err(projection_error(thread_id))
    }

    /// `getThreadRecords`.
    pub async fn get_thread_records(
        &self,
        thread_id: &str,
        fields: &[ProjectionRecordField],
        filter: ProjectionRecordFilter,
    ) -> Result<ThreadRecords, OrchestratorError> {
        self.ensure_projection_transcript(thread_id).await?;
        let orchestrator = &self.services.orchestrator;
        orchestrator
            .get_thread_records(thread_id, fields, filter)
            .await
    }

    /// `getProjectThreadRecords`.
    pub async fn get_project_thread_records(
        &self,
        input: ProjectThread<'_>,
        fields: &[ProjectionRecordField],
        filter: ProjectionRecordFilter,
    ) -> Result<ThreadRecords, ThreadManagementError> {
        let records = self
            .get_thread_records(input.thread_id, fields, filter)
            .await
            .map_err(|cause| input.load_error(cause))?;
        if required(&records.thread, "projectId") == input.project_id
            && records.thread["deletedAt"].is_null()
        {
            return Ok(records);
        }
        Err(ThreadManagementError::ThreadNotFound {
            project_id: input.project_id.to_owned(),
            thread_id: input.thread_id.to_owned(),
        })
    }

    /// `getThreadSnapshot`: `{ schemaVersion, snapshotSequence, projection }`.
    pub async fn get_thread_snapshot(&self, thread_id: &str) -> Result<Value, OrchestratorError> {
        self.ensure_projection_transcript(thread_id).await?;
        self.services
            .orchestrator
            .get_thread_snapshot(thread_id)
            .await
    }

    /// `getThreadTranscript`: `{ threadId, title, updatedAt, items }`. `environment_id` is the
    /// `getEnvironmentId` of `ServerEnvironmentIdentity`.
    pub async fn get_thread_transcript(
        &self,
        thread_id: &str,
        environment_id: &str,
    ) -> Result<Value, ThreadTranscriptError> {
        // It is never closed, so a permit always comes.
        let _permit = self.transcript_export_permits.acquire().await.ok();
        let fits = |size_bytes: usize| {
            if size_bytes > PROVIDER_SEND_TURN_MAX_FILE_BYTES {
                return Err(ThreadTranscriptError::TooLarge {
                    thread_id: thread_id.to_owned(),
                });
            }
            Ok(())
        };
        self.ensure_projection_transcript(thread_id).await?;
        let orchestrator = &self.services.orchestrator;
        let byte_floor = orchestrator
            .get_transcript_byte_floor(
                thread_id,
                i64::try_from(PROVIDER_SEND_TURN_MAX_FILE_BYTES).unwrap_or(i64::MAX),
            )
            .await?;
        fits(usize::try_from(byte_floor).unwrap_or(0))?;
        let mut snapshot = orchestrator.get_thread_snapshot(thread_id).await?;
        let projection = &mut snapshot["projection"];
        let items = projection["visibleTurnItems"].take();
        let mut transcript = json!({
            "threadId": projection["thread"]["id"],
            "title": projection["thread"]["title"],
            "updatedAt": projection["updatedAt"],
        });
        let mut size_bytes = thread_transcript_header(
            environment_id,
            required(&transcript, "title"),
            required(&transcript, "threadId"),
            required(&transcript, "updatedAt"),
        )
        .len();
        fits(size_bytes)?;
        for row in items.as_array().map_or(&[][..], Vec::as_slice) {
            size_bytes += bytes_of_json(row) + 1;
            fits(size_bytes)?;
        }
        transcript["items"] = items;
        Ok(transcript)
    }

    /// `listedThreadStatus` of active threads, without building their shells.
    pub async fn list_active_thread_statuses(
        &self,
        project_id: Option<&str>,
    ) -> Result<Vec<(String, String)>, OrchestratorError> {
        self.services
            .orchestrator
            .list_active_thread_statuses(project_id)
            .await
    }

    /// `listProjectThreads`. Omit `project_id` to list every project's threads. Side chats are
    /// never listed.
    pub async fn list_project_threads(
        &self,
        project_id: Option<&str>,
        include_subagents: bool,
    ) -> Result<Vec<ActiveThread>, ThreadManagementError> {
        let mut threads = self
            .services
            .orchestrator
            .list_active_threads(project_id)
            .await
            .map_err(|cause| ThreadManagementError::ProjectThreadsList {
                project_id: project_id.map(str::to_owned),
                cause: cause.into(),
            })?;
        threads.retain(|thread| {
            if include_subagents {
                thread.lineage.side_chat != Some(true)
            } else {
                is_listed(thread)
            }
        });
        let updated_at = |thread: &ActiveThread| date_parse(&thread.updated_at).unwrap_or(0);
        threads.sort_by(|left, right| {
            updated_at(right)
                .cmp(&updated_at(left))
                .then_with(|| locale_compare(&right.id, &left.id))
        });
        Ok(threads)
    }
}
