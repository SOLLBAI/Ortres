#![allow(dead_code)]
#![allow(clippy::result_large_err)]

//! `layerQueryRunner`, the `ClaudeAgentSdkQueryRunner` service of `apps/server/src/
//! orchestration-v2/Adapters/ClaudeAdapterV2.ts`.
//!
//! The SDK's session history functions are JavaScript, as is `resolveSettings`. They run in the
//! server's history worker, or in the Node server itself where the caller's [`ClaudeHistory`]
//! asks it.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_shared::agent_scope::AgentScopeShape;
use ortres_shared::js_text::js_trim;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::io::{AsyncRead, AsyncReadExt as _};

use crate::claude_process::{
    ClaudeDescendantPoll, ClaudeProcess, ClaudeProcessError, ClaudeSpawnOptions, ProcessOwnership,
};
use crate::claude_query_runner::{
    ClaudeQueryOpenError, ClaudeQueryOpenInput, ClaudeQueryTimeouts, ClaudeQueryTransport,
    ClaudeScopeWrap, OnStartupPhase, claude_needs_scope_wrap, claude_query_launch,
    open_claude_query_with,
};
use crate::claude_query_runner_session::{
    ClaudeAgentSdkProtocolLogger, ClaudeAgentSdkQueryRunnerError, ClaudeAgentSdkQuerySession,
    LogWarning, log_protocol_event,
};
use crate::node_child_process::{ChildCommand, spawn_child, spawn_error_message};

const SUBAGENT_MESSAGES: &str = "getSubagentMessages";
/// Internal option for `getSessionMessages`: return only the tail that resumption reads.
pub const HISTORY_RESUME_TAIL: &str = "resumeTail";
const CLAUDE_WORKER_TIMEOUT: Duration = Duration::from_secs(30);
/// `MAX_PROBE_OUTPUT_BYTES` of `snapshotProbe.ts`.
const MAX_PROBE_OUTPUT_BYTES: usize = 8 * 1024 * 1024;
/// `PROBE_FORCE_KILL_AFTER`.
const PROBE_FORCE_KILL_AFTER: Duration = Duration::from_secs(1);

type RunnerResult<T> = Result<T, ClaudeAgentSdkQueryRunnerError>;

/// How to start Ortres's Node server's `claude-history-worker`.
#[derive(Debug, Clone)]
pub struct ClaudeHistoryWorkerHost {
    /// `HostProcess.ExecutablePath`.
    pub executable_path: String,
    /// `HostProcess.IsExecutable`: the server is one executable that hosts the worker itself.
    pub is_executable: bool,
    /// The path of `claude-history-worker.ts` or, in a bundle, `claude-history-worker.mjs`.
    pub entry: String,
}

impl ClaudeHistoryWorkerHost {
    /// `workerArguments`.
    fn arguments(&self) -> Vec<String> {
        if self.is_executable {
            return vec!["__claude-history".to_owned()];
        }
        let from_source = Path::new(&self.entry)
            .extension()
            .is_some_and(|extension| extension == "ts");
        from_source
            .then(|| "--experimental-strip-types".to_owned())
            .into_iter()
            .chain([self.entry.clone()])
            .collect()
    }

    /// `runClaudeWorker`. The SDK reads `CLAUDE_CONFIG_DIR` from `process.env`, so each session's
    /// environment gets its own process.
    async fn run_worker(
        &self,
        method: &'static str,
        session_id: &str,
        options: &Value,
        environment: &[(String, String)],
    ) -> RunnerResult<String> {
        let failed = |cause: String| ClaudeAgentSdkQueryRunnerError::message(method, cause);
        let mut env = environment.to_vec();
        env.retain(|(name, _)| name != "ELECTRON_RUN_AS_NODE");
        env.push(("ELECTRON_RUN_AS_NODE".to_owned(), "1".to_owned()));
        let mut args = self.arguments();
        args.extend([
            method.to_owned(),
            session_id.to_owned(),
            options.to_string(),
        ]);
        let child = spawn_child(&ChildCommand {
            command: self.executable_path.clone(),
            args,
            env: Some(env),
            force_kill_after: Some(PROBE_FORCE_KILL_AFTER),
            ..ChildCommand::default()
        })
        .map_err(|error| failed(spawn_error_message(&self.executable_path, &error)))?;
        // Complete session histories have no size limit; stderr stays bounded.
        let is_history = matches!(method, "getSessionMessages" | SUBAGENT_MESSAGES);
        let stdout_limit = (!is_history).then_some(MAX_PROBE_OUTPUT_BYTES);
        let collected = async {
            tokio::try_join!(
                collect("stdout", child.stdout, stdout_limit),
                collect("stderr", child.stderr, Some(MAX_PROBE_OUTPUT_BYTES)),
                child.scope.exit_code(),
            )
        };
        let result = tokio::time::timeout(CLAUDE_WORKER_TIMEOUT, collected).await;
        child.scope.close().await;
        let (stdout, stderr, code) = result
            .map_err(|_| failed("Claude history worker timed out.".to_owned()))?
            .map_err(failed)?;
        if code != 0 {
            let stderr = js_trim(&stderr);
            return Err(failed(if stderr.is_empty() {
                format!("Claude history worker exited with code {code}.")
            } else {
                stderr.to_owned()
            }));
        }
        Ok(stdout)
    }
}

