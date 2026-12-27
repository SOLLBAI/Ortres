#![allow(dead_code)]

//! `ThreadManagementService.getThreadRecords` and `.dispatch`, as inputs for the services that call
//! no more of it than that.

use std::error::Error;
use std::fmt;

use futures::future::BoxFuture;
use ortres_store::thread_records::records::ThreadRecords;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::Value;

use crate::event_sink::write_effect::WriteCause;
use crate::orchestrator::{OrchestratorError, OrchestratorV2DispatchResult};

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
    ) -> BoxFuture<'a, Result<OrchestratorV2DispatchResult, ThreadDispatchError>>;
}

/// What `dispatch` fails with.
#[derive(Debug)]
pub enum ThreadDispatchError {
    Orchestrator(OrchestratorError),
    /// A `ThreadManagementError`, or a defect, whose tag is empty.
    Management {
        tag: &'static str,
        error: WriteCause,
    },
}

impl ThreadDispatchError {
    /// The `_tag` of the TypeScript class.
    pub fn tag(&self) -> &'static str {
        match self {
            Self::Orchestrator(error) => error.tag(),
            Self::Management { tag, .. } => tag,
        }
    }
}

impl From<OrchestratorError> for ThreadDispatchError {
    fn from(error: OrchestratorError) -> Self {
        Self::Orchestrator(error)
    }
}

impl fmt::Display for ThreadDispatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Orchestrator(error) => error.fmt(f),
            Self::Management { error, .. } => error.fmt(f),
        }
    }
}

impl Error for ThreadDispatchError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Orchestrator(error) => error.source(),
            Self::Management { error, .. } => error.source(),
        }
    }
}
