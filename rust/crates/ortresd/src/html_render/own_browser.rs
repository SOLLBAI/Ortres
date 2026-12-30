//! The browser of a server without Node, which installs it and explains why it does not start.

use std::collections::HashMap;
use std::sync::Arc;

use futures::FutureExt as _;
use futures::future::BoxFuture;

use super::headless_chrome::STDERR_TAIL_UNITS;
use crate::cli::invocation::{HostProcess, resolve_root_cli_command};
use crate::preview::preview_browser::{PreviewBrowser, PreviewBrowserError};
use crate::preview::preview_browser_host::{
    DiagnoseLaunchFailureInput, PreviewBrowserHostError, SETUP_SUBCOMMAND, diagnose_launch_failure,
};
use crate::process::node_child_process_spawner::NodeChildProcessSpawner;
use crate::process_runner::{self, ProcessRunInput};
use crate::without_node::server_log::redaction;
use ortres_shared::host_process;

/// What a browser that stopped by itself had said.
pub struct LaunchFailure {
    pub executable: String,
    pub output: String,
}

pub struct OwnBrowser {
    /// `PreviewBrowser.executable`.
    pub executable:
        Arc<dyn Fn() -> BoxFuture<'static, Result<String, PreviewBrowserError>> + Send + Sync>,
    /// `diagnoseLaunchFailure`.
    pub diagnose: Arc<
        dyn Fn(LaunchFailure) -> BoxFuture<'static, Option<PreviewBrowserHostError>> + Send + Sync,
    >,
}

impl OwnBrowser {
    pub fn new(browser: PreviewBrowser, base_dir: String) -> Self {
        Self {
            executable: Arc::new(move || {
                let browser = browser.clone();
                async move { browser.executable().await }.boxed()
            }),
            diagnose: Arc::new(move |failure| diagnose(failure, base_dir.clone()).boxed()),
        }
    }
}

fn environment() -> HashMap<String, String> {
    host_process::environment()
        .into_iter()
        .filter_map(|(name, value)| Some((name, value?)))
        .collect()
}

pub(crate) fn this_process() -> HostProcess {
    HostProcess {
        environment: environment(),
        platform: host_process::platform().to_owned(),
        executable_path: host_process::executable_path(),
        arguments: host_process::arguments(),
        is_executable: true,
        invoked_as: host_process::invoked_as(),
        working_directory: host_process::working_directory(),
        home_directory: host_process::home_directory(),
        version: crate::without_node::facts::app_version().unwrap_or_default(),
    }
}

async fn diagnose(failure: LaunchFailure, base_dir: String) -> Option<PreviewBrowserHostError> {
    // sudo resets the environment, so the command has to name this server's home.
    let setup_command = tokio::task::spawn_blocking(move || {
        resolve_root_cli_command(
            &this_process(),
            SETUP_SUBCOMMAND,
            &["--base-dir", &base_dir],
        )
    });
    let setup_command = setup_command.await.ok()?;
    let input = DiagnoseLaunchFailureInput {
        executable: &failure.executable,
        output: &failure.output,
        setup_command: &setup_command,
    };
    let (platform, user_id) = (host_process::platform(), host_process::user_id());
    diagnose_launch_failure(input, platform, user_id, |command, args| {
        output_of(command.to_owned(), args)
    })
    .await
}

/// All that a short command prints, or nothing if it does not run or end.
async fn output_of(command: String, args: Vec<String>) -> String {
    let runner = process_runner::make(
        Arc::new(NodeChildProcessSpawner::default()),
        host_process::platform(),
        environment(),
        None,
    );
    let input = ProcessRunInput {
        command,
        args,
        cwd: None,
        spawn_cwd: None,
        timeout: Some("5 seconds".to_owned()),
        env: None,
        stdin: None,
        on_stdout_chunk: None,
        on_spawn: None,
        max_output_bytes: None,
        output_mode: None,
        truncated_marker: None,
        timeout_behavior: None,
    };
    let ran = runner.run(input).await;
    ran.map(|output| format!("{}\n{}", output.stdout, output.stderr))
        .unwrap_or_default()
}

