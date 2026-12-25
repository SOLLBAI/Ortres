//! `apps/server/src/inference/InferenceServerRegistry.test.ts`: the probe, lifecycle and
//! `servedContextWindowForModel` cases.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::atomic::{AtomicBool, Ordering};

use futures::future::ready;
use pretty_assertions::assert_eq;

use super::super::test_support::{Requests, Routes, Seen, TestClock, fake_http, secrets, settle};
use super::*;
use crate::inference_image_verdicts::layer_memory;

const HOST: &str = "http://rtx.test:8888";

fn at(path: &str) -> String {
    format!("{HOST}{path}")
}

fn routes<const N: usize>(entries: [(&str, Value); N]) -> Routes {
    let entries = entries.map(|(path, route)| (at(path), route));
    Arc::new(Mutex::new(entries.into_iter().collect()))
}

struct Built {
    registry: Arc<dyn InferenceServerRegistry>,
    settings: Arc<Mutex<Value>>,
    changes: mpsc::UnboundedSender<Value>,
    clock: TestClock,
    seen: Requests,
    verdicts: InferenceImageVerdicts,
    may_run: Arc<AtomicBool>,
}

impl Built {
    fn update_settings(&self, inference_servers: Value) {
        let settings = json!({ "inferenceServers": inference_servers });
        *lock(&self.settings) = settings.clone();
        self.changes.send(settings).unwrap();
    }

    async fn rtx(&self) -> Value {
        let snapshots = self.registry.refresh(None).await;
        find_snapshot(&snapshots, "rtx").cloned().unwrap()
    }
}

fn build(routes: Routes, inference_servers: Value) -> Built {
    let settings = json!({ "inferenceServers": inference_servers });
    let settings = Arc::new(Mutex::new(settings));
    let current = settings.clone();
    let (changes, received) = mpsc::unbounded_channel();
    let settings_changes = stream::unfold(received, |mut received| async move {
        Some((received.recv().await?, received))
    });
    let clock = TestClock::new();
    let seen = Requests::default();
    let verdicts = layer_memory();
    let may_run = Arc::new(AtomicBool::new(false));
    let may_run_now = may_run.clone();
    let registry = make(InferenceServerRegistryServices {
        client: fake_http(routes, seen.clone(), json!({ "statusCode": 404 })),
        get_settings: Arc::new(move || ready(Some(lock(&current).clone())).boxed()),
        settings_changes: settings_changes.boxed(),
        get_background_activity_settings: Arc::new(|| ready(None).boxed()),
        should_run_scope_work: Arc::new(move |_| ready(may_run_now.load(Ordering::SeqCst)).boxed()),
        secrets: secrets(),
        image_verdicts: verdicts.clone(),
        now_millis: clock.now_millis(),
        sleep: clock.sleep(),
    });
    Built {
        registry,
        settings,
        changes,
        clock,
        seen,
        verdicts,
        may_run,
    }
}

fn server(config: Value) -> Value {
    let mut server = json!({ "baseUrl": at("/v1"), "apiKey": "", "enabled": true });
    for (field, value) in config.as_object().unwrap() {
        server[field] = value.clone();
    }
    json!({ "rtx": server })
}

async fn probe(routes: Routes, config: Value) -> (Value, Vec<Seen>) {
    let built = build(routes, server(config));
    let snapshot = built.rtx().await;
    let seen = lock(&built.seen).clone();
    (snapshot, seen)
}

/// `toMatchObject`, over the top-level fields.
fn assert_matches(snapshot: &Value, expected: Value) {
    for (field, value) in expected.as_object().unwrap() {
        assert_eq!(&snapshot[field], value, "{field} of {snapshot}");
    }
}

fn assert_absent(snapshot: &Value, fields: &[&str]) {
    for field in fields {
        assert_eq!(snapshot.get(field), None, "{field}");
    }
}

fn list(model: Value) -> Value {
    json!({ "object": "list", "data": [model] })
}

