#![allow(dead_code)]
//! Local inference engine adapters, ported from
//! `apps/server/src/inference/LocalEngineAdapters.ts`.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use serde_json::{Map, Value, json};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalEngineLaunchSpec {
    pub command: String,
    pub args: Vec<String>,
    pub env: Option<BTreeMap<String, String>>,
}

type InstallHint = fn(&str) -> String;
type BuildStart = fn(&str, &Value) -> LocalEngineLaunchSpec;
type BuildUpdate = fn(&str, &str) -> Option<LocalEngineLaunchSpec>;

#[derive(Debug, Clone)]
pub struct LocalEngineAdapter {
    pub kind: &'static str,
    pub display_name: String,
    pub description: String,
    pub default_port: u32,
    pub binaries: Vec<String>,
    pub version_args: Vec<String>,
    pub capabilities: Value,
    pub install_hint: InstallHint,
    pub build_start: BuildStart,
    pub build_update: Option<BuildUpdate>,
}

fn is_js_space(ch: char) -> bool {
    matches!(
        ch,
        '\u{0009}'..='\u{000D}'
            | '\u{0020}'
            | '\u{00A0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200A}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202F}'
            | '\u{205F}'
            | '\u{3000}'
            | '\u{FEFF}'
    )
}

fn js_trim(value: &str) -> &str {
    value.trim_matches(is_js_space)
}

fn config_str<'a>(config: &'a Value, key: &str) -> Option<&'a str> {
    config.get(key).and_then(Value::as_str)
}

fn config_positive_u64(config: &Value, key: &str) -> Option<u64> {
    config
        .get(key)
        .and_then(Value::as_u64)
        .filter(|value| *value > 0)
}

fn config_u64(config: &Value, key: &str) -> Option<u64> {
    config.get(key).and_then(Value::as_u64)
}

fn config_bool(config: &Value, key: &str) -> Option<bool> {
    config.get(key).and_then(Value::as_bool)
}

fn config_f64(config: &Value, key: &str) -> Option<f64> {
    config.get(key).and_then(Value::as_f64)
}

fn config_extra_args(config: &Value) -> Vec<String> {
    parse_extra_args(config_str(config, "extraArgs"))
}

fn config_trimmed_model(config: &Value) -> Option<&str> {
    config_str(config, "model")
        .map(js_trim)
        .filter(|model| !model.is_empty())
}

/// Quote-aware CLI argument splitter so user `extraArgs` never pass through a shell.
/// Supports single quotes, double quotes, and backslash escapes.
pub fn parse_extra_args(raw: Option<&str>) -> Vec<String> {
    let Some(raw) = raw else {
        return Vec::new();
    };
    if js_trim(raw).is_empty() {
        return Vec::new();
    }
    let mut args: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut escaping = false;

    for ch in raw.chars() {
        if escaping {
            current.push(ch);
            escaping = false;
            continue;
        }
        if ch == '\\' && quote != Some('\'') {
            escaping = true;
            continue;
        }
        if let Some(active_quote) = quote {
            if ch == active_quote {
                quote = None;
            } else {
                current.push(ch);
            }
            continue;
        }
        if ch == '\'' || ch == '"' {
            quote = Some(ch);
            continue;
        }
        if is_js_space(ch) {
            if !current.is_empty() {
                args.push(std::mem::take(&mut current));
            }
            continue;
        }
        current.push(ch);
    }
    if !current.is_empty() {
        args.push(current);
    }
    args
}

fn engine_host(config: &Value) -> String {
    let host = config_str(config, "host").map(js_trim);
    match host {
        Some(host) if !host.is_empty() => host.to_owned(),
        _ => "127.0.0.1".to_owned(),
    }
}

fn engine_port_for(default_port: u32, config: &Value) -> u32 {
    match config
        .get("port")
        .and_then(Value::as_u64)
        .filter(|port| *port > 0)
    {
        Some(port) => port as u32,
        None => default_port,
    }
}

pub fn engine_port(adapter: &LocalEngineAdapter, config: &Value) -> u32 {
    engine_port_for(adapter.default_port, config)
}

