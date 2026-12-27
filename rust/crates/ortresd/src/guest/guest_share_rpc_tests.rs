#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use pretty_assertions::assert_eq;

use super::*;

struct Shares;

impl GuestShares for Shares {
    fn create<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<GuestShareCreateResult, GuestShareCreateError>> {
        let result = match thread_id {
            "shared" => Ok(GuestShareCreateResult {
                url: "https://host/guest#invite".to_owned(),
                share: json!({ "id": "one" }),
            }),
            _ => Err(GuestShareCreateError::Disabled),
        };
        std::future::ready(result).boxed()
    }
}

#[tokio::test]
async fn answers_the_link_and_the_share() {
    let thread = read_create(&json!({ "threadId": " shared " })).expect("thread");
    let answered = create(&Shares, thread).await.expect("link");
    assert_eq!(
        answered.to_string(),
        r#"{"url":"https://host/guest#invite","share":{"id":"one"}}"#
    );
    assert!(read_create(&json!({ "threadId": " " })).is_none());
}

#[tokio::test]
async fn refuses_with_the_reason_alone() {
    match create(&Shares, "other".to_owned()).await {
        Err(Failure::Fail(error)) => assert_eq!(
            error.to_string(),
            r#"{"_tag":"GuestShareCreateError","reason":"disabled"}"#
        ),
        other => panic!("{other:?}"),
    }
}

#[test]
fn asks_for_both_scopes_in_nodes_order() {
    assert_eq!(REQUIRED_SCOPES, ["access:write", "orchestration:read"]);
    assert_eq!(
        crate::rpc_scopes::required_scope("guestShare.create"),
        Some(REQUIRED_SCOPES[0])
    );
}