const MAX_SAID_LINES: usize = 3;
const MAX_SAID_CHARACTERS: usize = 400;

/// The severity in the header that Chrome puts before a message, and the message.
fn chrome_message(line: &str) -> Option<(&str, &str)> {
    let (header, message) = line.strip_prefix('[')?.split_once(']')?;
    let severity = header.split(':').find(|part| {
        matches!(*part, "INFO" | "WARNING" | "ERROR" | "FATAL") || part.starts_with("VERBOSE")
    })?;
    // What a page wrote to its console is not Chrome's.
    let severity = if header.contains(":CONSOLE") {
        "INFO"
    } else {
        severity
    };
    Some((severity, message.trim()))
}

/// The last errors of Chrome's stderr, without its log headers and stack traces.
pub fn said_by_chrome(output: &str) -> Option<String> {
    let cut = output.encode_utf16().count() >= STDERR_TAIL_UNITS;
    let mut said: Vec<&str> = Vec::new();
    // A line without a header goes on with the message before it.
    let mut of_an_error = !cut;
    for line in output.lines() {
        let message = match chrome_message(line) {
            Some((severity, message)) => {
                of_an_error = matches!(severity, "ERROR" | "FATAL");
                message
            }
            None => line.trim(),
        };
        let in_stack = message.starts_with('#') || message.starts_with("[end of stack");
        if of_an_error && !in_stack && !message.is_empty() && !said.contains(&message) {
            said.push(message);
        }
    }
    let last = said.split_off(said.len().saturating_sub(MAX_SAID_LINES));
    // Redacted before it is cut, as half a secret is not recognized.
    let text = redaction::text(&last.join(" | "));
    let mut characters = text.trim().chars();
    let mut shown: String = characters.by_ref().take(MAX_SAID_CHARACTERS).collect();
    if characters.next().is_some() {
        shown.push('\u{2026}');
    }
    (!shown.is_empty()).then_some(shown)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn names_the_last_errors_of_chrome() {
        let output = "[1229/101112.1:WARNING:a.cc(1)] A warning\r\n\
            [1229/101112.2:ERROR:gpu_process_host.cc(956)] GPU process exited unexpectedly: exit_code=-2147483645\r\n\
            [7:8:1229/101112.3:ERROR:gpu_process_host.cc:956] GPU process exited unexpectedly: exit_code=-2147483645\r\n\
            [7:8:1229/101112.4:FATAL:gpu_data_manager.cc:415] GPU process isn't usable. Goodbye.\r\n\
            #0 0x7ff6 base::debug\r\n\
            [end of stack trace]\r\n";
        assert_eq!(
            said_by_chrome(output).unwrap(),
            "GPU process exited unexpectedly: exit_code=-2147483645 | GPU process isn't usable. Goodbye."
        );
    }

    #[test]
    fn leaves_out_what_a_page_wrote_and_what_is_secret() {
        let page = "[1229/1.2:INFO:CONSOLE(1)] \"first\nsecond\", source: https://page.test/";
        assert_eq!(said_by_chrome(page), None);
        let page = "[1229/1.2:ERROR:CONSOLE:1] \"first\nsecond\", source: https://page.test/";
        assert_eq!(said_by_chrome(page), None);
        let said = said_by_chrome("Could not load https://page.test/a?token=hidden").unwrap();
        assert!(!said.contains("hidden"), "{said}");
        assert_eq!(said_by_chrome("\n  \n"), None);
    }

    #[test]
    fn keeps_what_chrome_said_short() {
        let said = said_by_chrome(&"word ".repeat(200)).unwrap();
        assert_eq!(said.chars().count(), MAX_SAID_CHARACTERS + 1);
        // The first line of a cut tail can be the rest of any message.
        let cut = format!(
            "{}\n[1/1.1:ERROR:a.cc(1)] Failed",
            "x".repeat(STDERR_TAIL_UNITS)
        );
        assert_eq!(said_by_chrome(&cut).unwrap(), "Failed");
    }
}