pub fn engine_base_url(adapter: &LocalEngineAdapter, config: &Value) -> String {
    let raw_host = engine_host(config);
    let client_host = if raw_host == "0.0.0.0" || raw_host == "::" {
        "127.0.0.1".to_owned()
    } else {
        raw_host
    };
    format!("http://{}:{}/v1", client_host, engine_port(adapter, config))
}

pub fn engine_server_id(kind: &str) -> String {
    format!("local-{kind}")
}

fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn is_boundary(bytes: &[u8], index: usize) -> bool {
    let left = index > 0 && bytes.get(index - 1).is_some_and(|byte| is_word_byte(*byte));
    let right = bytes.get(index).is_some_and(|byte| is_word_byte(*byte));
    left != right
}

fn consume_digits(bytes: &[u8], mut index: usize) -> usize {
    while bytes.get(index).is_some_and(|byte| byte.is_ascii_digit()) {
        index += 1;
    }
    index
}

fn is_semver_suffix_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-')
}

fn match_semver_at(text: &str, bytes: &[u8], start: usize) -> Option<String> {
    let mut position = start;
    if bytes.get(position) == Some(&b'v') {
        position += 1;
    }
    let capture_start = position;
    let after_major = consume_digits(bytes, position);
    if after_major == position || bytes.get(after_major) != Some(&b'.') {
        return None;
    }
    let after_minor = consume_digits(bytes, after_major + 1);
    if after_minor == after_major + 1 {
        return None;
    }

    let mut number_ends = Vec::new();
    if bytes.get(after_minor) == Some(&b'.') {
        let after_patch = consume_digits(bytes, after_minor + 1);
        if after_patch > after_minor + 1 {
            number_ends.push(after_patch);
        }
    }
    number_ends.push(after_minor);

    for base_end in number_ends {
        if bytes.get(base_end) == Some(&b'-')
            && bytes
                .get(base_end + 1)
                .is_some_and(|byte| is_semver_suffix_byte(*byte))
        {
            let mut suffix_end = base_end + 1;
            while bytes
                .get(suffix_end)
                .is_some_and(|byte| is_semver_suffix_byte(*byte))
            {
                suffix_end += 1;
            }
            while suffix_end > base_end + 1 {
                if is_boundary(bytes, suffix_end) {
                    return text.get(capture_start..suffix_end).map(str::to_owned);
                }
                suffix_end -= 1;
            }
        }
        if is_boundary(bytes, base_end) {
            return text.get(capture_start..base_end).map(str::to_owned);
        }
    }
    None
}

fn find_semver(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    for index in 0..=bytes.len() {
        if !is_boundary(bytes, index) {
            continue;
        }
        if let Some(matched) = match_semver_at(text, bytes, index) {
            return Some(matched);
        }
    }
    None
}

fn find_build_tag(text: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    let mut search = 0;
    while let Some(relative) = lower.get(search..)?.find("version:") {
        let after_colon = search + relative + "version:".len();
        let rest = text.get(after_colon..)?;
        let rest = rest.trim_start_matches(is_js_space);
        let capture: String = rest
            .chars()
            .take_while(|ch| !is_js_space(*ch) && *ch != '(')
            .collect();
        if !capture.is_empty() {
            return Some(capture);
        }
        search = after_colon;
    }
    None
}

fn first_trimmed_line(text: &str) -> &str {
    let trimmed = js_trim(text);
    let first = trimmed.split('\n').next().unwrap_or("");
    let first = match first.strip_suffix('\r') {
        Some(stripped) => stripped,
        None => first,
    };
    js_trim(first)
}

pub fn parse_version_output(stdout: &str) -> Option<String> {
    let trimmed = js_trim(stdout);
    if trimmed.is_empty() {
        return None;
    }
    let first_line = first_trimmed_line(stdout);
    if first_line.is_empty() {
        return None;
    }
    if let Some(semver) = find_semver(first_line) {
        return Some(semver);
    }
    if let Some(build) = find_build_tag(first_line) {
        return Some(build);
    }
    let units: Vec<u16> = first_line.encode_utf16().take(64).collect();
    Some(String::from_utf16_lossy(&units))
}