fn tensor_fold_models() -> Value {
    list(json!({
        "id": "GLM-5.3-Flash",
        "object": "model",
        "owned_by": "tensorfold",
        "context_length": 813056,
        "max_model_len": 813056,
        "reasoning": {
            "default_enabled": false,
            "default_effort": "xhigh",
            "supported_efforts": ["max", "high", "low"],
        },
    }))
}

fn rtx_metrics(hits: u64, queries: u64) -> Value {
    let lines = [
        "tensorfold:requests_running 0".to_owned(),
        "tensorfold:requests_waiting 0".to_owned(),
        "# TYPE tensorfold:prompt_cache_budget_bytes gauge".to_owned(),
        "tensorfold:prompt_cache_budget_bytes 9122911181".to_owned(),
        "tensorfold:prompt_cache_minimum_state_bytes 249561088".to_owned(),
        "tensorfold:prompt_cache_states 18".to_owned(),
        "tensorfold:prompt_cache_bytes 9122611200".to_owned(),
        "# TYPE tensorfold:prefix_cache_queries_total counter".to_owned(),
        format!("tensorfold:prefix_cache_queries_total {queries}"),
        format!("tensorfold:prefix_cache_hits_total {hits}"),
    ];
    json!(lines.join("\n"))
}

// InferenceServerRegistry.test.ts:146
#[tokio::test]
async fn reads_tensorfold_models_batch_size_and_load() {
    let (snapshot, seen) = probe(
        routes([
            ("/v1/models", tensor_fold_models()),
            (
                "/health",
                json!({
                    "status": "ok",
                    "model": "GLM-5.3-Flash",
                    "max_batch_size": 4,
                    "warming": false,
                }),
            ),
            (
                "/metrics",
                json!(
                    "# HELP tensorfold:requests_running Running\ntensorfold:requests_running 1\ntensorfold:requests_waiting 0\n"
                ),
            ),
            // Routes that exist reject an empty body; missing ones answer 404.
            ("/v1/chat/completions", json!({ "statusCode": 400 })),
            ("/v1/responses", json!({ "statusCode": 422 })),
            ("/v1/messages", json!({ "statusCode": 400 })),
            ("/v1/completions", json!({ "statusCode": 500 })),
        ]),
        json!({ "apiKey": "secret-key", "displayName": "rtx" }),
    )
    .await;
    assert_eq!(
        snapshot,
        json!({
            "id": "rtx",
            "displayName": "rtx",
            "baseUrl": at("/v1"),
            "enabled": true,
            "status": "ready",
            "checkedAt": "2026-11-13T12:00:00.000Z",
            "engine": "TensorFold",
            "models": [{
                "id": "GLM-5.3-Flash",
                "servedContextWindow": 813056,
                "reasoningEfforts": ["max", "high", "low"],
            }],
            "load": { "running": 1, "waiting": 0 },
            "maxConcurrentRequests": 4,
            "apiProtocols": ["chat-completions", "responses", "messages"],
        })
    );
    assert!(!seen.is_empty());
    let expected = Some("Bearer secret-key");
    assert!(seen.iter().all(|seen| seen.auth.as_deref() == expected));
}

// InferenceServerRegistry.test.ts:192
#[tokio::test]
async fn reads_the_prompt_cache_and_its_cached_share_between_probes() {
    let live = routes([
        ("/v1/models", tensor_fold_models()),
        ("/metrics", rtx_metrics(35_252_224, 44_188_980)),
    ]);
    let built = build(live.clone(), server(json!({})));
    built.rtx().await;
    let later = rtx_metrics(35_252_224 + 850, 44_188_980 + 1_000);
    lock(&live).insert(at("/metrics"), later);
    assert_eq!(
        built.rtx().await["promptCache"],
        json!({
            "budgetBytes": 9_122_911_181_u64,
            "retainedBytes": 9_122_611_200_u64,
            "states": 18,
            "recentCachedShare": 0.85,
            "status": "ok",
        })
    );
}

