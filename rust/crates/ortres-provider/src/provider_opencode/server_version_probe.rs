#![allow(dead_code)]

//! Port of `packages/provider-opencode/src/server/versionProbe.ts` (208 lines).
//! Slice 1 of #1432 (C8). The Effect `Cache.makeWith(capacity 1, v2-forever)`
//! behaviour of `makeOpenCodeRuntimeProbe` becomes a small struct over an
//! injected probe future; HTTP/binary probing runs over injected slices.

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use ortres_shared::semver::parse_semver;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::Mutex;

// Meant to stop a hung `--version`; wrapped installs can take several seconds to start cold.
pub const OPENCODE_VERSION_PROBE_TIMEOUT_MS: u64 = 10_000;
pub const OPENCODE_SERVER_PROBE_TIMEOUT_MS: u64 = 5_000;

/// `ProbedOpenCode` (lines 15–18).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbedOpenCode {
    pub generation: String,
    pub version: String,
}

fn probed(version: Option<&str>) -> Option<ProbedOpenCode> {
    let version = version?;
    let major = parse_semver(version)?.major;
    Some(ProbedOpenCode {
        generation: if major >= 2 { "v2" } else { "v1" }.to_string(),
        version: version.to_string(),
    })
}

/// `parseGenericCliVersion` (`@ortres/provider-core/server/snapshotProbe`):
/// first `\bv?(\d+\.\d+\.\d+)\b` match.
pub fn parse_generic_cli_version(output: &str) -> Option<String> {
    let bytes = output.as_bytes();
    let mut index = 0usize;
    while index < bytes.len() {
        // Word boundary before optional v / digit.
        let at_boundary =
            index == 0 || !(bytes[index - 1].is_ascii_alphanumeric() || bytes[index - 1] == b'_');
        if at_boundary {
            let mut start = index;
            if matches!(bytes.get(start), Some(b'v' | b'V')) {
                start += 1;
            }
            if let Some(end) = match_semver_at(bytes, start) {
                return Some(output[start..end].to_string());
            }
        }
        index += 1;
    }
    None
}

fn match_semver_at(bytes: &[u8], start: usize) -> Option<usize> {
    let mut index = start;
    for segment in 0..3 {
        let digits_start = index;
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            index += 1;
        }
        if index == digits_start {
            return None;
        }
        if segment < 2 {
            if bytes.get(index) != Some(&b'.') {
                return None;
            }
            index += 1;
        }
    }
    // Trailing word boundary.
    let next_is_word =
        index < bytes.len() && (bytes[index].is_ascii_alphanumeric() || bytes[index] == b'_');
    if next_is_word {
        return None;
    }
    Some(index)
}

/// `classifyOpenCodeCliVersion` (line 37).
pub fn classify_open_code_cli_version(output: &str) -> Option<ProbedOpenCode> {
    probed(parse_generic_cli_version(output).as_deref())
}

/// Kilo CLI, an OpenCode fork whose `serve` speaks the 1.x API whatever its own version says.
pub fn is_kilo_command_path(binary_path: &str) -> bool {
    let name = binary_path
        .trim()
        .replace('\\', "/")
        .rsplit('/')
        .next()
        .unwrap_or("")
        .to_string();
    let lowered = name.to_lowercase();
    lowered == "kilo"
        || lowered == "kilocode"
        || lowered == "kilo.exe"
        || lowered == "kilo.cmd"
        || lowered == "kilocode.exe"
        || lowered == "kilocode.cmd"
}

/// `decodeApiInfo` (line 24): `{version: String, pid: Int}` from a JSON string.
fn decode_api_info(body: &str) -> Option<String> {
    let value: Value = serde_json::from_str(body).ok()?;
    let version = value.get("version")?.as_str()?;
    let pid = value.get("pid")?;
    pid.as_i64()?;
    Some(version.to_string())
}

