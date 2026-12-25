//! `apps/server/src/inference/InferenceServerRegistry.test.ts`: the cases of the functions in
//! lines 1–315, and the bodies its probe cases serve, read by those functions directly. The probe
//! cases themselves need `make`, which is in the rest of the file.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use pretty_assertions::assert_eq;

use super::*;

const BUDGET: &str = "prompt_cache_budget_bytes";
const BYTES: &str = "prompt_cache_bytes";

fn totals(values: &[(&str, f64)]) -> HashMap<String, f64> {
    let named = values
        .iter()
        .map(|(name, value)| (format!("tensorfold:{name}"), *value));
    named.collect()
}

fn counters(hits: f64, queries: f64, last: Option<(f64, bool)>) -> PromptCacheCounters {
    PromptCacheCounters {
        hits,
        queries,
        share: last.map(|(share, _)| share),
        falling: last.map(|(_, falling)| falling),
    }
}

// InferenceServerRegistry.test.ts:675
#[test]
fn reads_the_prompt_cache_between_probes() {
    let before = counters(140.0, 200.0, Some((0.9, false)));
    for (name, retained, hits, queries, previous, share, status, next) in [
        (
            "first sight has no share",
            990.0,
            50.0,
            100.0,
            None,
            None,
            "ok",
            counters(50.0, 100.0, None),
        ),
        (
            "an interval's share",
            990.0,
            140.0,
            200.0,
            Some(counters(50.0, 100.0, None)),
            Some(0.9),
            "ok",
            before,
        ),
        (
            "an idle interval keeps the last share",
            990.0,
            140.0,
            200.0,
            Some(before),
            Some(0.9),
            "ok",
            before,
        ),
        (
            "a restart counts from zero",
            990.0,
            30.0,
            100.0,
            Some(counters(900.0, 1_000.0, Some((0.9, false)))),
            Some(0.3),
            "saturated-falling",
            counters(30.0, 100.0, Some((0.3, true))),
        ),
        (
            "a falling share in a full cache",
            990.0,
            160.0,
            300.0,
            Some(before),
            Some(0.2),
            "saturated-falling",
            counters(160.0, 300.0, Some((0.2, true))),
        ),
        (
            "a falling share with room to spare",
            500.0,
            160.0,
            300.0,
            Some(before),
            Some(0.2),
            "ok",
            counters(160.0, 300.0, Some((0.2, true))),
        ),
    ] {
        let totals = totals(&[
            (BUDGET, 1_000.0),
            (BYTES, retained),
            ("prefix_cache_hits_total", hits),
            ("prefix_cache_queries_total", queries),
        ]);
        let read = read_prompt_cache(&totals, previous);
        let cache = read.cache.unwrap();
        assert_eq!(cache["status"], status, "{name}");
        let read_share = cache.get("recentCachedShare").and_then(Value::as_f64);
        assert_eq!(read_share, share, "{name}");
        assert_eq!(read.counters, Some(next), "{name}");
    }
}

// InferenceServerRegistry.test.ts:734
#[test]
fn knows_nothing_without_a_budget() {
    let counted = totals(&[
        ("prefix_cache_hits_total", 1.0),
        ("prefix_cache_queries_total", 2.0),
    ]);
    assert_eq!(
        read_prompt_cache(&counted, None),
        PromptCacheReading::default()
    );
}

// InferenceServerRegistry.test.ts:742
#[test]
fn adds_the_configured_levels_only_when_the_server_reports_none() {
    let levels = |levels: &[&str]| -> Vec<String> {
        levels.iter().map(|level| (*level).to_owned()).collect()
    };
    let with = with_configured_thinking_levels;
    assert_eq!(
        with(json!({ "id": "m" }), Some(&levels(&["low", "high"]))),
        json!({ "id": "m", "reasoningEfforts": ["low", "high"] })
    );
    let reported = json!({ "id": "m", "reasoningEfforts": ["max"] });
    assert_eq!(with(reported.clone(), Some(&levels(&["low"]))), reported);
    assert_eq!(with(json!({ "id": "m" }), Some(&[])), json!({ "id": "m" }));
    assert_eq!(with(json!({ "id": "m" }), None), json!({ "id": "m" }));
}

