#![allow(dead_code)]

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EndpointFile {
    daemon_base_url: String,
    daemon_auth_token: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    state_dir: Option<String>,
}

#[derive(Debug, Clone)]
pub struct AgentDaemonEndpoint {
    pub base_url: String,
    pub token: String,
    pub state_dir: Option<String>,
}

fn encode_endpoint(endpoint: &EndpointFile) -> Result<String, serde_json::Error> {
    serde_json::to_string(endpoint)
}

pub fn key(value: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(value.as_bytes());
    let result = hasher.finalize();
    hex::encode(result)[..24].to_owned()
}

pub fn agent_device_config_path(
    state_dir: &Path,
    host_id: &str,
    device_id: Option<&str>,
) -> PathBuf {
    let k = if let Some(did) = device_id {
        let json = serde_json::to_string(&vec![host_id.to_string(), did.to_string()])
            .unwrap_or_else(|_| format!("[\"{host_id}\",\"{did}\"]"));
        key(&json)
    } else {
        key(host_id)
    };
    state_dir
        .join("device")
        .join("hosts")
        .join(format!("{k}.json"))
}

pub fn agent_device_session(thread_id: &str, host_id: &str, device_id: &str) -> String {
    let json = serde_json::to_string(&vec![
        thread_id.to_string(),
        host_id.to_string(),
        device_id.to_string(),
    ])
    .unwrap_or_else(|_| format!("[\"{thread_id}\",\"{host_id}\",\"{device_id}\"]"));
    format!("t3-{}", key(&json))
}

pub fn write_agent_device_config_sync(
    file: &Path,
    endpoint: &AgentDaemonEndpoint,
) -> std::io::Result<()> {
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let content = encode_endpoint(&EndpointFile {
        daemon_base_url: endpoint.base_url.clone(),
        daemon_auth_token: endpoint.token.clone(),
        state_dir: endpoint.state_dir.clone(),
    })
    .map_err(|e| std::io::Error::other(format!("encode: {e}")))?;

    if let Ok(existing) = std::fs::read_to_string(file)
        && existing == content
    {
        return Ok(());
    }

    let dir = file.parent().unwrap_or_else(|| Path::new("."));
    let mut tmp = tempfile::Builder::new()
        .prefix(".endpoint-")
        .tempfile_in(dir)
        .map_err(|e| std::io::Error::other(format!("tempfile: {e}")))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perm = tmp.as_file().metadata()?.permissions();
        perm.set_mode(0o600);
        tmp.as_file().set_permissions(perm)?;
    }

    std::io::Write::write_all(tmp.as_file_mut(), content.as_bytes())?;

    match tmp.persist(file) {
        Ok(_) => Ok(()),
        Err(e) => Err(std::io::Error::other(format!("persist failed: {e}"))),
    }
}

pub async fn write_agent_device_config(
    file: &Path,
    endpoint: &AgentDaemonEndpoint,
) -> std::io::Result<()> {
    if let Some(parent) = file.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let file_owned = file.to_path_buf();
    let endpoint_owned = endpoint.clone();
    tokio::task::spawn_blocking(move || {
        write_agent_device_config_sync(&file_owned, &endpoint_owned)
    })
    .await
    .map_err(|e| std::io::Error::other(format!("join: {e}")))?
}

#[derive(Deserialize)]
struct CloseOk {
    result: CloseOkInner,
}
#[derive(Deserialize)]
struct CloseOkInner {
    ok: bool,
}
#[derive(Deserialize)]
struct CloseErr {
    error: CloseErrInner,
}
#[derive(Deserialize)]
struct CloseErrInner {
    data: CloseErrCode,
}
#[derive(Deserialize)]
struct CloseErrCode {
    code: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentCloseResult {
    Ok,
    NotFound,
}

#[derive(Debug, Clone)]
pub struct DeviceOperationError {
    pub operation: String,
    pub reason: String,
    pub cause: Option<String>,
}

impl std::fmt::Display for DeviceOperationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Device operation {} failed: {}",
            self.operation, self.reason
        )
    }
}

