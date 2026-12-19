#![allow(dead_code, clippy::result_large_err)]

//! Port of `apps/server/src/process/windowsTcpListeners.ts`.

use ortres_shared::js_text::{is_js_space, js_trim};
use ortres_shared::preview::LSOF_LOCAL_HOST_TOKENS;

use crate::process_runner::{ProcessRunError, ProcessRunInput, ProcessRunOutput, ProcessRunner};

const NETSTAT_TIMEOUT: &str = "5 seconds";
/// `netstat -ano` lists every connection, not just listeners; ~80 bytes per row, sized for ~200k rows.
const NETSTAT_MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsTcpListener {
    pub port: u16,
    pub pid: Option<u32>,
}

fn split_js_whitespace(text: &str) -> Vec<&str> {
    let mut fields = Vec::new();
    let mut start = None;
    for (index, character) in text.char_indices() {
        if is_js_space(character) {
            if let Some(field_start) = start.take() {
                fields.push(&text[field_start..index]);
            }
        } else if start.is_none() {
            start = Some(index);
        }
    }
    if let Some(field_start) = start {
        fields.push(&text[field_start..]);
    }
    fields
}

fn parse_positive_integer(text: &str) -> Option<u64> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse::<u64>().ok()
}

fn parse_windows_tcp_listener_line(line: &str) -> Option<WindowsTcpListener> {
    // Foreign port `:0` identifies a listening TCP socket regardless of Windows locale.
    let trimmed = js_trim(line);
    let fields = split_js_whitespace(trimmed);
    if fields.len() < 4 || fields[0].to_uppercase() != "TCP" {
        return None;
    }
    let local_endpoint = fields[1];
    let foreign_endpoint = fields[2];
    if !foreign_endpoint.ends_with(":0") {
        return None;
    }
    let last_colon = local_endpoint.rfind(':')?;
    if last_colon == 0 {
        return None;
    }
    let host = &local_endpoint[..last_colon];
    if !LSOF_LOCAL_HOST_TOKENS.contains(&host) && host != "::" {
        return None;
    }
    let port = parse_positive_integer(&local_endpoint[last_colon + 1..])?;
    if port == 0 || port >= 65536 {
        return None;
    }
    let pid = fields
        .last()
        .and_then(|field| parse_positive_integer(field))
        .filter(|pid| *pid > 0)
        .and_then(|pid| u32::try_from(pid).ok());
    Some(WindowsTcpListener {
        port: u16::try_from(port).ok()?,
        pid,
    })
}

fn parse_windows_tcp_listeners(raw: &str) -> Vec<WindowsTcpListener> {
    raw.split('\n')
        .filter_map(|line| parse_windows_tcp_listener_line(line.strip_suffix('\r').unwrap_or(line)))
        .collect()
}

fn exited_with_error(result: &ProcessRunOutput) -> bool {
    result.code.is_some() && result.code != Some(0)
}

fn netstat_input(netstat_command: &str, protocol: &str) -> ProcessRunInput {
    ProcessRunInput {
        command: netstat_command.to_string(),
        args: vec!["-ano".to_string(), "-p".to_string(), protocol.to_string()],
        cwd: None,
        spawn_cwd: None,
        timeout: Some(NETSTAT_TIMEOUT.to_string()),
        env: None,
        stdin: None,
        on_stdout_chunk: None,
        on_spawn: None,
        max_output_bytes: Some(NETSTAT_MAX_OUTPUT_BYTES),
        output_mode: None,
        truncated_marker: None,
        timeout_behavior: None,
    }
}

