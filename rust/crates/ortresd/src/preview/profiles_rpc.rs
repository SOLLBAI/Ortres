//! `preview.reportProfiles` and `preview.clearProfile`. ortresd holds the reported profiles, and
//! Node's `ServerBrowser` reads them here (apps/server/src/ortresd/OrtresdPreviews.ts). Beside Node
//! the browser runs there, so it is Node that closes a cleared profile and deletes its data.

use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use futures::FutureExt as _;
use ortres_protocol::{Failure, Router};
use serde_json::{Value, json};

use super::reported_profiles::{ProfileReporter, ProfileStore, decode_report};
use crate::methods::{HandBack, hand_back_because, is_untrimmed, require_scope};
use crate::node_calls::NodeCalls;

const REPORT: &str = "preview.reportProfiles";
const CLEAR: &str = "preview.clearProfile";
const SCOPE: &str = "preview:operate";

/// What Node is asked to run for `preview.clearProfile`.
const CLEAR_IN_NODE: &str = "previewClearProfile";
/// The longest Node lets a request of ortresd run.
const CLEAR_TIMEOUT: Duration = Duration::from_secs(40);
const PROFILE_ID_MAX_LENGTH: usize = 64;

static STORE: OnceLock<Arc<ProfileStore>> = OnceLock::new();

/// Reads the saved catalog. Until then ortresd hands these methods to Node.
pub async fn start(state_dir: &Path) {
    let path = state_dir
        .join("server-browser")
        .join("reported-profiles.json");
    let store = ProfileStore::read(path).await;
    if STORE.set(store).is_err() {
        tracing::warn!("the browser profiles were already being held");
    }
}

/// The catalog, once it is read.
pub fn held() -> Option<Arc<ProfileStore>> {
    STORE.get().cloned()
}

fn store() -> Result<Arc<ProfileStore>, Failure> {
    held().ok_or_else(|| hand_back_because(HandBack::Gate))
}

pub fn handles(tag: &str) -> bool {
    tag == REPORT || tag == CLEAR
}

/// `BrowserProfileId`, trimmed already.
fn profile_id(payload: &Value) -> Option<&str> {
    let id = payload.get("profileId")?.as_str()?;
    let kept = !id.is_empty()
        && is_untrimmed(id)
        && id.encode_utf16().count() <= PROFILE_ID_MAX_LENGTH
        && !id.contains(char::is_control);
    kept.then_some(id)
}

/// Node refuses what this does.
pub fn is_valid_input(tag: &str, payload: &Value) -> bool {
    match tag {
        REPORT => decode_report(payload).is_some(),
        CLEAR => profile_id(payload).is_some(),
        _ => false,
    }
}

fn report(reporter: &ProfileReporter, payload: &Value) -> futures::future::BoxFuture<'static, ()> {
    match decode_report(payload) {
        Some(input) => reporter.report(input),
        None => std::future::ready(()).boxed(),
    }
}

/// Asks who has the browser. Deleting twice is deleting once, so an unanswered call goes to Node.
async fn clear(node: &NodeCalls, payload: &Value) -> Result<Value, Failure> {
    let profile_id = profile_id(payload).ok_or_else(|| hand_back_because(HandBack::Gate))?;
    let asked = json!({ "profileId": profile_id });
    match node.call(CLEAR_IN_NODE, asked, CLEAR_TIMEOUT).await {
        Ok(answer) => match answer.get("error") {
            Some(error) => Err(Failure::Fail(error.clone())),
            None => Ok(Value::Null),
        },
        Err(error) => {
            tracing::warn!(?error, "Node did not clear the browser profile");
            Err(hand_back_because(HandBack::NodeCall))
        }
    }
}

fn client_routes_with(
    router: Router,
    scopes: &Arc<Vec<String>>,
    node: Arc<NodeCalls>,
    store: impl Fn() -> Result<Arc<ProfileStore>, Failure> + Send + Sync + 'static,
) -> Router {
    // One per connection: it goes with the router, which withdraws the client's report.
    let reporter: OnceLock<ProfileReporter> = OnceLock::new();
    let (report_scopes, clear_scopes) = (scopes.clone(), scopes.clone());
    router
        .unary(REPORT, move |payload, _| {
            let allowed = require_scope(&report_scopes, SCOPE).and_then(|()| store());
            // Applied here, so that a connection's reports count in the order it sent them.
            let saved =
                allowed.map(|store| report(reporter.get_or_init(|| store.reporter()), &payload));
            async move {
                saved?.await;
                Ok(Value::Null)
            }
            .boxed()
        })
        .unary(CLEAR, move |payload, _| {
            let allowed = require_scope(&clear_scopes, SCOPE);
            let node = Arc::clone(&node);
            async move {
                allowed?;
                clear(&node, &payload).await
            }
            .boxed()
        })
}

/// The methods of one client connection, for a session with `scopes`.
pub fn client_routes(router: Router, scopes: &Arc<Vec<String>>, node: Arc<NodeCalls>) -> Router {
    client_routes_with(router, scopes, node, store)
}

#[cfg(test)]
#[path = "profiles_rpc_tests.rs"]
mod tests;