// InferenceServerRegistry.test.ts:213
#[tokio::test]
async fn reports_a_zero_budget_as_no_prompt_cache_and_no_metrics_as_unknown() {
    let spark1 = "tensorfold:requests_running 1\ntensorfold:requests_waiting 0\ntensorfold:prompt_cache_budget_bytes 0\ntensorfold:prompt_cache_minimum_state_bytes 272629760\ntensorfold:prompt_cache_can_keep_state 0";
    let (none, _) = probe(
        routes([
            ("/v1/models", tensor_fold_models()),
            ("/metrics", json!(spark1)),
        ]),
        json!({}),
    )
    .await;
    assert_eq!(
        none["promptCache"],
        json!({ "budgetBytes": 0, "status": "none" })
    );
    let idle = "tensorfold:requests_running 0\ntensorfold:requests_waiting 0\n";
    let (unknown, _) = probe(
        routes([
            ("/v1/models", tensor_fold_models()),
            ("/metrics", json!(idle)),
        ]),
        json!({}),
    )
    .await;
    assert_absent(&unknown, &["promptCache"]);
}

// InferenceServerRegistry.test.ts:228
#[tokio::test]
async fn reads_vllm_served_window_and_labeled_load_without_trusting_its_batch_size() {
    let metrics = [
        r#"vllm:num_requests_running{model_name="Qwen/Qwen3-32B"} 2.0"#,
        r#"vllm:num_requests_waiting{model_name="Qwen/Qwen3-32B"} 3.0"#,
    ];
    let (snapshot, _) = probe(
        routes([
            (
                "/v1/models",
                list(json!({
                    "id": "Qwen/Qwen3-32B",
                    "object": "model",
                    "owned_by": "vllm",
                    "root": "Qwen/Qwen3-32B",
                    "max_model_len": 32768,
                })),
            ),
            ("/health", json!({ "max_batch_size": 256 })),
            ("/metrics", json!(metrics.join("\n"))),
        ]),
        json!({}),
    )
    .await;
    assert_matches(
        &snapshot,
        json!({
            "status": "ready",
            "engine": "vLLM",
            "models": [{ "id": "Qwen/Qwen3-32B", "servedContextWindow": 32768 }],
            "load": { "running": 2, "waiting": 3 },
        }),
    );
    assert_absent(&snapshot, &["maxConcurrentRequests", "apiProtocols"]);
}

// InferenceServerRegistry.test.ts:263
#[tokio::test]
async fn keeps_llama_cpp_trained_window_apart_from_the_served_one_and_counts_its_slots() {
    let (snapshot, _) = probe(
        routes([
            (
                "/v1/models",
                list(json!({
                    "id": "gemma-3-27b.gguf",
                    "object": "model",
                    "created": 1,
                    "owned_by": "llamacpp",
                    "meta": {
                        "n_vocab": 262144,
                        "n_ctx_train": 131072,
                        "n_params": 27_000_000_000_u64,
                    },
                })),
            ),
            (
                "/slots",
                json!([{ "id": 0 }, { "id": 1 }, { "id": 2 }, { "id": 3 }]),
            ),
            (
                "/metrics",
                json!("llamacpp:requests_processing 1\nllamacpp:requests_deferred 2\n"),
            ),
            (
                "/props",
                json!({ "modalities": { "vision": true, "audio": false } }),
            ),
        ]),
        json!({}),
    )
    .await;
    assert_matches(
        &snapshot,
        json!({
            "status": "ready",
            "engine": "llama.cpp",
            // No servedContextWindow.
            "models": [{
                "id": "gemma-3-27b.gguf",
                "trainedContextWindow": 131072,
                "capabilities": { "image": { "supported": true, "source": "reported" } },
            }],
            "load": { "running": 1, "waiting": 2 },
            "maxConcurrentRequests": 4,
        }),
    );
}

