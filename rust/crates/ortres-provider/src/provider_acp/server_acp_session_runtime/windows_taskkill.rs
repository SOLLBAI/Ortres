//! `windowsTaskkillResultIsSuccess` and `terminateWindowsProcessTreeWithTaskkill` of
//! `packages/provider-acp/src/server/AcpSessionRuntime.ts`.

use std::future::Future;
use std::process::Stdio;

use ortres_shared::js_text::js_trim;
use ortres_shared::windows_system::windows_system32_path;
use tokio::process::Command;

use crate::server_acp_session_runtime::AcpProcessGroupTerminationError;

const TASKKILL_CAUSE_LIMIT: usize = 500;
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsTaskkillCommand {
    pub executable: String,
    pub args: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WindowsTaskkillOutput {
    pub exit_code: f64,
    pub output: String,
}

pub fn windows_taskkill_result_is_success(exit_code: f64, _output: Option<&str>) -> bool {
    exit_code == 0.0
}

pub fn windows_taskkill_command(
    env: &dyn Fn(&str) -> Option<String>,
    pid: i64,
) -> WindowsTaskkillCommand {
    WindowsTaskkillCommand {
        executable: windows_system32_path(env, "taskkill.exe"),
        args: vec![
            "/PID".to_owned(),
            pid.to_string(),
            "/T".to_owned(),
            "/F".to_owned(),
        ],
    }
}

pub async fn terminate_windows_process_tree_with_taskkill(
    pid: i64,
) -> Result<(), AcpProcessGroupTerminationError> {
    let env = |key: &str| std::env::var(key).ok();
    terminate_windows_process_tree_with_taskkill_using(pid, &env, run_windows_taskkill).await
}

pub async fn terminate_windows_process_tree_with_taskkill_using<F, Fut>(
    pid: i64,
    env: &(dyn Fn(&str) -> Option<String> + Sync),
    run: F,
) -> Result<(), AcpProcessGroupTerminationError>
where
    F: FnOnce(WindowsTaskkillCommand) -> Fut,
    Fut: Future<Output = Result<WindowsTaskkillOutput, String>>,
{
    let command = windows_taskkill_command(env, pid);
    match run(command).await {
        Ok(result) => finish_windows_taskkill(pid, result),
        Err(cause) => Err(AcpProcessGroupTerminationError {
            detail: format!("Failed to run taskkill for ACP process tree {pid}"),
            pid: Some(pid),
            exit_code: None,
            cause: Some(cause),
        }),
    }
}

async fn run_windows_taskkill(
    command: WindowsTaskkillCommand,
) -> Result<WindowsTaskkillOutput, String> {
    let mut process = Command::new(&command.executable);
    process
        .args(&command.args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    process.creation_flags(CREATE_NO_WINDOW);
    let output = process.output().await.map_err(|error| error.to_string())?;
    let mut bytes = output.stdout;
    bytes.extend_from_slice(&output.stderr);
    // Node reports a Windows exit code unsigned, and a signal as a failure to run.
    let Some(exit_code) = output.status.code() else {
        return Err(output.status.to_string());
    };
    Ok(WindowsTaskkillOutput {
        exit_code: f64::from(exit_code.cast_unsigned()),
        output: String::from_utf8_lossy(&bytes).into_owned(),
    })
}

fn finish_windows_taskkill(
    pid: i64,
    result: WindowsTaskkillOutput,
) -> Result<(), AcpProcessGroupTerminationError> {
    if windows_taskkill_result_is_success(result.exit_code, Some(&result.output)) {
        return Ok(());
    }
    let cause = trimmed_taskkill_cause(&result.output);
    Err(AcpProcessGroupTerminationError {
        detail: format!(
            "taskkill exited {} for ACP process tree {pid}",
            result.exit_code
        ),
        pid: Some(pid),
        exit_code: Some(result.exit_code),
        cause,
    })
}

fn trimmed_taskkill_cause(output: &str) -> Option<String> {
    let trimmed = js_trim(output);
    if trimmed.is_empty() {
        return None;
    }
    Some(truncate_utf16_units(trimmed, TASKKILL_CAUSE_LIMIT))
}

fn truncate_utf16_units(value: &str, limit: usize) -> String {
    let units = value.encode_utf16().take(limit).collect::<Vec<_>>();
    String::from_utf16_lossy(&units)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let values: std::collections::HashMap<String, String> = pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect();
        move |key: &str| values.get(key).cloned()
    }

    #[test]
    fn recognizes_only_a_zero_exit_code_as_success() {
        assert!(windows_taskkill_result_is_success(0.0, None));
        assert!(windows_taskkill_result_is_success(
            0.0,
            Some("ERROR: The process \"42\" not found.")
        ));
        assert!(!windows_taskkill_result_is_success(1.0, None));
        assert!(!windows_taskkill_result_is_success(
            128.0,
            Some("SUCCESS: The process with PID 42 has been terminated.")
        ));
    }

    #[test]
    fn builds_taskkill_command_from_system32() {
        let command = windows_taskkill_command(&env(&[]), 4242);
        assert_eq!(command.executable, r#"C:\Windows\System32\taskkill.exe"#);
        assert_eq!(command.args, vec!["/PID", "4242", "/T", "/F"]);

        let command = windows_taskkill_command(&env(&[("SystemRoot", r"D:\Win")]), 77);
        assert_eq!(command.executable, r#"D:\Win\System32\taskkill.exe"#);
        assert_eq!(command.args, vec!["/PID", "77", "/T", "/F"]);
    }

    #[tokio::test]
    async fn runs_taskkill_and_accepts_zero_exit() {
        let captured = std::sync::Arc::new(std::sync::Mutex::new(None));
        let captured_runner = std::sync::Arc::clone(&captured);
        let result = terminate_windows_process_tree_with_taskkill_using(
            4242,
            &env(&[("SystemRoot", r"D:\Win")]),
            move |command| {
                *captured_runner.lock().unwrap() = Some(command);
                async {
                    Ok(WindowsTaskkillOutput {
                        exit_code: 0.0,
                        output: "SUCCESS: terminated".to_owned(),
                    })
                }
            },
        )
        .await;
        assert!(result.is_ok());
        let command = captured.lock().unwrap().clone().unwrap();
        assert_eq!(command.executable, r#"D:\Win\System32\taskkill.exe"#);
        assert_eq!(command.args, vec!["/PID", "4242", "/T", "/F"]);
    }

    #[tokio::test]
    async fn maps_nonzero_exit_with_trimmed_output_to_termination_error() {
        let error =
            terminate_windows_process_tree_with_taskkill_using(4242, &env(&[]), |_| async {
                Ok(WindowsTaskkillOutput {
                    exit_code: 128.0,
                    output: "  ERROR: The process \"4242\" not found.\r\n".to_owned(),
                })
            })
            .await
            .unwrap_err();
        assert_eq!(
            error.detail,
            "taskkill exited 128 for ACP process tree 4242"
        );
        assert_eq!(error.pid, Some(4242));
        assert_eq!(error.exit_code, Some(128.0));
        assert_eq!(
            error.cause.as_deref(),
            Some("ERROR: The process \"4242\" not found.")
        );
    }

    #[tokio::test]
    async fn omitted_cause_when_failed_taskkill_output_is_blank() {
        let error = terminate_windows_process_tree_with_taskkill_using(99, &env(&[]), |_| async {
            Ok(WindowsTaskkillOutput {
                exit_code: 1.0,
                output: " \r\n\t".to_owned(),
            })
        })
        .await
        .unwrap_err();
        assert_eq!(error.detail, "taskkill exited 1 for ACP process tree 99");
        assert_eq!(error.pid, Some(99));
        assert_eq!(error.exit_code, Some(1.0));
        assert_eq!(error.cause, None);
    }

    #[tokio::test]
    async fn truncates_failed_taskkill_output_to_500_code_units() {
        let output = format!("\n  {}  \n", "x".repeat(700));
        let error =
            terminate_windows_process_tree_with_taskkill_using(7, &env(&[]), |_| async move {
                Ok(WindowsTaskkillOutput {
                    exit_code: 5.0,
                    output,
                })
            })
            .await
            .unwrap_err();
        let cause = error.cause.unwrap();
        assert_eq!(cause.len(), 500);
        assert!(cause.chars().all(|character| character == 'x'));
    }

    #[tokio::test]
    async fn maps_taskkill_spawn_failure_to_termination_error() {
        let error =
            terminate_windows_process_tree_with_taskkill_using(4242, &env(&[]), |_| async {
                Err("taskkill.exe could not be started".to_owned())
            })
            .await
            .unwrap_err();
        assert_eq!(
            error.detail,
            "Failed to run taskkill for ACP process tree 4242"
        );
        assert_eq!(error.pid, Some(4242));
        assert_eq!(error.exit_code, None);
        assert_eq!(
            error.cause.as_deref(),
            Some("taskkill.exe could not be started")
        );
    }
}
