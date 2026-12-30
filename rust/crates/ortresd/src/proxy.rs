//! The routes of the public listeners. What no other route takes goes to the web app's router, and
//! WebSocket upgrades to `socket`.

use crate::assets::source_control_media;
use crate::auth::owner::{self, Answering};
use crate::http_without_node;
use crate::mcp::http_server::{self, McpEndpoint};
use crate::net::{client_headers, is_hop_by_hop};
use crate::orchestrator_runtime::run;
use crate::peer::link_thread_http;
use crate::scheduled_tasks::webhook_route::{self, WebhookRoute};
use crate::socket;
use crate::without_node::{inference_access, web_app};
use axum::body::Body;
use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{ConnectInfo, FromRequestParts, State};
use axum::http::request::Parts;
use axum::http::{Request, Response, StatusCode};
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

/// The client's address, as the connection it came on saw it.
#[derive(Clone, Copy, Debug)]
pub struct Peer(pub SocketAddr);

/// What answers a request that no other route takes: a webhook, else the web app.
pub struct Web {
    pub app: Arc<web_app::WebApp>,
    pub hooks: Arc<WebhookRoute>,
}

impl Web {
    async fn answer(&self, request: Request<Body>) -> Response<Body> {
        match webhook_route::find(request.method(), request.uri().path()) {
            Some(found) => self.hooks.answer(found, request).await,
            None => web_app::answer(State(Arc::clone(&self.app)), request).await,
        }
    }
}

pub struct AppState {
    /// The web app, the webhooks and what else no other route takes.
    pub web: Web,
    pub files: Arc<ortres_fs::metadata::MetadataHost>,
    pub db: Arc<crate::db::Store>,
    pub git: Arc<Option<String>>,
    /// Node's `localeCompare` sorts by a ported collation (English or Vietnamese, see
    /// `ortres_fs::collation`), so the locale-sorted methods may answer.
    pub collation_ported: bool,
    /// The server's `settings.json`, and whether a managed policy lays over it.
    pub settings: Arc<crate::agent_sessions::SettingsSource>,
    pub marketplace: Arc<crate::marketplace::Marketplace>,
    /// The marketplace library. Node writes it too, for encrypted clients and requests handed back,
    /// so each write here holds a `shared_file_turn`; so does each of `agent_profiles`.
    pub marketplace_manager: Arc<crate::marketplace::manager::MarketplaceManager>,
    pub agent_profiles: Arc<crate::agent_profiles::agent_profile_service::rpc::AgentProfilesHost>,
    /// Workspace search indexes for `projects.searchEntries`.
    pub search_indexes: Arc<crate::file_search::Indexes>,
    /// Content indexes for `projects.searchContents`.
    pub content_indexes: Arc<crate::file_search::contents::ContentIndexes>,
    pub vcs: Arc<crate::vcs_branch::VcsState>,
    /// The tracked reads `review.getDiffPreview` completes.
    pub diff_previews: Arc<crate::vcs_status::review_diff_preview::TrackedPreviews>,
    pub acp_registry: Arc<crate::acp_registry_catalog::AcpRegistryCatalog>,
    /// The lifecycle log `subscribeServerLifecycle` streams.
    pub lifecycle: crate::server_lifecycle_events::ServerLifecycleEvents,
    /// The task and team tables, which ortresd writes for Node too.
    pub tables: Arc<crate::owned_tables::OwnedTables>,
    /// The source control and issue services; `None` leaves their methods with Node.
    pub source_control:
        Option<Arc<crate::source_control::source_control_services::SourceControlServices>>,
    /// The pull request methods answered here; `None` leaves them with Node.
    pub pull_requests:
        Option<Arc<crate::pull_request::pull_request_service::live::PullRequestLive>>,
    /// The repository methods over the same services.
    pub source_control_rpc: Option<crate::source_control::source_control_rpc::SourceControlRpc>,
    /// The project clones; `None` leaves their methods with Node.
    pub project_clones: Option<Arc<crate::source_control::source_control_rpc::SourceControlState>>,
    /// Host resources, npm releases, source control discovery and the update refusals.
    pub server_methods: Arc<crate::server_methods::ServerMethods>,
    pub device_credentials: Arc<crate::device_eas_account::DeviceCredentials>,
    pub device_test_host: Arc<crate::device_test_host::DeviceTestHost>,
    /// The one background policy, which Node asks too.
    pub background: Arc<crate::background::background_policy::live_policy::LivePolicy>,
    /// What `/api/assets` and `assets.createUrl` share; `None` leaves both with Node.
    pub assets: Option<Arc<crate::assets::asset_access::AssetAccess>>,
    /// The folders of No project threads and named projects, while Node dispatches for them.
    pub project_folders: Arc<crate::project::node_projects::NodeProjectFolders>,
    /// The caches of in-thread find.
    pub thread_search: Arc<crate::stored_thread_search::StoredThreadSearch>,
    pub mcp: McpEndpoint,
}

