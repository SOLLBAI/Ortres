#![allow(dead_code)]
//! HTTP readiness probing, ported from `packages/shared/src/httpReadiness.ts`.

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use serde_json::{Map, Value, json};
use tokio::time::Instant;
use url::Url;

pub const DEFAULT_HTTP_READY_PROBE_TIMEOUT_MS: u64 = 1_000;

/// `describeReadinessCause`.
pub fn describe_readiness_cause(cause: &Value) -> Value {
    let Some(record) = cause.as_object() else {
        return cause.clone();
    };
    let is_error = record.get("stack").is_some_and(Value::is_string);
    if is_error {
        let mut out = Map::new();
        if let Some(tag) = record.get("_tag").and_then(Value::as_str) {
            out.insert("_tag".to_owned(), Value::String(tag.to_owned()));
        } else if let Some(name) = record.get("name").and_then(Value::as_str) {
            out.insert("name".to_owned(), Value::String(name.to_owned()));
        }
        if let Some(message) = record.get("message").and_then(Value::as_str) {
            out.insert("message".to_owned(), Value::String(message.to_owned()));
        }
        if let Some(nested) = record.get("cause") {
            out.insert("cause".to_owned(), describe_readiness_cause(nested));
        }
        return Value::Object(out);
    }
    let mut out = Map::new();
    if let Some(tag) = record.get("_tag").and_then(Value::as_str) {
        out.insert("_tag".to_owned(), Value::String(tag.to_owned()));
    }
    if let Some(message) = record.get("message").and_then(Value::as_str) {
        out.insert("message".to_owned(), Value::String(message.to_owned()));
    }
    if let Some(reason) = record.get("reason") {
        out.insert("reason".to_owned(), describe_readiness_cause(reason));
    }
    if let Some(nested) = record.get("cause") {
        out.insert("cause".to_owned(), describe_readiness_cause(nested));
    }
    Value::Object(out)
}

fn decode_chunked(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut index = 0usize;
    loop {
        let line_end = bytes
            .get(index..)?
            .windows(2)
            .position(|window| window == b"\r\n")?
            + index;
        let line = std::str::from_utf8(bytes.get(index..line_end)?).ok()?;
        let size = usize::from_str_radix(line.split(';').next()?.trim(), 16).ok()?;
        index = line_end + 2;
        if size == 0 {
            return Some(out);
        }
        out.extend_from_slice(bytes.get(index..index + size)?);
        index += size;
        if bytes.get(index..index + 2) != Some(b"\r\n") {
            return None;
        }
        index += 2;
    }
}

fn http_get(url: &Url, timeout_ms: u64) -> Result<(u16, String), Value> {
    if url.scheme() != "http" {
        return Err(Value::String(url.scheme().to_owned()));
    }
    let host = url.host_str().ok_or(Value::Null)?;
    let port = url.port_or_known_default().unwrap_or(80);
    let timeout = Duration::from_millis(timeout_ms.max(1));
    let addresses: Vec<_> = (host, port)
        .to_socket_addrs()
        .map_err(|error| Value::String(error.to_string()))?
        .collect();
    let mut stream = None;
    let mut last_error = Value::Null;
    for address in addresses {
        match TcpStream::connect_timeout(&address, timeout) {
            Ok(connected) => {
                stream = Some(connected);
                break;
            }
            Err(error) => last_error = Value::String(error.to_string()),
        }
    }
    let mut stream = stream.ok_or(last_error)?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    let mut target = url.path().to_owned();
    if target.is_empty() {
        target.push('/');
    }
    if let Some(query) = url.query() {
        target.push('?');
        target.push_str(query);
    }
    let host_header = match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    };
    let request = format!(
        "GET {target} HTTP/1.1\r\nHost: {host_header}\r\nConnection: close\r\nAccept: */*\r\n\r\n"
    );
    stream
        .write_all(request.as_bytes())
        .map_err(|error| Value::String(error.to_string()))?;
    let mut bytes = Vec::new();
    stream
        .read_to_end(&mut bytes)
        .map_err(|error| Value::String(error.to_string()))?;
    let header_end = bytes
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .ok_or(Value::Null)?;
    let head = std::str::from_utf8(bytes.get(..header_end).unwrap_or(&[]))
        .map_err(|error| Value::String(error.to_string()))?;
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split(' ').nth(1))
        .and_then(|status| status.parse::<u16>().ok())
        .ok_or(Value::Null)?;
    let body_bytes = bytes.get(header_end + 4..).unwrap_or(&[]);
    let chunked = head.lines().any(|line| {
        line.to_ascii_lowercase().starts_with("transfer-encoding:")
            && line.to_ascii_lowercase().contains("chunked")
    });
    let body = if chunked {
        decode_chunked(body_bytes).unwrap_or_default()
    } else {
        body_bytes.to_vec()
    };
    Ok((status, String::from_utf8_lossy(&body).into_owned()))
}

