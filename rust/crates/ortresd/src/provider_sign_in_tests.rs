#![allow(clippy::unwrap_used)]

use ortres_protocol::Session;

use super::*;
use crate::methods::is_local;

fn request(tag: &str, payload: &Value) -> Value {
    json!({ "_tag": "Request", "id": "1", "tag": tag, "payload": payload, "headers": [] })
}

fn valid_requests() -> Vec<(&'static str, Value)> {
    let of_flow = json!({ "instanceId": "signin", "flowId": "f" });
    let mut respond = of_flow.clone();
    respond["interactionId"] = json!("i");
    respond["response"] = json!({ "type": "browser", "action": "accept" });
    let mut complete = of_flow.clone();
    complete["callbackUrl"] = json!("http://localhost/callback");
    let transferred = json!({
        "registration": { "clientId": "oaiapp_test" },
        "credentials": {
            "clientId": "oaiapp_test",
            "accessToken": "access",
            "refreshToken": "refresh",
            "expiresAt": 1,
            "earliestRefreshAt": null,
            "scopes": [],
            "subject": "user-test",
            "email": null,
            "idToken": "identity",
            "issuer": "https://identity.test",
        },
    });
    vec![
        (START, json!({ "instanceId": "signin" })),
        (RESPOND, respond),
        (COMPLETE, complete),
        (CANCEL, of_flow),
        (
            REMOVE_METHOD,
            json!({ "instanceId": "signin", "methodId": "m" }),
        ),
        (LOGOUT, json!({ "instanceId": "signin" })),
        (
            IMPORT_PROFILE,
            json!({ "instanceId": "signin", "profile": transferred }),
        ),
        (SUBSCRIBE, json!({ "instanceId": "signin" })),
        (LOGOUT_ACP_REGISTRY, json!({ "instanceId": "signin" })),
    ]
}

#[test]
fn takes_only_what_node_accepts() {
    let session = Session::new(Arc::new(Router::new()), Vec::new());
    for (tag, valid) in valid_requests() {
        assert!(is_local(&request(tag, &valid), &session), "{tag}");
        for field in valid.as_object().unwrap().keys() {
            for value in [json!(null), json!(1), json!("")] {
                let mut payload = valid.clone();
                payload[field] = value;
                let taken = is_local(&request(tag, &payload), &session);
                assert!(!taken, "{tag} {payload}");
            }
        }
        for payload in [json!(null), json!([]), json!({})] {
            assert!(!is_local(&request(tag, &payload), &session), "{tag}");
        }
    }
}
