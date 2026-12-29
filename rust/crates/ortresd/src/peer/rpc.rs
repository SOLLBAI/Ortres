//! The `peerLinks.*` methods, and the one owner of what is behind them: the
//! `peer_environment_links` table, the links' secrets, and the locks that let one answer end a
//! link request. Node's own callers (the MCP tools, delegation, `/api/links`) reach the same owner
//! over the internal listener (apps/server/src/ortresd/OrtresdPeerLinks.ts), so nothing here
//! answers before Node handed them over, and a client's request until then is Node's to forward.

use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use futures::{FutureExt, StreamExt, future, stream};
use ortres_forge::node_calls::NodeCalls;
use ortres_orchestration::sql_client::SqlClient;
use ortres_protocol::message::error_defect;
use ortres_protocol::server::ChunkStream;
use ortres_protocol::{Failure, Router};
use ortres_store::auth_sessions::{self, GetAuthSessionByIdInput};
use ortres_store::thread_records::records::{ThreadRecords, get_thread_records};
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::runtime::Handle;
use tokio::sync::OnceCell;

use super::peer_client_pairing::{ClientOf, PairingClient, PeerClientPairing};
use super::peer_link_requests::{
    self, CardThreads, LinkPeer, PeerLinkRequestAnswer, PeerLinkRequestAnswerInput,
    PeerLinkRequests, PeerLinkRequestsDependencies, ThreadFailure,
};
use super::peer_links::{
    self, ExplainFailure, PeerLinkCreateInput, PeerLinkStatus, PeerLinksDependencies,
    PeerLinksService, SelfEnvironment, StoredPeerLink, peer_http_client,
};
use super::peer_mcp_client::{
    self, PeerHttp, PeerLinkError, PeerLinkErrorReason, PeerLinks, PeerMcpClient, tokio_sleep,
};
use super::peer_thread_relay::{self, PeerLinkThreadInput, PeerReadFailure, PeerThreadRelay};
use crate::auth::environment_auth::mcp_client_scopes;
use crate::auth::pairing_grant_store::AuthMcpClientAccess;
use crate::auth_server_secret_store::ServerSecretStore;
use crate::methods::{HandBack, gate, hand_back_because, is_untrimmed, require_scope};
use crate::node_dispatch;
use crate::owned_tables::{OwnedTables, now_millis};
use crate::source_control::source_control_services::settings_file;

const LIST: &str = "peerLinks.list";
const LINK: &str = "peerLinks.link";
const UNLINK: &str = "peerLinks.unlink";
const ANSWER_REQUEST: &str = "peerLinks.answerRequest";
const SUBSCRIBE_THREAD: &str = "peerLinks.subscribeThread";
const THREAD_HISTORY_PAGE: &str = "peerLinks.threadHistoryPage";
const THREAD_ITEM: &str = "peerLinks.threadItem";
const PAIR_CLIENT: &str = "peerLinks.pairClient";
const PAIR_LINK: &str = "peerLinks.pairLink";

const UNARY: [&str; 8] = [
    LIST,
    LINK,
    UNLINK,
    ANSWER_REQUEST,
    THREAD_HISTORY_PAGE,
    THREAD_ITEM,
    PAIR_CLIENT,
    PAIR_LINK,
];

/// What Node's own callers ask of the owner.
const INTERNAL: [&str; 8] = [
    "peerLinks.list",
    "peerLinks.link",
    "peerLinks.unlink",
    "peerLinks.answerRequest",
    "peerLinks.request",
    "peerLinks.resolve",
    "peerLinks.recordOutcome",
    "peerLinks.recordExpiry",
];

const ANSWER: Duration = Duration::from_secs(10);
/// Past Node's own probe, which waits up to 10 s for a remote address.
const EXPLAIN: Duration = Duration::from_secs(15);

static OWNER: OnceCell<Arc<PeerRpc>> = OnceCell::const_new();

pub fn handles(tag: &str) -> bool {
    tag == SUBSCRIBE_THREAD || UNARY.contains(&tag)
}

/// The session a socket was opened with.
#[derive(Clone)]
pub struct SessionClient {
    pub scopes: Arc<Vec<String>>,
    /// Absent from a Node too old to send it.
    pub id: Option<String>,
}