fn readiness_failure<E, M>(
    make_error: &M,
    request_url: &str,
    probe_timeout_ms: u64,
    attempt: u64,
    cause: Value,
) -> E
where
    M: Fn(&str, u64, u64, &Value) -> E,
{
    make_error(request_url, probe_timeout_ms, attempt, &cause)
}

fn overall_timeout_cause(base_url: &str, timeout_ms: u64, last_failure: &Value) -> Value {
    json!({
        "kind": "overall-timeout",
        "baseUrl": base_url,
        "timeoutMs": timeout_ms,
        "lastFailure": last_failure,
    })
}

/// `waitForHttpReady`.
pub async fn wait_for_http_ready<E, F, M>(
    base_url: &str,
    path: Option<&str>,
    timeout_ms: Option<u64>,
    interval_ms: Option<u64>,
    probe_timeout_ms: Option<u64>,
    accept: Option<F>,
    make_error: M,
) -> Result<(), E>
where
    F: Fn(&str) -> bool,
    M: Fn(&str, u64, u64, &Value) -> E,
{
    let timeout_ms = timeout_ms.unwrap_or(30_000);
    let interval_ms = interval_ms.unwrap_or(100);
    let probe_timeout_ms = probe_timeout_ms.unwrap_or(DEFAULT_HTTP_READY_PROBE_TIMEOUT_MS);
    let request_url = match Url::parse(base_url).and_then(|base| base.join(path.unwrap_or("/"))) {
        Ok(url) => url.to_string(),
        Err(error) => {
            return Err(readiness_failure(
                &make_error,
                base_url,
                probe_timeout_ms,
                0,
                Value::String(error.to_string()),
            ));
        }
    };
    let parsed_url = match Url::parse(&request_url) {
        Ok(url) => url,
        Err(error) => {
            return Err(readiness_failure(
                &make_error,
                &request_url,
                probe_timeout_ms,
                0,
                Value::String(error.to_string()),
            ));
        }
    };

    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    let mut attempt: u64 = 0;
    let mut last_failure = Value::Null;
    let overall = |attempt: u64, last_failure: &Value| {
        readiness_failure(
            &make_error,
            &request_url,
            probe_timeout_ms,
            attempt,
            overall_timeout_cause(base_url, timeout_ms, last_failure),
        )
    };

    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(overall(attempt, &last_failure));
        }
        attempt += 1;
        let probe_limit = Duration::from_millis(probe_timeout_ms).min(remaining);
        let probe_overall_limited = probe_limit < Duration::from_millis(probe_timeout_ms);
        let url_for_probe = parsed_url.clone();
        let joined =
            tokio::task::spawn_blocking(move || http_get(&url_for_probe, probe_timeout_ms));
        let outcome = tokio::time::timeout(probe_limit, joined).await;
        let failure_cause = match outcome {
            Err(_) if probe_overall_limited => {
                return Err(overall(attempt, &last_failure));
            }
            Err(_) => json!({
                "kind": "probe-timeout",
                "attempt": attempt,
                "probeTimeoutMs": probe_timeout_ms,
            }),
            Ok(Err(error)) => Value::String(error.to_string()),
            Ok(Ok(Err(cause))) => cause,
            Ok(Ok(Ok((status, body)))) => {
                if (200..300).contains(&status)
                    && accept.as_ref().is_none_or(|accept| accept(&body))
                {
                    return Ok(());
                }
                if !(200..300).contains(&status) {
                    Value::from(status)
                } else {
                    json!({"kind": "response-not-accepted", "attempt": attempt})
                }
            }
        };
        let described = describe_readiness_cause(&failure_cause);
        last_failure = json!({"attempt": attempt, "cause": described});
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(overall(attempt, &last_failure));
        }
        let pause = Duration::from_millis(interval_ms).min(remaining);
        tokio::time::sleep(pause).await;
        if Instant::now() >= deadline {
            return Err(overall(attempt, &last_failure));
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    #[derive(Debug, PartialEq)]
    struct TestError {
        request_url: String,
        probe_timeout_ms: u64,
        attempt: u64,
        cause: Value,
    }

    struct TestServer {
        base_url: String,
        requests: Arc<AtomicUsize>,
        stop: Arc<AtomicBool>,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    impl TestServer {
        fn start<F>(respond: F) -> Self
        where
            F: Fn(usize) -> (u16, String) + Send + Sync + 'static,
        {
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
            let address = listener.local_addr().expect("addr");
            let requests = Arc::new(AtomicUsize::new(0));
            let stop = Arc::new(AtomicBool::new(false));
            let requests_for_thread = Arc::clone(&requests);
            let stop_for_thread = Arc::clone(&stop);
            listener.set_nonblocking(true).expect("nonblocking");
            let respond: Arc<dyn Fn(usize) -> (u16, String) + Send + Sync> = Arc::new(respond);
            let handle = std::thread::spawn(move || {
                while !stop_for_thread.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let number = requests_for_thread.fetch_add(1, Ordering::SeqCst) + 1;
                            let respond = Arc::clone(&respond);
                            std::thread::spawn(move || {
                                let (status, body) = respond(number);
                                let mut buffer = [0u8; 1024];
                                let _ = stream.read(&mut buffer);
                                if status == 0 {
                                    return;
                                }
                                let response = format!(
                                    "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                    body.len()
                                );
                                let _ = stream.write_all(response.as_bytes());
                            });
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(2));
                        }
                        Err(_) => break,
                    }
                }
            });
            Self {
                base_url: format!("http://{address}"),
                requests,
                stop,
                handle: Some(handle),
            }
        }

        fn requests(&self) -> usize {
            self.requests.load(Ordering::SeqCst)
        }
    }

    impl Drop for TestServer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }

    fn make_error(
        request_url: &str,
        probe_timeout_ms: u64,
        attempt: u64,
        cause: &Value,
    ) -> TestError {
        TestError {
            request_url: request_url.to_owned(),
            probe_timeout_ms,
            attempt,
            cause: cause.clone(),
        }
    }

    #[test]
    fn default_probe_timeout_constant() {
        assert_eq!(DEFAULT_HTTP_READY_PROBE_TIMEOUT_MS, 1_000);
    }

    #[test]
    fn describes_error_and_record_causes_recursively() {
        assert_eq!(describe_readiness_cause(&json!("plain")), json!("plain"));
        assert_eq!(describe_readiness_cause(&Value::Null), Value::Null);
        assert_eq!(
            describe_readiness_cause(&json!({
                "name": "Error",
                "message": "outer",
                "stack": "trace",
                "cause": {"name": "TypeError", "message": "inner", "stack": "trace"}
            })),
            json!({
                "name": "Error",
                "message": "outer",
                "cause": {"name": "TypeError", "message": "inner"}
            })
        );
        assert_eq!(
            describe_readiness_cause(&json!({
                "_tag": "HttpClientError",
                "name": "Ignored",
                "message": "failed",
                "reason": {"_tag": "Reason", "message": "why", "extra": 1},
                "cause": "nested",
                "ignored": true
            })),
            json!({
                "_tag": "HttpClientError",
                "message": "failed",
                "reason": {"_tag": "Reason", "message": "why"},
                "cause": "nested"
            })
        );
        assert_eq!(
            describe_readiness_cause(&json!({"message": "no tag"})),
            json!({"message": "no tag"})
        );
    }

    #[tokio::test]
    async fn succeeds_on_an_accepted_two_xx_response() {
        let server = TestServer::start(|_| (200, "ready".to_owned()));
        let result: Result<(), TestError> = wait_for_http_ready(
            &server.base_url,
            Some("/health"),
            Some(500),
            Some(10),
            Some(100),
            Some(|body: &str| body == "ready"),
            make_error,
        )
        .await;
        assert_eq!(result, Ok(()));
        assert_eq!(server.requests(), 1);
    }

    #[tokio::test]
    async fn retries_after_a_non_two_xx_response() {
        let server = TestServer::start(|number| {
            if number == 1 {
                (503, "starting".to_owned())
            } else {
                (200, "ok".to_owned())
            }
        });
        let result: Result<(), TestError> = wait_for_http_ready(
            &server.base_url,
            None,
            Some(1_000),
            Some(5),
            Some(100),
            None::<fn(&str) -> bool>,
            make_error,
        )
        .await;
        assert_eq!(result, Ok(()));
        assert_eq!(server.requests(), 2);
    }

    #[tokio::test]
    async fn rejects_a_body_the_accept_check_refuses_until_the_overall_timeout() {
        let server = TestServer::start(|_| (200, "starting".to_owned()));
        let result: Result<(), TestError> = wait_for_http_ready(
            &server.base_url,
            Some("/health"),
            Some(1_000),
            Some(10),
            Some(900),
            Some(|_: &str| false),
            make_error,
        )
        .await;
        let error = result.expect_err("expected overall timeout");
        assert_eq!(error.request_url, format!("{}/health", server.base_url));
        assert_eq!(error.probe_timeout_ms, 900);
        assert_eq!(error.cause["kind"], "overall-timeout");
        assert_eq!(error.cause["baseUrl"], server.base_url);
        assert_eq!(error.cause["timeoutMs"], 1_000);
        // The overall timeout can cut the final probe short before its failure is recorded, so the
        // last recorded failure may be the previous attempt.
        let last_attempt = error.cause["lastFailure"]["attempt"].as_u64();
        assert!(
            last_attempt == Some(error.attempt) || last_attempt == Some(error.attempt - 1),
            "last failure attempt {last_attempt:?} vs error attempt {}",
            error.attempt
        );
        assert_eq!(error.cause["lastFailure"]["cause"], json!({}));
    }

    #[tokio::test]
    async fn probe_timeout_is_reported_and_retried_until_the_overall_timeout() {
        let server = TestServer::start(|_| {
            std::thread::sleep(Duration::from_millis(100));
            (200, "late".to_owned())
        });
        let result: Result<(), TestError> = wait_for_http_ready(
            &server.base_url,
            None,
            Some(500),
            Some(5),
            Some(8),
            None::<fn(&str) -> bool>,
            make_error,
        )
        .await;
        let error = result.expect_err("expected overall timeout");
        assert_eq!(error.probe_timeout_ms, 8);
        assert_eq!(error.cause["kind"], "overall-timeout");
        // The last attempt is usually cut off by the probe timeout, but on a busy runner the
        // socket can fail first (for example EAGAIN), so either cause is fine here.
        let last_cause = &error.cause["lastFailure"]["cause"];
        assert!(
            *last_cause == json!({}) || last_cause.is_string(),
            "unexpected last failure cause: {last_cause}"
        );
        // When the overall timeout cuts a probe short, the error counts that attempt while the
        // last recorded failure is still the one before it.
        let last_attempt = error.cause["lastFailure"]["attempt"].as_u64();
        assert!(
            last_attempt == Some(error.attempt) || last_attempt == Some(error.attempt - 1),
            "last failure attempt {last_attempt:?} vs error attempt {}",
            error.attempt
        );
    }

    #[tokio::test]
    async fn connection_failures_are_retried_until_the_overall_timeout() {
        let server = TestServer::start(|_| (0, String::new()));
        let result: Result<(), TestError> = wait_for_http_ready(
            &server.base_url,
            None,
            Some(500),
            Some(5),
            Some(400),
            None::<fn(&str) -> bool>,
            make_error,
        )
        .await;
        let error = result.expect_err("expected overall timeout");
        assert_eq!(error.cause["kind"], "overall-timeout");
        // On a busy runner the overall timeout can cut a probe short, as in the test above.
        let last_attempt = error.cause["lastFailure"]["attempt"].as_u64();
        assert!(
            last_attempt == Some(error.attempt) || last_attempt == Some(error.attempt - 1),
            "last failure attempt {last_attempt:?} vs error attempt {}",
            error.attempt
        );
        assert!(error.cause["lastFailure"]["cause"].is_null());
    }
}