/// Resolves to `Ok(None)` when either query exits nonzero.
pub async fn query_windows_tcp_listeners(
    process_runner: &ProcessRunner,
    netstat_command: &str,
) -> Result<Option<Vec<WindowsTcpListener>>, ProcessRunError> {
    let tcp4 = process_runner.run(netstat_input(netstat_command, "tcp"));
    let tcp6 = process_runner.run(netstat_input(netstat_command, "tcpv6"));
    let (tcp4, tcp6) = tokio::join!(tcp4, tcp6);
    let tcp4 = tcp4?;
    let tcp6 = tcp6?;
    // One failed query leaves a partial snapshot that could hide another process sharing a
    // port across IPv4/IPv6.
    if exited_with_error(&tcp4) || exited_with_error(&tcp6) {
        return Ok(None);
    }
    Ok(Some(parse_windows_tcp_listeners(&format!(
        "{}\n{}",
        tcp4.stdout, tcp6.stdout
    ))))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    use futures::future::BoxFuture;
    use futures::stream::{BoxStream, StreamExt};
    use serde_json::Value;

    use super::*;
    use crate::process_runner::{ChildProcessHandle, ChildProcessSpawner};

    struct FakeHandle {
        stdout: Vec<u8>,
        exit_code: i32,
    }

    impl ChildProcessHandle for FakeHandle {
        fn stdout(&self) -> BoxStream<'static, Result<Vec<u8>, Value>> {
            futures::stream::iter(vec![Ok(self.stdout.clone())]).boxed()
        }

        fn stderr(&self) -> BoxStream<'static, Result<Vec<u8>, Value>> {
            futures::stream::empty().boxed()
        }

        fn write_stdin(&self, _input: Vec<u8>) -> BoxFuture<'static, Result<(), Value>> {
            Box::pin(async { Ok(()) })
        }

        fn exit_code(&self) -> BoxFuture<'static, Result<i32, Value>> {
            let exit_code = self.exit_code;
            Box::pin(async move { Ok(exit_code) })
        }
    }

    struct FakeSpawner {
        calls: Arc<Mutex<Vec<(String, Vec<String>)>>>,
        responses: Arc<Mutex<HashMap<String, (i32, String)>>>,
    }

    impl ChildProcessSpawner for FakeSpawner {
        fn spawn(
            &self,
            command: String,
            args: Vec<String>,
            _cwd: Option<String>,
            _env: Option<HashMap<String, String>>,
            _extend_env: bool,
            _shell: bool,
            _force_kill_after_ms: u64,
        ) -> BoxFuture<'static, Result<Arc<dyn ChildProcessHandle>, Value>> {
            self.calls.lock().unwrap().push((command, args.clone()));
            let protocol = args.last().cloned().unwrap_or_default();
            let response = self
                .responses
                .lock()
                .unwrap()
                .get(&protocol)
                .cloned()
                .unwrap_or_else(|| (0, String::new()));
            Box::pin(async move {
                Ok(Arc::new(FakeHandle {
                    stdout: response.1.into_bytes(),
                    exit_code: response.0,
                }) as Arc<dyn ChildProcessHandle>)
            })
        }
    }

    fn runner_with(
        responses: HashMap<String, (i32, String)>,
    ) -> (ProcessRunner, Arc<Mutex<Vec<(String, Vec<String>)>>>) {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let runner = crate::process_runner::make(
            Arc::new(FakeSpawner {
                calls: Arc::clone(&calls),
                responses: Arc::new(Mutex::new(responses)),
            }),
            "linux",
            HashMap::new(),
            None,
        );
        (runner, calls)
    }

    fn output(code: Option<i32>) -> ProcessRunOutput {
        ProcessRunOutput {
            stdout: String::new(),
            stderr: String::new(),
            code,
            timed_out: false,
            stdout_truncated: false,
            stderr_truncated: false,
            stdout_invalid_utf8: false,
            stderr_invalid_utf8: false,
        }
    }

    #[test]
    fn parses_an_ipv4_listener_line() {
        assert_eq!(
            parse_windows_tcp_listener_line("  TCP  127.0.0.1:8080  0.0.0.0:0  LISTENING  1234  "),
            Some(WindowsTcpListener {
                port: 8080,
                pid: Some(1234),
            })
        );
    }

    #[test]
    fn parses_ipv6_bracket_and_raw_hosts() {
        assert_eq!(
            parse_windows_tcp_listener_line("TCP [::1]:5173 [::]:0 LISTENING 42"),
            Some(WindowsTcpListener {
                port: 5173,
                pid: Some(42),
            })
        );
        assert_eq!(
            parse_windows_tcp_listener_line("TCP [::]:80 [::]:0 LISTENING 43"),
            Some(WindowsTcpListener {
                port: 80,
                pid: Some(43),
            })
        );
        assert_eq!(
            parse_windows_tcp_listener_line("TCP :::443 :::0 LISTENING 44"),
            Some(WindowsTcpListener {
                port: 443,
                pid: Some(44),
            })
        );
    }

    #[test]
    fn accepts_every_local_host_token() {
        for host in LSOF_LOCAL_HOST_TOKENS {
            let line = format!("TCP {host}:3000 0.0.0.0:0 LISTENING 7");
            assert_eq!(
                parse_windows_tcp_listener_line(&line),
                Some(WindowsTcpListener {
                    port: 3000,
                    pid: Some(7),
                }),
                "host {host}"
            );
        }
    }

    #[test]
    fn rejects_rows_that_are_not_listening_tcp() {
        assert_eq!(
            parse_windows_tcp_listener_line("TCP 127.0.0.1:8080 127.0.0.1:5000 ESTABLISHED 1"),
            None
        );
        assert_eq!(
            parse_windows_tcp_listener_line("UDP 127.0.0.1:8080 *:* 1"),
            None
        );
        assert_eq!(parse_windows_tcp_listener_line("TCP 127.0.0.1:8080"), None);
        assert_eq!(parse_windows_tcp_listener_line(""), None);
    }

    #[test]
    fn protocol_is_matched_case_insensitively() {
        assert_eq!(
            parse_windows_tcp_listener_line("tcp 127.0.0.1:8080 0.0.0.0:0 LISTENING 1"),
            Some(WindowsTcpListener {
                port: 8080,
                pid: Some(1),
            })
        );
    }

    #[test]
    fn rejects_unknown_hosts_and_missing_or_leading_colons() {
        assert_eq!(
            parse_windows_tcp_listener_line("TCP 10.0.0.1:8080 0.0.0.0:0 LISTENING 1"),
            None
        );
        assert_eq!(
            parse_windows_tcp_listener_line("TCP localhost 0.0.0.0:0 LISTENING 1"),
            None
        );
        assert_eq!(
            parse_windows_tcp_listener_line("TCP :80 0.0.0.0:0 LISTENING 1"),
            None
        );
    }

    #[test]
    fn rejects_out_of_range_or_non_numeric_ports() {
        for endpoint in [
            "localhost:0",
            "localhost:65536",
            "localhost:abc",
            "localhost:",
            "localhost:-1",
        ] {
            let line = format!("TCP {endpoint} 0.0.0.0:0 LISTENING 1");
            assert_eq!(parse_windows_tcp_listener_line(&line), None, "{endpoint}");
        }
        assert_eq!(
            parse_windows_tcp_listener_line("TCP localhost:1 0.0.0.0:0 LISTENING 1"),
            Some(WindowsTcpListener {
                port: 1,
                pid: Some(1),
            })
        );
        assert_eq!(
            parse_windows_tcp_listener_line("TCP localhost:65535 0.0.0.0:0 LISTENING 1"),
            Some(WindowsTcpListener {
                port: 65535,
                pid: Some(1),
            })
        );
    }

    #[test]
    fn pid_is_null_unless_it_is_a_positive_integer() {
        for pid in ["0", "-5", "abc", "999999999999999999999"] {
            let line = format!("TCP localhost:8080 0.0.0.0:0 LISTENING {pid}");
            assert_eq!(
                parse_windows_tcp_listener_line(&line),
                Some(WindowsTcpListener {
                    port: 8080,
                    pid: None,
                }),
                "pid {pid}"
            );
        }
    }

    #[test]
    fn parses_crlf_lines_in_order_and_skips_blanks() {
        let raw = "TCP 127.0.0.1:8081 0.0.0.0:0 LISTENING 11\r\n\r\nTCP [::1]:8082 [::]:0 LISTENING 12\r\n";
        assert_eq!(
            parse_windows_tcp_listeners(raw),
            vec![
                WindowsTcpListener {
                    port: 8081,
                    pid: Some(11),
                },
                WindowsTcpListener {
                    port: 8082,
                    pid: Some(12),
                },
            ]
        );
    }

    #[test]
    fn exited_with_error_only_treats_nonzero_codes_as_errors() {
        assert!(!exited_with_error(&output(None)));
        assert!(!exited_with_error(&output(Some(0))));
        assert!(exited_with_error(&output(Some(1))));
    }

    #[tokio::test]
    async fn query_runs_both_protocols_and_combines_the_output() {
        let (runner, calls) = runner_with(HashMap::from([
            (
                "tcp".to_string(),
                (0, "TCP 127.0.0.1:8080 0.0.0.0:0 LISTENING 1234".to_string()),
            ),
            (
                "tcpv6".to_string(),
                (0, "TCP [::1]:5173 [::]:0 LISTENING 5678".to_string()),
            ),
        ]));
        let listeners = query_windows_tcp_listeners(&runner, "netstat.exe")
            .await
            .expect("query");
        assert_eq!(
            listeners,
            Some(vec![
                WindowsTcpListener {
                    port: 8080,
                    pid: Some(1234),
                },
                WindowsTcpListener {
                    port: 5173,
                    pid: Some(5678),
                },
            ])
        );
        let calls = calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 2);
        let mut args: Vec<Vec<String>> = calls.iter().map(|(_, args)| args.clone()).collect();
        args.sort();
        assert_eq!(
            args,
            vec![
                vec!["-ano".to_string(), "-p".to_string(), "tcp".to_string(),],
                vec!["-ano".to_string(), "-p".to_string(), "tcpv6".to_string(),],
            ]
        );
        assert!(calls.iter().all(|(command, _)| command == "netstat.exe"));
    }

    #[tokio::test]
    async fn query_returns_none_when_either_protocol_exits_nonzero() {
        let (runner, _) = runner_with(HashMap::from([
            (
                "tcp".to_string(),
                (0, "TCP 127.0.0.1:8080 0.0.0.0:0 LISTENING 1234".to_string()),
            ),
            ("tcpv6".to_string(), (1, String::new())),
        ]));
        assert_eq!(
            query_windows_tcp_listeners(&runner, "netstat.exe")
                .await
                .expect("query"),
            None
        );
    }
}