fn trimmed_lines(text: &str) -> Vec<&str> {
    text.split('\n')
        .map(|line| {
            let line = match line.strip_suffix('\r') {
                Some(stripped) => stripped,
                None => line,
            };
            js_trim(line)
        })
        .collect()
}

fn split_columns(line: &str) -> Vec<&str> {
    let mut cols: Vec<&str> = Vec::new();
    let mut token_start = 0usize;
    let mut space_start: Option<usize> = None;
    let mut space_len = 0usize;
    for (index, ch) in line.char_indices() {
        if is_js_space(ch) {
            if space_start.is_none() {
                space_start = Some(index);
            }
            space_len += 1;
            continue;
        }
        if let Some(start) = space_start.take()
            && space_len >= 2
            && let Some(column) = line.get(token_start..start)
        {
            cols.push(column);
            token_start = index;
        }
        space_len = 0;
    }
    if let Some(start) = space_start
        && space_len >= 2
    {
        if let Some(column) = line.get(token_start..start) {
            cols.push(column);
        }
        token_start = line.len();
    }
    if let Some(column) = line.get(token_start..) {
        cols.push(column);
    }
    cols
}

/// Parse `ollama list` tabular output into structured model entries.
pub fn parse_ollama_list(stdout: &str) -> Vec<Value> {
    let lines = trimmed_lines(stdout);
    let mut models: Vec<Value> = Vec::new();
    for line in lines {
        if line.is_empty() || line.starts_with("NAME") {
            continue;
        }
        let cols = split_columns(line);
        let id = cols.first().map(|column| js_trim(column));
        let Some(id) = id else {
            continue;
        };
        if id.is_empty() {
            continue;
        }
        let size_str = cols.get(2).map(|column| js_trim(column));
        let size_bytes = parse_human_size_to_bytes(size_str);
        let mut model = Map::new();
        model.insert("id".to_owned(), Value::String(id.to_owned()));
        if let Some(size_bytes) = size_bytes {
            model.insert("sizeBytes".to_owned(), Value::from(size_bytes));
        }
        models.push(Value::Object(model));
    }
    models
}

/// Parse `ollama ps` tabular output into active model IDs.
pub fn parse_ollama_ps(stdout: &str) -> Vec<String> {
    let lines = trimmed_lines(stdout);
    let mut active: Vec<String> = Vec::new();
    for line in lines {
        if line.is_empty() || line.starts_with("NAME") {
            continue;
        }
        let cols = split_columns(line);
        let id = cols.first().map(|column| js_trim(column));
        if let Some(id) = id
            && !id.is_empty()
        {
            active.push(id.to_owned());
        }
    }
    active
}

pub fn parse_human_size_to_bytes(raw: Option<&str>) -> Option<u64> {
    let raw = raw?;
    if raw.is_empty() {
        return None;
    }
    let trimmed = js_trim(raw);
    let bytes = trimmed.as_bytes();
    let mut index = 0usize;
    let digits_start = index;
    while bytes.get(index).is_some_and(|byte| byte.is_ascii_digit()) {
        index += 1;
    }
    if index == digits_start {
        return None;
    }
    if bytes.get(index) == Some(&b'.') {
        index += 1;
        let fraction_start = index;
        while bytes.get(index).is_some_and(|byte| byte.is_ascii_digit()) {
            index += 1;
        }
        if index == fraction_start {
            return None;
        }
    }
    let number_text = trimmed.get(digits_start..index)?;
    let rest = trimmed.get(index..)?;
    let unit = rest.trim_start_matches(is_js_space);
    let multiplier: u64 = if unit.eq_ignore_ascii_case("B") {
        1
    } else if unit.eq_ignore_ascii_case("KB") {
        1024
    } else if unit.eq_ignore_ascii_case("MB") {
        1024 * 1024
    } else if unit.eq_ignore_ascii_case("GB") {
        1024 * 1024 * 1024
    } else if unit.eq_ignore_ascii_case("TB") {
        1024 * 1024 * 1024 * 1024
    } else {
        return None;
    };
    let value = number_text.parse::<f64>().ok()?;
    if !value.is_finite() || value < 0.0 {
        return None;
    }
    let result = (value * multiplier as f64).round();
    if !result.is_finite() || result < 0.0 || result > u64::MAX as f64 {
        return None;
    }
    Some(result as u64)
}

