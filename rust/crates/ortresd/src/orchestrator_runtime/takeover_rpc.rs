//! `internal.orchestration.takeOver`: Node, started with `ORTRES_RUST_ORCHESTRATOR`, asks ortresd
//! to run the threads (apps/server/src/ortresd/OrtresdOrchestration.ts).

use futures::{FutureExt, future};
use ortres_protocol::Router;
use serde_json::json;

const TAKE_OVER: &str = "internal.orchestration.takeOver";

/// Refuses before it takes the lock or copies anything, since `takeover::prepare` has nothing to
/// hand the tables to until every host port of the orchestrator exists.
pub fn routes(router: Router) -> Router {
    router.unary(TAKE_OVER, |_, _| {
        future::ready(Ok(json!({
            "owner": "node",
            "reason": "this version of ortresd cannot run threads yet",
        })))
        .boxed()
    })
}
