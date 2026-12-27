#![allow(dead_code)]

//! `guestShare.create` of `apps/server/src/ws.ts`, over `GuestShareService`. The URL holds the
//! invite: never log the answer. It dispatches a command, so it can be answered here only once
//! Node stops writing orchestration events.

use futures::future::{BoxFuture, FutureExt};
use ortres_protocol::Failure;
use ortres_shared::js_text::js_trim;
use serde_json::{Value, json};

use crate::guest_share_service::{
    GuestShareCreateError, GuestShareCreateResult, GuestShareService,
};

/// `GuestShareService.create`.
pub trait GuestShares: Send + Sync {
    fn create<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<GuestShareCreateResult, GuestShareCreateError>>;
}

impl GuestShares for GuestShareService {
    fn create<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<GuestShareCreateResult, GuestShareCreateError>> {
        GuestShareService::create(self, thread_id).boxed()
    }
}

/// `GuestShareCreateInput`, as its `threadId`. `None` is a payload Node refuses.
pub fn read_create(payload: &Value) -> Option<String> {
    let id = js_trim(payload.get("threadId")?.as_str()?);
    (!id.is_empty()).then(|| id.to_owned())
}

/// `requiredScopesForRpcCall`: handing out a share also takes reading what it shares.
pub const REQUIRED_SCOPES: [&str; 2] = ["access:write", "orchestration:read"];

/// `guestShare.create`.
pub async fn create(shares: &impl GuestShares, thread_id: String) -> Result<Value, Failure> {
    match shares.create(&thread_id).await {
        Ok(result) => Ok(json!({ "url": result.url, "share": result.share })),
        Err(error) => Err(Failure::Fail(json!({
            "_tag": "GuestShareCreateError",
            "reason": error.reason(),
        }))),
    }
}

#[cfg(test)]
#[path = "guest_share_rpc_tests.rs"]
mod tests;
