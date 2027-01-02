//! What clients ask from the cards of a thread that ortresd runs: a secret request, an MCP app,
//! the sign-in of an agent's MCP server and the sign-in page of an ACP Registry agent
//! (`apps/server/src/ws.ts`). While Node runs the threads, the request goes on to Node.
//!
//! A payload here can hold a secret or a sign-in code: never log one.

use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_protocol::server::UnaryResult;
use ortres_protocol::{Failure, Router};
use ortres_shared::js_text::js_trim;
use serde_json::{Value, json};

use super::host_ports::AppModelContext;
use super::run::{self, RunningThreads};
use crate::auth_server_secret_store::{SecretStoreError, ServerSecretStore};
use crate::mcp_apps::mcp_app_model_context::{
    self, McpAppModelContext as _, McpAppModelContextError, McpAppModelContextInput,
};
use crate::mcp_apps::mcp_app_requests::{self, McpAppRequests};
use crate::mcp_apps::mcp_app_rpc as apps;
use crate::mcp_apps::mcp_sign_in::McpSignIn;
use crate::methods::{HandBack, hand_back_because, require_scope};
use crate::peer::peer_mcp_client::tokio_sleep;
use crate::rpc_scopes::required_scope;
use crate::secrets::secret_host::{SECRETS, SecretHost};
use crate::secrets::secret_request_rpc as secret_rpc;
use crate::secrets::secret_requests::{
    self, SecretRequestAnswer, SecretRequests, SecretRequestsDependencies,
};
use crate::settings_plain::utf16_len;
use crate::without_node::acp_registry_answers;

pub const ANSWER_SECRET: &str = "secrets.answerRequest";
pub const STORE_PASTED: &str = "secrets.storePasted";
pub const ACCEPT_URL_AUTH: &str = "server.acceptAcpRegistryUrlAuth";
const CALL_TOOL: &str = "mcpApps.callTool";
const TOOL_INFO: &str = "mcpApps.toolInfo";
const READ_RESOURCE: &str = "mcpApps.readResource";
const UPDATE_MODEL_CONTEXT: &str = "mcpApps.updateModelContext";
const SIGN_IN_START: &str = "provider.mcpSignIn.start";
const SIGN_IN_COMPLETE: &str = "provider.mcpSignIn.complete";

const METHODS: [&str; 9] = [
    ANSWER_SECRET,
    STORE_PASTED,
    ACCEPT_URL_AUTH,
    CALL_TOOL,
    TOOL_INFO,
    READ_RESOURCE,
    UPDATE_MODEL_CONTEXT,
    SIGN_IN_START,
    SIGN_IN_COMPLETE,
];

/// `AcpRegistryProbeText`.
const ELICITATION_ID_MAX_LENGTH: usize = 256;

pub fn handles(tag: &str) -> bool {
    METHODS.contains(&tag)
}

/// The input of `acceptUrlAuthentication`, trimmed as Node's schema does.
fn read_url_auth(payload: &Value) -> Option<Value> {
    let text = |key: &str| {
        let text = js_trim(payload.get(key)?.as_str()?);
        (!text.is_empty()).then_some(text)
    };
    let elicitation_id =
        text("elicitationId").filter(|id| utf16_len(id) <= ELICITATION_ID_MAX_LENGTH)?;
    Some(json!({ "instanceId": text("instanceId")?, "elicitationId": elicitation_id }))
}

/// Whether Node's schema would take this payload.
fn is_valid_input(tag: &str, payload: &Value) -> bool {
    match tag {
        ANSWER_SECRET => secret_rpc::read_answer(payload).is_some(),
        STORE_PASTED => secret_rpc::read_store_pasted(payload).is_some(),
        ACCEPT_URL_AUTH => read_url_auth(payload).is_some(),
        CALL_TOOL => apps::read_call_tool(payload).is_some(),
        TOOL_INFO => apps::read_tool_info(payload).is_some(),
        READ_RESOURCE => apps::read_read_resource(payload).is_some(),
        UPDATE_MODEL_CONTEXT => apps::read_update_model_context(payload).is_some(),
        SIGN_IN_START => apps::read_sign_in_start(payload).is_some(),
        SIGN_IN_COMPLETE => apps::read_sign_in_complete(payload).is_some(),
        _ => false,
    }
}