// InferenceServerRegistry.test.ts:299
#[tokio::test]
async fn lists_ollama_and_lm_studio_models_and_whether_they_read_images_without_load() {
    let cases = [
        (
            "Ollama",
            "qwen3:8b",
            "library",
            "/api/show",
            json!({ "capabilities": ["completion", "tools"] }),
        ),
        (
            "LM Studio",
            "qwen/qwen3-8b",
            "organization_owner",
            "/api/v0/models",
            json!({ "data": [{ "id": "qwen/qwen3-8b", "type": "llm" }] }),
        ),
    ];
    for (engine, model, owner, path, native) in cases {
        let models = list(json!({ "id": model, "object": "model", "owned_by": owner }));
        let (snapshot, _) =
            probe(routes([("/v1/models", models), (path, native)]), json!({})).await;
        assert_matches(
            &snapshot,
            json!({
                "status": "ready",
                "engine": engine,
                "models": [{
                    "id": model,
                    "capabilities": { "image": { "supported": false, "source": "reported" } },
                }],
            }),
        );
        assert_absent(&snapshot, &["load", "maxConcurrentRequests"]);
    }
}

fn omlx_models() -> Value {
    list(json!({ "id": "Qwen3.5-4B-MLX-4bit", "object": "model", "owned_by": "omlx" }))
}

// InferenceServerRegistry.test.ts:330
#[tokio::test]
async fn names_omlx_and_reads_its_load_from_its_status() {
    let (snapshot, _) = probe(
        routes([
            ("/v1/models", omlx_models()),
            (
                "/api/status",
                json!({
                    "status": "ok",
                    "active_requests": 1,
                    "waiting_requests": 2,
                    "total_prompt_tokens": 225,
                    "total_cached_tokens": 0,
                }),
            ),
        ]),
        json!({}),
    )
    .await;
    assert_matches(
        &snapshot,
        json!({
            "status": "ready",
            "engine": "oMLX",
            "models": [{ "id": "Qwen3.5-4B-MLX-4bit" }],
            "load": { "running": 1, "waiting": 2 },
        }),
    );
    assert_absent(&snapshot, &["maxConcurrentRequests"]);
}

// InferenceServerRegistry.test.ts:357
#[tokio::test]
async fn leaves_omlx_load_out_when_its_status_does_not_carry_both_counts() {
    let status = json!({ "status": "ok", "active_requests": 1 });
    let (snapshot, _) = probe(
        routes([("/v1/models", omlx_models()), ("/api/status", status)]),
        json!({}),
    )
    .await;
    assert_matches(&snapshot, json!({ "status": "ready", "engine": "oMLX" }));
    assert_absent(&snapshot, &["load"]);
}

// InferenceServerRegistry.test.ts:371
#[tokio::test]
async fn names_osaurus_and_locals_models_without_load() {
    for (engine, id, owner) in [
        ("Osaurus", "gemma-4-e4b-it-mxfp4", "osaurus"),
        ("Locals", "locals/qwen3.5-4b", "locals"),
    ] {
        let models = list(json!({ "id": id, "object": "model", "owned_by": owner }));
        // Only oMLX's status is read; another engine's is never asked for.
        let status = json!({ "active_requests": 9, "waiting_requests": 9 });
        let (snapshot, seen) = probe(
            routes([("/v1/models", models), ("/api/status", status)]),
            json!({}),
        )
        .await;
        assert_matches(
            &snapshot,
            json!({ "status": "ready", "engine": engine, "models": [{ "id": id }] }),
        );
        assert_absent(&snapshot, &["load"]);
        assert!(seen.iter().all(|seen| seen.url != at("/api/status")));
    }
}

