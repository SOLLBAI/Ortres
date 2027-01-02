//! The reads of `ProjectionStoreV2` that the background services make.

use std::sync::Arc;

use futures::future::BoxFuture;
use ortres_store::control_reads::{ControlReadError, single_records};
use ortres_store::limit_recovery::{get_limit_recovery_candidates, get_limit_recovery_wake_at};
use ortres_store::settlement_candidates::{
    get_settlement_candidates, get_threads_with_pull_requests,
};
use ortres_store::shell_snapshot::get_shell_snapshot;
use ortres_store::shell_thread_rows::ShellRowOptions;
use ortres_store::thread_records::records::{ThreadRecords, get_thread_records};
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::Value;

use crate::event_sink::write_effect::WriteCause;
use crate::provider_commit_batch::BoxError;
use crate::pull_request_sync_reactor::PullRequestProjections;
use crate::sql_client::SqlClient;
use crate::thread_settlement_service::SettlementProjections;
use crate::usage_limit_recovery_worker::LimitRecoveryProjections;

type Read<'a, T> = BoxFuture<'a, Result<T, BoxError>>;

pub trait BackgroundProjections: Send + Sync {
    /// `getThread`. Fails for a thread that does not exist.
    fn get_thread<'a>(&'a self, thread_id: &'a str) -> Read<'a, Value>;

    fn get_thread_records<'a>(
        &'a self,
        thread_id: &'a str,
        fields: &'a [ProjectionRecordField],
        filter: ProjectionRecordFilter,
    ) -> Read<'a, ThreadRecords>;

    fn get_runtime_request<'a>(
        &'a self,
        thread_id: &'a str,
        request_id: &'a str,
    ) -> Read<'a, Option<Value>>;
}

fn boxed(error: ControlReadError) -> BoxError {
    Arc::new(error)
}

impl BackgroundProjections for SqlClient {
    fn get_thread<'a>(&'a self, thread_id: &'a str) -> Read<'a, Value> {
        Box::pin(async move {
            self.read(|connection| single_records::get_thread(connection, thread_id))
                .await
                .map_err(boxed)
        })
    }

    fn get_thread_records<'a>(
        &'a self,
        thread_id: &'a str,
        fields: &'a [ProjectionRecordField],
        filter: ProjectionRecordFilter,
    ) -> Read<'a, ThreadRecords> {
        Box::pin(async move {
            self.read(|connection| get_thread_records(connection, thread_id, fields, &filter))
                .await
                .map_err(boxed)
        })
    }

    fn get_runtime_request<'a>(
        &'a self,
        thread_id: &'a str,
        request_id: &'a str,
    ) -> Read<'a, Option<Value>> {
        Box::pin(async move {
            self.read(|connection| {
                single_records::get_runtime_request(connection, thread_id, request_id)
            })
            .await
            .map_err(boxed)
        })
    }
}

impl PullRequestProjections for SqlClient {
    fn get_threads_with_pull_requests<'a>(
        &'a self,
        thread_id: Option<&'a str>,
        include_archived: bool,
    ) -> Read<'a, Vec<Value>> {
        Box::pin(async move {
            self.read(|connection| {
                get_threads_with_pull_requests(connection, thread_id, include_archived)
            })
            .await
            .map_err(|error| Arc::new(error) as BoxError)
        })
    }
}

impl SettlementProjections for SqlClient {
    fn get_settlement_candidates<'a>(&'a self, thread_id: Option<&'a str>) -> Read<'a, Vec<Value>> {
        Box::pin(async move {
            self.read(|connection| get_settlement_candidates(connection, thread_id))
                .await
                .map_err(|error| Arc::new(error) as BoxError)
        })
    }

    fn get_thread<'a>(&'a self, thread_id: &'a str) -> Read<'a, Option<Value>> {
        Box::pin(async move {
            let read = self
                .read(|connection| single_records::get_thread(connection, thread_id))
                .await;
            match read {
                Ok(thread) => Ok(Some(thread)),
                Err(ControlReadError::ThreadNotFound(_)) => Ok(None),
                Err(error) => Err(boxed(error)),
            }
        })
    }

    fn get_shell_snapshot<'a>(&'a self, options: &'a ShellRowOptions) -> Read<'a, Value> {
        Box::pin(async move {
            self.read(|connection| get_shell_snapshot(connection, options))
                .await
                .ok_or_else(|| {
                    Arc::new(std::io::Error::other(
                        "The shell snapshot could not be read.",
                    )) as BoxError
                })
        })
    }
}

impl LimitRecoveryProjections for SqlClient {
    fn get_limit_recovery_candidates(
        &self,
        now_ms: i64,
        auto_resume: bool,
        snooze: bool,
    ) -> BoxFuture<'_, Result<Vec<Value>, WriteCause>> {
        Box::pin(async move {
            self.read(|connection| {
                get_limit_recovery_candidates(connection, now_ms, auto_resume, snooze)
            })
            .await
            .map_err(WriteCause::from)
        })
    }

    fn get_limit_recovery_wake_at(
        &self,
        now_ms: i64,
    ) -> BoxFuture<'_, Result<Option<i64>, WriteCause>> {
        Box::pin(async move {
            self.read(|connection| get_limit_recovery_wake_at(connection, now_ms))
                .await
                .map_err(WriteCause::from)
        })
    }
}