// The metrics of InferenceServerRegistry.test.ts:146, 192, 213, 228 and 263.
#[test]
fn reads_load_and_prompt_cache_from_metrics() {
    let rtx = |hits: u64, queries: u64| {
        sum_metrics(&format!(
            "tensorfold:requests_running 0\ntensorfold:requests_waiting 0\n\
             # TYPE tensorfold:prompt_cache_budget_bytes gauge\n\
             tensorfold:prompt_cache_budget_bytes 9122911181\n\
             tensorfold:prompt_cache_minimum_state_bytes 249561088\n\
             tensorfold:prompt_cache_states 18\ntensorfold:prompt_cache_bytes 9122611200\n\
             # TYPE tensorfold:prefix_cache_queries_total counter\n\
             tensorfold:prefix_cache_queries_total {queries}\n\
             tensorfold:prefix_cache_hits_total {hits}"
        ))
    };
    let first = read_prompt_cache(&rtx(35_252_224, 44_188_980), None);
    let second = rtx(35_252_224 + 850, 44_188_980 + 1_000);
    assert_eq!(
        read_prompt_cache(&second, first.counters).cache,
        Some(json!({
            "budgetBytes": 9_122_911_181_i64,
            "retainedBytes": 9_122_611_200_i64,
            "states": 18,
            "recentCachedShare": 0.85,
            "status": "ok",
        }))
    );
    let none = "tensorfold:requests_running 1\ntensorfold:requests_waiting 0\n\
                tensorfold:prompt_cache_budget_bytes 0\n\
                tensorfold:prompt_cache_minimum_state_bytes 272629760\n\
                tensorfold:prompt_cache_can_keep_state 0";
    assert_eq!(
        read_prompt_cache(&sum_metrics(none), None).cache,
        Some(json!({ "budgetBytes": 0, "status": "none" }))
    );

    for (metrics, expected) in [
        (
            "# HELP tensorfold:requests_running Running\ntensorfold:requests_running 1\n\
             tensorfold:requests_waiting 0\n",
            Some(("TensorFold", 1, 0)),
        ),
        (
            "vllm:num_requests_running{model_name=\"Qwen/Qwen3-32B\"} 2.0\n\
             vllm:num_requests_waiting{model_name=\"Qwen/Qwen3-32B\"} 3.0",
            Some(("vLLM", 2, 3)),
        ),
        (
            "llamacpp:requests_processing 1\r\nllamacpp:requests_deferred 2\r\n",
            Some(("llama.cpp", 1, 2)),
        ),
        ("vllm:num_requests_running 2", None),
    ] {
        let expected = expected.map(|(engine, running, waiting)| {
            (engine, json!({ "running": running, "waiting": waiting }))
        });
        assert_eq!(read_load(&sum_metrics(metrics)), expected);
    }
}

#[test]
fn sums_a_series_across_labels_and_skips_unusable_samples() {
    let totals =
        sum_metrics("a{x=\"1\"} 1.5\na{x=\"2\"} 2 1700\nb NaN\nb -1\nb +Inf\nc 0x10\nd 1e3");
    let expected = [("a", 3.5), ("c", 16.0), ("d", 1000.0)];
    assert_eq!(
        totals,
        expected
            .map(|(name, value)| (name.to_owned(), value))
            .into()
    );
}