/// Asked for each request: Node can leave the threads to ortresd while a client is connected.
pub fn is_here(tag: &str, payload: &Value) -> bool {
    run::running().is_ok() && is_valid_input(tag, payload)
}

fn invalid(tag: &str) -> Failure {
    Failure::Die(json!(format!("Invalid input for {tag}")))
}

/// `requiredScopesForRpcCall`.
fn authorize(scopes: &[String], tag: &str, payload: &Value) -> Result<(), Failure> {
    if tag == ANSWER_SECRET {
        let input = secret_rpc::read_answer(payload).ok_or_else(|| invalid(tag))?;
        let wanted = secret_rpc::required_scopes(&input);
        return (wanted.iter()).try_for_each(|scope| require_scope(scopes, scope));
    }
    require_scope(scopes, required_scope(tag).ok_or_else(|| invalid(tag))?)
}

fn now_millis() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

impl mcp_app_requests::AppModelContext for AppModelContext {
    fn set<'a>(
        &'a self,
        input: McpAppModelContextInput<'a>,
    ) -> BoxFuture<'a, Result<(), McpAppModelContextError>> {
        let written = self
            .0
            .run(move |connection| mcp_app_model_context::layer(connection).set(input));
        written.boxed()
    }
}

fn app_requests(threads: &RunningThreads) -> McpAppRequests {
    let runtime = &threads.runtime;
    McpAppRequests {
        orchestrator: runtime.orchestrator.clone(),
        thread_management: runtime.threads.clone(),
        provider_sessions: runtime.provider_sessions.clone(),
        model_context: Arc::new(AppModelContext(runtime.stores.sql.clone())),
    }
}

fn sign_ins(threads: &RunningThreads) -> McpSignIn {
    McpSignIn {
        thread_management: threads.runtime.threads.clone(),
        provider_sessions: threads.runtime.provider_sessions.clone(),
        now: Arc::new(now_millis),
    }
}

/// Made at the first answer, and kept: only one answer may be stored at a time.
static SECRET_REQUESTS: Mutex<Option<Arc<SecretRequests>>> = Mutex::new(None);

pub(crate) fn secret_requests(
    threads: &RunningThreads,
    host: &SecretHost,
    secrets_dir: &Path,
) -> Result<Arc<SecretRequests>, SecretStoreError> {
    let mut made = SECRET_REQUESTS
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if let Some(requests) = &*made {
        return Ok(Arc::clone(requests));
    }
    let requests = Arc::new(secret_requests::make(SecretRequestsDependencies {
        store: Arc::new(ServerSecretStore::open(secrets_dir)?),
        thread_management: threads.runtime.threads.clone(),
        resolver: (*host.resolver()).clone(),
        now: Arc::new(now_millis),
        sleep: tokio_sleep(),
    })?);
    *made = Some(Arc::clone(&requests));
    Ok(requests)
}

/// Node made this service at its start: what earlier runs left goes then, and every hour after.
pub(crate) fn sweep_secret_requests(secrets_dir: &Path) {
    let (Ok(threads), Some(host)) = (run::running(), SECRETS.get()) else {
        tracing::warn!("Could not sweep expired secrets");
        return;
    };
    if let Err(cause) = secret_requests(&threads, host, secrets_dir) {
        tracing::warn!(%cause, "Could not sweep expired secrets");
    }
}

/// The agent's tools take the stored answer in Node, from the same secret store.
async fn answer_secret(
    threads: Arc<RunningThreads>,
    payload: &Value,
    secrets_dir: &Path,
) -> Result<Value, Failure> {
    let input = secret_rpc::read_answer(payload).ok_or_else(|| invalid(ANSWER_SECRET))?;
    let host = SECRETS
        .get()
        .ok_or_else(|| hand_back_because(HandBack::Unsupported))?;
    // Without the settings of now, a reference would read as one that no provider knows.
    if matches!(input.answer, SecretRequestAnswer::Reference(_)) && !host.reads_settings() {
        return Err(hand_back_because(HandBack::Unsupported));
    }
    let requests = secret_requests(&threads, host, secrets_dir)
        .map_err(|_| hand_back_because(HandBack::Io))?;
    // Its own task: an answer that is stored is also recorded when the client goes away.
    let answered = tokio::spawn(async move { secret_rpc::answer_request(&*requests, input).await });
    let failed = |error: tokio::task::JoinError| Failure::Die(json!(error.to_string()));
    answered.await.map_err(failed)?
}

