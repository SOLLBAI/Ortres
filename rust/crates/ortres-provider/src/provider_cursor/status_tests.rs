#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! Port of the cases of `status.test.ts` that `cursor_models.rs` does not cover.

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use futures::FutureExt;
use pretty_assertions::assert_eq;

use super::*;
use crate::server_cursor_sdk_catalog::{
    CursorSdkCatalogProbes, CursorSdkCatalogSnapshot, make_cursor_sdk_catalog,
};

const CHECKED_AT: &str = "2026-01-01T00:00:00.000Z";

type CatalogResult = Result<CursorSdkCatalogSnapshot, CursorSdkCatalogError>;

fn settings() -> CursorSettings {
    CursorSettings {
        enabled: true,
        ..CursorSettings::default()
    }
}

fn sdk_parameterized_model() -> CatalogModel {
    serde_json::from_value(json!({
        "id": "claude-opus-4-8",
        "displayName": "Opus 4.8",
        "parameters": [
            { "id": "context", "displayName": "Context", "values": [
                { "value": "300k", "displayName": "300K" },
                { "value": "1m", "displayName": "1M" },
            ] },
        ],
        "variants": [{
            "displayName": "Opus 4.8",
            "isDefault": true,
            "params": [{ "id": "context", "value": "1m" }],
        }],
    }))
    .unwrap()
}

fn user(api_key_name: &str) -> CatalogUser {
    serde_json::from_value(json!({
        "apiKeyName": api_key_name,
        "userEmail": "cursor@example.com",
        "createdAt": CHECKED_AT,
    }))
    .unwrap()
}

fn found() -> CatalogResult {
    Ok(CursorSdkCatalogSnapshot {
        user: Some(user("test-key")),
        models: vec![sdk_parameterized_model()],
    })
}

fn services(read: impl Fn(&str) -> CatalogResult + Send + Sync + 'static) -> CursorStatusServices {
    CursorStatusServices {
        read_catalog: Arc::new(move |api_key| std::future::ready(read(&api_key)).boxed()),
        sleep: Arc::new(|_| std::future::pending().boxed()),
        log_warning: Arc::new(|message, _| assert_eq!(message, "Cursor SDK catalog probe failed")),
    }
}

fn key(api_key: &str) -> HashMap<String, String> {
    HashMap::from([("CURSOR_API_KEY".to_owned(), api_key.to_owned())])
}

async fn check(services: &CursorStatusServices, environment: &HashMap<String, String>) -> Value {
    let api_key = CursorAuthenticationType::ApiKey;
    json!(
        check_cursor_provider_status(services, &settings(), environment, api_key, CHECKED_AT).await
    )
}

// status.test.ts:103 "advertises manual compaction only when enabled"
#[test]
fn advertises_manual_compaction_only_when_enabled() {
    for enabled in [true, false] {
        let settings = CursorSettings {
            enabled,
            ..settings()
        };
        let provider = build_initial_cursor_provider_snapshot(&settings, CHECKED_AT);
        let commands = if enabled {
            json!([compact_slash_command()])
        } else {
            json!([])
        };
        assert_eq!(provider["slashCommands"], commands);
    }
}

// status.test.ts:117 "downgrades ready status to warning when SDK model discovery returns no
// models"
#[test]
fn downgrades_ready_to_warning_when_discovery_returns_no_models() {
    let warning = "Cursor SDK model discovery returned no built-in models.";
    let parsed = CursorProviderProbeResult {
        version: None,
        status: "ready",
        auth: json!({ "status": "authenticated", "type": "api-key", "label": "Cursor API key" }),
        message: None,
    };
    let provider =
        build_cursor_provider_snapshot(CHECKED_AT, &settings(), parsed, Vec::new(), Some(warning));
    assert_eq!(provider["status"], "warning");
    assert_eq!(provider["message"], warning);
    assert_eq!(provider["models"], json!([]));
    assert_eq!(provider["slashCommands"], json!([compact_slash_command()]));
    assert_eq!(provider["supportsConversationRollback"], true);
}

