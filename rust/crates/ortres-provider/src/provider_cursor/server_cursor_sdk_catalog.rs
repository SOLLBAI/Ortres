#![allow(dead_code)]

//! The Cursor SDK catalog, ported from
//! `packages/provider-cursor/src/server/CursorSdkCatalog.ts`.
//!
//! NOT DONE: `makeLiveProbes` and `layer`. The live probes need an HTTP client and
//! `ortres-provider` has none; adding a dependency is outside this file's allowed
//! changes. The error mapping its inner `request` helper performs for a non-2xx
//! response is ported as `error_from_response`, and `layerTest` is ported as
//! `layer_test` (it needs no HTTP client).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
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

/// `CatalogUser` (the `/v1/me` response schema).
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogUser {
    pub api_key_name: String,
    pub created_at: String,
    pub user_id: Option<f64>,
    pub user_email: Option<String>,
    pub user_first_name: Option<String>,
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
    pub display_name: Option<String>,
}

/// The anonymous `parameters` item schema inside `CatalogModel`.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogModelParameter {
    pub id: String,
    pub display_name: Option<String>,
    pub values: Vec<CatalogModelParameterValue>,
}

/// The anonymous `variants` item schema inside `CatalogModel`.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogModelVariant {
    pub params: Vec<ModelParameterValue>,
    pub display_name: String,
    pub description: Option<String>,
    pub is_default: Option<bool>,
    pub is_max_mode: Option<bool>,
}

/// `CatalogModel`.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogModel {
    pub id: String,
    pub display_name: String,
    pub description: Option<String>,
    pub aliases: Option<Vec<String>>,
    pub parameters: Option<Vec<CatalogModelParameter>>,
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
fn error_from_response(status: i64, path: &str, body: &Value) -> CursorSdkCatalogError {
    let parsed = decode_api_error_envelope(body)
        .map(|envelope| envelope.error)
        .or_else(|| decode_api_error(body));
    let (code, message) = match &parsed {
        Some(error) => (error.code.clone(), error.message.clone()),
        None => (None, None),
    };
    CursorSdkCatalogError {
        authentication_failure: status == 401,
        status: Some(status),
        code,
        cause: message.unwrap_or_else(|| format!("Cursor {path} returned HTTP {status}.")),
    }
}

type CatalogUserProbe =
    Arc<dyn Fn(&str) -> Result<CatalogUser, CursorSdkCatalogError> + Send + Sync>;
type CatalogModelsProbe =
    Arc<dyn Fn(&str) -> Result<Vec<CatalogModel>, CursorSdkCatalogError> + Send + Sync>;

/// `CursorSdkCatalogProbes`.
#[derive(Clone)]
pub struct CursorSdkCatalogProbes {
    pub read_user: CatalogUserProbe,
    pub read_models: CatalogModelsProbe,
}

const MODEL_CACHE_CAPACITY: usize = 32;
const MODEL_CACHE_TTL: Duration = Duration::from_secs(30 * 60);

type ModelCache = Arc<Mutex<HashMap<String, (Instant, Vec<CatalogModel>)>>>;

#[derive(Clone)]
enum CursorSdkCatalogInner {
    Probes {
        probes: CursorSdkCatalogProbes,
        cache: ModelCache,
    },
    ReadOverride(fn(&str) -> Result<CursorSdkCatalogSnapshot, CursorSdkCatalogError>),
}

/// `CursorSdkCatalog`.
#[derive(Clone)]
pub struct CursorSdkCatalog {
    inner: CursorSdkCatalogInner,
}

impl CursorSdkCatalog {
    /// `CursorSdkCatalog.read`.
    pub fn read(&self, api_key: &str) -> Result<CursorSdkCatalogSnapshot, CursorSdkCatalogError> {
        match &self.inner {
            CursorSdkCatalogInner::ReadOverride(read) => read(api_key),
            CursorSdkCatalogInner::Probes { probes, cache } => {
                // Enterprise teams can block account labels while model discovery still works.
                let user_result = (probes.read_user)(api_key);
                let models = models_cached(cache, probes, api_key)?;
                let user = match user_result {
                    Ok(user) => Some(user),
                    Err(error) if error.account_blocked() => None,
                    Err(error) => return Err(error),
                };
                Ok(CursorSdkCatalogSnapshot { user, models })
            }
        }
    }
}