// The model lists of InferenceServerRegistry.test.ts:146, 228, 263, 299, 330, 371 and 389.
#[test]
fn reads_model_lists_and_names_their_engine() {
    for (data, engine, models) in [
        (
            json!([{
                "id": "GLM-5.3-Flash", "object": "model", "owned_by": "tensorfold",
                "context_length": 813_056, "max_model_len": 813_056,
                "reasoning": { "supported_efforts": ["max", "high", "low"] },
            }]),
            Some("TensorFold"),
            json!([{
                "id": "GLM-5.3-Flash",
                "servedContextWindow": 813_056,
                "reasoningEfforts": ["max", "high", "low"],
            }]),
        ),
        (
            json!([{ "id": "Qwen/Qwen3-32B", "owned_by": "vllm", "max_model_len": 32_768 }]),
            Some("vLLM"),
            json!([{ "id": "Qwen/Qwen3-32B", "servedContextWindow": 32_768 }]),
        ),
        (
            json!([{
                "id": "gemma-3-27b.gguf", "owned_by": "llamacpp",
                "meta": { "n_vocab": 262_144, "n_ctx_train": 131_072 },
            }]),
            Some("llama.cpp"),
            json!([{ "id": "gemma-3-27b.gguf", "trainedContextWindow": 131_072 }]),
        ),
        (
            json!([{ "id": "qwen3:8b", "owned_by": "library" }]),
            Some("Ollama"),
            json!([{ "id": "qwen3:8b" }]),
        ),
        (
            json!([{ "id": "qwen/qwen3-8b", "owned_by": "organization_owner" }]),
            Some("LM Studio"),
            json!([{ "id": "qwen/qwen3-8b" }]),
        ),
        (
            json!([{ "id": "Qwen3.5-4B-MLX-4bit", "owned_by": "omlx" }]),
            Some("oMLX"),
            json!([{ "id": "Qwen3.5-4B-MLX-4bit" }]),
        ),
        (
            json!([{ "id": "gemma-4-e4b-it-mxfp4", "owned_by": "osaurus" }]),
            Some("Osaurus"),
            json!([{ "id": "gemma-4-e4b-it-mxfp4" }]),
        ),
        (
            json!([{ "id": "locals/qwen3.5-4b", "owned_by": "locals", "context_length": 217_088 }]),
            Some("Locals"),
            json!([{ "id": "locals/qwen3.5-4b", "servedContextWindow": 217_088 }]),
        ),
        (
            json!([
                { "object": "model" },
                "not a model",
                {
                    "id": "kept", "context_length": "huge",
                    "reasoning": { "supported_efforts": [1, "low"] },
                },
            ]),
            None,
            json!([{ "id": "kept", "reasoningEfforts": ["low"] }]),
        ),
    ] {
        let list = read_model_list(&json!({ "data": data }).to_string()).unwrap();
        assert_eq!(list.engine, engine);
        assert_eq!(Value::Array(list.models), models);
    }
    assert_eq!(read_model_list("<html>not json"), None);
    assert_eq!(read_model_list(r#"{"models":[]}"#), None);
}

// The native answers of InferenceServerRegistry.test.ts:263, 299, 330 and 357.
#[test]
fn reads_vision_and_omlx_load() {
    let props = json!({ "modalities": { "vision": true, "audio": false } });
    assert_eq!(read_llama_cpp_vision(&props), Some(true));
    assert_eq!(read_llama_cpp_vision(&json!({ "modalities": {} })), None);
    let show = |capabilities: Value| read_ollama_vision(&json!({ "capabilities": capabilities }));
    assert_eq!(show(json!(["completion", "tools"])), Some(false));
    assert_eq!(show(json!(["vision"])), Some(true));
    assert_eq!(show(json!("vision")), None);
    let list = json!({ "data": [
        { "id": "qwen/qwen3-8b", "type": "llm" },
        { "id": "eyes", "type": "vlm" },
        { "id": "vectors", "type": "embeddings" },
    ] });
    let expected = [("qwen/qwen3-8b", false), ("eyes", true)];
    assert_eq!(
        read_lm_studio_vision(&list),
        expected.map(|(id, vision)| (id.to_owned(), vision)).into()
    );
    let status = json!({ "status": "ok", "active_requests": 1, "waiting_requests": 2 });
    assert_eq!(
        read_omlx_load(&status),
        Some(json!({ "running": 1, "waiting": 2 }))
    );
    assert_eq!(
        read_omlx_load(&json!({ "status": "ok", "active_requests": 1 })),
        None
    );
}

// The base URLs of InferenceServerRegistry.test.ts:446 and 460.
#[test]
fn parses_a_base_url_without_showing_credentials() {
    assert_eq!(
        parse_base_url("http://rtx.test:8888/v1/"),
        Endpoint::Usable {
            base: "http://rtx.test:8888/v1".to_owned(),
            origin: "http://rtx.test:8888".to_owned(),
            display: "http://rtx.test:8888/v1".to_owned(),
        }
    );
    let query = "The base URL cannot carry a query string; put credentials in the API key.";
    for (raw, error, display) in [
        (
            "http://user:hunter2@rtx.test:8888/v1",
            "Put credentials in the API key, not the base URL.",
            "http://rtx.test:8888/v1",
        ),
        (
            "http://rtx.test:8888/v1?api_key=hunter2",
            query,
            "http://rtx.test:8888/v1",
        ),
        ("http://rtx.test/#hunter2", query, "http://rtx.test"),
        (
            "ftp://rtx.test/v1",
            "The base URL must start with http:// or https://.",
            "ftp://rtx.test/v1",
        ),
        (
            "HTTP://user:hunter2@rtx test/v1",
            "The base URL is not a valid URL.",
            "HTTP://rtx test/v1",
        ),
    ] {
        assert_eq!(
            parse_base_url(raw),
            Endpoint::Refused {
                error,
                display: display.to_owned()
            }
        );
    }
}

#[test]
fn names_a_server_by_its_name_its_host_then_its_id() {
    let name = |config: Value| display_name_of("rtx", &config);
    let url = "http://rtx.test:8888/v1";
    assert_eq!(name(json!({ "displayName": "Lab", "baseUrl": url })), "Lab");
    assert_eq!(name(json!({ "baseUrl": url })), "rtx.test");
    assert_eq!(name(json!({ "baseUrl": "nonsense" })), "rtx");
}

#[test]
fn a_changed_url_key_or_fallback_routes_elsewhere() {
    let pinned = json!({ "baseUrl": "a", "apiKey": "k", "enabled": true });
    let changed = |key: &str, value: Value| {
        let mut current = pinned.clone();
        current[key] = value;
        routes_alike(&pinned, &current)
    };
    assert!(changed("enabled", json!(false)));
    assert!(!changed("baseUrl", json!("b")));
    assert!(!changed(
        "apiKey",
        json!({ "provider": "vault", "reference": "k" })
    ));
    assert!(!changed("fallbackServerId", json!("other")));
}