/// The Agent SDK's functions that `claude-history-worker` offers. The SDK is JavaScript.
pub trait ClaudeHistory: Send + Sync {
    /// `method` for the session, with its JSON `options`, under the config folder that
    /// `environment` names. Returns the JSON that the worker prints.
    fn run<'a>(
        &'a self,
        method: &'static str,
        session_id: &'a str,
        options: &'a Value,
        environment: &'a [(String, String)],
    ) -> BoxFuture<'a, RunnerResult<String>>;
}

impl ClaudeHistory for ClaudeHistoryWorkerHost {
    fn run<'a>(
        &'a self,
        method: &'static str,
        session_id: &'a str,
        options: &'a Value,
        environment: &'a [(String, String)],
    ) -> BoxFuture<'a, RunnerResult<String>> {
        self.run_worker(method, session_id, options, environment)
            .boxed()
    }
}

async fn run_json<T: serde::de::DeserializeOwned>(
    history: &dyn ClaudeHistory,
    method: &'static str,
    session_id: &str,
    options: &Value,
    environment: &[(String, String)],
) -> RunnerResult<T> {
    let output = history
        .run(method, session_id, options, environment)
        .await?;
    serde_json::from_str(&output)
        .map_err(|error| ClaudeAgentSdkQueryRunnerError::message(method, error.to_string()))
}

/// The SDK's `resolveSettings(options)`; the user's settings are those of `environment`.
pub async fn resolve_settings(
    history: &dyn ClaudeHistory,
    options: &Value,
    environment: &[(String, String)],
) -> RunnerResult<Value> {
    run_json(history, "resolveSettings", "none", options, environment).await
}

/// The SDK's `getSubagentMessages`, which TypeScript calls in the server's own process.
pub fn subagent_messages(
    history: Arc<dyn ClaudeHistory>,
    host_environment: Vec<(String, String)>,
) -> GetSubagentMessages {
    let environment = Arc::new(host_environment);
    Arc::new(move |session_id, agent_id, mut options| {
        let (history, environment) = (Arc::clone(&history), Arc::clone(&environment));
        async move {
            options["agentId"] = agent_id.into();
            run_json(
                history.as_ref(),
                SUBAGENT_MESSAGES,
                &session_id,
                &options,
                &environment,
            )
            .await
            .map_err(|error| error.cause.to_string())
        }
        .boxed()
    })
}

/// `collectUint8StreamText`, with the `ProviderProbeOutputLimitError` of `spawnAndCollect`.
async fn collect<R: AsyncRead + Unpin>(
    stream: &str,
    reader: Option<R>,
    max_bytes: Option<usize>,
) -> Result<String, String> {
    let mut bytes = Vec::new();
    if let Some(mut reader) = reader {
        let read = match max_bytes {
            Some(max) => reader.take(max as u64 + 1).read_to_end(&mut bytes).await,
            None => reader.read_to_end(&mut bytes).await,
        };
        read.map_err(|error| error.to_string())?;
    }
    match max_bytes {
        Some(max) if bytes.len() > max => Err(format!(
            "Provider status check produced too much {stream} (limit {max} bytes). Check the configured executable or wrapper in this environment's terminal."
        )),
        _ => Ok(String::from_utf8_lossy(&bytes).into_owned()),
    }
}

/// `makeClaudeAgentSdkProtocolLogger` for a thread and a provider session.
pub type ProtocolLoggerFor = Arc<dyn Fn(&str, &str) -> ClaudeAgentSdkProtocolLogger + Send + Sync>;

