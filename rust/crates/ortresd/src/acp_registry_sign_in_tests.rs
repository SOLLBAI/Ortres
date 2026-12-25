#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use futures::poll;
use pretty_assertions::assert_eq;
use tokio::sync::oneshot;

use super::*;

fn state(phase: &str, interaction: Option<Value>) -> ProviderAuthState {
    serde_json::from_value(json!({
        "instanceId": "instance",
        "phase": phase,
        "flowId": "flow",
        "authorizationUrl": null,
        "expiresAt": null,
        "message": null,
        "interaction": interaction,
        "credentialOwner": "provider",
    }))
    .unwrap()
}

#[test]
fn shows_the_same_page_again_after_the_agent_went_on() {
    let page = json!({
        "type": "browser",
        "id": "consent",
        "url": "https://example.com/sign-in",
        "requiresConsent": true,
    });
    let mut seen = Seen {
        interaction: None,
        verifying: false,
        over: false,
    };
    let sent: Vec<Value> = [
        state("starting", None),
        state("waiting", Some(page.clone())),
        state("waiting", Some(page.clone())),
        state("verifying", None),
        state("verifying", None),
        state("waiting", Some(page.clone())),
        state("verifying", None),
        state("succeeded", None),
    ]
    .into_iter()
    .flat_map(|state| step(&mut seen, state, "instance"))
    .flat_map(Result::unwrap)
    .collect();
    let shown = json!({ "_tag": "Interaction", "interaction": page });
    let verifying = json!({ "_tag": "Verifying" });
    assert_eq!(
        sent,
        [&shown, &verifying, &shown, &verifying].map(Clone::clone)
    );
    assert!(seen.over);
}

/// A scope of `sign_ins` whose agent is gone once the sender is used.
fn slow_scope(sign_ins: &SignIns, id: &str) -> oneshot::Sender<()> {
    let (gone, ending) = oneshot::channel();
    let Ok(scope) = open_scope(sign_ins, id) else {
        panic!("the table is open");
    };
    scope.add_finalizer(async move {
        let _ = ending.await;
    });
    gone
}

#[tokio::test]
async fn waits_for_the_agents_of_one_id_or_of_all() {
    let sign_ins = make_sign_ins();
    assert!(
        lock(&TABLES)
            .iter()
            .filter_map(Weak::upgrade)
            .any(|table| Arc::ptr_eq(&table, &sign_ins))
    );
    let first = slow_scope(&sign_ins, "first");
    let second = slow_scope(&sign_ins, "second");

    let mut stopped = Box::pin(stop(&sign_ins, json!({ "signInId": "first" })));
    assert!(poll!(&mut stopped).is_pending());
    first.send(()).unwrap();
    assert_eq!(stopped.await, Ok(Value::Null));

    let mut closed = Box::pin(close_scopes(stop_all(&sign_ins)));
    assert!(poll!(&mut closed).is_pending());
    assert!(open_scope(&sign_ins, "late").is_err());
    second.send(()).unwrap();
    closed.await;
    assert!(lock(&sign_ins).scopes.is_empty());
}