// status.test.ts:199 "uses the SDK catalog when CURSOR_API_KEY is configured"
#[tokio::test]
async fn uses_the_sdk_catalog_when_an_api_key_is_configured() {
    let services = services(|api_key| {
        assert_eq!(api_key, "test-cursor-key");
        found()
    });
    let settings = CursorSettings {
        custom_models: vec![json!("internal/cursor-model")],
        ..settings()
    };
    let provider = check_cursor_provider_status(
        &services,
        &settings,
        &key("test-cursor-key"),
        CursorAuthenticationType::ApiKey,
        CHECKED_AT,
    )
    .await;
    assert_eq!(provider["status"], "ready");
    assert_eq!(provider["slashCommands"], json!([compact_slash_command()]));
    assert_eq!(
        provider["auth"],
        json!({
            "status": "authenticated",
            "type": "api-key",
            "label": "Cursor API key (test-key)",
            "email": "cursor@example.com",
        })
    );
    let models: Vec<(&Value, &Value)> = provider["models"]
        .as_array()
        .unwrap()
        .iter()
        .map(|model| (&model["slug"], &model["isCustom"]))
        .collect();
    assert_eq!(
        models,
        [
            (&json!("claude-opus-4-8"), &json!(false)),
            (&json!("internal/cursor-model"), &json!(true)),
        ]
    );
}

// status.test.ts:241 "allows slow SDK discovery with a configured readiness timeout"
#[tokio::test]
async fn allows_slow_discovery_with_a_configured_readiness_timeout() {
    let waits: Arc<Mutex<Vec<Duration>>> = Arc::default();
    let recorded = Arc::clone(&waits);
    let services = CursorStatusServices {
        // The read takes 20 seconds, so only a longer limit lets it end first.
        read_catalog: Arc::new(|_| {
            async {
                tokio::task::yield_now().await;
                found()
            }
            .boxed()
        }),
        sleep: Arc::new(move |limit| {
            recorded.lock().unwrap().push(limit);
            if limit > Duration::from_secs(20) {
                std::future::pending().boxed()
            } else {
                std::future::ready(()).boxed()
            }
        }),
        ..services(|_| found())
    };
    let mut environment = key("test-key");
    environment.insert(
        "ORTRES_CURSOR_PROBE_TIMEOUT_MS".to_owned(),
        "30000".to_owned(),
    );
    assert_eq!(check(&services, &environment).await["status"], "ready");
    assert_eq!(*waits.lock().unwrap(), [Duration::from_secs(30)]);
}

fn failure(authentication_failure: bool, code: Option<&str>) -> CursorSdkCatalogError {
    CursorSdkCatalogError {
        authentication_failure,
        status: None,
        code: code.map(str::to_owned),
        cause: "refused".to_owned(),
    }
}

// status.test.ts:273 "surfaces SDK authentication failures"
#[tokio::test]
async fn surfaces_sdk_authentication_failures() {
    let services = services(|_| Err(failure(true, None)));
    let provider = check(&services, &key("invalid-test-key")).await;
    assert_eq!(provider["status"], "error");
    assert_eq!(provider["auth"], json!({ "status": "unauthenticated" }));
    assert_eq!(
        provider["message"],
        "Cursor SDK authentication failed. Check CURSOR_API_KEY."
    );
}

// status.test.ts:308 "explains a rejected plan for $authenticationType authentication"
#[tokio::test]
async fn explains_a_rejected_plan() {
    let services = services(|_| Err(failure(false, Some("plan_required"))));
    for (kind, message) in [
        (
            CursorAuthenticationType::Browser,
            "Cursor needs a paid plan to run in Ortres. Upgrade this account or sign in with a different one.",
        ),
        (
            CursorAuthenticationType::ApiKey,
            "Cursor needs a paid plan to run in Ortres. Upgrade the account that owns CURSOR_API_KEY or use a key from a paid account.",
        ),
    ] {
        let environment = key("free-plan-key");
        let provider =
            check_cursor_provider_status(&services, &settings(), &environment, kind, CHECKED_AT)
                .await;
        assert_eq!(provider["status"], "error");
        assert_eq!(provider["auth"], json!({ "status": "unknown" }));
        assert_eq!(provider["message"], message);
    }
}

