#![allow(dead_code)]

//! Port of the process-tree and Linux cgroup helpers in
//! `packages/provider-acp/src/server/AcpSessionRuntime.ts`.

use std::fmt;

pub mod linux_cgroup;
pub mod process_tree;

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

mod startup;
pub use startup::{AcpSessionRuntime, AcpStartupError, AcpStartupOptions};

mod session;
pub use session::{AcpSession, AcpSessionOptions};

mod stop;

mod pool;
pub use pool::{AcpSharedProcessPool, AcpSharedSession};

mod relay;
pub use relay::relay_stdio;

mod config;
pub use config::AcpConfigValue;
