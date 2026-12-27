//! `server.runStorageCleanup` of `apps/server/src/ws.ts`: `StorageCleanup.runNow`. It deletes the
//! user's files, and a caller that goes away does not stop the sweep.

use std::sync::Arc;

use ortres_protocol::Failure;
use serde_json::{Value, json};

use crate::owned_tables::{Caller, OwnedTables};
use crate::server_get_storage_cleanup_report::encode_report;
use crate::storage_cleanup::CleanupError;
use crate::storage_cleanup::live;
use crate::vcs_branch::VcsState;

pub fn is_valid_input(payload: &Value) -> bool {
    payload.is_object()
}

pub async fn handler(vcs: &Arc<VcsState>, tables: &Arc<OwnedTables>) -> Result<Value, Failure> {
    live::ensure_ours(tables, Caller::Client).await?;
    let cleanup = live::cleanup(vcs, tables).await.map_err(failure)?;
    let report = cleanup.run_now().await.map_err(failure)?;
    encode_report(&report).map_err(|_| {
        Failure::Die(json!(
            "Failed to encode response for RPC \"server.runStorageCleanup\""
        ))
    })
}

/// `runNow` fails only with `ServerSettingsError`, which arrives already encoded. Anything else is
/// a defect in Node.
fn failure(error: CleanupError) -> Failure {
    match error {
        CleanupError::Git(error) => Failure::Fail(error),
        CleanupError::Failed(message) => Failure::Die(json!(message)),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn validates_object_payloads_only() {
        assert!(is_valid_input(&json!({})));
        for payload in [json!(null), json!([]), json!("x"), json!(1), json!(true)] {
            assert!(!is_valid_input(&payload), "{payload}");
        }
    }

    #[test]
    fn an_encoded_error_fails_and_any_other_one_dies() {
        let settings = json!({ "_tag": "ServerSettingsError" });
        let Failure::Fail(error) = failure(CleanupError::Git(settings.clone())) else {
            panic!("expected a typed failure");
        };
        assert_eq!(error, settings);
        let Failure::Die(defect) = failure(CleanupError::Failed("broken".to_owned())) else {
            panic!("expected a defect");
        };
        assert_eq!(defect, json!("broken"));
    }
}