// status.test.ts:345, the six cases of a failing /v1/me
#[tokio::test]
async fn answers_a_failing_account_request() {
    let kept = json!({ "status": "authenticated", "type": "api-key", "label": "Cursor API key" });
    let plan = "Cursor needs a paid plan to run in Ortres. Upgrade the account that owns CURSOR_API_KEY or use a key from a paid account.";
    let rejected = "Cursor SDK authentication failed. Check CURSOR_API_KEY.";
    let unknown = json!({ "status": "unknown" });
    let signed_out = json!({ "status": "unauthenticated" });
    let cases = [
        (403, Some("feature_unavailable"), "ready", &kept, None),
        (403, Some("unknown"), "ready", &kept, None),
        (403, Some("plan_required"), "error", &unknown, Some(plan)),
        (
            503,
            Some("unknown"),
            "error",
            &unknown,
            Some("Cursor SDK catalog request failed. Check server logs for details."),
        ),
        (
            401,
            Some("feature_unavailable"),
            "error",
            &signed_out,
            Some(rejected),
        ),
        (401, None, "error", &signed_out, Some(rejected)),
    ];
    for (status, code, expected, auth, message) in cases {
        let error = CursorSdkCatalogError {
            status: Some(status),
            ..failure(status == 401, code)
        };
        let catalog = make_cursor_sdk_catalog(CursorSdkCatalogProbes {
            read_user: Arc::new(move |_| std::future::ready(Err(error.clone())).boxed()),
            read_models: Arc::new(|_| {
                std::future::ready(Ok(vec![sdk_parameterized_model()])).boxed()
            }),
        });
        let services = CursorStatusServices {
            read_catalog: catalog.read,
            ..services(|_| found())
        };
        let provider = check(&services, &key("enterprise-key")).await;
        assert_eq!(provider["status"], expected, "{status} {code:?}");
        assert_eq!(provider["auth"], *auth, "{status} {code:?}");
        match message {
            Some(message) => assert_eq!(provider["message"], message),
            None => assert_eq!(provider["models"][0]["slug"], "claude-opus-4-8"),
        }
    }
}

fn services_answering_after(slow_reads: usize) -> (CursorStatusServices, Arc<AtomicUsize>) {
    let reads: Arc<AtomicUsize> = Arc::default();
    let counted = Arc::clone(&reads);
    let services = CursorStatusServices {
        read_catalog: Arc::new(move |_| {
            if counted.fetch_add(1, Ordering::SeqCst) < slow_reads {
                std::future::pending().boxed()
            } else {
                std::future::ready(found()).boxed()
            }
        }),
        sleep: Arc::new(|_| std::future::ready(()).boxed()),
        ..services(|_| found())
    };
    (services, reads)
}

// status.test.ts:417 "does not report a single slow catalog read as a provider error"
#[tokio::test]
async fn does_not_report_a_single_slow_read_as_an_error() {
    let (services, reads) = services_answering_after(1);
    let provider = check(&services, &key("test-cursor-key")).await;
    assert_eq!(provider["status"], "ready");
    assert_eq!(reads.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn reports_two_slow_reads_with_the_limit() {
    let (services, _) = services_answering_after(2);
    let provider = check(&services, &key("test-cursor-key")).await;
    assert_eq!(provider["status"], "error");
    assert_eq!(
        provider["message"],
        "Cursor SDK catalog request timed out after 15000ms."
    );
}

// status.test.ts:449 "requires a Cursor API key without probing any external Cursor binary"
#[tokio::test]
async fn requires_an_api_key_without_probing() {
    let services = services(|_| panic!("SDK catalog must not be used without CURSOR_API_KEY"));
    let provider = check(&services, &HashMap::new()).await;
    assert_eq!(provider["installed"], true);
    assert_eq!(provider["status"], "error");
    assert_eq!(provider["auth"], json!({ "status": "unauthenticated" }));
    assert_eq!(
        provider["message"],
        "Sign in with Cursor or add CURSOR_API_KEY in provider settings."
    );
}
