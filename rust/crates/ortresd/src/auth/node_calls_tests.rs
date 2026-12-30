use pretty_assertions::assert_eq;

use super::*;
use crate::auth::environment_auth::tests::{Options, fixture};
use crate::auth::owner::open;

async fn ask(auth: &EnvironmentAuth, call: &str, input: Value) -> Result<Value, Failure> {
    let call = serde_json::from_value(json!({ "call": call, "input": input })).unwrap();
    run(auth, call).await
}

fn bearer(token: &Value) -> Value {
    let authorization = format!("Bearer {}", token.as_str().unwrap());
    json!({
        "method": "GET",
        "url": "/api/orchestration",
        "originalUrl": "/api/orchestration",
        "headers": { "host": "localhost:13773", "authorization": authorization },
    })
}

async fn agent(auth: &EnvironmentAuth, peer_link: bool) -> Value {
    let input = json!({
        "label": "Laptop",
        "access": "full-access",
        "peerLink": peer_link,
        "client": { "deviceType": "bot" },
        "approvedAtRevocationCount": null,
    });
    ask(auth, "issueMcpClientSession", input).await.unwrap()
}

/// The session of a client that paired with a startup code.
async fn paired(auth: &EnvironmentAuth) -> (String, Value) {
    let code = ask(auth, "issueStartupPairingCredential", Value::Null)
        .await
        .unwrap();
    let credential = code["credential"].as_str().unwrap();
    let token = auth
        .exchange_bootstrap_credential_for_access_token(
            credential,
            None,
            json!({ "deviceType": "desktop" }),
            None,
        )
        .await
        .unwrap();
    let request = bearer(&json!(token.access_token.value()));
    let session = auth.authenticate_http_request(&request).await.unwrap();
    (session.session_id, request)
}

async fn next(stream: &mut ChunkStream) -> Value {
    let mut batch = stream.next().await.unwrap().unwrap();
    assert_eq!(batch.len(), 1);
    batch.remove(0)
}

#[test]
fn every_unary_call_is_known() {
    for name in CALLS {
        let error = serde_json::from_value::<NodeCall>(json!({ "call": name, "input": 1 }));
        let error = error.err().unwrap().to_string();
        assert!(!error.contains("unknown variant"), "{name}: {error}");
    }
}

#[tokio::test]
async fn authenticates_a_request_for_each_use() {
    let f = fixture(Options::default()).await;
    let (session_id, request) = paired(&f.auth).await;
    for request_use in ["http", "rpc", "media"] {
        let input = json!({ "use": request_use, "request": request });
        let session = ask(&f.auth, "authenticate", input).await.unwrap();
        assert_eq!(session["sessionId"], json!(session_id));
        assert_eq!(session["method"], json!("bearer-access-token"));
        // Node reads a missing field as absent and null as malformed.
        assert_eq!(session.get("proofKeyThumbprint"), None);
    }
}

#[tokio::test]
async fn a_refusal_names_the_error_and_never_the_credential() {
    let f = fixture(Options::default()).await;
    let refusal = |request: Value| {
        let input = json!({ "use": "http", "request": request });
        let auth = f.auth.clone();
        async move { ask(&auth, "authenticate", input).await.unwrap_err() }
    };
    assert_eq!(
        refusal(json!({ "headers": {} })).await,
        Failure::Fail(json!({ "_tag": "ServerAuthMissingCredentialError" }))
    );
    let Failure::Fail(error) = refusal(bearer(&json!("s3cret-token"))).await else {
        panic!("not a refusal");
    };
    assert_eq!(error["_tag"], json!("ServerAuthInvalidCredentialError"));
    assert!(!error.to_string().contains("s3cret-token"));

    let input = json!({ "code": "NO-SUCH-CODE", "access": "read-only", "peerLink": false });
    let error = ask(&f.auth, "consumeMcpApprovalCode", input).await;
    assert_eq!(
        error.unwrap_err(),
        Failure::Fail(json!({
            "_tag": "ServerAuthMcpApprovalCodeError",
            "reason": "unknown_or_used",
        }))
    );
}

