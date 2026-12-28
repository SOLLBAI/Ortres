//! No test here lets ortresd run the threads, so each one sees what a client gets while Node does.
//! What the services answer is tested with them (`mcp_apps`, `secrets/secret_requests`).

use ortres_protocol::Session;
use pretty_assertions::assert_eq;

use super::*;
use crate::methods;

fn payloads() -> Vec<(&'static str, Value)> {
    let of_item = |more: Value| {
        let mut payload = json!({ "threadId": "t", "itemId": "i" });
        for (key, value) in more.as_object().unwrap() {
            payload[key] = value.clone();
        }
        payload
    };
    let server = json!({ "threadId": "t", "providerThreadId": "p", "server": "s" });
    let mut callback = server.clone();
    callback["callbackUrl"] = json!("http://localhost/callback");
    vec![
        (
            ANSWER_SECRET,
            json!({ "threadId": "t", "turnItemId": "i", "answer": { "type": "decline" } }),
        ),
        (
            ACCEPT_URL_AUTH,
            json!({ "instanceId": "agent", "elicitationId": "e" }),
        ),
        (
            CALL_TOOL,
            of_item(json!({ "name": "tool", "arguments": {} })),
        ),
        (TOOL_INFO, of_item(json!({ "name": "tool" }))),
        (READ_RESOURCE, of_item(json!({ "uri": "ui://page" }))),
        (
            UPDATE_MODEL_CONTEXT,
            of_item(json!({ "conversationThreadId": "t" })),
        ),
        (SIGN_IN_START, server),
        (SIGN_IN_COMPLETE, callback),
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
    let router = routes(Router::new(), &Arc::default(), Path::new("secrets"));
    let session = Session::new(Arc::new(router), Vec::new());
    assert_eq!(payloads().len(), METHODS.len());
    for (tag, payload) in payloads() {
        assert!(handles(tag) && is_valid_input(tag, &payload), "{tag}");
        assert!(!is_here(tag, &payload), "{tag}");
        let request = json!({ "_tag": "Request", "id": "1", "tag": tag, "payload": payload });
        assert!(!methods::is_local(&request, &session), "{tag}");
    }
}

#[test]
fn node_gets_what_its_schema_may_refuse() {
    for (tag, payload) in payloads() {
        assert!(!is_valid_input(tag, &json!({})), "{tag}");
        for key in payload.as_object().unwrap().keys() {
            let mut blank = payload.clone();
            blank[key] = json!(" ");
            assert!(!is_valid_input(tag, &blank), "{tag} {key}");
        }
    }
    let long = json!({ "instanceId": "agent", "elicitationId": "e".repeat(257) });
    assert!(!is_valid_input(ACCEPT_URL_AUTH, &long));
}

#[test]
fn only_what_changed_nothing_yet_goes_back_to_node() {
    for (tag, _) in payloads() {
        let expected = matches!(tag, ANSWER_SECRET | ACCEPT_URL_AUTH);
        assert_eq!(methods::may_hand_back(tag), expected, "{tag}");
    }
}

#[test]
fn each_method_wants_the_scope_node_wants() {
    for (tag, payload) in payloads() {
        let scope = match tag {
            TOOL_INFO | READ_RESOURCE => "orchestration:read",
            ACCEPT_URL_AUTH | SIGN_IN_START | SIGN_IN_COMPLETE => "providers:manage",
            _ => "orchestration:operate",
        };
        assert_eq!(authorize(&[], tag, &payload), Err(missing(scope)), "{tag}");
        let granted = granted(&[scope]);
        assert_eq!(authorize(&granted, tag, &payload), Ok(()), "{tag}");
    }
}

/// RpcAuthorization.ts: the server reads a secret that the caller names.
#[test]
fn a_reference_answer_also_wants_the_providers_scope() {
    let payload = json!({ "threadId": "t", "turnItemId": "i", "answer": {
        "type": "reference", "reference": { "provider": "op", "reference": "op://a/b" },
    } });
    let operate = granted(&["orchestration:operate"]);
    assert_eq!(
        authorize(&operate, ANSWER_SECRET, &payload),
        Err(missing("providers:manage"))
    );
    let both = granted(&["orchestration:operate", "providers:manage"]);
    assert_eq!(authorize(&both, ANSWER_SECRET, &payload), Ok(()));
}

#[tokio::test]
async fn a_request_that_comes_too_early_is_refused_and_not_guessed() {
    let scopes = Arc::new(granted(&[
        "orchestration:operate",
        "orchestration:read",
        "providers:manage",
    ]));
    let folder: Arc<Path> = Arc::from(Path::new("secrets"));
    for (tag, payload) in payloads() {
        let refused = unary(Arc::clone(&scopes), Arc::clone(&folder), tag, payload).await;
        let too_early = Failure::Die(json!("ortresd does not run the threads"));
        assert_eq!(refused, Err(too_early), "{tag}");
    }
}