/// `decodeGlobalHealth` (line 27): `{healthy: true, version: String}`.
fn decode_global_health(body: &str) -> Option<String> {
    let value: Value = serde_json::from_str(body).ok()?;
    if value.get("healthy") != Some(&Value::Bool(true)) {
        return None;
    }
    Some(value.get("version")?.as_str()?.to_string())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeClassification {
    Probbed(Box<ProbedOpenCode>),
    Unauthorized,
}

/// `classifyOpenCodeProbeResponse` (lines 47–63). Cross-version paths return
/// HTML 200s, so require JSON; either version returns 401 for bad passwords.
pub fn classify_open_code_probe_response(
    path: &str,
    status: u16,
    content_type: Option<&str>,
    body: &str,
) -> Option<ProbeClassification> {
    if status == 401 {
        return Some(ProbeClassification::Unauthorized);
    }
    let media_type = content_type
        .and_then(|value| value.split(';').next())
        .map(|value| value.trim().to_lowercase());
    if status != 200 || media_type.as_deref() != Some("application/json") {
        return None;
    }
    let version = if path == "/api/info" {
        decode_api_info(body)
    } else {
        decode_global_health(body)
    };
    probed(version.as_deref()).map(|found| ProbeClassification::Probbed(Box::new(found)))
}

/// `OpenCodeRuntimeError` (`operation`/`detail`/`cause`).
#[derive(Debug, Clone, PartialEq)]
pub struct OpenCodeRuntimeError {
    pub operation: String,
    pub detail: String,
    pub cause: Option<String>,
}

impl fmt::Display for OpenCodeRuntimeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.detail)
    }
}

impl std::error::Error for OpenCodeRuntimeError {}

/// `resolveProviderProbeTimeoutMs` (`@ortres/provider-core/server/snapshotProbe`
/// lines 48–59): overrides only extend, capped at signed 32-bit.
pub fn resolve_provider_probe_timeout_ms(
    provider: &str,
    default_timeout_ms: u64,
    environment: &HashMap<String, String>,
) -> u64 {
    let key = format!("ORTRES_{}_PROBE_TIMEOUT_MS", provider.to_uppercase());
    let parsed = environment
        .get(&key)
        .and_then(|value| value.parse::<i64>().ok());
    match parsed {
        Some(timeout_ms)
            if timeout_ms > default_timeout_ms as i64 && timeout_ms <= 2_147_483_647 =>
        {
            timeout_ms as u64
        }
        _ => default_timeout_ms,
    }
}

/// Binary-runner slice (`OpenCodeRuntime.runOpenCodeCommand`).
pub type RunCommandFn = Arc<
    dyn Fn(
            String,
            Vec<String>,
            HashMap<String, String>,
        ) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send>>
        + Send
        + Sync,
>;

/// HTTP getter slice (`HttpClient.execute`): returns (status, content-type, body).
pub type HttpGetFn = Arc<
    dyn Fn(
            String,
            Option<String>,
        )
            -> Pin<Box<dyn Future<Output = Result<(u16, Option<String>, String), String>> + Send>>
        + Send
        + Sync,
>;

fn timeout_error(operation: &str, detail: String) -> OpenCodeRuntimeError {
    OpenCodeRuntimeError {
        operation: operation.to_string(),
        detail,
        cause: None,
    }
}

/// `probeOpenCodeBinary` (lines 65–100).
pub async fn probe_open_code_binary(
    run_command: &RunCommandFn,
    binary_path: &str,
    environment: &HashMap<String, String>,
) -> Result<ProbedOpenCode, OpenCodeRuntimeError> {
    let timeout_ms = resolve_provider_probe_timeout_ms(
        "opencode",
        OPENCODE_VERSION_PROBE_TIMEOUT_MS,
        environment,
    );
    let run = run_command(
        binary_path.to_string(),
        vec!["--version".to_string()],
        environment.clone(),
    );
    let stdout = match tokio::time::timeout(Duration::from_millis(timeout_ms), run).await {
        Ok(Ok(stdout)) => stdout,
        Ok(Err(cause)) => {
            return Err(OpenCodeRuntimeError {
                operation: "probeOpenCodeBinary".to_string(),
                detail: cause,
                cause: None,
            });
        }
        Err(_elapsed) => {
            return Err(timeout_error(
                "probeOpenCodeBinary",
                format!(
                    "OpenCode CLI version probe timed out after {} seconds.",
                    timeout_ms / 1_000
                ),
            ));
        }
    };
    match classify_open_code_cli_version(&stdout) {
        Some(result) => {
            if is_kilo_command_path(binary_path) {
                Ok(ProbedOpenCode {
                    generation: "v1".to_string(),
                    version: result.version,
                })
            } else {
                Ok(result)
            }
        }
        None => Err(timeout_error(
            "probeOpenCodeBinary",
            "Unable to determine OpenCode version from `opencode --version` output.".to_string(),
        )),
    }
}

