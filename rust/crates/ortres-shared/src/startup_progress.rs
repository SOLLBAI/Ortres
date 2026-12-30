//! How a server without Node says that its first start is still copying and checking its data.
//!
//! The line goes to the server's output for the desktop keeper, and the same record is written to
//! a state file for the service takeover.

use std::time::Duration;

use serde::{Deserialize, Serialize};

pub const STARTUP_PROGRESS_PREFIX: &str = "ORTRES_STARTUP_PROGRESS ";
pub const STARTUP_PROGRESS_FILE: &str = "startup-progress.json";
/// The server reports at least this often while it is still starting.
pub const STARTUP_PROGRESS_INTERVAL: Duration = Duration::from_secs(5);

pub const STARTUP_PHASE_COPYING: &str = "copying";
pub const STARTUP_PHASE_CHECKING: &str = "checking";
pub const STARTUP_PHASE_STARTING: &str = "starting";

pub const STARTUP_COPYING_MESSAGE: &str =
    "Copying your data for the first start of Ortres. This can take several minutes.";
pub const STARTUP_CHECKING_MESSAGE: &str =
    "Checking your data before sign-in opens. This can take several minutes.";
pub const STARTUP_STARTING_MESSAGE: &str = "Starting Ortres. This can take several minutes.";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartupProgress {
    pub pid: u32,
    pub phase: String,
    pub message: String,
    pub sequence: u64,
    pub updated_at: i64,
}

pub fn startup_progress_line(progress: &StartupProgress) -> String {
    format!(
        "{STARTUP_PROGRESS_PREFIX}{}",
        serde_json::to_string(progress).unwrap_or_default()
    )
}

pub fn parse_startup_progress(line: &str) -> Option<StartupProgress> {
    line.strip_prefix(STARTUP_PROGRESS_PREFIX)
        .and_then(|json| serde_json::from_str(json).ok())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn reads_only_its_own_progress_lines() {
        let progress = StartupProgress {
            pid: 7,
            phase: STARTUP_PHASE_COPYING.to_owned(),
            message: STARTUP_COPYING_MESSAGE.to_owned(),
            sequence: 2,
            updated_at: 1_700_000_000_000,
        };
        let line = startup_progress_line(&progress);
        assert_eq!(parse_startup_progress(&line), Some(progress));
        assert_eq!(parse_startup_progress("hello"), None);
        assert_eq!(parse_startup_progress("ORTRES_STARTUP_PROGRESS {"), None);
        assert!(STARTUP_PROGRESS_INTERVAL <= Duration::from_secs(10));
    }
}
