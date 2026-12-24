#![allow(dead_code)]

//! The Cursor SDK catalog, ported from
//! `packages/provider-cursor/src/server/CursorSdkCatalog.ts`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use futures::FutureExt;
use futures::future::{BoxFuture, WeakShared};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

/// `CursorSdkCatalogSnapshot`.
#[derive(Debug, Clone, PartialEq)]
pub struct CursorSdkCatalogSnapshot {
    pub user: Option<CatalogUser>,
    pub models: Vec<CatalogModel>,
}

/// `CursorSdkCatalogError`.
#[derive(Debug, Clone, PartialEq)]
pub struct CursorSdkCatalogError {
    pub authentication_failure: bool,
    pub status: Option<i64>,
    pub code: Option<String>,
    pub cause: String,
}

impl CursorSdkCatalogError {
    /// The TS `message` getter.
    pub fn message(&self) -> &'static str {
        if self.authentication_failure {
            "Cursor SDK authentication failed."
        } else {
            "Cursor SDK catalog request failed."
        }
    }

    /// `planRequired`.
    pub fn plan_required(&self) -> bool {
        self.code.as_deref() == Some("plan_required")
    }

    /// `accountBlocked`.
    pub fn account_blocked(&self) -> bool {
        self.status == Some(403) && !self.plan_required()
    }
}

impl std::fmt::Display for CursorSdkCatalogError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for CursorSdkCatalogError {}

/// `Schema.optionalKey`: the key may be missing, but its value is not `null`.
fn optional_key<'de, T: Deserialize<'de>, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

/// `CatalogUser` (the `/v1/me` response schema).
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogUser {
    pub api_key_name: String,
    pub created_at: String,
    #[serde(
        default,
        deserialize_with = "optional_key",
        skip_serializing_if = "Option::is_none"
    )]
    pub user_id: Option<f64>,
    #[serde(
        default,
        deserialize_with = "optional_key",
        skip_serializing_if = "Option::is_none"
    )]
    pub user_email: Option<String>,
    #[serde(
        default,
        deserialize_with = "optional_key",
        skip_serializing_if = "Option::is_none"
    )]
    pub user_first_name: Option<String>,
    #[serde(
        default,
        deserialize_with = "optional_key",
        skip_serializing_if = "Option::is_none"
    )]
    pub user_last_name: Option<String>,
}

/// `ModelParameterValue`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct ModelParameterValue {
    pub id: String,
    pub value: String,
}

/// The anonymous `values` item schema inside `CatalogModel.parameters`.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogModelParameterValue {
    pub value: String,
    #[serde(
        default,
        deserialize_with = "optional_key",
        skip_serializing_if = "Option::is_none"
    )]
    pub display_name: Option<String>,
}

/// The anonymous `parameters` item schema inside `CatalogModel`.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogModelParameter {
    pub id: String,
    #[serde(
        default,
        deserialize_with = "optional_key",
        skip_serializing_if = "Option::is_none"
    )]
    pub display_name: Option<String>,
    pub values: Vec<CatalogModelParameterValue>,
}

/// The anonymous `variants` item schema inside `CatalogModel`.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogModelVariant {
    pub params: Vec<ModelParameterValue>,
    pub display_name: String,
    #[serde(
        default,
        deserialize_with = "optional_key",
        skip_serializing_if = "Option::is_none"
    )]
    pub description: Option<String>,
    #[serde(
        default,
        deserialize_with = "optional_key",
        skip_serializing_if = "Option::is_none"
    )]
    pub is_default: Option<bool>,
    #[serde(
        default,
        deserialize_with = "optional_key",
        skip_serializing_if = "Option::is_none"
    )]
    pub is_max_mode: Option<bool>,
}