fn base64_encode_utf8(value: &str) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let bytes = value.as_bytes();
    let mut result = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        result.push(TABLE[(triple >> 18) as usize & 63] as char);
        result.push(TABLE[(triple >> 12) as usize & 63] as char);
        result.push(if chunk.len() > 1 {
            TABLE[(triple >> 6) as usize & 63] as char
        } else {
            '='
        });
        result.push(if chunk.len() > 2 {
            TABLE[triple as usize & 63] as char
        } else {
            '='
        });
    }
    result
}

/// `probeOpenCodeServer` path join (lines 120–122): keeps the base URL's path
/// prefix and keeps its query by appending via URL parse in the caller.
pub fn probe_url(server_url: &str, path: &str) -> Result<String, OpenCodeRuntimeError> {
    let trimmed = server_url.trim();
    // URL.parse equivalent: require http:/https: scheme.
    let Some(scheme_end) = trimmed.find("://") else {
        return Err(timeout_error(
            "probeOpenCodeServer",
            "The OpenCode server URL is not a valid http:// or https:// URL.".to_string(),
        ));
    };
    let scheme = &trimmed[..scheme_end].to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return Err(timeout_error(
            "probeOpenCodeServer",
            "The OpenCode server URL is not a valid http:// or https:// URL.".to_string(),
        ));
    }
    let rest = &trimmed[scheme_end + 3..];
    let (authority_and_path, query) = match rest.find('?') {
        Some(index) => (&rest[..index], Some(&rest[index..])),
        None => (rest, None),
    };
    let (authority, base_path) = match authority_and_path.find('/') {
        Some(index) => (&authority_and_path[..index], &authority_and_path[index..]),
        None => (authority_and_path, ""),
    };
    let joined = format!("{}{}", base_path.trim_end_matches('/'), path);
    let mut url = format!("{scheme}://{authority}{joined}");
    if let Some(query) = query {
        url.push_str(query);
    }
    Ok(url)
}

/// `probeOpenCodeServer` (lines 103–175). Use fixed status text; underlying
/// errors may expose URLs, credentials, or password headers.
pub async fn probe_open_code_server(
    http_get: &HttpGetFn,
    server_url: &str,
    server_password: &str,
    environment: &HashMap<String, String>,
) -> Result<ProbedOpenCode, OpenCodeRuntimeError> {
    // Validate the base URL first (fixed-detail error).
    probe_url(server_url, "/api/info")?;
    // UTF-8, as the 1.x SDK client sends it; `HttpClientRequest.basicAuth` uses Latin-1 `btoa`.
    let authorization = if server_password.is_empty() {
        None
    } else {
        Some(format!(
            "Basic {}",
            base64_encode_utf8(&format!("opencode:{server_password}"))
        ))
    };
    let timeout_ms = resolve_provider_probe_timeout_ms(
        "opencode",
        OPENCODE_SERVER_PROBE_TIMEOUT_MS,
        environment,
    );
    for path in ["/api/info", "/global/health"] {
        let url = match probe_url(server_url, path) {
            Ok(url) => url,
            Err(error) => return Err(error),
        };
        let request = http_get(url, authorization.clone());
        let (status, content_type, body) =
            match tokio::time::timeout(Duration::from_millis(timeout_ms), request).await {
                Ok(Ok(response)) => response,
                Ok(Err(_cause)) => {
                    return Err(OpenCodeRuntimeError {
                        operation: "probeOpenCodeServer".to_string(),
                        detail: "Couldn't reach the OpenCode server.".to_string(),
                        cause: None,
                    });
                }
                Err(_elapsed) => {
                    return Err(timeout_error(
                        "probeOpenCodeServer",
                        "Timed out while checking the OpenCode server version.".to_string(),
                    ));
                }
            };
        match classify_open_code_probe_response(path, status, content_type.as_deref(), &body) {
            Some(ProbeClassification::Unauthorized) => {
                return Err(timeout_error(
                    "probeOpenCodeServer",
                    "401 Unauthorized: the OpenCode server rejected the password.".to_string(),
                ));
            }
            Some(ProbeClassification::Probbed(found)) => return Ok(*found),
            None => continue,
        }
    }
    Err(timeout_error(
        "probeOpenCodeServer",
        "The server did not identify itself as OpenCode.".to_string(),
    ))
}