fn models_cached(
    cache: &ModelCache,
    probes: &CursorSdkCatalogProbes,
    api_key: &str,
) -> Result<Vec<CatalogModel>, CursorSdkCatalogError> {
    // The cache lock is held across the probe call so concurrent first discovery for
    // the same key shares one request, like `Cache.makeWith` in the TS port.
    let mut cache = cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some((at, models)) = cache.get(api_key) {
        if at.elapsed() < MODEL_CACHE_TTL {
            return Ok(models.clone());
        }
        cache.remove(api_key);
    }
    let models = (probes.read_models)(api_key)?;
    if !models.is_empty() {
        if cache.len() >= MODEL_CACHE_CAPACITY
            && !cache.contains_key(api_key)
            && let Some(oldest) = cache
                .iter()
                .min_by_key(|(_, (at, _))| *at)
                .map(|(key, _)| key.clone())
        {
            cache.remove(&oldest);
        }
        cache.insert(api_key.to_string(), (Instant::now(), models.clone()));
    }
    Ok(models)
}

/// `makeCursorSdkCatalog`.
pub fn make_cursor_sdk_catalog(probes: CursorSdkCatalogProbes) -> CursorSdkCatalog {
    CursorSdkCatalog {
        inner: CursorSdkCatalogInner::Probes {
            probes,
            cache: Arc::new(Mutex::new(HashMap::new())),
        },
    }
}

