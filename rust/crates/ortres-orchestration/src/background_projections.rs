//! The reads of `ProjectionStoreV2` that the background services make about one thread.

use std::sync::Arc;

use futures::future::BoxFuture;
use ortres_store::control_reads::{ControlReadError, single_records};
use ortres_store::thread_records::records::{ThreadRecords, get_thread_records};
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::Value;

use crate::provider_commit_batch::BoxError;
use crate::sql_client::SqlClient;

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
