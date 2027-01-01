//! The server methods behind what a team's rules ask for.

use ortres_shared::team_runtime::runtime::{Call, NewThread, Place, StartTurn};
use serde_json::{Value, json};

use crate::live::commands::{DISPATCH_COMMAND, new_id};
use crate::screens::agents::workspace::access::runtime_mode;
use crate::screens::agents::workspace::profiles::profile_fields;

const MESSAGE_PAGE: u32 = 60;
const LAUNCH: &str = "orchestration.launchThread";
pub const SESSION_TAG: &str = "agents-team-session";

/// Whose calls these are.
pub struct Caller<'a> {
    pub project_id: &'a str,
    pub root: &'a str,
    /// Names this app to the server among the clients that run team requests.
    pub client_id: &'a str,
}

fn model_selection(turn: &StartTurn) -> Value {
    let mut selection = json!({ "instanceId": turn.instance_id, "model": turn.model });
    if let Some((id, value)) = &turn.effort {
        selection["options"] = json!([{ "id": id, "value": value }]);
    }
    selection
}

fn start(turn: &StartTurn, project_id: &str) -> (&'static str, Value) {
    let Some(NewThread {
        title,
        profile_id,
        place,
    }) = &turn.creates
    else {
        let command = json!({
            "type": "message.dispatch",
            "createdBy": "user",
            "creationSource": "web",
            "threadId": turn.thread_id,
            "messageId": turn.message_id,
            "text": turn.text,
            "attachments": [],
            "modelSelection": model_selection(turn),
            // Waits for the running turn: each request needs a turn and an answer of its own, and
            // some harnesses end the turn before they read a message sent into it.
            "dispatchMode": { "type": "queue_after_active" },
        });
        return (DISPATCH_COMMAND, command);
    };
    let mut launch = json!({
        "creationSource": "web",
        "threadId": turn.thread_id,
        "projectId": project_id,
        "title": title,
        "generateTitle": true,
        "modelSelection": model_selection(turn),
        "runtimeMode": runtime_mode(&turn.execution_mode),
        "interactionMode": "default",
        "workspaceStrategy": match place {
            Place::ProjectFolder => json!({ "type": "root" }),
            Place::NewWorktree => json!({ "type": "worktree", "baseRef": "HEAD" }),
            Place::Worktree { path, branch: None } => {
                json!({ "type": "existing_worktree", "worktreePath": path })
            }
            Place::Worktree { path, branch } => {
                json!({ "type": "existing_worktree", "worktreePath": path, "branch": branch })
            }
        },
        "initialMessage": {
            "messageId": turn.message_id,
            "text": turn.text,
            "attachments": [],
        },
    });
    if let Some(profile_id) = profile_id {
        launch["agentProfileId"] = json!(profile_id);
    }
    (LAUNCH, launch)
}

/// The method and payload of a call. A command gets its id here, once: the server answers a
/// repeated id from its receipt, so the same payload can go again after a lost connection.
pub fn request(call: &Call, caller: &Caller) -> (&'static str, Value) {
    let project_id = caller.project_id;
    let (method, mut payload) = match call {
        Call::Load => (
            "teamWorkspace.get",
            json!({ "projectId": project_id, "messagesPerConversation": MESSAGE_PAGE }),
        ),
        Call::Save { state, revision } => {
            let mut payload = json!({ "projectId": project_id, "state": state });
            if let Some(revision) = revision {
                payload["revision"] = revision.clone();
            }
            ("teamWorkspace.save", payload)
        }
        Call::Claim { request_id } => (
            "teamWorkspace.claimRequest",
            json!({
                "projectId": project_id,
                "requestId": request_id,
                "clientId": caller.client_id,
            }),
        ),
        Call::Release {
            request_id,
            settled,
        } => (
            "teamWorkspace.releaseRequest",
            json!({
                "projectId": project_id,
                "requestId": request_id,
                "clientId": caller.client_id,
                "settled": settled,
            }),
        ),
        Call::StartTurn(turn) => start(turn, project_id),
        Call::Interrupt { thread_id, reason } => {
            let mut command = json!({ "type": "thread.stop", "threadId": thread_id });
            if let Some(reason) = reason {
                command["reason"] = json!(reason);
            }
            (DISPATCH_COMMAND, command)
        }
        Call::DeleteThread {
            thread_id,
            with_history,
        } => {
            let mut command = json!({ "type": "thread.delete", "threadId": thread_id });
            if *with_history {
                command["deleteProviderHistory"] = json!(true);
            }
            (DISPATCH_COMMAND, command)
        }
        Call::StartQueuedRun { thread_id, run_id } => (
            DISPATCH_COMMAND,
            json!({ "type": "queued-run.start", "threadId": thread_id, "runId": run_id }),
        ),
        Call::CancelQueuedRun { thread_id, run_id } => (
            DISPATCH_COMMAND,
            json!({ "type": "queued-run.cancel", "threadId": thread_id, "runId": run_id }),
        ),
        Call::TagSession { thread_id } => (
            DISPATCH_COMMAND,
            json!({
                "type": "thread.tag.set",
                "threadId": thread_id,
                "tag": SESSION_TAG,
                "tagged": true,
            }),
        ),
        Call::MoveSession {
            thread_id,
            worktree,
        } => {
            let (path, branch) = worktree.clone().unzip();
            (
                DISPATCH_COMMAND,
                json!({
                    "type": "thread.metadata.update",
                    "threadId": thread_id,
                    "branch": branch,
                    "worktreePath": path,
                }),
            )
        }
        Call::GitStatus { folder } => (
            "vcs.refreshStatus",
            json!({ "cwd": folder, "localOnly": true }),
        ),
        Call::NewBranch {
            folder,
            name,
            start,
        } => (
            "vcs.createRef",
            json!({
                "cwd": folder,
                "refName": name,
                "startPoint": start,
                "switchRef": true,
                "clearCaches": true,
            }),
        ),
        Call::NewWorktree { branch } => (
            "vcs.createWorktree",
            json!({
                "cwd": caller.root,
                "refName": "HEAD",
                "newRefName": branch,
                "path": null,
            }),
        ),
        Call::CreateProfile { agent } => ("agentProfiles.create", profile_fields(agent)),
    };
    if matches!(method, DISPATCH_COMMAND | LAUNCH) {
        payload["commandId"] = json!(new_id());
    }
    (method, payload)
}

/// Whether the same payload may be sent again when the connection was lost before the answer.
pub fn can_repeat(method: &str) -> bool {
    matches!(method, DISPATCH_COMMAND | LAUNCH)
}
