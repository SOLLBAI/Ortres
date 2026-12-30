//! `server.updateSettings` (apps/server/src/ws.ts): `updateSettings` and `updateProviderInstance`
//! of apps/server/src/serverSettings.ts.
//!
//! `settings.json` and the secret store beside it are the only state. Node writes them too, for
//! its own changes and for the requests handed back to it, so a change here holds Node's own write
//! lock on them. Node reads both again, and tells the parts of it that follow the settings,
//! before it takes that lock back; the client hears its answer after that.
//!
//! Whatever is handed back is decided before anything is written, or put back first. That is a
//! file `crate::server_settings` would not answer for, a file it would not answer for after the
//! change, every change Node refuses (its error is its own), and SSH device hosts, which Node
//! first compares with this machine.

pub(crate) mod plan;
pub mod scopes;
pub(crate) mod secrets;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::FutureExt;
use ortres_protocol::{Failure, Router};
use ortres_shared::atomic_write::write_file_string_atomically;
use serde_json::{Map, Value, json};

use self::secrets::NotApplied;
use crate::agent_sessions::SettingsSource;
use crate::auth_server_secret_store::ServerSecretStore;
use crate::methods::{HandBack, hand_back_because, require_scope};
use crate::node_calls::NodeCalls;
use crate::server_settings::{SettingsClient, answer_from_file, ask_owner, js_reorders_key};
use crate::server_settings_codec::patch::{decode_client_patch, decode_instance_mutation};
use crate::shared_file_turn::{SharedFiles, StillHeld, take_turn};

pub const UPDATE_SETTINGS: &str = "server.updateSettings";

/// The decoded request.
pub(crate) struct Update {
    pub patch: Map<String, Value>,
    pub instance_mutation: Option<Value>,
}

impl Update {
    pub(crate) fn read(payload: &Value) -> Option<Self> {
        let payload = payload.as_object()?;
        let is_nodes = |(key, value): (&String, &Value)| {
            !matches!(key.as_str(), "patch" | "providerInstanceMutation")
                || holds_reordered_key(value)
        };
        if !ortres_fs::collation::alone() && payload.iter().any(is_nodes) {
            return None;
        }
        let patch = decode_client_patch(payload.get("patch")?)?;
        Some(Self {
            patch,
            instance_mutation: match payload.get("providerInstanceMutation") {
                None => None,
                Some(mutation) => Some(decode_instance_mutation(mutation)?),
            },
        })
    }

    /// The owner of the settings drops the hosts that are this machine, which takes `ssh -G` and
    /// DNS.
    fn names_device_hosts(&self) -> bool {
        let hosts = self.patch.get("deviceHosts").and_then(Value::as_array);
        hosts.is_some_and(|hosts| !hosts.is_empty())
    }
}

fn holds_reordered_key(value: &Value) -> bool {
    match value {
        Value::Object(entries) => entries
            .iter()
            .any(|(key, value)| js_reorders_key(key) || holds_reordered_key(value)),
        Value::Array(items) => items.iter().any(holds_reordered_key),
        _ => false,
    }
}

/// A request this module can answer; any other goes to Node, and so does one with device hosts
/// while there is a Node.
pub fn is_valid_input(payload: &Value) -> bool {
    Update::read(payload).is_some()
}

/// Where the settings are, and who may see what of them.
#[derive(Clone)]
struct Target {
    settings_path: PathBuf,
    client: SettingsClient,
}

pub fn route(
    router: Router,
    scopes: &[String],
    node: &Arc<NodeCalls>,
    settings: &SettingsSource,
    client: SettingsClient,
) -> Router {
    let (scopes, node) = (scopes.to_vec(), Arc::clone(node));
    let managed_policy = settings.managed_policy;
    let target = Target {
        settings_path: settings.path.clone(),
        client,
    };
    router.unary(UPDATE_SETTINGS, move |payload, _| {
        let update = Update::read(&payload)
            .filter(|update| node.answers_here() || !update.names_device_hosts())
            .ok_or_else(|| hand_back_because(HandBack::Gate));
        let update = update.and_then(|update| {
            for scope in scopes::required(&update.patch, update.instance_mutation.is_some()) {
                require_scope(&scopes, scope)?;
            }
            // A policy vets each write, and only Node reads it.
            if managed_policy {
                return Err(unsupported());
            }
            Ok(update)
        });
        let (node, target) = (Arc::clone(&node), target.clone());
        async move {
            let update = update?;
            if let Some(answer) = ask_owner(&node, UPDATE_SETTINGS, &payload, target.client) {
                return answer.await;
            }
            answer(node, target, update).await
        }
        .boxed()
    })
}

async fn answer(node: Arc<NodeCalls>, target: Target, update: Update) -> Result<Value, Failure> {
    // A request that is interrupted must not give the lock back in the middle of its write.
    tokio::spawn(async move {
        let turn = take_turn(Some(&node), SharedFiles::Settings)
            .await
            .ok_or_else(|| hand_back_because(HandBack::Lease))?;
        let still_held = turn.still_held();
        let answer =
            tokio::task::spawn_blocking(move || apply(&update, &target, &still_held)).await;
        turn.release().await;
        answer.map_err(|join| Failure::Die(json!(join.to_string())))?
    })
    .await
    .map_err(|join| Failure::Die(json!(join.to_string())))?
}

fn unsupported() -> Failure {
    hand_back_because(HandBack::Unsupported)
}

fn io_failed() -> Failure {
    hand_back_because(HandBack::Io)
}

/// `updateAndPersistSettings`, under the write lock.
fn apply(update: &Update, target: &Target, still_held: &StillHeld) -> Result<Value, Failure> {
    let path: &Path = &target.settings_path;
    let secrets_dir = path.parent().ok_or_else(unsupported)?.join("secrets");
    let text = std::fs::read_to_string(path).map_err(|_| unsupported())?;
    answer_from_file(&text, &secrets_dir, target.client).ok_or_else(unsupported)?;
    let plan = plan::plan(&text, update).ok_or_else(unsupported)?;
    // Which secrets are stored does not decide whether there is an answer, only what it says.
    answer_from_file(&plan.text, &secrets_dir, target.client).ok_or_else(unsupported)?;

    let store = ServerSecretStore::open(secrets_dir.clone()).map_err(|_| io_failed())?;
    let written = secrets::apply(&store, &plan.secret_changes, &**still_held).map_err(|error| {
        hand_back_because(match error {
            NotApplied::LockLost => HandBack::Lease,
            NotApplied::Read(..) | NotApplied::Write(..) => HandBack::Io,
        })
    })?;
    let saved = answer_from_file(&plan.text, &secrets_dir, target.client)
        .ok_or_else(io_failed)
        .and_then(|answer| {
            if !still_held() {
                return Err(hand_back_because(HandBack::Lease));
            }
            write_file_string_atomically(path, &plan.text).map_err(|_| io_failed())?;
            Ok(answer)
        });
    if saved.is_err() {
        written.roll_back(&store);
    }
    saved
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