// InferenceServerRegistry.test.ts:389
#[tokio::test]
async fn skips_entries_without_an_id_and_ignores_metadata_of_the_wrong_type() {
    let models = json!({
        "data": [
            { "object": "model" },
            "not a model",
            {
                "id": "kept",
                "context_length": "huge",
                "reasoning": { "supported_efforts": [1, "low"] },
            },
        ],
    });
    let (snapshot, _) = probe(routes([("/v1/models", models)]), json!({})).await;
    assert_matches(
        &snapshot,
        json!({
            "status": "ready",
            "models": [{ "id": "kept", "reasoningEfforts": ["low"] }],
        }),
    );
}

// InferenceServerRegistry.test.ts:405
#[tokio::test]
async fn keeps_a_successful_model_list_when_every_enrichment_fails() {
    let (snapshot, _) = probe(
        routes([
            ("/v1/models", tensor_fold_models()),
            ("/health", json!({ "statusCode": 500 })),
            ("/metrics", json!("unreachable")),
        ]),
        json!({}),
    )
    .await;
    assert_matches(
        &snapshot,
        json!({ "status": "ready", "engine": "TensorFold" }),
    );
    assert_eq!(snapshot["models"][0]["id"], "GLM-5.3-Flash");
    assert_absent(&snapshot, &["load", "maxConcurrentRequests"]);
}

// InferenceServerRegistry.test.ts:422
#[tokio::test]
async fn reports_a_model_list_it_cannot_read_with_a_message() {
    let format = "The server's model list is not in the OpenAI format.";
    let cases = [
        (json!("<html>not json"), "error", format),
        (json!({ "models": [] }), "error", format),
        (
            json!({ "statusCode": 401 }),
            "error",
            "The server rejected the API key.",
        ),
        (
            json!({ "statusCode": 503 }),
            "error",
            "The server answered 503 when listing models.",
        ),
        (
            json!("unreachable"),
            "unreachable",
            "Could not connect to the server.",
        ),
    ];
    for (route, status, message) in cases {
        let (snapshot, _) = probe(routes([("/v1/models", route)]), json!({})).await;
        assert_matches(
            &snapshot,
            json!({ "status": status, "message": message, "models": [] }),
        );
    }
}

// InferenceServerRegistry.test.ts:437
#[tokio::test]
async fn gives_up_on_a_server_that_never_answers() {
    let built = build(routes([("/v1/models", json!("hang"))]), server(json!({})));
    let (snapshot, ()) = futures::join!(built.rtx(), built.clock.adjust(Duration::from_secs(60)),);
    assert_matches(
        &snapshot,
        json!({ "status": "unreachable", "message": "The server did not answer in time." }),
    );
}

// InferenceServerRegistry.test.ts:446
#[tokio::test]
async fn refuses_a_base_url_carrying_credentials_or_a_query_without_calling_it() {
    for base_url in [
        "http://user:hunter2@rtx.test:8888/v1",
        "http://rtx.test:8888/v1?api_key=hunter2",
    ] {
        let (snapshot, seen) = probe(routes([]), json!({ "baseUrl": base_url })).await;
        assert_eq!(snapshot["status"], "error");
        assert!(snapshot["message"].is_string());
        assert!(!snapshot["baseUrl"].as_str().unwrap().contains("hunter2"));
        assert_eq!(seen, []);
    }
}

// InferenceServerRegistry.test.ts:460
#[tokio::test]
async fn normalizes_a_trailing_slash_and_reads_a_referenced_api_key() {
    let (snapshot, seen) = probe(
        routes([("/v1/models", tensor_fold_models())]),
        json!({
            "baseUrl": at("/v1/"),
            "apiKey": { "provider": "vault", "reference": "rtx#key" },
        }),
    )
    .await;
    assert_matches(
        &snapshot,
        json!({ "status": "ready", "baseUrl": at("/v1") }),
    );
    let first = Seen {
        url: at("/v1/models"),
        auth: Some("Bearer resolved-key".to_owned()),
    };
    assert_eq!(seen[0], first);
}

