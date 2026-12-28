#![allow(dead_code)]

//! `ThreadManagementService.getThreadRecords` and `.dispatch`, as inputs for the services that call
//! no more of it than that.

use futures::future::BoxFuture;
use ortres_store::thread_records::records::ThreadRecords;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::Value;

use crate::orchestrator::{OrchestratorError, OrchestratorV2DispatchResult};
use crate::thread_management_service::{ThreadManagement, ThreadManagementFailure};

pub trait ThreadRecordReads: Send + Sync {
    /// `getThreadRecords`.
    fn get_thread_records<'a>(
        &'a self,
        thread_id: &'a str,
        fields: &'a [ProjectionRecordField],
        filter: ProjectionRecordFilter,
    ) -> BoxFuture<'a, Result<ThreadRecords, OrchestratorError>>;
}

pub trait ThreadDispatch: Send + Sync {
    /// `dispatch` of an `OrchestrationV2ServerCommand`.
    fn dispatch<'a>(
        &'a self,
        command: &'a Value,
    ) -> BoxFuture<'a, Result<OrchestratorV2DispatchResult, ThreadManagementFailure>>;
}

impl ThreadRecordReads for ThreadManagement {
    fn get_thread_records<'a>(
        &'a self,
        thread_id: &'a str,
        fields: &'a [ProjectionRecordField],
        filter: ProjectionRecordFilter,
    ) -> BoxFuture<'a, Result<ThreadRecords, OrchestratorError>> {
        Box::pin(Self::get_thread_records(self, thread_id, fields, filter))
    }
}

impl ThreadDispatch for ThreadManagement {
    fn dispatch<'a>(
        &'a self,
        command: &'a Value,
    ) -> BoxFuture<'a, Result<OrchestratorV2DispatchResult, ThreadManagementFailure>> {
        Box::pin(Self::dispatch(self, command))
    }
}