#[tokio::test]
async fn an_agents_token_opens_only_the_mcp_endpoint_until_it_is_revoked() {
    let f = fixture(Options::default()).await;
    let issued = agent(&f.auth, true).await;
    let request = bearer(&issued["token"]);
    let client = || {
        ask(
            &f.auth,
            "authenticateMcpClient",
            json!({ "request": request }),
        )
    };
    let known = client().await.unwrap();
    assert_eq!(known["sessionId"], issued["sessionId"]);
    assert_eq!(known["access"], json!("full-access"));
    assert_eq!(known["peerLink"], json!(true));
    assert!(known["linkExpiresAt"].is_string());
    let elsewhere = json!({ "use": "rpc", "request": request });
    assert!(ask(&f.auth, "authenticate", elsewhere).await.is_err());

    let token = json!({ "token": issued["token"] });
    let revoked = ask(&f.auth, "revokeMcpClientToken", token.clone()).await;
    assert_eq!(revoked, Ok(json!(true)));
    let again = ask(&f.auth, "revokeMcpClientToken", token).await;
    assert_eq!(again, Ok(json!(false)));
    assert!(client().await.is_err());
}

#[tokio::test]
async fn a_revoked_session_ends_the_wait_of_its_socket() {
    let f = fixture(Options::default()).await;
    let (session_id, _) = paired(&f.auth).await;
    let input = json!({ "sessionId": session_id, "proofKeyThumbprint": null });
    let waiting = ask(&f.auth, "awaitInvalidation", input);
    let revoking = async {
        // Whichever comes first, the wait sees the revocation.
        f.auth.revoke_session(&session_id).await.unwrap();
    };
    let (ended, ()) = future::join(waiting, revoking).await;
    assert_eq!(ended, Ok(Value::Null));
}

#[tokio::test]
async fn counts_a_socket_for_as_long_as_node_keeps_the_stream() {
    let f = fixture(Options::default()).await;
    let (session_id, _) = paired(&f.auth).await;
    let mut told = changes(&f.auth);
    assert_eq!(next(&mut told).await, json!({ "type": "ready" }));

    let mut socket = connected(f.auth.clone(), session_id.clone());
    assert_eq!(next(&mut socket).await, Value::Null);
    let up = next(&mut told).await;
    assert_eq!(up["type"], json!("clientUpserted"));
    assert_eq!(up["clientSession"]["sessionId"], json!(session_id));
    assert_eq!(up["clientSession"]["connected"], json!(true));

    drop(socket);
    let down = next(&mut told).await;
    assert_eq!(down["clientSession"]["connected"], json!(false));

    // Nobody waited for the answer: counted and taken back, in that order.
    drop(connected(f.auth.clone(), session_id));
    let up = next(&mut told).await;
    assert_eq!(up["clientSession"]["connected"], json!(true));
    let down = next(&mut told).await;
    assert_eq!(down["clientSession"]["connected"], json!(false));
}

#[tokio::test]
async fn tells_of_pairing_links_and_revocations() {
    let f = fixture(Options::default()).await;
    let (session_id, _) = paired(&f.auth).await;
    let mut told = changes(&f.auth);
    assert_eq!(next(&mut told).await, json!({ "type": "ready" }));
    let input = json!({ "scopes": ["orchestration:read"], "label": "Phone", "ttlMs": 60_000 });
    let link = ask(&f.auth, "createPairingLink", input).await.unwrap();
    let added = next(&mut told).await;
    assert_eq!(added["type"], json!("pairingLinkUpserted"));
    assert_eq!(added["pairingLink"]["id"], link["id"]);
    assert!(
        !added
            .to_string()
            .contains(link["credential"].as_str().unwrap())
    );

    f.auth.revoke_session(&session_id).await.unwrap();
    let removed = json!({ "type": "clientRemoved", "sessionId": session_id });
    assert_eq!(next(&mut told).await, removed);
}

#[test]
fn nothing_is_answered_while_ortresd_does_not_own_sign_in() {
    for owner in [
        AuthOwner::new(false, None),
        AuthOwner::new(true, Some(open)),
    ] {
        assert!(matches!(sign_in(&owner), Err(Failure::Die(_))));
    }
}