/// `CatalogModel`.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogModel {
    pub id: String,
    pub display_name: String,
    #[serde(
        default,
        deserialize_with = "optional_key",
        skip_serializing_if = "Option::is_none"
    )]
    pub description: Option<String>,
    #[serde(
        default,
        deserialize_with = "optional_key",
        skip_serializing_if = "Option::is_none"
    )]
    pub aliases: Option<Vec<String>>,
    #[serde(
        default,
        deserialize_with = "optional_key",
        skip_serializing_if = "Option::is_none"
    )]
    pub parameters: Option<Vec<CatalogModelParameter>>,
    #[serde(
        default,
        deserialize_with = "optional_key",
        skip_serializing_if = "Option::is_none"
    )]
    pub variants: Option<Vec<CatalogModelVariant>>,
}

/// `CatalogModels`.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct CatalogModels {
    pub items: Vec<CatalogModel>,
}

/// `ApiError`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct ApiError {
    pub code: Option<String>,
    pub message: Option<String>,
}

/// `ApiErrorEnvelope`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct ApiErrorEnvelope {
    pub error: ApiError,
}

fn optional_string(record: &serde_json::Map<String, Value>, key: &str) -> Option<Option<String>> {
    match record.get(key) {
        None => Some(None),
        Some(Value::String(value)) => Some(Some(value.clone())),
        Some(_) => None,
    }
}

/// `decodeApiError`.
pub fn decode_api_error(body: &Value) -> Option<ApiError> {
    let record = body.as_object()?;
    Some(ApiError {
        code: optional_string(record, "code")?,
        message: optional_string(record, "message")?,
    })
}

/// `decodeApiErrorEnvelope`.
pub fn decode_api_error_envelope(body: &Value) -> Option<ApiErrorEnvelope> {
    let record = body.as_object()?;
    Some(ApiErrorEnvelope {
        error: decode_api_error(record.get("error")?)?,
    })
}

/// `isCatalogError` (`Schema.is(CursorSdkCatalogError)`): every value of this type is one.
pub fn is_catalog_error(_error: &CursorSdkCatalogError) -> bool {
    true
}

/// The error the `request` helper inside `makeLiveProbes` builds for a non-2xx response:
/// the envelope wins over the bare error shape, and the cause falls back to
/// `Cursor <path> returned HTTP <status>.`.
fn error_from_response(status: u16, path: &str, body: &Value) -> CursorSdkCatalogError {
    let error = decode_api_error_envelope(body)
        .map(|envelope| envelope.error)
        .or_else(|| decode_api_error(body))
        .unwrap_or(ApiError {
            code: None,
            message: None,
        });
    CursorSdkCatalogError {
        authentication_failure: status == 401,
        status: Some(i64::from(status)),
        code: error.code,
        cause: error
            .message
            .unwrap_or_else(|| format!("Cursor {path} returned HTTP {status}.")),
    }
}

/// A failed request or an unreadable answer. The address stays out: a configured one can carry a
/// password.
fn error_from_request(error: reqwest::Error) -> CursorSdkCatalogError {
    let error = error.without_url();
    let causes = std::iter::successors(Some(&error as &dyn std::error::Error), |error| {
        error.source()
    });
    let causes: Vec<String> = causes.map(ToString::to_string).collect();
    CursorSdkCatalogError {
        authentication_failure: false,
        status: None,
        code: None,
        cause: causes.join(": "),
    }
}

type CatalogResult<T> = Result<T, CursorSdkCatalogError>;
type CatalogProbe<T> = Arc<dyn Fn(String) -> BoxFuture<'static, CatalogResult<T>> + Send + Sync>;

/// `CursorSdkCatalogProbes`. Both take an API key.
#[derive(Clone)]
pub struct CursorSdkCatalogProbes {
    pub read_user: CatalogProbe<CatalogUser>,
    pub read_models: CatalogProbe<Vec<CatalogModel>>,
}

/// Catalog discovery uses public HTTP routes so signed-in startup does not initialize the agent
/// runtime.
#[derive(Clone)]
struct LiveProbes {
    client: reqwest::Client,
    base_url: String,
}