/// `probeOpenCodeRuntime` (lines 177–191): server URL wins when non-blank.
pub async fn probe_open_code_runtime(
    run_command: &RunCommandFn,
    http_get: &HttpGetFn,
    binary_path: &str,
    server_url: &str,
    server_password: &str,
    environment: &HashMap<String, String>,
) -> Result<ProbedOpenCode, OpenCodeRuntimeError> {
    if !server_url.trim().is_empty() {
        probe_open_code_server(http_get, server_url, server_password, environment).await
    } else {
        probe_open_code_binary(run_command, binary_path, environment).await
    }
}

/// `makeOpenCodeRuntimeProbe` (lines 195–208): only 2.x is kept (1.x can be
/// upgraded in place while T3 runs, and 2.x converts the shared database).
/// `get` re-probes after a 1.x success or a failure; `refresh` always probes
/// but keeps the last success; `record` seeds the cache.
#[derive(Clone)]
pub struct OpenCodeRuntimeProbeState {
    cached: Arc<Mutex<Option<ProbedOpenCode>>>,
    last_success: Arc<Mutex<Option<ProbedOpenCode>>>,
}

impl OpenCodeRuntimeProbeState {
    pub fn new() -> Self {
        Self {
            cached: Arc::new(Mutex::new(None)),
            last_success: Arc::new(Mutex::new(None)),
        }
    }

    async fn run_probe<F>(&self, probe: F) -> Result<ProbedOpenCode, OpenCodeRuntimeError>
    where
        F: Future<Output = Result<ProbedOpenCode, OpenCodeRuntimeError>>,
    {
        let result = probe.await;
        if let Ok(found) = &result {
            let mut last = self.last_success.lock().await;
            *last = Some(found.clone());
            drop(last);
            // Capacity-1 cache: every successful probe replaces the single
            // slot. Only a v2 entry is kept (TTL infinity); a v1 result
            // evicts any prior v2 entry so the next `get` re-probes.
            let mut cached = self.cached.lock().await;
            *cached = if found.generation == "v2" {
                Some(found.clone())
            } else {
                None
            };
        }
        result
    }

    pub async fn get<F>(&self, probe: F) -> Result<ProbedOpenCode, OpenCodeRuntimeError>
    where
        F: Future<Output = Result<ProbedOpenCode, OpenCodeRuntimeError>>,
    {
        {
            let cached = self.cached.lock().await;
            if let Some(found) = cached.as_ref() {
                let last = self.last_success.lock().await;
                drop(last);
                return Ok(found.clone());
            }
        }
        self.run_probe(probe).await
    }

    pub async fn refresh<F>(&self, probe: F) -> Result<ProbedOpenCode, OpenCodeRuntimeError>
    where
        F: Future<Output = Result<ProbedOpenCode, OpenCodeRuntimeError>>,
    {
        self.run_probe(probe).await
    }