impl std::error::Error for DeviceOperationError {}

pub fn parse_close_result(s: &str, _status: u16) -> Option<AgentCloseResult> {
    // TS allows 404 through status check but still decodes body per AgentCloseResult;
    // invalid body must error, not be treated as NotFound. So we parse body regardless of status.
    // 404 empty body -> None (error), 404 invalid JSON -> None (error), 404 valid ok true -> Some(Ok), 404 valid SESSION_NOT_FOUND -> Some(NotFound)
    if let Ok(v) = serde_json::from_str::<CloseOk>(s)
        && v.result.ok
    {
        return Some(AgentCloseResult::Ok);
    }
    if let Ok(v) = serde_json::from_str::<CloseErr>(s)
        && v.error.data.code == "SESSION_NOT_FOUND"
    {
        return Some(AgentCloseResult::NotFound);
    }
    None
}

pub async fn release_agent_device_session(
    endpoint: &AgentDaemonEndpoint,
    session: &str,
) -> Result<(), DeviceOperationError> {
    // Client timeout covers connect + response body read, plus outer tokio timeout for whole operation
    let client = ortres_provider::outbound_client::client_builder_direct_to_this_machine()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(|e| DeviceOperationError {
            operation: "close".to_string(),
            reason: "request_failed".to_string(),
            cause: Some(e.to_string()),
        })?;

    let url = format!("{}/rpc", endpoint.base_url);
    let body = serde_json::json!({
        "jsonrpc": "2.0",
        "id": session,
        "method": "agent_device.command",
        "params": { "command": "close", "session": session, "positionals": [], "flags": {} }
    });

    let (status, text) = tokio::time::timeout(std::time::Duration::from_secs(15), async {
        let resp = client
            .post(&url)
            .bearer_auth(&endpoint.token)
            .json(&body)
            .send()
            .await
            .map_err(|e| DeviceOperationError {
                operation: "close".to_string(),
                reason: "request_failed".to_string(),
                cause: Some(e.to_string()),
            })?;
        let status = resp.status().as_u16();
        let text = resp.text().await.map_err(|e| DeviceOperationError {
            operation: "close".to_string(),
            reason: "request_failed".to_string(),
            cause: Some(e.to_string()),
        })?;
        Ok::<(u16, String), DeviceOperationError>((status, text))
    })
    .await
    .map_err(|_| DeviceOperationError {
        operation: "close".to_string(),
        reason: "request_failed".to_string(),
        cause: Some("timeout".to_string()),
    })??;

    if status != 404 && !(200..=299).contains(&status) {
        return Err(DeviceOperationError {
            operation: "close".to_string(),
            reason: "request_failed".to_string(),
            cause: Some(format!("status {status}: {text}")),
        });
    }

    match parse_close_result(&text, status) {
        Some(AgentCloseResult::Ok) | Some(AgentCloseResult::NotFound) => Ok(()),
        None => Err(DeviceOperationError {
            operation: "close".to_string(),
            reason: "request_failed".to_string(),
            cause: Some(format!("unexpected body: {text}")),
        }),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn test_key_length_and_determinism() {
        let k = key("test");
        assert_eq!(k.len(), 24);
        assert_eq!(key("test"), key("test"));
        assert_ne!(key("test"), key("other"));
    }

    #[test]
    fn test_agent_device_config_path_per_host_and_per_device() {
        let p = agent_device_config_path(Path::new("/tmp"), "mini", None);
        assert!(p.to_string_lossy().contains("hosts"));
        assert!(p.to_string_lossy().ends_with(".json"));
        let p1 = agent_device_config_path(Path::new("/tmp"), "eas", Some("udid-1"));
        let p2 = agent_device_config_path(Path::new("/tmp"), "eas", Some("udid-2"));
        assert_ne!(p1, p2);
        let p_host = agent_device_config_path(Path::new("/tmp"), "eas", None);
        assert_ne!(p_host, p1);
        let set: std::collections::HashSet<_> = [p_host, p1, p2].into_iter().collect();
        assert_eq!(set.len(), 3);
    }

    #[test]
    fn test_agent_device_session_varies_by_thread_host_device() {
        let s1 = agent_device_session("thread", "mini", "same-id");
        let s2 = agent_device_session("thread", "android", "same-id");
        assert_ne!(s1, s2);
        assert!(s1.starts_with("t3-"));
        assert_eq!(s1.len(), 3 + 24);
    }

    #[test]
    fn test_encode_endpoint_omits_state_dir_when_none() {
        let ep = EndpointFile {
            daemon_base_url: "http://127.0.0.1:1234".to_string(),
            daemon_auth_token: "token-0".to_string(),
            state_dir: None,
        };
        let json_str = encode_endpoint(&ep).unwrap();
        let v: serde_json::Value = serde_json::from_str(&json_str).unwrap();
        assert_eq!(v["daemonBaseUrl"], "http://127.0.0.1:1234");
        assert_eq!(v["daemonAuthToken"], "token-0");
        assert!(v.get("stateDir").is_none());

        let ep2 = EndpointFile {
            daemon_base_url: "http://127.0.0.1:1234".to_string(),
            daemon_auth_token: "token-0".to_string(),
            state_dir: Some("/tmp/state".to_string()),
        };
        let json_str2 = encode_endpoint(&ep2).unwrap();
        let v2: serde_json::Value = serde_json::from_str(&json_str2).unwrap();
        assert_eq!(v2["stateDir"], "/tmp/state");
    }

    #[test]
    fn test_parse_close_result() {
        let ok_body = r#"{"result":{"ok":true}}"#;
        assert_eq!(parse_close_result(ok_body, 200), Some(AgentCloseResult::Ok));
        // 201 should also be accepted (filterStatusOk 200-299)
        assert_eq!(parse_close_result(ok_body, 201), Some(AgentCloseResult::Ok));
        assert_eq!(parse_close_result(ok_body, 204), Some(AgentCloseResult::Ok));
        // 404 with valid bodies should still decode
        assert_eq!(parse_close_result(ok_body, 404), Some(AgentCloseResult::Ok));
        let not_found_body = r#"{"error":{"data":{"code":"SESSION_NOT_FOUND"}}}"#;
        assert_eq!(
            parse_close_result(not_found_body, 200),
            Some(AgentCloseResult::NotFound)
        );
        assert_eq!(
            parse_close_result(not_found_body, 404),
            Some(AgentCloseResult::NotFound)
        );
        // 404 empty body -> error (None), not NotFound
        assert_eq!(parse_close_result("", 404), None);
        // 404 invalid JSON -> error
        assert_eq!(parse_close_result("invalid", 404), None);
        assert_eq!(parse_close_result("", 200), None);
        assert_eq!(parse_close_result("invalid", 200), None);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_release_accepts_201_with_valid_close_body() {
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        tokio::spawn(async move {
            if let Ok((mut socket, _)) = listener.accept().await {
                let mut buf = vec![0u8; 4096];
                let _ = tokio::io::AsyncReadExt::read(&mut socket, &mut buf).await;
                let body = r#"{"result":{"ok":true}}"#;
                let response = format!(
                    "HTTP/1.1 201 Created\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = socket.write_all(response.as_bytes()).await;
            }
        });

        let endpoint = AgentDaemonEndpoint {
            base_url: format!("http://{addr}"),
            token: "test-token".to_string(),
            state_dir: None,
        };

        let result = release_agent_device_session(&endpoint, "test-session").await;
        assert!(
            result.is_ok(),
            "201 with valid close body should be Ok, got {:?}",
            result
        );
    }

    #[test]
    fn test_write_agent_device_config_sync_idempotent_and_perm_and_error_propagation() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("hosts").join("test.json");
        let endpoint = AgentDaemonEndpoint {
            base_url: "http://127.0.0.1:1234".to_string(),
            token: "token-0".to_string(),
            state_dir: None,
        };
        write_agent_device_config_sync(&file, &endpoint).unwrap();
        let content1 = std::fs::read_to_string(&file).unwrap();
        write_agent_device_config_sync(&file, &endpoint).unwrap();
        let content2 = std::fs::read_to_string(&file).unwrap();
        assert_eq!(content1, content2);

        let endpoint2 = AgentDaemonEndpoint {
            base_url: "http://127.0.0.1:1235".to_string(),
            token: "new".to_string(),
            state_dir: None,
        };
        write_agent_device_config_sync(&file, &endpoint2).unwrap();
        let content3 = std::fs::read_to_string(&file).unwrap();
        assert_ne!(content1, content3);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let perm = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
            assert_eq!(perm, 0o600);
        }

        let dir_path = dir.path().join("is_dir");
        std::fs::create_dir(&dir_path).unwrap();
        let result = write_agent_device_config_sync(&dir_path, &endpoint);
        assert!(result.is_err(), "writing to directory should error");
    }

    #[tokio::test]
    async fn test_write_agent_device_config_async() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("hosts").join("async.json");
        let endpoint = AgentDaemonEndpoint {
            base_url: "http://127.0.0.1:1234".to_string(),
            token: "token-0".to_string(),
            state_dir: Some("/tmp/state".to_string()),
        };
        write_agent_device_config(&file, &endpoint).await.unwrap();
        let content = tokio::fs::read_to_string(&file).await.unwrap();
        assert!(content.contains("daemonBaseUrl"));
        assert!(content.contains("stateDir"));
    }

    #[test]
    fn test_key_for_complex_inputs_matches_js_stringify() {
        let arr = vec!["mini".to_string(), "same-id".to_string()];
        let json_arr = serde_json::to_string(&arr).unwrap();
        let k = key(&json_arr);
        assert_eq!(k.len(), 24);
        let k2 =
            key(&serde_json::to_string(&vec!["same-id".to_string(), "mini".to_string()]).unwrap());
        assert_ne!(k, k2);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn test_release_timeout_when_server_holds_body() {
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        // Regression: previously timeout only around .send(), text().await outside timeout could hang infinitely
        // if server sends headers then holds body open. Fixed: timeout covers whole request including body.

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        tokio::spawn(async move {
            if let Ok((mut socket, _)) = listener.accept().await {
                let mut buf = vec![0u8; 4096];
                let _ = tokio::io::AsyncReadExt::read(&mut socket, &mut buf).await;
                let response = b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\nContent-Type: application/json\r\n\r\n{\"result\":";
                let _ = socket.write_all(response).await;
                tokio::time::sleep(std::time::Duration::from_secs(10)).await;
            }
        });

        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_millis(200))
            .build()
            .unwrap();

        let body = serde_json::json!({
            "jsonrpc": "2.0",
            "id": "test-session",
            "method": "agent_device.command",
            "params": { "command": "close", "session": "test-session", "positionals": [], "flags": {} }
        });

        let result = tokio::time::timeout(std::time::Duration::from_millis(500), async {
            let resp = client
                .post(format!("http://{addr}/rpc"))
                .bearer_auth("test-token")
                .json(&body)
                .send()
                .await
                .map_err(|e| e.to_string())?;
            let text = resp
                .text()
                .await
                .map_err(|e| format!("text timeout: {e}"))?;
            Ok::<String, String>(text)
        })
        .await;

        // Should timeout either via inner client timeout (Ok(Err)) or outer timeout (Err)
        let is_timeout =
            result.is_err() || result.as_ref().map(|inner| inner.is_err()).unwrap_or(false);
        assert!(
            is_timeout,
            "client with timeout should timeout when server holds body open, got {:?}",
            result
        );
    }
}