/// The SDK's `getSubagentMessages(sessionId, agentId, options)`.
pub type GetSubagentMessages = Arc<
    dyn Fn(String, String, Value) -> BoxFuture<'static, Result<Vec<Value>, String>> + Send + Sync,
>;

/// Starts the CLI; the second argument is the agent scope's unit.
pub type SpawnClaude<T> = Arc<
    dyn Fn(ClaudeSpawnOptions, Option<String>) -> BoxFuture<'static, Result<T, ClaudeProcessError>>
        + Send
        + Sync,
>;

/// `PortDiscovery.trackAgent`.
pub type TrackAgent = Arc<dyn Fn() -> Box<dyn Fn() + Send + Sync> + Send + Sync>;

/// `ClaudeAgentSdkQueryOpenInput`.
#[derive(Clone, Default)]
pub struct ClaudeAgentSdkQueryOpenInput {
    pub resume: bool,
    pub options: Map<String, Value>,
    pub thread_id: String,
    pub provider_session_id: String,
    pub on_startup_phase: Option<OnStartupPhase>,
}

/// `ClaudeAgentSdkSessionForkInput`.
#[derive(Debug, Clone)]
pub struct ClaudeAgentSdkSessionForkInput {
    pub session_id: String,
    /// `ForkSessionOptions`.
    pub options: Value,
    pub environment: Vec<(String, String)>,
    pub thread_id: String,
    pub provider_session_id: String,
}

/// `ForkSessionResult` with the `headMessageId` of the history it inherited.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeSessionForkResult {
    pub session_id: String,
    #[serde(default)]
    pub head_message_id: Option<String>,
}

/// `ClaudeAgentSdkSubagentLookupInput`.
#[derive(Debug, Clone)]
pub struct ClaudeAgentSdkSubagentLookupInput {
    pub session_id: String,
    pub agent_id: String,
    pub dir: Option<String>,
    pub thread_id: String,
    pub provider_session_id: String,
}

/// `ClaudeAgentSdkQueryRunner` over any way to start the CLI. `assertComplete` is a check for
/// replayed runners and has nothing to do here.
pub struct ClaudeAgentSdkQueryRunner<T> {
    pub spawn: SpawnClaude<T>,
    pub history: Arc<dyn ClaudeHistory>,
    /// `HostProcess.Environment`.
    pub host_environment: Vec<(String, String)>,
    pub agent_scope: Arc<dyn AgentScopeShape>,
    pub protocol_logger_for: Option<ProtocolLoggerFor>,
    pub get_subagent_messages: GetSubagentMessages,
    pub log_warning: LogWarning,
    pub timeouts: ClaudeQueryTimeouts,
}

/// What [`layer_query_runner`] reads.
pub struct ClaudeQueryRunnerLayerInput {
    pub history: Arc<dyn ClaudeHistory>,
    pub host_environment: Vec<(String, String)>,
    pub agent_scope: Arc<dyn AgentScopeShape>,
    pub protocol_logger_for: Option<ProtocolLoggerFor>,
    pub get_subagent_messages: GetSubagentMessages,
    pub log_warning: LogWarning,
    /// `ProviderProcesses.register`.
    pub provider_processes: Option<Arc<dyn ProcessOwnership>>,
    pub track_agent: TrackAgent,
}

/// What ends with a CLI: its record, its agent scope and its count as a running agent.
struct ClaudeCliOwnership {
    provider_processes: Option<Arc<dyn ProcessOwnership>>,
    agent_scope: Arc<dyn AgentScopeShape>,
    unit: Option<String>,
    track_agent: TrackAgent,
}

struct RunningClaudeCli {
    record: Option<Box<dyn Send>>,
    agent_scope: Arc<dyn AgentScopeShape>,
    unit: Option<String>,
    release_agent: Box<dyn Fn() + Send + Sync>,
}

impl ProcessOwnership for ClaudeCliOwnership {
    fn register(&self, pid: u32) -> Result<Box<dyn Send>, String> {
        let provider_processes = self.provider_processes.as_ref();
        let record = provider_processes
            .map(|provider_processes| provider_processes.register(pid))
            .transpose()?;
        Ok(Box::new(RunningClaudeCli {
            record,
            agent_scope: Arc::clone(&self.agent_scope),
            unit: self.unit.clone(),
            release_agent: (self.track_agent)(),
        }))
    }
}

