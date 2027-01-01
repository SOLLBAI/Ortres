//! What the Agent SDK reads of Claude Code's settings and sessions, for a server without Node.
//! Ported from the documentation and from what the SDK answered about made-up files
//! (`rust/fixtures/golden/claude_history`), never from its code.

use std::path::Path;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_provider::claude_query_runner_layer::{ClaudeHistory, HISTORY_RESUME_TAIL};
use ortres_provider::claude_query_runner_session::ClaudeAgentSdkQueryRunnerError;
use serde_json::Value;

use super::RunnerResult;
use crate::owned_tables::now_iso;
use crate::provider::drivers::claude_home::{ClaudeSettings, resolve_claude_home_path};

mod fork;
mod managed;
mod sessions;
mod settings;
mod subagents;

pub struct LocalHistory;

fn read(
    method: &str,
    session_id: &str,
    options: &Value,
    config_dir: &Path,
) -> Result<Value, String> {
    match method {
        "getSessionMessages" => {
            let dir = options["dir"].as_str();
            let messages = if options[HISTORY_RESUME_TAIL] == true {
                sessions::resume_messages(
                    config_dir,
                    session_id,
                    dir,
                    options["resumeSessionAt"].as_str(),
                )
            } else {
                sessions::messages(config_dir, session_id, dir)
            };
            messages
                .map(Value::Array)
                .map_err(|error| error.to_string())
        }
        "forkSession" => fork::fork(config_dir, session_id, options, &now_iso()),
        "getSubagentMessages" => subagents::messages(config_dir, session_id, options)
            .map(Value::Array)
            .map_err(|error| error.to_string()),
        "resolveSettings" => settings::resolve(config_dir, options, managed::Machine::read()?),
        _ => Err("This server cannot do this with the sessions of Claude yet.".to_owned()),
    }
}

impl ClaudeHistory for LocalHistory {
    fn run<'a>(
        &'a self,
        method: &'static str,
        session_id: &'a str,
        options: &'a Value,
        environment: &'a [(String, String)],
    ) -> BoxFuture<'a, RunnerResult<String>> {
        let config_dir = resolve_claude_home_path(&ClaudeSettings::default(), Some(environment));
        let (session_id, options) = (session_id.to_owned(), options.clone());
        async move {
            // A history can be large.
            let answer = tokio::task::spawn_blocking(move || {
                read(method, &session_id, &options, Path::new(&config_dir))
                    .map(|answer| answer.to_string())
            });
            answer
                .await
                .unwrap_or_else(|_| Err("Reading the files of Claude failed.".to_owned()))
                .map_err(|cause| ClaudeAgentSdkQueryRunnerError::message(method, cause))
        }
        .boxed()
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;
