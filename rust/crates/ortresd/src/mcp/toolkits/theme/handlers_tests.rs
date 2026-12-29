//! `t3_theme_set` up to Node, which `apps/server/src/ortresd/OrtresdThemes.test.ts` covers.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use futures::StreamExt as _;
use ortres_protocol::message::Exit;
use pretty_assertions::assert_eq;

use super::*;

fn failure(outcome: ToolOutcome) -> (String, String) {
    match outcome {
        ToolOutcome::Failure(value) => (
            value["code"].as_str().unwrap().to_owned(),
            value["message"].as_str().unwrap().to_owned(),
        ),
        _ => panic!("no failure"),
    }
}

async fn answered(choice: Value, answer: Exit) -> ToolOutcome {
    let node = Arc::<NodeCalls>::default();
    let mut requests = node.subscribe();
    let (outcome, ()) = tokio::join!(apply(&node, choice.clone()), async {
        let request = requests.next().await.unwrap().unwrap().remove(0);
        assert_eq!(request["tag"], json!(APPLY_THEME));
        assert_eq!(request["payload"], choice);
        node.answer(request["id"].as_u64().unwrap(), answer);
    });
    outcome
}

#[test]
fn sends_node_only_what_it_would_take() {
    for arguments in [
        json!({ "extra": 1 }),
        json!({ "themeId": "No!" }),
        json!({ "themeId": null }),
        json!({ "appearance": "dim" }),
        json!({ "theme": { "name": "Mine", "appearance": "dark" } }),
    ] {
        let read = choice(arguments.as_object().unwrap());
        assert_eq!(read, None, "{arguments}");
    }
    let both = json!({ "themeId": "mine", "theme": {}, "appearance": "dark" });
    assert_eq!(choice(both.as_object().unwrap()), Some(both.clone()));
}

#[tokio::test]
async fn says_what_was_applied() {
    let applied = || Exit::Success(json!({ "outcome": "applied" }));
    let theme = json!({ "themeId": "mine", "theme": { "name": "Mine" } });
    let ToolOutcome::Success(result) = answered(theme, applied()).await else {
        panic!("not applied");
    };
    assert_eq!(result, json!({ "themeId": "mine", "published": true }));
    let ToolOutcome::Success(result) = answered(json!({ "appearance": "dark" }), applied()).await
    else {
        panic!("not applied");
    };
    assert_eq!(result, json!({ "appearance": "dark", "published": false }));
}

#[tokio::test]
async fn says_why_it_was_not() {
    let mine = || json!({ "themeId": "mine" });
    let refused = json!({ "outcome": "refused", "message": "Theme \"mine\" is unknown." });
    let refused = failure(answered(mine(), Exit::Success(refused)).await);
    let expected = ("invalid_request", "Theme \"mine\" is unknown.");
    assert_eq!((refused.0.as_str(), refused.1.as_str()), expected);

    for answer in [
        Exit::Success(json!({ "outcome": "notSelected" })),
        Exit::fail(json!("secret")),
    ] {
        let failed = failure(answered(mine(), answer).await);
        assert_eq!(failed.1, unavailable().message);
    }
    let unreadable = Exit::Success(json!({ "outcome": "unreadable" }));
    let outcome = answered(mine(), unreadable).await;
    assert!(matches!(outcome, ToolOutcome::ToNode));

    let unconnected = NodeCalls::default();
    let outcome = apply(&unconnected, mine()).await;
    assert!(matches!(outcome, ToolOutcome::ToNode));
    let nothing = failure(apply(&unconnected, json!({})).await);
    assert_eq!(
        nothing.1,
        "Give `themeId`, `appearance`, or both. `theme` needs a `themeId`."
    );
}