fn numbers_string(value: f64) -> String {
    if value.fract() == 0.0 && value.abs() <= 9_007_199_254_740_991.0 {
        return (value as i64).to_string();
    }
    value.to_string()
}

fn capabilities(
    can_start_stop: bool,
    can_update: bool,
    can_pull_models: bool,
    can_load_unload: bool,
    can_delete_models: bool,
) -> Value {
    json!({
        "canStartStop": can_start_stop,
        "canUpdate": can_update,
        "canPullModels": can_pull_models,
        "canLoadUnload": can_load_unload,
        "canDeleteModels": can_delete_models,
    })
}

fn build_adapters() -> Vec<LocalEngineAdapter> {
    vec![
        LocalEngineAdapter {
            kind: "ollama",
            display_name: "Ollama".to_owned(),
            description: "One-command local model runner with built-in model registry and OpenAI API."
                .to_owned(),
            default_port: 11434,
            binaries: vec!["ollama".to_owned()],
            version_args: vec!["--version".to_owned()],
            capabilities: capabilities(true, true, true, true, true),
            install_hint: |platform| {
                if platform == "darwin" {
                    "brew install ollama".to_owned()
                } else {
                    "curl -fsSL https://ollama.com/install.sh | sh".to_owned()
                }
            },
            build_start: |binary_path, config| {
                let host = engine_host(config);
                let port = engine_port_for(11434, config);
                let mut env: BTreeMap<String, String> = BTreeMap::new();
                env.insert("OLLAMA_HOST".to_owned(), format!("{host}:{port}"));
                if let Some(context_length) = config_positive_u64(config, "contextLength") {
                    env.insert(
                        "OLLAMA_CONTEXT_LENGTH".to_owned(),
                        context_length.to_string(),
                    );
                }
                if let Some(parallel_slots) = config_positive_u64(config, "parallelSlots") {
                    env.insert("OLLAMA_NUM_PARALLEL".to_owned(), parallel_slots.to_string());
                }
                if let Some(flash_attention) = config_bool(config, "flashAttention") {
                    env.insert(
                        "OLLAMA_FLASH_ATTENTION".to_owned(),
                        if flash_attention { "1" } else { "0" }.to_owned(),
                    );
                }
                if let Some(quant) = config_str(config, "kvCacheQuant")
                    && quant != "auto"
                {
                    env.insert("OLLAMA_KV_CACHE_TYPE".to_owned(), quant.to_owned());
                }
                let mut args = vec!["serve".to_owned()];
                args.extend(config_extra_args(config));
                LocalEngineLaunchSpec {
                    command: binary_path.to_owned(),
                    args,
                    env: Some(env),
                }
            },
            build_update: Some(|_binary_path, platform| {
                if platform == "darwin" {
                    Some(LocalEngineLaunchSpec {
                        command: "brew".to_owned(),
                        args: vec!["upgrade".to_owned(), "ollama".to_owned()],
                        env: None,
                    })
                } else {
                    None
                }
            }),
        },
        LocalEngineAdapter {
            kind: "llama-cpp",
            display_name: "llama.cpp".to_owned(),
            description: "High-performance GGUF server (llama-server) with fine-grained KV cache, GPU offload, and context control."
                .to_owned(),
            default_port: 8080,
            binaries: vec!["llama-server".to_owned()],
            version_args: vec!["--version".to_owned()],
            capabilities: capabilities(true, true, false, false, false),
            install_hint: |platform| {
                if platform == "darwin" {
                    "brew install llama.cpp".to_owned()
                } else {
                    "Build from https://github.com/ggml-org/llama.cpp or install via your package manager"
                        .to_owned()
                }
            },
            build_start: |binary_path, config| {
                let mut args: Vec<String> = vec![
                    "--host".to_owned(),
                    engine_host(config),
                    "--port".to_owned(),
                    engine_port_for(8080, config).to_string(),
                ];
                if let Some(model) = config_trimmed_model(config) {
                    if model.contains('/')
                        && !model.starts_with('/')
                        && !model.starts_with('.')
                        && !model.ends_with(".gguf")
                    {
                        args.push("-hf".to_owned());
                        args.push(model.to_owned());
                    } else {
                        args.push("-m".to_owned());
                        args.push(model.to_owned());
                    }
                }
                if let Some(context_length) = config_positive_u64(config, "contextLength") {
                    args.push("-c".to_owned());
                    args.push(context_length.to_string());
                }
                if let Some(gpu_layers) = config_u64(config, "gpuLayers") {
                    args.push("-ngl".to_owned());
                    args.push(gpu_layers.to_string());
                }
                if let Some(parallel_slots) = config_positive_u64(config, "parallelSlots") {
                    args.push("--parallel".to_owned());
                    args.push(parallel_slots.to_string());
                }
                if config_bool(config, "flashAttention") == Some(true) {
                    args.push("-fa".to_owned());
                    args.push("on".to_owned());
                }
                if let Some(quant) = config_str(config, "kvCacheQuant")
                    && quant != "auto"
                    && quant != "fp8"
                {
                    args.push("-ctk".to_owned());
                    args.push(quant.to_owned());
                    args.push("-ctv".to_owned());
                    args.push(quant.to_owned());
                }
                args.extend(config_extra_args(config));
                LocalEngineLaunchSpec {
                    command: binary_path.to_owned(),
                    args,
                    env: None,
                }
            },
            build_update: Some(|_binary_path, platform| {
                if platform == "darwin" {
                    Some(LocalEngineLaunchSpec {
                        command: "brew".to_owned(),
                        args: vec!["upgrade".to_owned(), "llama.cpp".to_owned()],
                        env: None,
                    })
                } else {
                    None
                }
            }),
        },
        LocalEngineAdapter {
            kind: "mlx",
            display_name: "MLX (Apple Silicon)".to_owned(),
            description: "Native Apple Silicon MLX inference server (mlx_lm.server) with unified-memory efficiency."
                .to_owned(),
            default_port: 8081,
            binaries: vec!["mlx_lm.server".to_owned(), "mlx-lm".to_owned()],
            version_args: vec!["--help".to_owned()],
            capabilities: capabilities(true, true, false, false, false),
            install_hint: |_platform| {
                "pip3 install -U mlx-lm  (or uv tool install mlx-lm)".to_owned()
            },
            build_start: |binary_path, config| {
                let mut args: Vec<String> = vec![
                    "--host".to_owned(),
                    engine_host(config),
                    "--port".to_owned(),
                    engine_port_for(8081, config).to_string(),
                ];
                if let Some(model) = config_trimmed_model(config) {
                    args.push("--model".to_owned());
                    args.push(model.to_owned());
                }
                if let Some(context_length) = config_positive_u64(config, "contextLength") {
                    args.push("--max-tokens".to_owned());
                    args.push(context_length.to_string());
                }
                if config_str(config, "kvCacheQuant") == Some("q8_0") {
                    args.push("--kv-bits".to_owned());
                    args.push("8".to_owned());
                }
                if config_str(config, "kvCacheQuant") == Some("q4_0") {
                    args.push("--kv-bits".to_owned());
                    args.push("4".to_owned());
                }
                args.extend(config_extra_args(config));
                LocalEngineLaunchSpec {
                    command: binary_path.to_owned(),
                    args,
                    env: None,
                }
            },
            build_update: Some(|_binary_path, _platform| {
                Some(LocalEngineLaunchSpec {
                    command: "pip3".to_owned(),
                    args: vec![
                        "install".to_owned(),
                        "-U".to_owned(),
                        "mlx-lm".to_owned(),
                    ],
                    env: None,
                })
            }),
        },
        LocalEngineAdapter {
            kind: "lm-studio",
            display_name: "LM Studio".to_owned(),
            description:
                "Desktop & headless local model manager (lms CLI) with GGUF and MLX runtimes."
                    .to_owned(),
            default_port: 1234,
            binaries: vec!["lms".to_owned()],
            version_args: vec!["version".to_owned()],
            capabilities: capabilities(true, false, true, true, false),
            install_hint: |_platform| {
                "Install LM Studio from https://lmstudio.ai and enable the `lms` CLI".to_owned()
            },
            build_start: |binary_path, config| {
                let mut args: Vec<String> = vec![
                    "server".to_owned(),
                    "start".to_owned(),
                    "--port".to_owned(),
                    engine_port_for(1234, config).to_string(),
                ];
                args.extend(config_extra_args(config));
                LocalEngineLaunchSpec {
                    command: binary_path.to_owned(),
                    args,
                    env: None,
                }
            },
            build_update: None,
        },
        LocalEngineAdapter {
            kind: "vllm",
            display_name: "vLLM".to_owned(),
            description: "High-throughput PagedAttention inference server for NVIDIA / Linux GPU hosts."
                .to_owned(),
            default_port: 8000,
            binaries: vec!["vllm".to_owned()],
            version_args: vec!["--version".to_owned()],
            capabilities: capabilities(true, true, false, false, false),
            install_hint: |_platform| "pip3 install -U vllm".to_owned(),
            build_start: |binary_path, config| {
                let mut args: Vec<String> = vec!["serve".to_owned()];
                if let Some(model) = config_trimmed_model(config) {
                    args.push(model.to_owned());
                }
                args.push("--host".to_owned());
                args.push(engine_host(config));
                args.push("--port".to_owned());
                args.push(engine_port_for(8000, config).to_string());
                if let Some(context_length) = config_positive_u64(config, "contextLength") {
                    args.push("--max-model-len".to_owned());
                    args.push(context_length.to_string());
                }
                if config_str(config, "kvCacheQuant") == Some("fp8") {
                    args.push("--kv-cache-dtype".to_owned());
                    args.push("fp8".to_owned());
                }
                if let Some(memory_limit_gb) = config_f64(config, "memoryLimitGb")
                    && memory_limit_gb > 0.0
                    && memory_limit_gb <= 1.0
                {
                    args.push("--gpu-memory-utilization".to_owned());
                    args.push(numbers_string(memory_limit_gb));
                }
                args.extend(config_extra_args(config));
                LocalEngineLaunchSpec {
                    command: binary_path.to_owned(),
                    args,
                    env: None,
                }
            },
            build_update: Some(|_binary_path, _platform| {
                Some(LocalEngineLaunchSpec {
                    command: "pip3".to_owned(),
                    args: vec!["install".to_owned(), "-U".to_owned(), "vllm".to_owned()],
                    env: None,
                })
            }),
        },
        LocalEngineAdapter {
            kind: "sglang",
            display_name: "SGLang".to_owned(),
            description:
                "RadixAttention serving engine for fast prefix-cached multi-turn coding workloads."
                    .to_owned(),
            default_port: 30000,
            binaries: vec!["sglang".to_owned()],
            version_args: vec!["--version".to_owned()],
            capabilities: capabilities(true, true, false, false, false),
            install_hint: |_platform| "pip3 install -U 'sglang[all]'".to_owned(),
            build_start: |binary_path, config| {
                let mut args: Vec<String> = vec![
                    "launch_server".to_owned(),
                    "--host".to_owned(),
                    engine_host(config),
                    "--port".to_owned(),
                    engine_port_for(30000, config).to_string(),
                ];
                if let Some(model) = config_trimmed_model(config) {
                    args.push("--model-path".to_owned());
                    args.push(model.to_owned());
                }
                if let Some(context_length) = config_positive_u64(config, "contextLength") {
                    args.push("--context-length".to_owned());
                    args.push(context_length.to_string());
                }
                args.extend(config_extra_args(config));
                LocalEngineLaunchSpec {
                    command: binary_path.to_owned(),
                    args,
                    env: None,
                }
            },
            build_update: Some(|_binary_path, _platform| {
                Some(LocalEngineLaunchSpec {
                    command: "pip3".to_owned(),
                    args: vec![
                        "install".to_owned(),
                        "-U".to_owned(),
                        "sglang".to_owned(),
                    ],
                    env: None,
                })
            }),
        },
        LocalEngineAdapter {
            kind: "omega",
            display_name: "Omega Stack".to_owned(),
            description: "Pure seeded-Omega native serving stack (omega-router / q36-serve / ollm)."
                .to_owned(),
            default_port: 18090,
            binaries: vec![
                "omega-router".to_owned(),
                "q36-35b".to_owned(),
                "q36-serve".to_owned(),
                "ollm".to_owned(),
            ],
            version_args: vec!["--version".to_owned()],
            capabilities: capabilities(true, false, false, false, false),
            install_hint: |_platform| "Install omega-router or ollm into ~/.local/bin".to_owned(),
            build_start: |binary_path, config| {
                let mut args: Vec<String> = Vec::new();
                if binary_path.ends_with("ollm") {
                    args.push("serve".to_owned());
                    args.push("--port".to_owned());
                    args.push(engine_port_for(18090, config).to_string());
                }
                args.extend(config_extra_args(config));
                LocalEngineLaunchSpec {
                    command: binary_path.to_owned(),
                    args,
                    env: None,
                }
            },
            build_update: None,
        },
    ]
}