/// Text a schema of trimmed text leaves as it is.
fn text(payload: &Value, key: &str) -> Option<String> {
    let text = payload.get(key)?.as_str()?;
    (!text.is_empty() && is_untrimmed(text)).then(|| text.to_owned())
}

/// The outer `None` is a value the schema rejects.
fn optional_text(payload: &Value, key: &str) -> Option<Option<String>> {
    match payload.get(key) {
        None => Some(None),
        Some(_) => text(payload, key).map(Some),
    }
}

fn texts(payload: &Value, key: &str) -> Option<Vec<String>> {
    let items = payload.get(key)?.as_array()?;
    let text = |item: &Value| {
        let text = item.as_str()?;
        (!text.is_empty() && is_untrimmed(text)).then(|| text.to_owned())
    };
    items.iter().map(text).collect()
}

fn access(payload: &Value) -> Option<AuthMcpClientAccess> {
    AuthMcpClientAccess::parse(payload.get("access")?.as_str()?)
}

/// `PeerLinkCreateInput`.
fn read_link(payload: &Value) -> Option<PeerLinkCreateInput> {
    Some(PeerLinkCreateInput {
        url: text(payload, "url")?,
        alternate_urls: match payload.get("alternateUrls") {
            None => Vec::new(),
            Some(_) => texts(payload, "alternateUrls")?,
        },
        pairing_code: text(payload, "pairingCode")?,
        access: access(payload)?.as_str().to_owned(),
        expected_environment_id: optional_text(payload, "expectedEnvironmentId")?,
        expected_label: optional_text(payload, "expectedLabel")?,
    })
}

/// `PeerLinkRequestAnswerInput`.
fn read_answer(payload: &Value) -> Option<PeerLinkRequestAnswerInput> {
    let answer = payload.get("answer")?;
    let answer = match answer.get("type")?.as_str()? {
        "decline" => PeerLinkRequestAnswer::Decline,
        "use-existing" => PeerLinkRequestAnswer::UseExisting {
            environment_id: text(answer, "environmentId")?,
        },
        "link" => {
            let mut urls = texts(answer, "urls")?.into_iter();
            PeerLinkRequestAnswer::Link(PeerLinkCreateInput {
                url: urls.next()?,
                alternate_urls: urls.collect(),
                pairing_code: text(answer, "pairingCode")?,
                access: access(answer)?.as_str().to_owned(),
                expected_environment_id: optional_text(answer, "environmentId")?,
                expected_label: optional_text(answer, "label")?,
            })
        }
        _ => return None,
    };
    Some(PeerLinkRequestAnswerInput {
        thread_id: text(payload, "threadId")?,
        turn_item_id: text(payload, "turnItemId")?,
        answer,
    })
}

fn read_thread(payload: &Value) -> Option<PeerLinkThreadInput> {
    Some(PeerLinkThreadInput {
        environment_id: text(payload, "environmentId")?,
        thread_id: text(payload, "threadId")?,
    })
}

/// Anything the schema would reject or rewrite goes to Node.
pub fn is_valid_input(tag: &str, payload: &Value) -> bool {
    match tag {
        LIST => payload.is_object(),
        LINK => read_link(payload).is_some(),
        UNLINK | PAIR_CLIENT => text(payload, "environmentId").is_some(),
        PAIR_LINK => text(payload, "environmentId").is_some() && access(payload).is_some(),
        ANSWER_REQUEST => read_answer(payload).is_some(),
        SUBSCRIBE_THREAD => read_thread(payload).is_some(),
        THREAD_HISTORY_PAGE => read_thread(payload).is_some() && text(payload, "cursor").is_some(),
        THREAD_ITEM => {
            read_thread(payload).is_some()
                && text(payload, "itemId").is_some()
                && payload.get("revision").is_none_or(Value::is_string)
        }
        _ => false,
    }
}

