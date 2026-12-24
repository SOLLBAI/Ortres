#![allow(dead_code)]

//! The default limits of `packages/provider-acp/src/server/AcpSessionRuntime.ts`.

use std::time::Duration;

pub const DEFAULT_SESSION_LOAD_TIMEOUT: Duration = Duration::from_secs(90);
/// A live child that never answers the handshake would otherwise hold the start open forever.
pub const STARTUP_REQUEST_TIMEOUT: Duration = Duration::from_secs(90);
pub const DEFAULT_SESSION_LOAD_REPLAY_IDLE_GAP: Duration = Duration::from_secs(2);
pub const DEFAULT_CANCEL_TIMEOUT: Duration = Duration::from_secs(15);
pub const MAX_STARTUP_METADATA_UPDATES: usize = 32;
/// In UTF-16 units. Antigravity can emit an accepted 16 KiB Google authorization URL on stderr.
pub const MAX_STDERR_CHUNK_LENGTH: usize = 32_768;

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;
    use crate::provider_acp::server_adapter::AcpClientInfo;
    use crate::provider_acp::server_adapter::acp_session_runtime_options::AcpSessionRuntimeOptions;
    use crate::provider_acp_registry::server_acp_registry_support::with_cline_thinking::AcpSpawnInput;

    fn spawn(env: Option<HashMap<String, String>>, extend_env: Option<bool>) -> AcpSpawnInput {
        AcpSpawnInput {
            command: "agent".to_owned(),
            args: Vec::new(),
            cwd: "/work".to_owned(),
            env,
            extend_env,
            shell: None,
        }
    }

    #[test]
    fn options_left_out_take_the_default_limits() {
        assert_eq!(DEFAULT_SESSION_LOAD_TIMEOUT.as_millis(), 90_000);
        assert_eq!(STARTUP_REQUEST_TIMEOUT.as_millis(), 90_000);
        assert_eq!(DEFAULT_SESSION_LOAD_REPLAY_IDLE_GAP.as_millis(), 2_000);
        assert_eq!(DEFAULT_CANCEL_TIMEOUT.as_millis(), 15_000);
        assert_eq!(MAX_STARTUP_METADATA_UPDATES, 32);
        assert_eq!(MAX_STDERR_CHUNK_LENGTH, 32_768);

        let client_info = AcpClientInfo {
            name: "test".to_owned(),
            title: None,
            version: "0.0.0".to_owned(),
        };
        let mut options = AcpSessionRuntimeOptions::new(spawn(None, None), client_info);
        assert_eq!(options.cwd, "/work");
        assert_eq!(options.startup_timeout, None);
        assert_eq!(options.session_load_timeout, None);
        assert_eq!(options.session_load_replay_idle_gap, None);
        assert_eq!(options.cancel_timeout, None);
        assert_eq!(options.authenticate_on_auth_required, None);
        assert!(options.authenticates_on_auth_required());
        options.authenticate_on_auth_required = Some(false);
        assert!(!options.authenticates_on_auth_required());
    }

    // AcpJsonRpcConnection.test.ts "does not restore ambient variables to a sanitized child
    // environment"; the child process itself belongs to the spawn.
    #[test]
    fn a_given_environment_is_complete_unless_the_spawn_extends_it() {
        let given = || Some(HashMap::from([("A".to_owned(), "b".to_owned())]));
        assert!(!spawn(given(), None).extends_env());
        assert!(!spawn(Some(HashMap::new()), None).extends_env());
        assert!(spawn(None, None).extends_env());
        assert!(spawn(given(), Some(true)).extends_env());
        assert!(!spawn(None, Some(false)).extends_env());
    }
}