pub static LOCAL_ENGINE_ADAPTERS: LazyLock<Vec<LocalEngineAdapter>> = LazyLock::new(build_adapters);

pub fn get_local_engine_adapter(kind: &str) -> &'static LocalEngineAdapter {
    LOCAL_ENGINE_ADAPTERS
        .iter()
        .find(|adapter| adapter.kind == kind)
        .unwrap_or(&LOCAL_ENGINE_ADAPTERS[0])
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    fn env(entries: &[(&str, &str)]) -> BTreeMap<String, String> {
        entries
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect()
    }

    #[test]
    fn registers_all_expected_pluggable_engine_kinds() {
        let kinds: Vec<&str> = LOCAL_ENGINE_ADAPTERS
            .iter()
            .map(|adapter| adapter.kind)
            .collect();
        assert_eq!(
            kinds,
            vec![
                "ollama",
                "llama-cpp",
                "mlx",
                "lm-studio",
                "vllm",
                "sglang",
                "omega"
            ]
        );
    }

    #[test]
    fn parses_extra_args_safely_without_a_shell() {
        assert_eq!(parse_extra_args(None), Vec::<String>::new());
        assert_eq!(parse_extra_args(Some("   ")), Vec::<String>::new());
        assert_eq!(
            parse_extra_args(Some(
                "--cache-reuse 256 --chat-template \"chatml v2\" -k 'a b'"
            )),
            strings(&[
                "--cache-reuse",
                "256",
                "--chat-template",
                "chatml v2",
                "-k",
                "a b"
            ])
        );
    }

    #[test]
    fn extracts_version_tags_from_cli_output() {
        assert_eq!(
            parse_version_output("ollama version is 0.6.2\n").as_deref(),
            Some("0.6.2")
        );
        assert_eq!(
            parse_version_output("version: 5123 (abc1234)\nbuilt with clang").as_deref(),
            Some("5123")
        );
        assert_eq!(
            parse_version_output("vllm 0.8.3-rc1").as_deref(),
            Some("0.8.3-rc1")
        );
        assert_eq!(parse_version_output("   \n"), None);
    }

    #[test]
    fn parses_ollama_list_and_ps_tables() {
        let list_out = [
            "NAME                      ID              SIZE      MODIFIED",
            "qwen3:32b                 a1b2c3d4e5f6    19.8 GB   2 days ago",
            "nomic-embed-text:latest   9876543210ab    274 MB    3 weeks ago",
        ]
        .join("\n");
        assert_eq!(
            parse_ollama_list(&list_out),
            vec![
                json!({
                    "id": "qwen3:32b",
                    "sizeBytes": (19.8_f64 * 1024_f64.powi(3)).round() as u64
                }),
                json!({
                    "id": "nomic-embed-text:latest",
                    "sizeBytes": 274 * 1024 * 1024
                }),
            ]
        );

        let ps_out = [
            "NAME         ID              SIZE     PROCESSOR   UNTIL",
            "qwen3:32b    a1b2c3d4e5f6    22 GB    100% GPU    4 minutes from now",
        ]
        .join("\n");
        assert_eq!(parse_ollama_ps(&ps_out), strings(&["qwen3:32b"]));
        assert_eq!(
            parse_human_size_to_bytes(Some("1.5 GB")),
            Some((1.5_f64 * 1024_f64.powi(3)).round() as u64)
        );
        assert_eq!(parse_human_size_to_bytes(Some("invalid")), None);
    }

    #[test]
    fn builds_llama_cpp_launch_args_for_both_local_gguf_and_huggingface_repos() {
        let adapter = get_local_engine_adapter("llama-cpp");
        let hf_spec = (adapter.build_start)(
            "/opt/homebrew/bin/llama-server",
            &json!({
                "host": "127.0.0.1",
                "port": 8088,
                "model": "bartowski/Qwen3-32B-GGUF",
                "contextLength": 65536,
                "gpuLayers": 999,
                "kvCacheQuant": "q8_0",
                "parallelSlots": 4,
                "flashAttention": true,
                "extraArgs": "--jinja",
            }),
        );
        assert_eq!(
            hf_spec,
            LocalEngineLaunchSpec {
                command: "/opt/homebrew/bin/llama-server".to_owned(),
                args: strings(&[
                    "--host",
                    "127.0.0.1",
                    "--port",
                    "8088",
                    "-hf",
                    "bartowski/Qwen3-32B-GGUF",
                    "-c",
                    "65536",
                    "-ngl",
                    "999",
                    "--parallel",
                    "4",
                    "-fa",
                    "on",
                    "-ctk",
                    "q8_0",
                    "-ctv",
                    "q8_0",
                    "--jinja",
                ]),
                env: None,
            }
        );

        let file_spec = (adapter.build_start)(
            "/opt/homebrew/bin/llama-server",
            &json!({"model": "/models/qwen3.gguf"}),
        );
        assert!(file_spec.args.contains(&"-m".to_owned()));
        assert!(file_spec.args.contains(&"/models/qwen3.gguf".to_owned()));
    }

    #[test]
    fn builds_ollama_env_vars_and_mlx_cli_flags() {
        let ollama = get_local_engine_adapter("ollama");
        let ollama_spec = (ollama.build_start)(
            "/opt/homebrew/bin/ollama",
            &json!({
                "host": "0.0.0.0",
                "port": 11435,
                "contextLength": 32768,
                "parallelSlots": 2,
                "flashAttention": true,
                "kvCacheQuant": "q8_0",
            }),
        );
        assert_eq!(ollama_spec.args, strings(&["serve"]));
        assert_eq!(
            ollama_spec.env,
            Some(env(&[
                ("OLLAMA_HOST", "0.0.0.0:11435"),
                ("OLLAMA_CONTEXT_LENGTH", "32768"),
                ("OLLAMA_NUM_PARALLEL", "2"),
                ("OLLAMA_FLASH_ATTENTION", "1"),
                ("OLLAMA_KV_CACHE_TYPE", "q8_0"),
            ]))
        );
        let url_config = json!({"host": "0.0.0.0", "port": 11435});
        assert_eq!(
            engine_base_url(ollama, &url_config),
            "http://127.0.0.1:11435/v1"
        );
        assert_eq!(engine_server_id("ollama"), "local-ollama");

        let mlx = get_local_engine_adapter("mlx");
        let mlx_spec = (mlx.build_start)(
            "/usr/local/bin/mlx_lm.server",
            &json!({
                "model": "mlx-community/Qwen3-32B-4bit",
                "port": 8081,
                "contextLength": 16384,
                "kvCacheQuant": "q4_0",
            }),
        );
        assert_eq!(
            mlx_spec.args,
            strings(&[
                "--host",
                "127.0.0.1",
                "--port",
                "8081",
                "--model",
                "mlx-community/Qwen3-32B-4bit",
                "--max-tokens",
                "16384",
                "--kv-bits",
                "4",
            ])
        );
    }
}