impl Drop for RunningClaudeCli {
    fn drop(&mut self) {
        drop(self.record.take());
        if let Some(unit) = self.unit.take()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            runtime.spawn(self.agent_scope.stop(unit));
        }
        (self.release_agent)();
    }
}

/// `layerQueryRunner`.
pub fn layer_query_runner(
    input: ClaudeQueryRunnerLayerInput,
) -> ClaudeAgentSdkQueryRunner<ClaudeProcess> {
    let descendant_poll = Arc::new(ClaudeDescendantPoll::new());
    let agent_scope = Arc::clone(&input.agent_scope);
    let provider_processes = input.provider_processes;
    let track_agent = input.track_agent;
    ClaudeAgentSdkQueryRunner {
        spawn: Arc::new(move |options, unit| {
            let descendant_poll = Arc::clone(&descendant_poll);
            let ownership = ClaudeCliOwnership {
                provider_processes: provider_processes.clone(),
                agent_scope: Arc::clone(&agent_scope),
                unit,
                track_agent: Arc::clone(&track_agent),
            };
            async move { ClaudeProcess::spawn(options, Some(&ownership), &descendant_poll).await }
                .boxed()
        }),
        history: input.history,
        host_environment: input.host_environment,
        agent_scope: input.agent_scope,
        protocol_logger_for: input.protocol_logger_for,
        get_subagent_messages: input.get_subagent_messages,
        log_warning: input.log_warning,
        timeouts: ClaudeQueryTimeouts::default(),
    }
}

/// `loggedClaudeQueryOptions`.
pub fn logged_claude_query_options(options: &Map<String, Value>) -> Value {
    let mut logged = Map::new();
    let mut copy = |keys: &[&str]| {
        for key in keys {
            if let Some(value) = options.get(*key) {
                logged.insert((*key).to_owned(), value.clone());
            }
        }
    };
    copy(&[
        "model",
        "tools",
        "permissionMode",
        "sessionId",
        "resume",
        "resumeSessionAt",
        "cwd",
        "allowedTools",
        "disallowedTools",
    ]);
    // Settings can carry the user's --settings values, such as an env block with credentials.
    if let Some(Value::Object(settings)) = options.get("settings") {
        logged.insert(
            "settingKeys".to_owned(),
            settings.keys().cloned().collect::<Vec<_>>().into(),
        );
    }
    let is_true = |key: &str| options.get(key) == Some(&Value::Bool(true));
    let has = |key: &str| options.contains_key(key);
    if let Some(effort) = options.get("effort") {
        logged.insert("effort".to_owned(), effort.clone());
    }
    if is_true("includePartialMessages") {
        logged.insert("includePartialMessages".to_owned(), true.into());
    }
    if let Some(path) = options.get("pathToClaudeCodeExecutable") {
        logged.insert("pathToClaudeCodeExecutable".to_owned(), path.clone());
    }
    for (name, logs) in [
        ("hasExtraArgs", has("extraArgs")),
        (
            "allowDangerouslySkipPermissions",
            is_true("allowDangerouslySkipPermissions"),
        ),
        ("hasCanUseTool", has("canUseTool")),
        ("hasEnvironment", has("env")),
        ("hasMcpServers", has("mcpServers")),
    ] {
        if logs {
            logged.insert(name.to_owned(), true.into());
        }
    }
    Value::Object(logged)
}

/// `decodeClaudeHistoryMessages`.
fn decode_claude_history_messages(history: &str) -> Result<Vec<Value>, String> {
    let messages: Vec<Value> = serde_json::from_str(history).map_err(|error| error.to_string())?;
    let decodes = |message: &Value| {
        message.get("type").is_some_and(Value::is_string)
            && message.get("uuid").is_some_and(Value::is_string)
            && message.pointer("/message/content").is_some()
    };
    match messages.iter().position(|message| !decodes(message)) {
        Some(index) => Err(format!("Claude history message {index} is malformed")),
        None => Ok(messages),
    }
}

fn text<'a>(options: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    options.get(key).and_then(Value::as_str)
}