    pub async fn last_success(&self) -> Option<ProbedOpenCode> {
        self.last_success.lock().await.clone()
    }

    pub async fn record(&self, probed_value: ProbedOpenCode) {
        let mut last = self.last_success.lock().await;
        *last = Some(probed_value.clone());
        drop(last);
        // `Cache.set` also replaces the single slot (same eviction rule).
        let mut cached = self.cached.lock().await;
        *cached = if probed_value.generation == "v2" {
            Some(probed_value)
        } else {
            None
        };
    }
}

impl Default for OpenCodeRuntimeProbeState {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    // Recorded bodies from probeResponses.fixture.ts.
    const BODY_2_INFO: &str = "{\"version\":\"2.0.18\",\"pid\":2393556,\"urls\":[\"http://127.0.0.1:48771\"],\"paths\":{\"tmp\":\"/tmp/opencode\"}}";
    const BODY_1_HEALTH: &str = "{\"healthy\":true,\"version\":\"1.18.32\"}";
    const SPA_HTML: &str = "<!doctype html>\n<html lang=\"en\" style=\"background-color: var(--v2-background-bg-deep, #fafafa)\">\n";
    const UNAUTHORIZED_2: &str =
        r#"{"_tag":"UnauthorizedError","message":"Authentication required"}"#;

    const SERVER_URL: &str = "http://127.0.0.1:4096/";

    fn replay(
        responses: &HashMap<&'static str, (u16, Option<&'static str>, &'static str)>,
        password: &str,
        paths: Arc<std::sync::Mutex<Vec<String>>>,
        urls: Option<Arc<std::sync::Mutex<Vec<String>>>>,
    ) -> HttpGetFn {
        let responses = responses.clone();
        let password = password.to_string();
        Arc::new(move |url, authorization| {
            let expected = if password.is_empty() {
                None
            } else {
                Some(format!(
                    "Basic {}",
                    base64_encode_utf8(&format!("opencode:{password}"))
                ))
            };
            if let Some(urls) = &urls {
                urls.lock().expect("urls lock").push(url.clone());
            }
            let path = url
                .split('?')
                .next()
                .unwrap_or(&url)
                .splitn(4, '/')
                .nth(3)
                .map(|rest| format!("/{rest}"))
                .unwrap_or_else(|| "/".to_string());
            paths.lock().expect("paths lock").push(path.clone());
            let recorded = if authorization == expected {
                responses
                    .get(path.as_str())
                    .copied()
                    .unwrap_or(responses["unauthorized"])
            } else {
                responses["unauthorized"]
            };
            let (status, content_type, body) = recorded;
            Box::pin(
                async move { Ok((status, content_type.map(str::to_string), body.to_string())) },
            )
        })
    }