/// `requiredScopesForRpcCall`: the first one missing is the one named.
fn authorize(tag: &str, payload: &Value, scopes: &[String]) -> Result<(), Failure> {
    match tag {
        LIST => require_scope(scopes, "access:read"),
        SUBSCRIBE_THREAD | THREAD_HISTORY_PAGE | THREAD_ITEM => {
            require_scope(scopes, "orchestration:read")
        }
        PAIR_LINK => {
            require_scope(scopes, "access:write")?;
            // The caller gets back a credential it can spend itself.
            let held = mcp_client_scopes(access(payload).ok_or_else(gate)?);
            held.iter()
                .try_for_each(|scope| require_scope(scopes, scope))
        }
        _ => require_scope(scopes, "access:write"),
    }
}

fn link_failure(error: PeerLinkError) -> Failure {
    Failure::Fail(error.encode())
}

fn read_failure(error: PeerReadFailure) -> Failure {
    match error {
        PeerReadFailure::Read(error) => Failure::Fail(error.encode()),
        PeerReadFailure::Shape => hand_back_because(HandBack::Unsupported),
    }
}

fn defect(message: &str) -> Failure {
    Failure::Die(error_defect("Error", message))
}

fn encoded(value: &impl serde::Serialize) -> Result<Value, Failure> {
    serde_json::to_value(value).map_err(|error| defect(&error.to_string()))
}

fn decoded<T: DeserializeOwned>(value: &Value) -> Result<T, Failure> {
    serde_json::from_value(value.clone()).map_err(|error| defect(&error.to_string()))
}

/// Runs to its end also when the client goes away, so that no link is left half made.
async fn detached<T: Send + 'static>(
    work: impl Future<Output = T> + Send + 'static,
) -> Result<T, Failure> {
    tokio::spawn(work)
        .await
        .map_err(|error| defect(&error.to_string()))
}

/// The services behind the methods, over one set of links.
pub struct PeerRpc {
    links: Arc<PeerLinksService>,
    requests: Arc<PeerLinkRequests>,
    relay: PeerThreadRelay,
    pairing: PeerClientPairing,
    http_client: Arc<dyn PeerHttp>,
    node: Arc<NodeCalls>,
}

struct Parts {
    links: PeerLinksDependencies,
    threads: Arc<dyn CardThreads>,
    client_of: ClientOf,
    node: Arc<NodeCalls>,
}

impl PeerRpc {
    fn new(parts: Parts) -> Self {
        let http_client = Arc::clone(&parts.links.http_client);
        let now = Arc::clone(&parts.links.now);
        let sleep = Arc::clone(&parts.links.sleep);
        let links = Arc::new(peer_links::make(parts.links));
        let peer_links = Arc::clone(&links) as Arc<dyn PeerLinks>;
        Self {
            requests: Arc::new(peer_link_requests::make(PeerLinkRequestsDependencies {
                threads: parts.threads,
                peer_links: Arc::clone(&peer_links),
                link_peer: Arc::clone(&links) as Arc<dyn LinkPeer>,
                now: Arc::clone(&now),
            })),
            relay: peer_thread_relay::make(
                Arc::clone(&peer_links),
                Arc::clone(&http_client),
                Arc::clone(&sleep),
            ),
            pairing: PeerClientPairing {
                links: peer_links,
                client_of: parts.client_of,
                http_client: Arc::clone(&http_client),
                now,
                sleep,
            },
            links,
            http_client,
            node: parts.node,
        }
    }

