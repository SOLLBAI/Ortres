//! No test here lets ortresd run the threads, so each one sees what a client gets while Node does.
//! What the runtime answers is tested with it (`runtime_layer/tests/client.rs`).

use ortres_protocol::Session;
use pretty_assertions::assert_eq;

use super::*;
use crate::methods::{is_local, may_hand_back};

fn launch(text: &str) -> Value {
    json!({
        "commandId": "c",
        "projectId": "p",
        "title": "New thread",
        "modelSelection": { "instanceId": "codex", "model": "gpt-5.4" },
        "runtimeMode": "full-access",
        "interactionMode": "default",
        "workspaceStrategy": { "type": "root" },
        "initialMessage": { "text": text, "attachments": [] },
    })
}

/// A payload of each method that ortresd could answer.
fn payloads() -> Vec<(&'static str, Value)> {
    let archive = json!({ "type": "thread.archive", "commandId": "c", "threadId": "t" });
    vec![
        (DISPATCH_COMMAND, archive),
        (LAUNCH_THREAD, launch("Hi")),
        (WORKTREE_SETUP_CANCEL, json!({ "threadId": "t" })),
        (SUBSCRIBE_WORKTREE_SETUP, json!({ "threadId": "t" })),
        (FORCE_STOP_THREAD, json!({ "threadId": "t" })),
        (STOP_WORKFLOW, json!({ "threadId": "t", "subagentId": "s" })),
        (SUBSCRIBE_SHELL, json!({ "afterSequence": 1 })),
        (SUBSCRIBE_THREAD, json!({ "threadId": "t" })),
        (
            SUBSCRIBE_COMMAND_OUTPUT,
            json!({ "threadId": "t", "itemId": "i" }),
        ),
        (SUBSCRIBE_PROMPT_SUGGESTION, json!({ "threadId": "t" })),
    ]
}

fn granted(scopes: &[&str]) -> Vec<String> {
    scopes.iter().map(|&scope| scope.to_owned()).collect()
}

fn missing(scope: &str) -> Failure {
    require_scope(&[], scope).unwrap_err()
}

#[test]
fn node_answers_every_method_while_it_runs_the_threads() {
    let router = routes(Router::new(), &Arc::default());
    let session = Session::new(Arc::new(router), Vec::new());
    for (tag, payload) in payloads() {
        assert!(
            is_client_method(tag) && is_valid_input(tag, &payload),
            "{tag}"
        );
        assert!(!is_here(tag, &payload), "{tag}");
        let request = json!({ "_tag": "Request", "id": "1", "tag": tag, "payload": payload });
        assert!(!is_local(&request, &session), "{tag}");
    }
}

#[test]
fn nothing_goes_back_to_node_once_it_began() {
    for (tag, _) in payloads() {
        assert!(!may_hand_back(tag), "{tag}");
    }
}

#[test]
fn each_method_wants_the_scope_node_wants() {
    for (tag, payload) in payloads() {
        let scope = match tag {
            _ if UNARY.contains(&tag) => "orchestration:operate",
            _ => "orchestration:read",
        };
        assert_eq!(authorize(&[], tag, &payload), Err(missing(scope)), "{tag}");
        assert_eq!(
            authorize(&granted(&[scope]), tag, &payload),
            Ok(()),
            "{tag}"
        );
    }
}

/// RpcAuthorization.ts, `sendsProviderSignOutPrompt`.
#[test]
fn a_sign_out_prompt_also_wants_the_providers_scope() {
    let prompt = json!({
        "type": "message.dispatch", "commandId": "c", "threadId": "t", "messageId": "m",
        "createdBy": "user", "creationSource": "web", "text": "/logout", "attachments": [],
        "dispatchMode": { "type": "start_immediately" },
    });
    let operate = granted(&["orchestration:operate"]);
    let both = granted(&["orchestration:operate", "providers:manage"]);
    for (tag, prompt) in [
        (DISPATCH_COMMAND, prompt),
        (LAUNCH_THREAD, launch("/logout")),
    ] {
        assert!(is_valid_input(tag, &prompt));
        assert_eq!(
            authorize(&operate, tag, &prompt),
            Err(missing("providers:manage"))
        );
        assert_eq!(authorize(&both, tag, &prompt), Ok(()));
    }
}

#[tokio::test]
async fn a_request_that_comes_too_early_is_refused_and_not_guessed() {
    let scopes = Arc::new(granted(&["orchestration:operate", "orchestration:read"]));
    let too_early = Failure::Die(json!("ortresd does not run the threads"));
    for (tag, payload) in payloads() {
        let refused = if UNARY.contains(&tag) {
            unary(Arc::clone(&scopes), tag, payload).await.unwrap_err()
        } else {
            open(&scopes, tag, &payload).err().unwrap()
        };
        assert_eq!(refused, too_early, "{tag}");
    }
}
