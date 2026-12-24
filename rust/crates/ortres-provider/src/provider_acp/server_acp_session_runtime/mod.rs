#![allow(dead_code)]

//! Port of `packages/provider-acp/src/server/AcpSessionRuntime.ts`.

use std::fmt;

pub mod config_options;
pub mod connection;
pub mod events;
pub mod lifecycle;
pub mod linux_cgroup;
pub mod load;
pub mod load_gate;
pub mod options;
pub mod pool;
pub mod process_tree;
pub mod prompt;
pub mod runtime;
pub mod spawn;
pub mod start;
pub mod startup_auth;
pub mod state;
pub mod terminate;
pub mod windows_taskkill;

pub use runtime::{acp_session_runtime_layer, acp_shared_process_pools, make_acp_session_runtime};

#[cfg(test)]
mod mock_agent_tests;

#[derive(Debug, Clone, PartialEq, Default)]
pub struct AcpProcessGroupTerminationError {
    pub detail: String,
    pub pid: Option<i64>,
    pub exit_code: Option<f64>,
    pub cause: Option<String>,
}

impl AcpProcessGroupTerminationError {
    pub fn new(detail: impl Into<String>) -> Self {
        Self {
            detail: detail.into(),
            ..Self::default()
        }
    }
}

impl fmt::Display for AcpProcessGroupTerminationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.detail)
    }
}

impl std::error::Error for AcpProcessGroupTerminationError {}