    async fn answer(&self, tag: &str, payload: &Value) -> Result<Value, Failure> {
        let id = |key: &str| text(payload, key).ok_or_else(gate);
        match tag {
            LIST => {
                let links = self.links.list().await.map_err(link_failure)?;
                let summary = |(link, status): &(StoredPeerLink, PeerLinkStatus)| {
                    let mut link = link.encode();
                    link["status"] = json!(status.as_str());
                    link
                };
                Ok(json!({ "links": links.iter().map(summary).collect::<Vec<_>>() }))
            }
            LINK => {
                let input = read_link(payload).ok_or_else(gate)?;
                let links = Arc::clone(&self.links);
                let linked = detached(async move { links.link(&input).await }).await?;
                linked.map(|link| link.encode()).map_err(link_failure)
            }
            UNLINK => {
                let (links, id) = (Arc::clone(&self.links), id("environmentId")?);
                let unlinked = detached(async move { links.unlink(&id).await }).await?;
                let unlinked = unlinked.map_err(link_failure)?;
                Ok(json!({ "removed": unlinked.removed, "endedThere": unlinked.ended_there }))
            }
            ANSWER_REQUEST => {
                let input = read_answer(payload).ok_or_else(gate)?;
                let requests = Arc::clone(&self.requests);
                let answered = detached(async move { requests.answer(input).await }).await?;
                answered
                    .map(|()| Value::Null)
                    .map_err(|error| Failure::Fail(error.encode()))
            }
            THREAD_HISTORY_PAGE => {
                let input = read_thread(payload).ok_or_else(gate)?;
                let page = self.relay.history_page(&input, &id("cursor")?).await;
                page.map_err(read_failure)
            }
            THREAD_ITEM => {
                let input = read_thread(payload).ok_or_else(gate)?;
                let item = self.relay.item(&input, &id("itemId")?).await;
                item.map_err(read_failure)
            }
            _ => Err(gate()),
        }
    }

    async fn pair(
        &self,
        tag: &str,
        payload: &Value,
        client: &SessionClient,
    ) -> Result<Value, Failure> {
        let session_id = client.id.as_deref().ok_or_else(gate)?;
        let environment_id = text(payload, "environmentId").ok_or_else(gate)?;
        let paired = if tag == PAIR_CLIENT {
            let client = PairingClient {
                session_id,
                scopes: &client.scopes,
            };
            self.pairing.request(&environment_id, client).await
        } else {
            let access = access(payload).ok_or_else(gate)?;
            self.pairing
                .request_for_link(&environment_id, access, session_id)
                .await
        };
        encoded(&paired.map_err(link_failure)?)
    }

    fn subscribe(&self, input: PeerLinkThreadInput) -> ChunkStream {
        self.relay
            .subscribe(input)
            .map(|item| {
                item.map(|item| vec![item])
                    .map_err(|error| Failure::Fail(error.encode()))
            })
            .boxed()
    }

    /// `method` of [`INTERNAL`].
    async fn answer_node(&self, method: &str, payload: &Value) -> Result<Value, Failure> {
        let environment_id = || {
            let id = payload["environmentId"].as_str();
            id.ok_or_else(|| defect("Expected an environment id"))
        };
        match method {
            "peerLinks.request" => {
                let asker = decoded(&payload["asker"])?;
                let input = decoded(&payload["input"])?;
                let requests = Arc::clone(&self.requests);
                let asked = detached(async move { requests.request(&asker, input).await }).await?;
                let asked = asked.map_err(|failure| {
                    Failure::Fail(json!({
                        "_tag": "OrchestratorMcpFailure",
                        "code": failure.code,
                        "message": failure.message,
                    }))
                })?;
                encoded(&asked)
            }
            "peerLinks.resolve" => {
                let resolved = self.links.resolve_encoded(environment_id()?).await;
                resolved.map_err(link_failure)
            }
            "peerLinks.recordOutcome" => {
                let error = payload["error"].as_str();
                self.links.record_outcome(environment_id()?, error).await;
                Ok(Value::Null)
            }
            "peerLinks.recordExpiry" => {
                let expires_at = payload["expiresAt"].as_str().and_then(crate::iso::parse);
                let expires_at = expires_at.ok_or_else(|| defect("Expected a time"))?;
                self.links
                    .record_expiry(environment_id()?, expires_at)
                    .await;
                Ok(Value::Null)
            }
            _ => self.answer(method, payload).await,
        }
    }
}

/// The threads' cards: read here, and written by Node's orchestrator.
struct NodeThreads {
    sql: SqlClient,
    node: Arc<NodeCalls>,
}

impl CardThreads for NodeThreads {
    fn records<'a>(
        &'a self,
        thread_id: &'a str,
        field: ProjectionRecordField,
        filter: ProjectionRecordFilter,
    ) -> BoxFuture<'a, Result<ThreadRecords, ThreadFailure>> {
        async move {
            let id = thread_id.to_owned();
            let read = on_reader(&self.sql, move |connection| {
                get_thread_records(connection, &id, &[field], &filter).ok()
            });
            read.await
                .flatten()
                .ok_or_else(|| ThreadFailure::unread(thread_id))
        }
        .boxed()
    }

    fn record(&self, command: Value) -> BoxFuture<'_, Result<(), ThreadFailure>> {
        async move {
            node_dispatch::dispatch(&self.node, "linkRequestRecord", command)
                .await
                .map(|_| ())
                .map_err(|refusal| ThreadFailure {
                    message: refusal.message,
                    defect: refusal.defect,
                })
        }
        .boxed()
    }
}