async fn store_pasted_secret(
    threads: Arc<RunningThreads>,
    payload: &Value,
    secrets_dir: &Path,
) -> Result<Value, Failure> {
    let input = secret_rpc::read_store_pasted(payload).ok_or_else(|| invalid(STORE_PASTED))?;
    let host = SECRETS
        .get()
        .ok_or_else(|| hand_back_because(HandBack::Unsupported))?;
    let requests = secret_requests(&threads, host, secrets_dir)
        .map_err(|_| hand_back_because(HandBack::Io))?;
    tokio::task::spawn_blocking(move || secret_rpc::store_pasted(&*requests, input))
        .await
        .map_err(|error| Failure::Die(json!(error.to_string())))?
}

/// The pages that the provider settings ask for are where the providers are: in Node, or here
/// without it.
async fn accept_url_auth(threads: &RunningThreads, payload: &Value) -> Result<Value, Failure> {
    let input = read_url_auth(payload).ok_or_else(|| invalid(ACCEPT_URL_AUTH))?;
    if threads.agents.accept_url_authentication(&input).await {
        return Ok(json!({ "accepted": true }));
    }
    match acp_registry_answers::accept_url_authentication(&input).await {
        Some(accepted) => Ok(json!({ "accepted": accepted })),
        None => Err(hand_back_because(HandBack::Unsupported)),
    }
}

async fn ask_app(requests: &McpAppRequests, tag: &str, payload: &Value) -> Result<Value, Failure> {
    let refused = || invalid(tag);
    match tag {
        CALL_TOOL => {
            let input = apps::read_call_tool(payload).ok_or_else(refused)?;
            apps::call_tool(requests, input).await
        }
        TOOL_INFO => {
            let input = apps::read_tool_info(payload).ok_or_else(refused)?;
            apps::tool_info(requests, input).await
        }
        READ_RESOURCE => {
            let input = apps::read_read_resource(payload).ok_or_else(refused)?;
            apps::read_resource(requests, input).await
        }
        UPDATE_MODEL_CONTEXT => {
            let input = apps::read_update_model_context(payload).ok_or_else(refused)?;
            apps::update_model_context(requests, input).await
        }
        _ => Err(refused()),
    }
}

async fn ask_sign_in(sign_in: &McpSignIn, tag: &str, payload: &Value) -> Result<Value, Failure> {
    let refused = || invalid(tag);
    if tag == SIGN_IN_COMPLETE {
        let input = apps::read_sign_in_complete(payload).ok_or_else(refused)?;
        return apps::sign_in_complete(sign_in, input).await;
    }
    let input = apps::read_sign_in_start(payload).ok_or_else(refused)?;
    apps::sign_in_start(sign_in, input).await
}

async fn answer(tag: &str, payload: &Value, secrets_dir: &Path) -> Result<Value, Failure> {
    let threads = run::running().map_err(|error| Failure::Die(json!(error)))?;
    match tag {
        ANSWER_SECRET => answer_secret(threads, payload, secrets_dir).await,
        STORE_PASTED => store_pasted_secret(threads, payload, secrets_dir).await,
        ACCEPT_URL_AUTH => accept_url_auth(&threads, payload).await,
        SIGN_IN_START | SIGN_IN_COMPLETE => ask_sign_in(&sign_ins(&threads), tag, payload).await,
        _ => ask_app(&app_requests(&threads), tag, payload).await,
    }
}

fn unary(
    scopes: Arc<Vec<String>>,
    secrets_dir: Arc<Path>,
    tag: &'static str,
    payload: Value,
) -> UnaryResult {
    async move {
        authorize(&scopes, tag, &payload)?;
        answer(tag, &payload, &secrets_dir).await
    }
    .boxed()
}

pub fn routes(mut router: Router, scopes: &Arc<Vec<String>>, secrets_dir: &Path) -> Router {
    let secrets_dir: Arc<Path> = Arc::from(secrets_dir);
    for tag in METHODS {
        let (scopes, secrets_dir) = (Arc::clone(scopes), Arc::clone(&secrets_dir));
        router = router.unary(tag, move |payload, _| {
            unary(Arc::clone(&scopes), Arc::clone(&secrets_dir), tag, payload)
        });
    }
    router
}

#[cfg(test)]
#[path = "card_methods_tests.rs"]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;

#[cfg(test)]
#[path = "card_golden_tests.rs"]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod golden_tests;
