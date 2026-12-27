#![allow(dead_code)]

//! `projects.createFromThread` of `apps/server/src/ws.ts`, over `ScratchThreadPromotion`. It
//! dispatches commands and moves scheduled tasks, so it can be answered here only once Node stops
//! writing both.

use std::error::Error;

use futures::future::{BoxFuture, FutureExt};
use ortres_protocol::Failure;
use ortres_protocol::message::error_defect;
use ortres_shared::js_text::js_trim;
use serde_json::{Value, json};

use super::scratch_thread_promotion::{
    PromotedScratchThread, ScratchThreadPromotion, ScratchThreadPromotionError,
};
use crate::mcp_apps::mcp_app_rpc::cause_defect;
use crate::nested_defect::caused_by;

const ERROR_NAME: &str = "ScratchThreadPromotionError";

/// `ScratchThreadPromotion.promote`.
pub trait ScratchPromotions: Send + Sync {
    fn promote<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<PromotedScratchThread, ScratchThreadPromotionError>>;
}

impl ScratchPromotions for ScratchThreadPromotion {
    fn promote<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<PromotedScratchThread, ScratchThreadPromotionError>> {
        ScratchThreadPromotion::promote(self, thread_id).boxed()
    }
}

/// `ProjectCreateFromThreadInput`, as its `threadId`. `None` is a payload Node refuses.
pub fn read_create_from_thread(payload: &Value) -> Option<String> {
    let id = js_trim(payload.get("threadId")?.as_str()?);
    (!id.is_empty()).then(|| id.to_owned())
}

/// `OrchestrationDispatchCommandError` with the promotion's error as its cause.
fn dispatch_error(error: &ScratchThreadPromotionError) -> Failure {
    let cause = match error.source() {
        Some(inner) => caused_by(ERROR_NAME, &error.reason, cause_defect(inner)),
        None => error_defect(ERROR_NAME, &error.reason),
    };
    Failure::Fail(json!({
        "_tag": "OrchestrationDispatchCommandError",
        "message": js_trim(&error.reason),
        "cause": cause,
    }))
}

/// `projects.createFromThread`.
pub async fn create_from_thread(
    promotions: &impl ScratchPromotions,
    thread_id: String,
) -> Result<Value, Failure> {
    answer(promotions.promote(&thread_id).await)
}

/// What the promotion's result is sent as.
pub fn answer(
    promoted: Result<PromotedScratchThread, ScratchThreadPromotionError>,
) -> Result<Value, Failure> {
    match promoted {
        Ok(promoted) => Ok(json!({ "projectId": promoted.project_id })),
        Err(error) => Err(dispatch_error(&error)),
    }
}

#[cfg(test)]
#[path = "scratch_thread_promotion_rpc_tests.rs"]
mod tests;