/// `None` only when the blocking pool is gone.
async fn on_reader<T: Send + 'static>(
    sql: &SqlClient,
    read: impl FnOnce(&rusqlite::Connection) -> T + Send + 'static,
) -> Option<T> {
    let (sql, runtime) = (sql.clone(), Handle::current());
    tokio::task::spawn_blocking(move || runtime.block_on(sql.read(read)))
        .await
        .ok()
}

/// `linkedEnvironmentsEnabled`; Node reads settings only it can, as under a managed policy.
fn enabled(
    settings: &str,
    managed_policy: bool,
    node: &Arc<NodeCalls>,
) -> Arc<dyn Fn() -> BoxFuture<'static, bool> + Send + Sync> {
    let (read, node) = (settings_file(settings.into(), managed_policy), node.clone());
    Arc::new(move || {
        let (read, node) = (read.clone(), node.clone());
        async move {
            let read = tokio::task::spawn_blocking(move || read()).await;
            match read.ok().flatten() {
                Some(settings) => settings["linkedEnvironmentsEnabled"] == true,
                None => {
                    let answer = node.call("peerLinksEnabled", json!({}), ANSWER);
                    answer.await == Ok(json!(true))
                }
            }
        }
        .boxed()
    })
}

/// What the answer to `peerLinkProbeFailure` says. `None` for null.
pub fn explanation(failure: &Value) -> Option<PeerLinkError> {
    let reason = PeerLinkErrorReason::parse(failure["reason"].as_str()?)?;
    Some(PeerLinkError::new(reason, failure["message"].as_str()?))
}

/// A certificate or connection failure is worded with the code Node's network stack gives it.
fn explained_by(node: &Arc<NodeCalls>) -> ExplainFailure {
    let node = node.clone();
    Arc::new(move |origin| {
        let node = node.clone();
        async move {
            let failure = node.call("peerLinkProbeFailure", json!({ "origin": origin }), EXPLAIN);
            explanation(&failure.await.ok()?)
        }
        .boxed()
    })
}

fn client_of(sql: &SqlClient) -> ClientOf {
    let sql = sql.clone();
    Arc::new(move |session_id| {
        let sql = sql.clone();
        async move {
            let read = on_reader(&sql, move |connection| {
                let input = GetAuthSessionByIdInput { session_id };
                auth_sessions::make(connection).get_by_id(&input).ok()
            });
            let session = read.await.flatten().flatten()?;
            session.revoked_at_ms.is_none().then(|| {
                json!({
                    "label": session.client.label,
                    "browser": session.client.browser,
                    "os": session.client.os,
                })
            })
        }
        .boxed()
    })
}

async fn start(
    tables: &OwnedTables,
    node: &Arc<NodeCalls>,
    payload: &Value,
) -> Result<Arc<PeerRpc>, Failure> {
    let setting = |key: &str| {
        let value = payload[key].as_str().map(str::to_owned);
        value.ok_or_else(|| defect("Expected the server's configuration"))
    };
    let own = SelfEnvironment {
        environment_id: setting("environmentId")?,
        label: setting("label")?,
    };
    let sql = tables.connect().await?;
    let secrets = ServerSecretStore::open(setting("secretsDir")?);
    let http_client = peer_http_client().map_err(|error| defect(&error.to_string()))?;
    let managed_policy = payload["managedPolicy"] != false;
    Ok(Arc::new(PeerRpc::new(Parts {
        links: PeerLinksDependencies {
            database: sql.connection(),
            secrets: Arc::new(secrets.map_err(|error| defect(&error.to_string()))?),
            http_client: Arc::new(http_client),
            environment: Arc::new(move || future::ready(own.clone()).boxed()),
            enabled: enabled(&setting("settingsPath")?, managed_policy, node),
            now: Arc::new(now_millis),
            sleep: tokio_sleep(),
            explain: explained_by(node),
        },
        client_of: client_of(&sql),
        threads: Arc::new(NodeThreads {
            sql,
            node: node.clone(),
        }),
        node: node.clone(),
    })))
}