pub async fn handle(
    State(state): State<Arc<AppState>>,
    ConnectInfo(Peer(peer)): ConnectInfo<Peer>,
    request: Request<Body>,
) -> Response<Body> {
    let (mut parts, body) = request.into_parts();
    if parts.headers.contains_key("upgrade") {
        return match WebSocketUpgrade::from_request_parts(&mut parts, &state).await {
            Ok(upgrade) => socket::handle(state, peer, parts, upgrade).await,
            Err(rejection) => axum::response::IntoResponse::into_response(rejection),
        };
    }
    match owner::answering(parts.uri.path()) {
        Answering::Node => {}
        Answering::Nobody => return status(StatusCode::SERVICE_UNAVAILABLE),
        Answering::Ortresd(routes) => return routes.serve(parts, body, peer.ip()).await,
    }
    if let Some(assets) = &state.assets
        && let Some(response) = crate::assets::asset_route::serve(
            assets,
            state
                .source_control
                .as_deref()
                .map(source_control_media::of),
            &parts.method,
            parts.uri.path(),
            &parts.headers,
        )
        .await
    {
        return response;
    }
    if let Some(response) = link_thread_http::serve(&owner::sign_in(), peer.ip(), &parts).await {
        return response;
    }
    if parts.uri.path() == http_server::PATH && run::running().is_ok() {
        let sign_in = owner::sign_in();
        return state.mcp.serve(&sign_in, peer.ip(), parts, body).await;
    }
    if let Some(gateway) = inference_access::gateway_of(&parts) {
        return gateway.handle(&parts, body).await;
    }
    if let Some(route) = http_without_node::Route::of(&parts.method, parts.uri.path()) {
        return route.serve(&state, peer.ip(), parts, body).await;
    }
    web_app(&state, peer.ip(), parts, body, false).await
}

/// Asks [`AppState::web`], with the path resolved and the headers that name the client set.
pub async fn web_app(
    state: &AppState,
    peer: IpAddr,
    parts: Parts,
    body: Body,
    websocket: bool,
) -> Response<Body> {
    let path = parts.uri.path_and_query().map_or("/", |p| p.as_str());
    // As a URL resolves it: without `.` and `..` segments.
    let Ok(url) = reqwest::Url::parse(&format!("http://127.0.0.1{path}")) else {
        return status(StatusCode::BAD_GATEWAY);
    };
    let target = match url.query() {
        Some(query) => format!("{}?{query}", url.path()),
        None => url.path().to_owned(),
    };
    let Ok(mut request) = Request::builder()
        .method(parts.method)
        .uri(target)
        .body(body)
    else {
        return status(StatusCode::BAD_GATEWAY);
    };
    *request.headers_mut() = client_headers(&parts.headers, peer, websocket);
    let (mut head, body) = state.web.answer(request).await.into_parts();
    let hop_by_hop: Vec<_> = head
        .headers
        .keys()
        .filter(|name| is_hop_by_hop(name))
        .cloned()
        .collect();
    for name in hop_by_hop {
        head.headers.remove(name);
    }
    Response::from_parts(head, body)
}

pub fn status(code: StatusCode) -> Response<Body> {
    let mut response = Response::new(Body::empty());
    *response.status_mut() = code;
    response
}
