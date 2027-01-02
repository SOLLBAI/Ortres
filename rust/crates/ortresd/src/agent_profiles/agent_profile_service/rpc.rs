#![allow(dead_code)]

//! `agentProfiles.subscribe`, `create`, `update`, `setArchived` and `delete`: the handlers at
//! `WS_METHODS.agentProfilesSubscribe` and below in apps/server/src/ws.ts.

use std::path::Path;
use std::sync::Arc;

use futures::stream::{self, BoxStream};
use futures::{StreamExt as _, TryStreamExt as _};
use ortres_protocol::{Failure, Router};
use serde_json::{Value, json};
use tokio::sync::OnceCell;

use super::{
    AgentProfileError, AgentProfileErrorReason, AgentProfileFields, AgentProfileService,
    AgentProfileUpdateInput, StoredAgentProfile, decode_profile_fields, is_agent_profile_id, layer,
    to_wire_agent_profile, trimmed,
};
use crate::methods::{Deferred, hand_back_because, require_scope};
use crate::node_calls::NodeCalls;
use crate::watch_directory_replacements::AbortOnDrop;

pub const AGENT_PROFILES_SUBSCRIBE: &str = "agentProfiles.subscribe";
pub const AGENT_PROFILES_CREATE: &str = "agentProfiles.create";
pub const AGENT_PROFILES_UPDATE: &str = "agentProfiles.update";
pub const AGENT_PROFILES_SET_ARCHIVED: &str = "agentProfiles.setArchived";
pub const AGENT_PROFILES_DELETE: &str = "agentProfiles.delete";

pub const UNARY: [&str; 4] = [
    AGENT_PROFILES_CREATE,
    AGENT_PROFILES_UPDATE,
    AGENT_PROFILES_SET_ARCHIVED,
    AGENT_PROFILES_DELETE,
];

/// The one [`AgentProfileService`] of this server. It starts to follow its folder when something
/// first needs it.
pub struct AgentProfilesHost {
    agent_profiles_dir: String,
    node: Option<Arc<NodeCalls>>,
    service: OnceCell<(Arc<AgentProfileService>, AbortOnDrop)>,
}

impl AgentProfilesHost {
    /// `agentProfilesDir` of `apps/server/src/config.ts`.
    pub fn new(state_dir: &Path, node: Option<Arc<NodeCalls>>) -> Self {
        let directory = state_dir.join("agent-profiles");
        Self {
            agent_profiles_dir: directory.to_string_lossy().into_owned(),
            node,
            service: OnceCell::new(),
        }
    }

    pub async fn service(&self) -> Result<Arc<AgentProfileService>, AgentProfileError> {
        let start = || layer(self.agent_profiles_dir.clone(), self.node.clone());
        let (service, _) = self.service.get_or_try_init(start).await?;
        Ok(Arc::clone(service))
    }
}

enum Call {
    Create(AgentProfileFields),
    Update(AgentProfileUpdateInput),
    SetArchived { id: String, archived: bool },
    Delete { id: String },
}

/// The method's input struct in packages/contracts/src/agentProfile.ts; `None` for anything it
/// would reject.
fn read(tag: &str, payload: &Value) -> Option<Call> {
    let payload = payload.as_object()?;
    let fields = || decode_profile_fields(payload).ok();
    if tag == AGENT_PROFILES_CREATE {
        return fields().map(Call::Create);
    }
    let id = payload.get("id")?.as_str()?;
    let id = is_agent_profile_id(id).then(|| id.to_owned())?;
    Some(match tag {
        AGENT_PROFILES_UPDATE => Call::Update(AgentProfileUpdateInput {
            fields: fields()?,
            id,
            expected_revision: trimmed(payload.get("expectedRevision")?, usize::MAX)?,
        }),
        AGENT_PROFILES_SET_ARCHIVED => Call::SetArchived {
            id,
            archived: payload.get("archived")?.as_bool()?,
        },
        AGENT_PROFILES_DELETE => Call::Delete { id },
        _ => return None,
    })
}

/// Whether Rust answers `payload`; anything else goes to Node.
pub fn is_valid_input(tag: &str, payload: &Value) -> bool {
    if tag == AGENT_PROFILES_SUBSCRIBE {
        return payload.is_object();
    }
    read(tag, payload).is_some()
}

fn failure(error: AgentProfileError) -> Failure {
    // Its `cause` is a Node error; Node repeats what failed and words it, unless that would write
    // a second time.
    if error.reason == AgentProfileErrorReason::Unavailable && !error.written {
        return hand_back_because(Deferred::Io);
    }
    let mut encoded = json!({ "_tag": "AgentProfileError", "reason": error.reason });
    if let Some(profile_id) = error.profile_id {
        encoded["profileId"] = Value::from(profile_id);
    }
    Failure::Fail(encoded)
}

/// The answer to one of the methods. Instructions can carry private prompts, so only a session
/// with `providers:manage` has `instructions_visible`.
pub async fn answer(
    tag: &str,
    host: &Arc<AgentProfilesHost>,
    payload: &Value,
    instructions_visible: bool,
) -> Result<Value, Failure> {
    let call = read(tag, payload).ok_or_else(|| hand_back_because(Deferred::Gate))?;
    let host = Arc::clone(host);
    let profile = move |stored: StoredAgentProfile| json!({ "profile": to_wire_agent_profile(&stored, instructions_visible) });
    // An interrupted request must not stop between the files a write touches, so it has its own
    // task.
    let answered = tokio::spawn(async move {
        let profiles = host.service().await?;
        match call {
            Call::Create(fields) => profiles.create(fields).await.map(profile),
            Call::Update(input) => profiles.update(input).await.map(profile),
            Call::SetArchived { id, archived } => {
                profiles.set_archived(&id, archived).await.map(profile)
            }
            Call::Delete { id } => {
                profiles.delete(&id).await?;
                Ok(json!({ "id": id }))
            }
        }
    });
    match answered.await {
        Ok(answer) => answer.map_err(failure),
        Err(join) => Err(Failure::Die(json!(join.to_string()))),
    }
}

pub fn mount_subscription(
    router: Router,
    scopes: &Arc<Vec<String>>,
    host: &Arc<AgentProfilesHost>,
) -> Router {
    let (scopes, host) = (scopes.clone(), host.clone());
    router.stream(AGENT_PROFILES_SUBSCRIBE, move |_, _| {
        if let Err(failure) = require_scope(&scopes, "orchestration:read") {
            return stream::once(async { Err(failure) }).boxed();
        }
        // Instructions can carry private prompts.
        let visible = require_scope(&scopes, "providers:manage").is_ok();
        subscribe(host.clone(), visible)
    })
}

/// `agentProfiles.subscribe`: every profile now, then again after each change. Node and this server
/// each read the folder, so a write of either is seen by both.
fn subscribe(
    host: Arc<AgentProfilesHost>,
    instructions_visible: bool,
) -> BoxStream<'static, Result<Vec<Value>, Failure>> {
    let snapshots = async move {
        let service = host.service().await.map_err(failure)?;
        let changes = service.stream_changes().map(move |snapshot| {
            let profiles: Vec<_> = (snapshot.profiles.iter())
                .map(|stored| to_wire_agent_profile(stored, instructions_visible))
                .collect();
            Ok::<_, Failure>(vec![json!({
                "profiles": profiles,
                "issues": snapshot.issues,
                "directory": snapshot.directory,
            })])
        });
        Ok::<_, Failure>(changes)
    };
    stream::once(snapshots).try_flatten().boxed()
}

#[cfg(test)]
#[path = "rpc_tests.rs"]
mod rpc_tests;