/// Takes the links over from Node, which asks once per start; `without_node` does where there is no
/// Node. Fails with `OrtresdDefer`, and Node keeps them, when the database is not this build's.
pub async fn activate(
    tables: &OwnedTables,
    node: &Arc<NodeCalls>,
    payload: &Value,
) -> Result<(), Failure> {
    let started = OWNER.get_or_try_init(|| start(tables, node, payload));
    started.await.map(|_| ())
}

fn owner() -> Result<Arc<PeerRpc>, Failure> {
    OWNER
        .get()
        .cloned()
        .ok_or_else(|| hand_back_because(HandBack::Db))
}

/// The owner's services for this process's own callers. `None` until Node handed the links over.
pub fn owned() -> Option<(Arc<PeerLinksService>, Arc<PeerLinkRequests>)> {
    let owner = OWNER.get()?;
    Some((Arc::clone(&owner.links), Arc::clone(&owner.requests)))
}

/// The owner's links, and what calls the tools of the environments behind them.
pub fn peers() -> Option<(Arc<dyn PeerLinks>, PeerMcpClient)> {
    let owner = OWNER.get()?;
    let links = Arc::clone(&owner.links) as Arc<dyn PeerLinks>;
    let http_client = Arc::clone(&owner.http_client);
    let peers = peer_mcp_client::make(Arc::clone(&links), http_client, tokio_sleep());
    Some((links, peers))
}

async fn answer_client(
    owner: Result<Arc<PeerRpc>, Failure>,
    tag: &str,
    payload: &Value,
    client: &SessionClient,
) -> Result<Value, Failure> {
    authorize(tag, payload, &client.scopes)?;
    let owner = owner?;
    match tag {
        PAIR_CLIENT | PAIR_LINK => owner.pair(tag, payload, client).await,
        ANSWER_REQUEST => {
            // Linking spends the pairing code, so only once Node can record the answer.
            node_dispatch::ready(&owner.node).await?;
            owner.answer(tag, payload).await
        }
        _ => owner.answer(tag, payload).await,
    }
}

fn subscribe_client(
    owner: Result<Arc<PeerRpc>, Failure>,
    payload: &Value,
    client: &SessionClient,
) -> ChunkStream {
    let opened = authorize(SUBSCRIBE_THREAD, payload, &client.scopes).and_then(|()| {
        let input = read_thread(payload).ok_or_else(gate)?;
        Ok(owner?.subscribe(input))
    });
    opened.unwrap_or_else(|failure| stream::once(future::ready(Err(failure))).boxed())
}

pub fn routes(router: Router, client: &SessionClient) -> Router {
    let router = UNARY.iter().fold(router, |router, tag| {
        let client = client.clone();
        router.unary(tag, move |payload, _| {
            let client = client.clone();
            async move { answer_client(owner(), tag, &payload, &client).await }.boxed()
        })
    });
    let client = client.clone();
    router.stream(SUBSCRIBE_THREAD, move |payload, _| {
        subscribe_client(owner(), &payload, &client)
    })
}

/// `internal.peerLinks.*`, for Node.
pub fn internal_routes(router: Router, tables: &Arc<OwnedTables>, node: &Arc<NodeCalls>) -> Router {
    let (tables, node) = (Arc::clone(tables), Arc::clone(node));
    let router = router.unary("internal.peerLinks.activate", move |payload, _| {
        let (tables, node) = (Arc::clone(&tables), Arc::clone(&node));
        async move {
            activate(&tables, &node, &payload)
                .await
                .map(|()| Value::Null)
        }
        .boxed()
    });
    INTERNAL.iter().fold(router, |router, method| {
        router.unary(&format!("internal.{method}"), move |payload, _| {
            async move { owner()?.answer_node(method, &payload).await }.boxed()
        })
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "rpc_tests.rs"]
mod tests;