/// `layerTest`.
pub fn layer_test(
    read: fn(&str) -> Result<CursorSdkCatalogSnapshot, CursorSdkCatalogError>,
) -> CursorSdkCatalog {
    CursorSdkCatalog {
        inner: CursorSdkCatalogInner::ReadOverride(read),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::Condvar;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn user() -> CatalogUser {
        CatalogUser {
            api_key_name: "test-key".to_string(),
            created_at: "2026-01-01T00:00:00.000Z".to_string(),
            user_id: None,
            user_email: Some("cursor@example.com".to_string()),
            user_first_name: None,
            user_last_name: None,
        }
    }

    fn model() -> CatalogModel {
        CatalogModel {
            id: "claude-opus-4-8".to_string(),
            display_name: "Opus 4.8".to_string(),
            description: None,
            aliases: None,
            parameters: Some(vec![]),
            variants: None,
        }
    }

    fn rich_model() -> CatalogModel {
        let mut model = model();
        model.aliases = Some(vec!["opus".to_string()]);
        model.parameters = Some(vec![CatalogModelParameter {
            id: "fast".to_string(),
            display_name: None,
            values: vec![CatalogModelParameterValue {
                value: "true".to_string(),
                display_name: None,
            }],
        }]);
        model.variants = Some(vec![CatalogModelVariant {
            params: vec![ModelParameterValue {
                id: "fast".to_string(),
                value: "true".to_string(),
            }],
            display_name: "Fast".to_string(),
            description: None,
            is_default: Some(true),
            is_max_mode: Some(true),
        }]);
        model
    }

    fn rich_models_body() -> Value {
        json!({
            "items": [{
                "id": "claude-opus-4-8",
                "displayName": "Opus 4.8",
                "aliases": ["opus"],
                "parameters": [{ "id": "fast", "values": [{ "value": "true" }] }],
                "variants": [{
                    "displayName": "Fast",
                    "params": [{ "id": "fast", "value": "true" }],
                    "isDefault": true,
                    "isMaxMode": true
                }]
            }]
        })
    }

    fn decode_error() -> CursorSdkCatalogError {
        CursorSdkCatalogError {
            authentication_failure: false,
            status: None,
            code: None,
            cause: "Cursor SDK catalog request failed.".to_string(),
        }
    }

    /// Probes that behave like the live ones for one TS table row: the named route
    /// answers with the row's status/body (a 200 `models` row is the missing-name
    /// decode failure, a 200 `me` row with a string body is the invalid-JSON one),
    /// the other route answers normally.
    fn catalog_for_route(route: &str, status: i64, body: Value) -> CursorSdkCatalog {
        let user_body = body.clone();
        let models_body = body;
        let route_for_user = route.to_string();
        let route_for_models = route.to_string();
        make_cursor_sdk_catalog(CursorSdkCatalogProbes {
            read_user: Arc::new(move |_| {
                if route_for_user != "me" {
                    return Ok(user());
                }
                if status == 200 {
                    if user_body.as_str().is_some() {
                        Err(decode_error())
                    } else {
                        Ok(user())
                    }
                } else {
                    Err(error_from_response(status, "/v1/me", &user_body))
                }
            }),
            read_models: Arc::new(move |_| {
                if route_for_models != "models" {
                    return Ok(vec![rich_model()]);
                }
                if status == 200 {
                    Err(decode_error())
                } else {
                    Err(error_from_response(status, "/v1/models", &models_body))
                }
            }),
        })
    }

    fn assert_error(catalog: &CursorSdkCatalog, auth: bool, plan: bool, blocked: bool) {
        let error = catalog.read("test-key").expect_err("read fails");
        assert!(is_catalog_error(&error));
        assert_eq!(error.authentication_failure, auth);
        assert_eq!(error.plan_required(), plan);
        assert_eq!(error.account_blocked(), blocked);
    }

    // TS `it.effect.each` rows (CursorSdkCatalog.test.ts lines 41-62). The TS test also
    // asserts the SDK is never loaded and the request carried `Bearer test-key`; there
    // is no SDK loader or HTTP layer in this port (see NOT DONE for makeLiveProbes).

    #[test]
    fn me_200_is_ready() {
        let decoded: CatalogModels =
            serde_json::from_value(rich_models_body()).expect("models decode");
        assert_eq!(decoded.items, vec![rich_model()]);
        let catalog = catalog_for_route("me", 200, json!(user()));
        let snapshot = catalog.read("test-key").expect("ready");
        assert_eq!(
            snapshot,
            CursorSdkCatalogSnapshot {
                user: Some(user()),
                models: vec![rich_model()],
            }
        );
    }

    #[test]
    fn me_401_is_unauthenticated() {
        let catalog = catalog_for_route(
            "me",
            401,
            json!({ "error": { "code": "feature_unavailable" } }),
        );
        assert_error(&catalog, true, false, false);
        assert_eq!(
            catalog.read("test-key").expect_err("read fails").message(),
            "Cursor SDK authentication failed."
        );
    }

    #[test]
    fn me_403_feature_unavailable_is_no_user() {
        let catalog = catalog_for_route(
            "me",
            403,
            json!({ "error": { "code": "feature_unavailable" } }),
        );
        let snapshot = catalog
            .read("test-key")
            .expect("no-user still reads models");
        assert_eq!(snapshot.user, None);
        assert_eq!(snapshot.models, vec![rich_model()]);
    }

    #[test]
    fn me_403_string_body_is_no_user() {
        let catalog = catalog_for_route("me", 403, json!("Forbidden"));
        let snapshot = catalog
            .read("test-key")
            .expect("no-user still reads models");
        assert_eq!(snapshot.user, None);
        assert_eq!(snapshot.models, vec![rich_model()]);
    }

    #[test]
    fn me_403_plan_required_is_plan() {
        let catalog = catalog_for_route("me", 403, json!({ "code": "plan_required" }));
        assert_error(&catalog, false, true, false);
    }

    #[test]
    fn models_403_plan_required_envelope_is_plan() {
        let catalog = catalog_for_route(
            "models",
            403,
            json!({ "error": { "code": "plan_required" } }),
        );
        assert_error(&catalog, false, true, false);
    }

    #[test]
    fn models_403_empty_body_is_blocked() {
        let catalog = catalog_for_route("models", 403, json!({}));
        assert_error(&catalog, false, false, true);
    }

    #[test]
    fn me_503_is_error() {
        let catalog = catalog_for_route("me", 503, json!("Unavailable"));
        assert_error(&catalog, false, false, false);
        assert_eq!(
            error_from_response(503, "/v1/me", &json!("Unavailable")).cause,
            "Cursor /v1/me returned HTTP 503."
        );
    }

    #[test]
    fn models_200_missing_display_name_is_error() {
        assert!(
            serde_json::from_value::<CatalogModels>(json!({ "items": [{ "id": "missing-name" }] }))
                .is_err()
        );
        let catalog = catalog_for_route(
            "models",
            200,
            json!({ "items": [{ "id": "missing-name" }] }),
        );
        assert_error(&catalog, false, false, false);
    }

    #[test]
    fn me_200_invalid_json_is_error() {
        assert!(serde_json::from_value::<CatalogUser>(json!("invalid JSON")).is_err());
        let catalog = catalog_for_route("me", 200, json!("invalid JSON"));
        assert_error(&catalog, false, false, false);
    }

    #[test]
    fn shares_concurrent_first_model_discovery_until_the_response_arrives() {
        struct Gate {
            entered: bool,
            released: bool,
            calls: usize,
        }
        let gate = Arc::new((
            Mutex::new(Gate {
                entered: false,
                released: false,
                calls: 0,
            }),
            Condvar::new(),
        ));
        let probe_gate = Arc::clone(&gate);
        let probes = CursorSdkCatalogProbes {
            read_user: Arc::new(|_| Ok(user())),
            read_models: Arc::new(move |_| {
                let mut state = probe_gate.0.lock().unwrap();
                state.calls += 1;
                state.entered = true;
                probe_gate.1.notify_all();
                while !state.released {
                    state = probe_gate.1.wait(state).unwrap();
                }
                Ok(vec![model()])
            }),
        };
        let catalog = make_cursor_sdk_catalog(probes);
        let first_catalog = catalog.clone();
        let first = std::thread::spawn(move || first_catalog.read("test-key"));
        {
            let mut state = gate.0.lock().unwrap();
            while !state.entered {
                state = gate.1.wait(state).unwrap();
            }
        }
        let second_catalog = catalog.clone();
        let second = std::thread::spawn(move || second_catalog.read("test-key"));
        {
            let mut state = gate.0.lock().unwrap();
            state.released = true;
            gate.1.notify_all();
        }
        assert_eq!(
            first.join().unwrap().expect("first read").models,
            vec![model()]
        );
        assert_eq!(
            second.join().unwrap().expect("second read").models,
            vec![model()]
        );
        assert_eq!(gate.0.lock().unwrap().calls, 1);

        // `layerTest` installs the given read with no probes at all.
        fn read(_api_key: &str) -> Result<CursorSdkCatalogSnapshot, CursorSdkCatalogError> {
            Ok(CursorSdkCatalogSnapshot {
                user: None,
                models: vec![model()],
            })
        }
        assert_eq!(
            layer_test(read)
                .read("test-key")
                .expect("override read")
                .models,
            vec![model()]
        );
    }

    #[test]
    fn does_not_cache_failed_or_empty_model_discovery() {
        let calls = Arc::new(AtomicUsize::new(0));
        let probe_calls = Arc::clone(&calls);
        let probes = CursorSdkCatalogProbes {
            read_user: Arc::new(|_| Ok(user())),
            read_models: Arc::new(move |_| match probe_calls.fetch_add(1, Ordering::SeqCst) {
                0 => Err(decode_error()),
                1 => Ok(vec![]),
                _ => Ok(vec![model()]),
            }),
        };
        let catalog = make_cursor_sdk_catalog(probes);
        assert!(catalog.read("test-key").is_err());
        assert_eq!(
            catalog.read("test-key").expect("empty models").models,
            Vec::<CatalogModel>::new()
        );
        assert_eq!(
            catalog.read("test-key").expect("models").models,
            vec![model()]
        );
        assert_eq!(
            catalog.read("test-key").expect("cached models").models,
            vec![model()]
        );
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }
}