    fn responses_2() -> HashMap<&'static str, (u16, Option<&'static str>, &'static str)> {
        let mut map = HashMap::new();
        map.insert("/api/info", (200, Some("application/json"), BODY_2_INFO));
        map.insert("/global/health", (200, Some("text/html"), SPA_HTML));
        map.insert(
            "unauthorized",
            (401, Some("application/json"), UNAUTHORIZED_2),
        );
        map
    }

    fn responses_1() -> HashMap<&'static str, (u16, Option<&'static str>, &'static str)> {
        let mut map = HashMap::new();
        map.insert("/api/info", (200, Some("text/html"), SPA_HTML));
        map.insert(
            "/global/health",
            (200, Some("application/json"), BODY_1_HEALTH),
        );
        map.insert("unauthorized", (401, None, ""));
        map
    }

    fn no_binary() -> RunCommandFn {
        Arc::new(|_, _, _| Box::pin(async { Err("must not run the local binary".to_string()) }))
    }

    fn probe_server(
        server_url: &str,
        password: &str,
        http: HttpGetFn,
    ) -> impl Future<Output = Result<ProbedOpenCode, OpenCodeRuntimeError>> {
        let env = HashMap::new();
        let run = no_binary();
        let server_url = server_url.to_string();
        let password = password.to_string();
        async move {
            probe_open_code_runtime(&run, &http, "opencode", &server_url, &password, &env).await
        }
    }

    // TS: "classifies the recorded `opencode --version` output of both versions"
    #[test]
    fn classifies_recorded_cli_version_output() {
        assert_eq!(
            classify_open_code_cli_version("1.18.32\n"),
            Some(ProbedOpenCode {
                generation: "v1".to_string(),
                version: "1.18.32".to_string()
            })
        );
        assert_eq!(
            classify_open_code_cli_version("opencode v2.0.18\n"),
            Some(ProbedOpenCode {
                generation: "v2".to_string(),
                version: "2.0.18".to_string()
            })
        );
        assert_eq!(classify_open_code_cli_version("opencode dev build\n"), None);
        // Kilo fork paths classify as v1 regardless of their own version.
        assert!(is_kilo_command_path("/usr/local/bin/kilo"));
        assert!(is_kilo_command_path("C:\\tools\\kilocode.exe"));
        assert!(!is_kilo_command_path("/usr/local/bin/opencode"));
    }

    // TS: "finds 2.x at /api/info without falling through to its HTML /global/health"
    #[tokio::test]
    async fn finds_v2_at_api_info() {
        let paths = Arc::new(std::sync::Mutex::new(Vec::new()));
        let http = replay(&responses_2(), "pw", Arc::clone(&paths), None);
        let probed = probe_server(SERVER_URL, "pw", http).await.expect("v2");
        assert_eq!(
            probed,
            ProbedOpenCode {
                generation: "v2".to_string(),
                version: "2.0.18".to_string()
            }
        );
        assert_eq!(
            paths.lock().expect("lock").clone(),
            ["/api/info".to_string()]
        );
    }

    // TS: "skips the HTML 1.x serves at /api/info and finds it at /global/health"
    #[tokio::test]
    async fn finds_v1_at_global_health() {
        let paths = Arc::new(std::sync::Mutex::new(Vec::new()));
        let http = replay(&responses_1(), "pw", Arc::clone(&paths), None);
        let probed = probe_server(SERVER_URL, "pw", http).await.expect("v1");
        assert_eq!(
            probed,
            ProbedOpenCode {
                generation: "v1".to_string(),
                version: "1.18.32".to_string()
            }
        );
        assert_eq!(
            paths.lock().expect("lock").clone(),
            ["/api/info".to_string(), "/global/health".to_string()]
        );
    }

    // TS: "keeps a server URL's path prefix and query when probing"
    #[tokio::test]
    async fn keeps_url_path_prefix_and_query() {
        let urls = Arc::new(std::sync::Mutex::new(Vec::new()));
        let underlying = replay(
            &responses_1(),
            "pw",
            Arc::new(std::sync::Mutex::new(Vec::new())),
            None,
        );
        let captured = Arc::clone(&urls);
        let http: HttpGetFn = Arc::new(move |url, authorization| {
            let underlying = Arc::clone(&underlying);
            let captured = Arc::clone(&captured);
            Box::pin(async move {
                captured.lock().expect("lock").push(url.clone());
                let rewritten = url.replace("/opencode/", "/");
                underlying(rewritten, authorization).await
            })
        });
        let probed = probe_server("http://proxy:8080/opencode/?route=oc", "pw", http)
            .await
            .expect("v1");
        assert_eq!(probed.generation, "v1");
        assert_eq!(
            urls.lock().expect("lock").clone(),
            [
                "http://proxy:8080/opencode/api/info?route=oc".to_string(),
                "http://proxy:8080/opencode/global/health?route=oc".to_string(),
            ]
        );
    }

    // TS: "reports a rejected password instead of guessing a version"
    #[tokio::test]
    async fn reports_rejected_password() {
        for responses in [responses_1(), responses_2()] {
            let paths = Arc::new(std::sync::Mutex::new(Vec::new()));
            let http = replay(&responses, "pw", Arc::clone(&paths), None);
            let error = probe_server(SERVER_URL, "wrong", http)
                .await
                .expect_err("401");
            assert!(
                error.detail.contains("401 Unauthorized"),
                "{}",
                error.detail
            );
            assert_eq!(
                paths.lock().expect("lock").clone(),
                ["/api/info".to_string()]
            );
        }
    }

    // TS: "sends a non-ASCII password as UTF-8, as both versions expect"
    #[tokio::test]
    async fn sends_non_ascii_password_as_utf8() {
        for (responses, password, generation) in [
            (responses_1(), "pässwörd", "v1"),
            (responses_2(), "pass€word", "v2"),
        ] {
            let paths = Arc::new(std::sync::Mutex::new(Vec::new()));
            let http = replay(&responses, password, paths, None);
            let probed = probe_server(SERVER_URL, password, http)
                .await
                .expect("generation");
            assert_eq!(probed.generation, generation);
        }
    }

    // TS: "does not take other JSON at /api/info for OpenCode 2"
    #[tokio::test]
    async fn rejects_impostor_json_at_api_info() {
        let mut responses = responses_1();
        responses.insert(
            "/api/info",
            (200, Some("application/json"), "{\"version\":\"3.4.1\"}"),
        );
        responses.insert("/global/health", (200, Some("text/html"), SPA_HTML));
        let http = replay(
            &responses,
            "pw",
            Arc::new(std::sync::Mutex::new(Vec::new())),
            None,
        );
        let error = probe_server(SERVER_URL, "pw", http)
            .await
            .expect_err("impostor");
        assert!(
            error.detail.contains("did not identify itself as OpenCode"),
            "{}",
            error.detail
        );
    }

    // TS: "never puts the configured URL or its credentials in an error detail"
    #[tokio::test]
    async fn never_leaks_url_or_credentials_in_errors() {
        let secret = "userinfo-secret";
        let unreachable: HttpGetFn =
            Arc::new(|_url, _auth| Box::pin(async { Err("should not be reached".to_string()) }));
        let refused: HttpGetFn = Arc::new(|url, _auth| {
            Box::pin(async move { Err(format!("connect ECONNREFUSED {url}")) })
        });
        for (server_url, http) in [
            (
                format!("127.0.0.1:4096?token={secret}"),
                Arc::clone(&unreachable),
            ),
            (format!("localhost:4096/{secret}"), Arc::clone(&unreachable)),
            (
                format!("http://user:{secret}@10.0.0.1:4096/?token={secret}"),
                Arc::clone(&refused),
            ),
        ] {
            let error = probe_server(&server_url, secret, http)
                .await
                .expect_err("error");
            assert!(!error.detail.contains(secret), "{}", error.detail);
            assert!(!error.detail.contains(&server_url), "{}", error.detail);
            assert!(!error.detail.contains("10.0.0.1"), "{}", error.detail);
        }
    }

    // TS probeBinary behaviour (via makeOpenCodeRuntimeProbe test below) and
    // isKiloCommandPath rewriting.
    #[tokio::test]
    async fn probe_binary_rewrites_kilo_to_v1() {
        let run_kilo: RunCommandFn = Arc::new(|_path, args, _env| {
            assert_eq!(args, ["--version"]);
            Box::pin(async { Ok("2.5.0\n".to_string()) })
        });
        let env = HashMap::new();
        let probed = probe_open_code_binary(&run_kilo, "/usr/local/bin/kilo", &env)
            .await
            .expect("kilo");
        assert_eq!(probed.generation, "v1");
        assert_eq!(probed.version, "2.5.0");

        let run_unknown: RunCommandFn =
            Arc::new(|_path, _args, _env| Box::pin(async { Ok("no version here\n".to_string()) }));
        let error = probe_open_code_binary(&run_unknown, "opencode", &env)
            .await
            .expect_err("unknown");
        assert!(
            error
                .detail
                .contains("Unable to determine OpenCode version")
        );
    }

    // TS: "remembers a probed 2.x runtime but re-probes 1.x and failures"
    #[tokio::test]
    async fn remembers_v2_but_reprobes_v1_and_failures() {
        let outputs: Arc<std::sync::Mutex<Vec<&'static str>>> =
            Arc::new(std::sync::Mutex::new(vec![
                "",
                "opencode v2.0.18\n",
                "1.18.32\n",
                "1.18.32\n",
            ]));
        let calls = Arc::new(std::sync::Mutex::new(0usize));
        let run: RunCommandFn = {
            let outputs = Arc::clone(&outputs);
            let calls = Arc::clone(&calls);
            Arc::new(move |_path, _args, _env| {
                let outputs = Arc::clone(&outputs);
                let calls = Arc::clone(&calls);
                Box::pin(async move {
                    let index = {
                        let mut guard = calls.lock().expect("calls lock");
                        let value = *guard;
                        *guard += 1;
                        value
                    };
                    let stdout = outputs.lock().expect("outputs lock")[index];
                    if stdout.is_empty() {
                        Err("ENOENT".to_string())
                    } else {
                        Ok(stdout.to_string())
                    }
                })
            })
        };
        let http: HttpGetFn = Arc::new(|_url, _auth| {
            Box::pin(async { Err("local binary must not be probed over HTTP".to_string()) })
        });
        let env = HashMap::new();
        let probe = |run: RunCommandFn, http: HttpGetFn, env: HashMap<String, String>| async move {
            probe_open_code_runtime(&run, &http, "opencode", "", "", &env).await
        };

        let state = OpenCodeRuntimeProbeState::new();
        let first = state
            .get(probe(Arc::clone(&run), Arc::clone(&http), env.clone()))
            .await;
        assert!(first.is_err());
        assert_eq!(state.last_success().await, None);
        assert_eq!(
            state
                .get(probe(Arc::clone(&run), Arc::clone(&http), env.clone()))
                .await
                .expect("v2")
                .generation,
            "v2"
        );
        assert_eq!(
            state
                .get(probe(Arc::clone(&run), Arc::clone(&http), env.clone()))
                .await
                .expect("cached v2")
                .generation,
            "v2"
        );
        assert_eq!(*calls.lock().expect("calls"), 2);
        assert_eq!(
            state
                .refresh(probe(Arc::clone(&run), Arc::clone(&http), env.clone()))
                .await
                .expect("refresh v1")
                .generation,
            "v1"
        );
        assert_eq!(*calls.lock().expect("calls"), 3);
        assert_eq!(
            state
                .get(probe(Arc::clone(&run), Arc::clone(&http), env.clone()))
                .await
                .expect("reprobe v1")
                .generation,
            "v1"
        );
        assert_eq!(*calls.lock().expect("calls"), 4);
    }

    // TS: resolveProviderProbeTimeoutMs behaviour exercised via probe timeouts:
    #[test]
    fn probe_timeout_overrides_only_extend() {
        let mut env = HashMap::new();
        assert_eq!(
            resolve_provider_probe_timeout_ms("opencode", 10_000, &env),
            10_000
        );
        env.insert(
            "ORTRES_OPENCODE_PROBE_TIMEOUT_MS".to_string(),
            "5000".to_string(),
        );
        assert_eq!(
            resolve_provider_probe_timeout_ms("opencode", 10_000, &env),
            10_000,
            "shorter overrides are ignored"
        );
        env.insert(
            "ORTRES_OPENCODE_PROBE_TIMEOUT_MS".to_string(),
            "20000".to_string(),
        );
        assert_eq!(
            resolve_provider_probe_timeout_ms("opencode", 10_000, &env),
            20_000
        );
        env.insert(
            "ORTRES_OPENCODE_PROBE_TIMEOUT_MS".to_string(),
            "9999999999".to_string(),
        );
        assert_eq!(
            resolve_provider_probe_timeout_ms("opencode", 10_000, &env),
            10_000,
            "overflowing overrides are ignored"
        );
    }
}