// InferenceServerRegistry.test.ts:477
#[tokio::test]
async fn does_not_call_a_server_whose_key_cannot_be_read() {
    let (snapshot, seen) = probe(
        routes([("/v1/models", tensor_fold_models())]),
        json!({ "apiKey": { "provider": "vault", "reference": "missing#key" } }),
    )
    .await;
    assert_eq!(snapshot["status"], "error");
    assert_eq!(seen, []);
}

// InferenceServerRegistry.test.ts:490
#[tokio::test]
async fn lists_a_turned_off_server_without_probing_it() {
    let (snapshot, seen) = probe(
        routes([("/v1/models", tensor_fold_models())]),
        json!({ "enabled": false }),
    )
    .await;
    assert_matches(
        &snapshot,
        json!({
            "enabled": false,
            "models": [],
            "status": "unreachable",
            "checkedAt": null,
            "message": "Turned off.",
        }),
    );
    assert_eq!(seen, []);
}

// Not in the TypeScript tests: T3's own check outranks what the engine says, and a declared
// thinking level shows where the server reports none.
#[tokio::test]
async fn prefers_the_checked_verdict_and_adds_the_configured_thinking_levels() {
    let models = list(json!({ "id": "qwen3:8b", "owned_by": "library" }));
    let show = json!({ "capabilities": ["completion", "tools"] });
    let built = build(
        routes([("/v1/models", models), ("/api/show", show)]),
        server(json!({ "thinkingLevels": ["low", "high"] })),
    );
    built.verdicts.record(&at("/v1"), "qwen3:8b", true);
    let model = built.rtx().await["models"][0].clone();
    assert_eq!(model["capabilities"]["image"]["supported"], true);
    assert_eq!(model["capabilities"]["image"]["source"], "checked");
    assert_eq!(model["reasoningEfforts"], json!(["low", "high"]));
}

// Not in the TypeScript tests: an Ollama answer is reused for ten minutes.
#[tokio::test]
async fn asks_ollama_about_a_model_again_only_after_ten_minutes() {
    let models = list(json!({ "id": "qwen3:8b", "owned_by": "library" }));
    let show = json!({ "capabilities": ["vision"] });
    let built = build(
        routes([("/v1/models", models), ("/api/show", show)]),
        server(json!({})),
    );
    let asked = || {
        let seen = lock(&built.seen);
        seen.iter()
            .filter(|seen| seen.url == at("/api/show"))
            .count()
    };
    settle().await;
    built.rtx().await;
    assert_eq!(asked(), 1);
    built.clock.adjust(Duration::from_secs(10 * 60)).await;
    built.rtx().await;
    assert_eq!(asked(), 2);
}

// InferenceServerRegistry.test.ts:523
#[tokio::test]
async fn carries_the_gateway_queue_on_the_snapshot_until_it_drains_across_probes() {
    let built = build(routes([("/v1/models", tensor_fold_models())]), json!({}));
    built.update_settings(server(json!({})));
    built.registry.refresh(None).await;
    let queue = json!({
        "capacity": 1,
        "active": [{ "purpose": "background" }],
        "waiting": [{ "purpose": "interactive", "position": 1 }],
    });
    let carried = || built.registry.current()[0].get("gatewayQueue").cloned();
    built
        .registry
        .publish_gateway_queue("rtx", queue.clone())
        .await;
    assert_eq!(carried(), Some(queue.clone()));
    built.registry.refresh(Some("rtx")).await;
    assert_eq!(carried(), Some(queue));
    let drained = json!({ "capacity": 1, "active": [], "waiting": [] });
    built.registry.publish_gateway_queue("rtx", drained).await;
    assert_eq!(carried(), None);
}