impl LiveProbes {
    async fn request<T: DeserializeOwned>(&self, api_key: &str, path: &str) -> CatalogResult<T> {
        let answered = async {
            let response = self
                .client
                .get(format!("{}{path}", self.base_url))
                .bearer_auth(api_key)
                .send()
                .await
                .map_err(error_from_request)?;
            let status = response.status();
            if !status.is_success() {
                let body = response.json().await.unwrap_or_default();
                return Err(error_from_response(status.as_u16(), path, &body));
            }
            response.json().await.map_err(error_from_request)
        };
        // The cause is logged, and an answer could repeat the key it refused.
        answered.await.map_err(|error| CursorSdkCatalogError {
            cause: if api_key.is_empty() {
                error.cause
            } else {
                error.cause.replace(api_key, "[redacted]")
            },
            ..error
        })
    }
}

/// `baseUrl`. `environment` is the one `Config.String` reads.
fn base_url(environment: &HashMap<String, String>) -> String {
    let base_url = environment
        .get("CURSOR_BACKEND_URL")
        .map_or("https://api.cursor.com", String::as_str);
    base_url.strip_suffix('/').unwrap_or(base_url).to_owned()
}

/// `makeLiveProbes`.
fn make_live_probes(
    client: reqwest::Client,
    environment: &HashMap<String, String>,
) -> CursorSdkCatalogProbes {
    let probes = LiveProbes {
        client,
        base_url: base_url(environment),
    };
    let models = probes.clone();
    CursorSdkCatalogProbes {
        read_user: Arc::new(move |api_key| {
            let probes = probes.clone();
            async move { probes.request(&api_key, "/v1/me").await }.boxed()
        }),
        read_models: Arc::new(move |api_key| {
            let probes = models.clone();
            async move {
                let body: CatalogModels = probes.request(&api_key, "/v1/models").await?;
                Ok(body.items)
            }
            .boxed()
        }),
    }
}

const MODEL_CACHE_CAPACITY: usize = 32;
const MODEL_CACHE_TTL: Duration = Duration::from_secs(30 * 60);

type ModelLookup = BoxFuture<'static, CatalogResult<Vec<CatalogModel>>>;

enum ModelEntry {
    /// The lookup its readers share. It ends with the last of them, so it is only held weakly.
    Pending(WeakShared<ModelLookup>),
    Listed(Vec<CatalogModel>, Instant),
}

/// `modelCache`, a `Cache.makeWith`: the entries by API key, the least recently read one first.
struct ModelCache {
    read_models: CatalogProbe<Vec<CatalogModel>>,
    time_to_live: Duration,
    entries: Mutex<Vec<(String, u64, ModelEntry)>>,
    next_id: AtomicU64,
}

impl ModelCache {
    fn new(read_models: CatalogProbe<Vec<CatalogModel>>, time_to_live: Duration) -> Arc<Self> {
        Arc::new(Self {
            read_models,
            time_to_live,
            entries: Mutex::default(),
            next_id: AtomicU64::new(0),
        })
    }