impl<T: ClaudeQueryTransport + 'static> ClaudeAgentSdkQueryRunner<T> {
    /// `allocateSessionId`.
    pub fn allocate_session_id(&self) -> String {
        uuid::Uuid::new_v4().to_string()
    }

    fn protocol_logger(
        &self,
        thread_id: &str,
        provider_session_id: &str,
    ) -> Option<ClaudeAgentSdkProtocolLogger> {
        self.protocol_logger_for
            .as_ref()
            .map(|logger_for| logger_for(thread_id, provider_session_id))
    }

    /// `open`. A fresh ID may already have a transcript, so a fresh session retries under a new
    /// ID; the adapter adopts it from the init message, as it does after /clear.
    pub async fn open(
        &self,
        input: &ClaudeAgentSdkQueryOpenInput,
    ) -> RunnerResult<ClaudeAgentSdkQuerySession> {
        match self.open_query(input).await {
            Err(error) if error.is_mcp_registration_timeout() => {}
            opened => return opened,
        }
        if input.options.contains_key("resume") {
            return self.open_query(input).await;
        }
        let mut input = input.clone();
        input
            .options
            .insert("sessionId".to_owned(), self.allocate_session_id().into());
        self.open_query(&input).await
    }

    async fn read_resume_history(
        &self,
        input: &ClaudeAgentSdkQueryOpenInput,
    ) -> RunnerResult<Option<Vec<Value>>> {
        const METHOD: &str = "getSessionMessages";
        let Some(session_id) = text(&input.options, "resume").filter(|_| input.resume) else {
            return Ok(None);
        };
        let environment = match input.options.get("env") {
            Some(Value::Object(env)) => env
                .iter()
                .filter_map(|(name, value)| Some((name.clone(), value.as_str()?.to_owned())))
                .collect(),
            _ => self.host_environment.clone(),
        };
        let mut options = Map::new();
        if let Some(cwd) = text(&input.options, "cwd") {
            options.insert("dir".to_owned(), json!(cwd));
        }
        if let Some(at) = text(&input.options, "resumeSessionAt") {
            options.insert("resumeSessionAt".to_owned(), json!(at));
        }
        options.insert(HISTORY_RESUME_TAIL.to_owned(), json!(true));
        let options = Value::Object(options);
        let history = self
            .history
            .run(METHOD, session_id, &options, &environment)
            .await?;
        decode_claude_history_messages(&history)
            .map(Some)
            .map_err(|cause| ClaudeAgentSdkQueryRunnerError::message(METHOD, cause))
    }

    /// The scope wrapper of a native binary; script entries run through node.
    async fn wrap_in_agent_scope(
        &self,
        input: &ClaudeQueryOpenInput,
    ) -> RunnerResult<(Option<ClaudeScopeWrap>, Option<String>)> {
        let binary_path = text(&input.options, "pathToClaudeCodeExecutable");
        let Some(binary_path) = binary_path.filter(|path| claude_needs_scope_wrap(Some(path)))
        else {
            return Ok((None, None));
        };
        let launch = claude_query_launch(input).map_err(ClaudeAgentSdkQueryRunnerError::open)?;
        let wrapped = self
            .agent_scope
            .wrap(
                binary_path.to_owned(),
                Vec::new(),
                "claude".to_owned(),
                Some(input.thread_id.clone()),
                Some(launch.launch.env.into_iter().collect()),
                None,
                None,
            )
            .await;
        let wrap = ClaudeScopeWrap {
            command: wrapped.command,
            args: wrapped.args,
            unit: wrapped.unit.is_some(),
        };
        Ok((Some(wrap), wrapped.unit))
    }

    /// `openQuery`.
    async fn open_query(
        &self,
        input: &ClaudeAgentSdkQueryOpenInput,
    ) -> RunnerResult<ClaudeAgentSdkQuerySession> {
        let logger = self.protocol_logger(&input.thread_id, &input.provider_session_id);
        let mut open_input = ClaudeQueryOpenInput {
            options: input.options.clone(),
            host_env: self.host_environment.clone(),
            thread_id: input.thread_id.clone(),
            resume: input.resume,
            resume_history: self.read_resume_history(input).await?,
            scope_wrap: None,
        };
        let (scope_wrap, unit) = self.wrap_in_agent_scope(&open_input).await?;
        open_input.scope_wrap = scope_wrap;
        let opened = open_claude_query_with(
            &open_input,
            self.timeouts,
            input.on_startup_phase.as_ref(),
            |options| (self.spawn)(options, unit),
        )
        .await
        .map_err(|error| {
            if let ClaudeQueryOpenError::McpRegistrationTimeout(phase)
            | ClaudeQueryOpenError::ExitUnconfirmed(phase) = &error
            {
                (self.log_warning)(
                    "orchestration-v2.claude-mcp-registration-timeout",
                    json!({
                        "threadId": input.thread_id,
                        "providerSessionId": input.provider_session_id,
                        "phase": phase.as_str(),
                    }),
                );
            }
            ClaudeAgentSdkQueryRunnerError::open(error)
        })?;
        if !opened.unavailable_mcp_servers.is_empty() {
            (self.log_warning)(
                "orchestration-v2.claude-mcp-servers-unavailable",
                json!({
                    "threadId": input.thread_id,
                    "servers": opened.unavailable_mcp_servers,
                }),
            );
        }
        log_protocol_event(logger.as_ref(), "outgoing", || {
            json!({
                "type": "query.open",
                "options": logged_claude_query_options(&input.options),
            })
        })
        .await;
        Ok(ClaudeAgentSdkQuerySession::start(
            opened,
            input.thread_id.clone(),
            logger,
            Arc::clone(&self.log_warning),
        ))
    }

    /// `forkSession`.
    pub async fn fork_session(
        &self,
        input: &ClaudeAgentSdkSessionForkInput,
    ) -> RunnerResult<ClaudeSessionForkResult> {
        const METHOD: &str = "forkSession";
        let logger = self.protocol_logger(&input.thread_id, &input.provider_session_id);
        log_protocol_event(logger.as_ref(), "outgoing", || {
            json!({
                "type": "session.fork",
                "sessionId": input.session_id,
                "options": input.options,
            })
        })
        .await;
        let output = self
            .history
            .run(
                METHOD,
                &input.session_id,
                &input.options,
                &input.environment,
            )
            .await?;
        let result: ClaudeSessionForkResult = serde_json::from_str(&output)
            .map_err(|error| ClaudeAgentSdkQueryRunnerError::message(METHOD, error.to_string()))?;
        log_protocol_event(
            logger.as_ref(),
            "incoming",
            || json!({ "type": "session.forked", "sessionId": result.session_id }),
        )
        .await;
        Ok(result)
    }

    async fn subagent_messages(
        &self,
        input: &ClaudeAgentSdkSubagentLookupInput,
        limit: Option<u32>,
    ) -> RunnerResult<Vec<Value>> {
        let mut options = Map::new();
        if let Some(dir) = &input.dir {
            options.insert("dir".to_owned(), json!(dir));
        }
        if let Some(limit) = limit {
            options.insert("limit".to_owned(), json!(limit));
        }
        (self.get_subagent_messages)(
            input.session_id.clone(),
            input.agent_id.clone(),
            Value::Object(options),
        )
        .await
        .map_err(|cause| ClaudeAgentSdkQueryRunnerError::message(SUBAGENT_MESSAGES, cause))
    }

    /// `subagentLaunchToolUseId`.
    pub async fn subagent_launch_tool_use_id(
        &self,
        input: &ClaudeAgentSdkSubagentLookupInput,
    ) -> RunnerResult<Option<String>> {
        let logger = self.protocol_logger(&input.thread_id, &input.provider_session_id);
        log_protocol_event(logger.as_ref(), "outgoing", || {
            json!({
                "type": "subagent.lookup",
                "sessionId": input.session_id,
                "agentId": input.agent_id,
            })
        })
        .await;
        let messages = self.subagent_messages(input, Some(1)).await?;
        let tool_use_id = messages
            .first()
            .and_then(|message| message.get("parent_tool_use_id"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        log_protocol_event(
            logger.as_ref(),
            "incoming",
            || json!({ "type": "subagent.found", "toolUseId": tool_use_id }),
        )
        .await;
        Ok(tool_use_id)
    }

    /// `subagentModel`: the model a subagent's transcript says it ran on.
    pub async fn subagent_model(
        &self,
        input: &ClaudeAgentSdkSubagentLookupInput,
    ) -> RunnerResult<Option<String>> {
        let messages = self.subagent_messages(input, None).await?;
        Ok(messages
            .iter()
            .rev()
            .filter(|message| message.get("type").and_then(Value::as_str) == Some("assistant"))
            .find_map(|message| message.pointer("/message/model").and_then(Value::as_str))
            .map(str::to_owned))
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "claude_query_runner_layer_tests.rs"]
mod tests;