// InferenceServerRegistry.test.ts:556
#[tokio::test]
async fn probes_a_server_added_in_settings_and_drops_a_removed_one() {
    let built = build(routes([("/v1/models", tensor_fold_models())]), json!({}));
    let mut updates = built.registry.stream_changes();
    built.update_settings(server(json!({})));
    let ready = loop {
        let snapshots = updates.next().await.unwrap();
        if snapshots
            .iter()
            .any(|snapshot| snapshot["status"] == "ready")
        {
            break snapshots;
        }
    };
    let ids: Vec<&Value> = ready.iter().map(|snapshot| &snapshot["id"]).collect();
    assert_eq!(ids, ["rtx"]);

    built.update_settings(json!({}));
    while !updates.next().await.unwrap().is_empty() {}
    assert!(built.registry.current().is_empty());
}

// InferenceServerRegistry.test.ts:592
#[tokio::test]
async fn probes_on_the_interval_only_while_background_work_may_run() {
    let built = build(
        routes([("/v1/models", tensor_fold_models())]),
        server(json!({})),
    );
    let ten_minutes = Duration::from_secs(10 * 60);
    built.registry.refresh(None).await;
    built.clock.adjust(ten_minutes).await;
    let after_startup = lock(&built.seen).len();
    built.clock.adjust(ten_minutes).await;
    assert_eq!(lock(&built.seen).len(), after_startup);
    built.may_run.store(true, Ordering::SeqCst);
    built.clock.adjust(ten_minutes).await;
    assert!(lock(&built.seen).len() > after_startup);
}

// Not in the TypeScript tests: a refresh of one server leaves the others as they were.
#[tokio::test]
async fn refreshes_only_the_named_server() {
    let built = build(
        routes([("/v1/models", tensor_fold_models())]),
        json!({
            "rtx": { "baseUrl": at("/v1"), "apiKey": "", "enabled": true },
            "spark1": { "baseUrl": "http://spark1.test/v1", "apiKey": "", "enabled": true },
        }),
    );
    settle().await;
    let before = lock(&built.seen).len();
    let snapshots = built.registry.refresh(Some("rtx")).await;
    assert_eq!(snapshots.len(), 2);
    let seen = lock(&built.seen)[before..].to_vec();
    assert!(!seen.is_empty());
    assert!(seen.iter().all(|seen| seen.url.starts_with(HOST)));
}

fn lookup(model: &str, enabled: bool, linked: bool) -> ServedContextWindow {
    let snapshots = [json!({
        "id": "rtx",
        "displayName": "rtx",
        "baseUrl": at("/v1"),
        "enabled": true,
        "status": "ready",
        "checkedAt": "2026-11-07T00:00:00.000Z",
        "models": [
            { "id": "GLM-5.3-Flash", "servedContextWindow": 813056 },
            { "id": "gemma.gguf", "trainedContextWindow": 131072 },
        ],
    })];
    let instance = if linked {
        json!({ "inferenceServerId": "rtx" })
    } else {
        json!({})
    };
    served_context_window_for_model(&ServedContextWindowInput {
        instance: Some(&instance),
        inference_servers: &server(json!({ "enabled": enabled })),
        snapshots: &snapshots,
        model,
    })
}

// InferenceServerRegistry.test.ts:648
#[test]
fn matches_a_model_to_the_window_its_server_gives_it() {
    let window = ServedContextWindow {
        window: Some(json!(813056)),
        unmatched: None,
    };
    let unmatched = ServedContextWindow {
        window: None,
        unmatched: Some("rtx".to_owned()),
    };
    for (model, expected) in [
        ("GLM-5.3-Flash", window.clone()),
        ("t3-rtx/GLM-5.3-Flash", window),
        ("gemma.gguf", ServedContextWindow::default()),
        ("GLM-4", unmatched.clone()),
        ("notGLM-5.3-Flash", unmatched),
    ] {
        assert_eq!(lookup(model, true, true), expected, "{model}");
    }
}

// InferenceServerRegistry.test.ts:658
#[test]
fn knows_nothing_for_an_unlinked_instance_or_a_turned_off_server() {
    let nothing = ServedContextWindow::default();
    assert_eq!(lookup("GLM-5.3-Flash", true, false), nothing);
    assert_eq!(lookup("GLM-5.3-Flash", false, true), nothing);
}