    fn entries(&self) -> MutexGuard<'_, Vec<(String, u64, ModelEntry)>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `Cache.get`.
    fn get(self: &Arc<Self>, api_key: String) -> ModelLookup {
        let mut entries = self.entries();
        if let Some(index) = entries.iter().position(|(key, ..)| *key == api_key) {
            let entry = entries.remove(index);
            let found = match &entry.2 {
                ModelEntry::Pending(lookup) => lookup.upgrade().map(FutureExt::boxed),
                ModelEntry::Listed(models, expires_at) => (Instant::now() < *expires_at)
                    .then(|| std::future::ready(Ok(models.clone())).boxed()),
            };
            if let Some(found) = found {
                entries.push(entry);
                return found;
            }
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (cache, key) = (Arc::clone(self), api_key.clone());
        let lookup = async move {
            let result = (cache.read_models)(key).await;
            cache.settle(id, &result);
            result
        }
        .boxed()
        .shared();
        if let Some(pending) = lookup.downgrade() {
            entries.push((api_key, id, ModelEntry::Pending(pending)));
        }
        if entries.len() > MODEL_CACHE_CAPACITY {
            entries.remove(0);
        }
        lookup.boxed()
    }

    /// Keeps the models of a lookup that found any; a later read asks again after another end.
    fn settle(&self, id: u64, result: &CatalogResult<Vec<CatalogModel>>) {
        let mut entries = self.entries();
        let Some(index) = entries.iter().position(|(_, entry, _)| *entry == id) else {
            return;
        };
        match result {
            Ok(models) if !models.is_empty() => {
                let expires_at = Instant::now() + self.time_to_live;
                entries[index].2 = ModelEntry::Listed(models.clone(), expires_at);
            }
            _ => {
                entries.remove(index);
            }
        }
    }
}

/// `CursorSdkCatalog.read`, for an API key.
pub type ReadCursorSdkCatalog = CatalogProbe<CursorSdkCatalogSnapshot>;

/// `CursorSdkCatalog`.
#[derive(Clone)]
pub struct CursorSdkCatalog {
    pub read: ReadCursorSdkCatalog,
}

/// `makeCursorSdkCatalog`.
pub fn make_cursor_sdk_catalog(probes: CursorSdkCatalogProbes) -> CursorSdkCatalog {
    let read_user = probes.read_user;
    let model_cache = ModelCache::new(probes.read_models, MODEL_CACHE_TTL);
    CursorSdkCatalog {
        read: Arc::new(move |api_key| {
            let (read_user, model_cache) = (Arc::clone(&read_user), Arc::clone(&model_cache));
            async move {
                // Enterprise teams can block account labels while model discovery still works.
                let user = read_user(api_key.clone()).map(|user| match user {
                    Ok(user) => Ok(Some(user)),
                    Err(error) if error.account_blocked() => Ok(None),
                    Err(error) => Err(error),
                });
                let (user, models) = futures::try_join!(user, model_cache.get(api_key))?;
                Ok(CursorSdkCatalogSnapshot { user, models })
            }
            .boxed()
        }),
    }
}

/// `layer`. `client` is its `HttpClient`; `environment` is the server's own.
pub fn layer(client: reqwest::Client, environment: &HashMap<String, String>) -> CursorSdkCatalog {
    make_cursor_sdk_catalog(make_live_probes(client, environment))
}

/// `layerTest`.
pub fn layer_test(read: ReadCursorSdkCatalog) -> CursorSdkCatalog {
    CursorSdkCatalog { read }
}

/// A Cursor API on this machine.
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
pub(crate) mod test_api {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;

    pub(crate) struct TestApi {
        /// `CURSOR_BACKEND_URL` for this API.
        pub(crate) environment: HashMap<String, String>,
        /// The request line and the `authorization` header of each request.
        pub(crate) requests: Arc<Mutex<Vec<(String, String)>>>,
        server: tokio::task::JoinHandle<()>,
    }

    impl Drop for TestApi {
        fn drop(&mut self) {
            self.server.abort();
        }
    }

    /// A client that ignores the machine's proxy settings.
    pub(crate) fn client() -> reqwest::Client {
        reqwest::Client::builder().no_proxy().build().unwrap()
    }

    /// Serves what `answer` gives for a path: the status and the body.
    pub(crate) async fn serve(
        answer: impl Fn(&str) -> (u16, String) + Send + Sync + 'static,
    ) -> TestApi {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let requests: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
        let recorded = Arc::clone(&requests);
        let server = tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    match socket.read_u8().await {
                        Ok(byte) => request.push(byte),
                        Err(_) => break,
                    }
                }
                let request = String::from_utf8(request).unwrap();
                let Some(line) = request.lines().next() else {
                    continue;
                };
                let authorization = request.lines().find_map(|line| {
                    let (name, value) = line.split_once(": ")?;
                    name.eq_ignore_ascii_case("authorization").then_some(value)
                });
                let line = line.trim_end_matches(" HTTP/1.1").to_owned();
                let (status, body) = answer(line.trim_start_matches("GET "));
                let authorization = authorization.unwrap_or_default().to_owned();
                recorded.lock().unwrap().push((line, authorization));
                let length = body.len();
                let response = format!(
                    "HTTP/1.1 {status} Answer\r\ncontent-type: application/json\r\ncontent-length: {length}\r\nconnection: close\r\n\r\n{body}"
                );
                // A reader that failed on the other route has already hung up.
                let _ = socket.write_all(response.as_bytes()).await;
            }
        });
        TestApi {
            environment: HashMap::from([("CURSOR_BACKEND_URL".to_owned(), url)]),
            requests,
            server,
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use pretty_assertions::assert_eq;
    use serde_json::json;
    use tokio::sync::{Notify, watch};

    use super::test_api::{client, serve};
    use super::*;

    const HANG: Duration = Duration::from_secs(20);

    async fn soon<T>(future: impl Future<Output = T>) -> T {
        tokio::time::timeout(HANG, future).await.unwrap()
    }

    fn user() -> Value {
        json!({
            "apiKeyName": "test-key",
            "userEmail": "cursor@example.com",
            "createdAt": "2026-01-01T00:00:00.000Z",
        })
    }

    fn model() -> CatalogModel {
        let model = json!({ "id": "claude-opus-4-8", "displayName": "Opus 4.8", "parameters": [] });
        serde_json::from_value(model).unwrap()
    }

    fn models() -> Value {
        json!([{
            "id": "claude-opus-4-8",
            "displayName": "Opus 4.8",
            "aliases": ["opus"],
            "parameters": [{ "id": "fast", "values": [{ "value": "true" }] }],
            "variants": [{
                "params": [{ "id": "fast", "value": "true" }],
                "displayName": "Fast",
                "isDefault": true,
                "isMaxMode": true,
            }],
        }])
    }

    /// Reads a catalog whose `route` answers with `status` and `body`; the other route works.
    async fn read_route(
        route: &'static str,
        status: u16,
        body: String,
    ) -> CatalogResult<CursorSdkCatalogSnapshot> {
        let api = serve(move |path| {
            if path == format!("/v1/{route}") {
                (status, body.clone())
            } else if path == "/v1/me" {
                (200, user().to_string())
            } else {
                (200, json!({ "items": models() }).to_string())
            }
        })
        .await;
        let catalog = layer(client(), &api.environment);
        let result = soon((catalog.read)("test-key".to_owned())).await;
        let requests = api.requests.lock().unwrap();
        for (_, authorization) in requests.iter() {
            assert_eq!(authorization, "Bearer test-key");
        }
        let asked = format!("GET /v1/{route}");
        assert!(requests.iter().any(|(line, _)| *line == asked));
        result
    }

    // CursorSdkCatalog.test.ts:41 "reads $route HTTP $status as $expected without loading the
    // SDK", its ten cases. Rust has no SDK that it could load.
    #[tokio::test]
    async fn reads_each_answer_as_the_sdk_would() {
        let feature = json!({ "error": { "code": "feature_unavailable" } }).to_string();
        let bare_plan = json!({ "code": "plan_required" }).to_string();
        let plan = json!({ "error": { "code": "plan_required" } }).to_string();
        let nameless = json!({ "items": [{ "id": "missing-name" }] }).to_string();
        for (route, status, body, expected) in [
            ("me", 200, user().to_string(), "ready"),
            ("me", 401, feature.clone(), "unauthenticated"),
            ("me", 403, feature, "no-user"),
            ("me", 403, "Forbidden".to_owned(), "no-user"),
            ("me", 403, bare_plan, "plan"),
            ("models", 403, plan, "plan"),
            ("models", 403, "{}".to_owned(), "blocked"),
            ("me", 503, "Unavailable".to_owned(), "error"),
            ("models", 200, nameless, "error"),
            ("me", 200, "invalid JSON".to_owned(), "error"),
        ] {
            match read_route(route, status, body).await {
                Ok(snapshot) => {
                    let found = (expected == "ready").then(user);
                    assert_eq!(json!(snapshot.user), json!(found), "{route} {status}");
                    assert_eq!(json!(snapshot.models), models(), "{route} {status}");
                    assert!(matches!(expected, "ready" | "no-user"));
                }
                Err(error) => {
                    let kind = [
                        (error.authentication_failure, "unauthenticated"),
                        (error.plan_required(), "plan"),
                        (error.account_blocked(), "blocked"),
                    ];
                    let kind: Vec<&str> = kind
                        .iter()
                        .filter_map(|(is, kind)| is.then_some(*kind))
                        .collect();
                    let wanted = if expected == "error" {
                        vec![]
                    } else {
                        vec![expected]
                    };
                    assert_eq!(kind, wanted, "{route} {status}");
                }
            }
        }
    }

    #[tokio::test]
    async fn names_the_cause_without_the_key() {
        let error = read_route("me", 503, "Unavailable".to_owned())
            .await
            .unwrap_err();
        assert_eq!(error.cause, "Cursor /v1/me returned HTTP 503.");
        assert_eq!(error.message(), "Cursor SDK catalog request failed.");

        let refused = json!({ "error": { "message": "Bad key test-key." } });
        let error = read_route("me", 401, refused.to_string())
            .await
            .unwrap_err();
        assert_eq!(error.cause, "Bad key [redacted].");
        assert_eq!(error.message(), "Cursor SDK authentication failed.");

        // `Schema.optionalKey` takes a missing value, not `null`.
        let mut nameless = user();
        nameless["userEmail"] = Value::Null;
        let error = read_route("me", 200, nameless.to_string())
            .await
            .unwrap_err();
        assert_eq!(error.status, None);
        assert!(error.cause.starts_with("error decoding response body"));
    }

    #[tokio::test]
    async fn fails_when_the_api_cannot_be_reached() {
        // Nothing listens on a port whose listener is gone.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        let environment = HashMap::from([("CURSOR_BACKEND_URL".to_owned(), url)]);
        let catalog = layer(client(), &environment);
        let error = soon((catalog.read)("test-key".to_owned()))
            .await
            .unwrap_err();
        assert!(!error.authentication_failure);
        assert_eq!((error.status, &error.code), (None, &None));
        assert!(error.cause.starts_with("error sending request"));
        assert!(!format!("{error:?}").contains("test-key"));
    }

    fn probes(read_models: CatalogProbe<Vec<CatalogModel>>) -> CursorSdkCatalogProbes {
        CursorSdkCatalogProbes {
            read_user: Arc::new(|_| {
                std::future::ready(Ok(serde_json::from_value(user()).unwrap())).boxed()
            }),
            read_models,
        }
    }

    // CursorSdkCatalog.test.ts:134 "shares concurrent first model discovery until the response
    // arrives"
    #[tokio::test]
    async fn shares_concurrent_first_model_discovery_until_the_response_arrives() {
        let (user_calls, model_calls) =
            (Arc::<AtomicUsize>::default(), Arc::<AtomicUsize>::default());
        let (models_entered, second_user_entered) =
            (Arc::<Notify>::default(), Arc::<Notify>::default());
        let (respond, response) = watch::channel(false);
        let catalog = make_cursor_sdk_catalog(CursorSdkCatalogProbes {
            read_user: {
                let (calls, entered) = (user_calls.clone(), second_user_entered.clone());
                Arc::new(move |_| {
                    if calls.fetch_add(1, Ordering::SeqCst) == 1 {
                        entered.notify_one();
                    }
                    std::future::ready(Ok(serde_json::from_value(user()).unwrap())).boxed()
                })
            },
            read_models: {
                let (calls, entered) = (model_calls.clone(), models_entered.clone());
                Arc::new(move |_| {
                    calls.fetch_add(1, Ordering::SeqCst);
                    entered.notify_one();
                    let mut response = response.clone();
                    async move {
                        response.wait_for(|sent| *sent).await.unwrap();
                        Ok(vec![model()])
                    }
                    .boxed()
                })
            },
        });
        assert_eq!(model_calls.load(Ordering::SeqCst), 0);
        let first = tokio::spawn((catalog.read)("test-key".to_owned()));
        soon(models_entered.notified()).await;
        let second = tokio::spawn((catalog.read)("test-key".to_owned()));
        soon(second_user_entered.notified()).await;
        assert_eq!(model_calls.load(Ordering::SeqCst), 1);
        respond.send(true).unwrap();
        for read in [first, second] {
            assert_eq!(soon(read).await.unwrap().unwrap().models, [model()]);
        }
        assert_eq!(model_calls.load(Ordering::SeqCst), 1);
    }

    // CursorSdkCatalog.test.ts:171 "does not cache failed or empty model discovery"
    #[tokio::test]
    async fn does_not_cache_failed_or_empty_model_discovery() {
        let calls = Arc::<AtomicUsize>::default();
        let counted = Arc::clone(&calls);
        let catalog = make_cursor_sdk_catalog(probes(Arc::new(move |_| {
            let result = match counted.fetch_add(1, Ordering::SeqCst) {
                0 => Err(CursorSdkCatalogError {
                    authentication_failure: false,
                    status: None,
                    code: None,
                    cause: "catalog unavailable".to_owned(),
                }),
                1 => Ok(vec![]),
                _ => Ok(vec![model()]),
            };
            std::future::ready(result).boxed()
        })));
        let read = || (catalog.read)("test-key".to_owned());
        assert!(read().await.is_err());
        assert_eq!(read().await.unwrap().models, []);
        assert_eq!(read().await.unwrap().models, [model()]);
        assert_eq!(read().await.unwrap().models, [model()]);
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }

    /// Records the key of each lookup.
    fn recording_cache(time_to_live: Duration) -> (Arc<ModelCache>, Arc<Mutex<Vec<String>>>) {
        let asked: Arc<Mutex<Vec<String>>> = Arc::default();
        let recorded = Arc::clone(&asked);
        let read_models: CatalogProbe<Vec<CatalogModel>> = Arc::new(move |key| {
            recorded.lock().unwrap().push(key);
            std::future::ready(Ok(vec![model()])).boxed()
        });
        (ModelCache::new(read_models, time_to_live), asked)
    }

    #[tokio::test]
    async fn asks_again_after_the_time_to_live() {
        for (time_to_live, lookups) in [(MODEL_CACHE_TTL, 1), (Duration::ZERO, 2)] {
            let (cache, asked) = recording_cache(time_to_live);
            for _ in 0..2 {
                cache.get("key".to_owned()).await.unwrap();
            }
            assert_eq!(asked.lock().unwrap().len(), lookups);
        }
    }

    #[tokio::test]
    async fn drops_the_least_recently_read_key_of_33() {
        let (cache, asked) = recording_cache(MODEL_CACHE_TTL);
        for key in 0..MODEL_CACHE_CAPACITY {
            cache.get(key.to_string()).await.unwrap();
        }
        for key in ["0", "new", "0", "1"] {
            cache.get(key.to_owned()).await.unwrap();
        }
        assert_eq!(asked.lock().unwrap()[MODEL_CACHE_CAPACITY..], ["new", "1"]);
    }

    /// The driver gives up on a slow read and starts another, which must not join the old one.
    #[tokio::test]
    async fn ends_a_lookup_with_its_last_reader() {
        let calls = Arc::<AtomicUsize>::default();
        let counted = Arc::clone(&calls);
        let read_models: CatalogProbe<Vec<CatalogModel>> = Arc::new(move |_| {
            if counted.fetch_add(1, Ordering::SeqCst) == 0 {
                std::future::pending().boxed()
            } else {
                std::future::ready(Ok(vec![model()])).boxed()
            }
        });
        let cache = ModelCache::new(read_models, MODEL_CACHE_TTL);
        let mut abandoned = cache.get("key".to_owned());
        assert!(futures::poll!(&mut abandoned).is_pending());
        drop(abandoned);
        let models = soon(cache.get("key".to_owned())).await.unwrap();
        assert_eq!(models, [model()]);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn asks_cursor_unless_another_backend_is_set() {
        let base_url = |url: Option<&str>| {
            let environment = url
                .map(|url| ("CURSOR_BACKEND_URL".to_owned(), url.to_owned()))
                .into_iter()
                .collect();
            base_url(&environment)
        };
        assert_eq!(base_url(None), "https://api.cursor.com");
        assert_eq!(base_url(Some("http://localhost:1/")), "http://localhost:1");
        assert_eq!(base_url(Some("http://localhost:1")), "http://localhost:1");
    }
}
