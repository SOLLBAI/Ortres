#![allow(dead_code)]

//! Starting, stopping and updating engines, and changing their models.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use futures::StreamExt;
use ortres_provider::node_child_process::Exit;
use ortres_shared::js_text::js_trim;
use serde_json::{Map, Value, json};

use super::command::{Command, CommandOutput, HttpRequest, append_log_lines, spawn, text_chunks};
use super::inspect::Env;
use super::left_behind::{forget, remember, stop_left_behind};
use super::settings::ServerUpdate;
use super::{
    CMD_TIMEOUT, LocalEngineError, LocalEngineManager, MODEL_OP_TIMEOUT, ManagedProcess,
    ProcessLog, UPDATE_TIMEOUT, locked, server_at,
};
use crate::local_engine_adapters::{
    LocalEngineAdapter, LocalEngineLaunchSpec, engine_base_url, engine_port, engine_server_id,
};

const LOAD_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_OUTPUT: usize = 8000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalEngineControlAction {
    Start,
    Stop,
    Restart,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalEngineModelAction {
    Pull,
    Load,
    Unload,
    Delete,
}

impl LocalEngineModelAction {
    fn as_str(self) -> &'static str {
        match self {
            Self::Pull => "pull",
            Self::Load => "load",
            Self::Unload => "unload",
            Self::Delete => "delete",
        }
    }
}

fn combined_output(result: &CommandOutput) -> String {
    let parts = [js_trim(&result.stdout), js_trim(&result.stderr)];
    let parts: Vec<_> = parts.into_iter().filter(|part| !part.is_empty()).collect();
    parts.join("\n")
}

/// `output.slice(0, 8000)`, or nothing when there is none.
fn output_field(output: &str) -> Option<Value> {
    let units: Vec<u16> = output.encode_utf16().take(MAX_OUTPUT).collect();
    (!units.is_empty()).then(|| String::from_utf16_lossy(&units).into())
}

/// The arguments of Node's `exit` event: a code or a signal.
fn exit_event(exit: &Exit, killed: bool) -> (Option<i32>, Option<&str>) {
    match exit {
        // Windows ends a killed process with a code of its own; libuv reports the signal.
        Ok(_) if killed && cfg!(windows) => (None, Some("SIGTERM")),
        Ok(code) => (Some(*code), None),
        Err(reason) => (None, reason.split('\'').nth(1)),
    }
}

/// Writes down how the engine ended.
async fn log_exit(
    exit: impl Future<Output = Exit>,
    process: Weak<ManagedProcess>,
    log: Arc<Mutex<ProcessLog>>,
) {
    let exit = exit.await;
    let process = process.upgrade();
    let killed = process.is_none_or(|process| process.killed.load(Ordering::SeqCst));
    let (code, signal) = exit_event(&exit, killed);
    let shown = code.map_or_else(|| "null".to_owned(), |code| code.to_string());
    let line = format!(
        "[m3] exited (code={shown}, signal={})",
        signal.unwrap_or("null")
    );
    let mut log = locked(&log);
    append_log_lines(&mut log.lines, &line);
    log.exit_code = code;
    if let Some(code) = code.filter(|code| *code != 0) {
        log.last_error = Some(format!("Exited with code {code}"));
    }
}

fn environment(env: &Env, spec: &LocalEngineLaunchSpec) -> Vec<(String, String)> {
    let mut env = env.to_vec();
    env.extend(spec.env.clone().into_iter().flatten());
    env
}

impl LocalEngineManager {
    async fn run_spec(
        &self,
        spec: LocalEngineLaunchSpec,
        timeout: Duration,
        env: &Env,
    ) -> CommandOutput {
        let env = environment(env, &spec);
        (self.run_command)(Command {
            command: spec.command,
            args: spec.args,
            timeout,
            env,
        })
        .await
    }

    /// `autoRegisterInGateway`.
    async fn auto_register_in_gateway(&self, adapter: &LocalEngineAdapter, launch_config: &Value) {
        if launch_config.get("autoRegister") == Some(&Value::Bool(false)) {
            return;
        }
        let base_url = engine_base_url(adapter, launch_config);
        let Some(existing) = self.settings.get_settings().await.inference_servers else {
            // Adding the default entry could replace one that is there, with its key.
            tracing::warn!(kind = adapter.kind, "could not register a local engine");
            return;
        };
        let id = match server_at(&existing, &base_url) {
            Some(server) => {
                let id = server.id.clone();
                if !server.enabled {
                    let update = ServerUpdate::Enable { id: id.clone() };
                    self.settings.update_settings(update).await;
                }
                id
            }
            None => {
                let id = engine_server_id(adapter.kind);
                let server = json!({
                    "displayName": format!("{} (Local)", adapter.display_name),
                    "baseUrl": base_url,
                    "apiKey": "",
                    "enabled": true,
                });
                let update = ServerUpdate::Add {
                    id: id.clone(),
                    server,
                };
                self.settings.update_settings(update).await;
                id
            }
        };
        self.settings.refresh(id).await;
    }

    /// `stopManagedProcess`.
    async fn stop_managed_process(
        &self,
        adapter: &LocalEngineAdapter,
        binary_path: &str,
        env: &Env,
    ) -> bool {
        let process = locked(&self.managed).get(adapter.kind).cloned();
        if let Some(process) = process {
            process.stop().await;
            locked(&self.managed).remove(adapter.kind);
            return true;
        }
        if stop_left_behind(&self.processes_path, adapter.kind).await {
            return true;
        }
        if adapter.kind != "lm-studio" {
            return false;
        }
        let stopped = self.run(binary_path, &["server", "stop"], CMD_TIMEOUT, env);
        stopped.await.exit_code == 0
    }

    /// `startManagedProcess`.
    async fn start_managed_process(
        &self,
        adapter: &LocalEngineAdapter,
        binary_path: &str,
        launch_config: &Value,
        env: &Env,
    ) -> Result<(), LocalEngineError> {
        let spec = (adapter.build_start)(binary_path, launch_config);
        if adapter.kind == "lm-studio" {
            let started = self.run_spec(spec, CMD_TIMEOUT, env).await;
            if started.exit_code == 0 {
                return Ok(());
            }
            let message = [js_trim(&started.stderr), js_trim(&started.stdout)];
            let message = message.into_iter().find(|text| !text.is_empty());
            let message = message.unwrap_or("Failed to start LM Studio server.");
            return Err(LocalEngineError::new(adapter, message));
        }
        // Its pid would be overwritten, and nothing could stop it any more.
        stop_left_behind(&self.processes_path, adapter.kind).await;
        let (process, ended) = self.spawn_managed(adapter, &spec, env)?;
        // An engine that ended has nothing more to show, so its failure need not wait.
        let _ = tokio::time::timeout(self.start_grace, ended).await;
        let log = locked(&process.log);
        if log.exit_code.is_none_or(|code| code == 0) {
            return Ok(());
        }
        let tail = log.lines.get(log.lines.len().saturating_sub(4)..);
        let tail = tail.unwrap_or_default().join("\n");
        Err(LocalEngineError::new(adapter, tail))
    }

    /// Starts the engine and keeps it, or does neither once `close` ran: both are under the lock
    /// `close` takes, so no engine outlives it.
    fn spawn_managed(
        &self,
        adapter: &LocalEngineAdapter,
        spec: &LocalEngineLaunchSpec,
        env: &Env,
    ) -> Result<(Arc<ManagedProcess>, impl Future + use<>), LocalEngineError> {
        let mut managed = locked(&self.managed);
        if self.closed.load(Ordering::SeqCst) {
            return Err(LocalEngineError::new(adapter, "The server is stopping."));
        }
        let failed = || {
            let message = format!("Failed to spawn {}", spec.command);
            LocalEngineError::new(adapter, message)
        };
        let child = spawn(&spec.command, &spec.args, environment(env, spec));
        let child = child.map_err(|_| failed())?;
        let pid = child.scope.pid().ok_or_else(failed)?;
        let args = spec.args.join(" ");
        let log = Arc::new(Mutex::new(ProcessLog {
            lines: vec![format!("[m3] started {} {args} (pid {pid})", spec.command)],
            ..ProcessLog::default()
        }));
        let outputs = [
            text_chunks(child.stdout).boxed(),
            text_chunks(child.stderr).boxed(),
        ];
        let outputs = outputs.map(|mut output| {
            let log = Arc::clone(&log);
            tokio::spawn(async move {
                while let Some(chunk) = output.next().await {
                    append_log_lines(&mut locked(&log).lines, &chunk);
                }
            })
        });
        let exit = child.scope.exit_code();
        let process = Arc::new(ManagedProcess {
            scope: child.scope,
            pid,
            log: Arc::clone(&log),
            killed: AtomicBool::new(false),
        });
        let exited = log_exit(exit, Arc::downgrade(&process), log);
        let (processes_path, kind) = (self.processes_path.clone(), adapter.kind);
        let exited = tokio::spawn(async move {
            exited.await;
            forget(&processes_path, kind, pid);
        });
        managed.insert(adapter.kind, Arc::clone(&process));
        remember(&self.processes_path, adapter.kind, pid);
        let ended = futures::future::join(exited, futures::future::join_all(outputs));
        Ok((process, ended))
    }

    pub async fn save_config(&self, kind: &str, launch_config: &Map<String, Value>) -> Value {
        self.save(kind, launch_config);
        json!({ "engine": self.inspect(self.adapter(kind)).await })
    }

    pub async fn control(
        &self,
        kind: &str,
        action: LocalEngineControlAction,
        launch_config: Option<&Map<String, Value>>,
    ) -> Result<Value, LocalEngineError> {
        let adapter = self.adapter(kind);
        if let Some(launch_config) = launch_config {
            self.save(kind, launch_config);
        }
        let launch_config = self.launch_config(adapter);
        let env = &self.settings.get_settings().await.environment;
        let name = &adapter.display_name;
        let Some(binary_path) = self.binary_path(adapter, env) else {
            let hint = (adapter.install_hint)(self.host.platform);
            let message = format!("{name} is not installed. Install it with: {hint}");
            return Err(LocalEngineError::new(adapter, message));
        };
        // In turns: a stop that ends beside a restart would take the new process for the old one.
        let changing = self.change(adapter, action, &binary_path, &launch_config, env);
        let message = (self.controls.with_lock(adapter.kind, Box::pin(changing))).await?;
        let engine = self.inspect(adapter).await;
        Ok(json!({ "engine": engine, "message": message }))
    }

    async fn change(
        &self,
        adapter: &LocalEngineAdapter,
        action: LocalEngineControlAction,
        binary_path: &str,
        launch_config: &Value,
        env: &Env,
    ) -> Result<String, LocalEngineError> {
        let name = &adapter.display_name;
        Ok(if action == LocalEngineControlAction::Stop {
            if self.stop_managed_process(adapter, binary_path, env).await {
                format!("Stopped {name}.")
            } else {
                format!(
                    "{name} is running externally (not started by Ortres): stop it from its own service manager."
                )
            }
        } else {
            let restart = action == LocalEngineControlAction::Restart;
            let managed = locked(&self.managed).contains_key(adapter.kind);
            if restart || managed {
                self.stop_managed_process(adapter, binary_path, env).await;
            }
            (self.start_managed_process(adapter, binary_path, launch_config, env)).await?;
            self.auto_register_in_gateway(adapter, launch_config).await;
            let done = if restart { "Restarted" } else { "Started" };
            let port = engine_port(adapter, launch_config);
            format!("{done} {name} on port {port}.")
        })
    }

    pub async fn update(&self, kind: &str) -> Result<Value, LocalEngineError> {
        let adapter = self.adapter(kind);
        let env = &self.settings.get_settings().await.environment;
        let name = &adapter.display_name;
        let platform = self.host.platform;
        let hint = (adapter.install_hint)(platform);
        let Some(binary_path) = self.binary_path(adapter, env) else {
            let message = format!("{name} is not installed. Install with: {hint}");
            return Err(LocalEngineError::new(adapter, message));
        };
        let spec = (adapter.build_update).and_then(|build| build(&binary_path, platform));
        let Some(spec) = spec else {
            let message = format!(
                "Automatic updates for {name} are not configured on {platform}. Update it using: {hint}"
            );
            return Err(LocalEngineError::new(adapter, message));
        };
        let version_args = &adapter.version_args;
        let previous = (self.get_version(&binary_path, version_args, true, env)).await;
        let updated = self.run_spec(spec, UPDATE_TIMEOUT, env).await;
        let output = combined_output(&updated);
        if updated.exit_code != 0 {
            let message = if output.is_empty() {
                format!(
                    "Update command failed with exit code {}.",
                    updated.exit_code
                )
            } else {
                output
            };
            return Err(LocalEngineError::new(adapter, message));
        }
        let refreshed = self.binary_path(adapter, env).unwrap_or(binary_path);
        let new = (self.get_version(&refreshed, version_args, true, env)).await;
        let message = if previous == new {
            let version = new.as_deref().unwrap_or("installed");
            format!("{name} is up to date ({version}).")
        } else {
            let previous = previous.as_deref().unwrap_or("unknown");
            let new = new.as_deref().unwrap_or("latest");
            format!("Updated {name} from {previous} to {new}.")
        };
        let mut result = json!({ "kind": kind, "updated": true });
        if let Some(previous) = previous {
            result["previousVersion"] = previous.into();
        }
        if let Some(new) = new {
            result["newVersion"] = new.into();
        }
        result["message"] = message.into();
        if let Some(output) = output_field(&output) {
            result["output"] = output;
        }
        Ok(result)
    }

    /// Warms the model with an empty prompt, so it stays loaded in memory.
    async fn load_in_ollama(
        &self,
        adapter: &LocalEngineAdapter,
        model: &str,
    ) -> Result<(), LocalEngineError> {
        let base_url = engine_base_url(adapter, &self.launch_config(adapter));
        let root_url = base_url.strip_suffix("/v1").unwrap_or(&base_url);
        let url = format!("{root_url}/api/generate");
        let payload = json!({ "model": model, "prompt": "", "keep_alive": "10m" });
        let request = (self.http)(HttpRequest {
            url: url.clone(),
            body: Some(payload.to_string()),
        });
        let error = match tokio::time::timeout(LOAD_TIMEOUT, request).await {
            Ok(Some(_)) => return Ok(()),
            Ok(None) => format!("HttpClientError: Transport error (POST {url})"),
            Err(_) => "TimeoutError: Operation timed out after '1m'".to_owned(),
        };
        let message = format!("Failed to load {model} in Ollama: {error}");
        Err(LocalEngineError::new(adapter, message))
    }

    pub async fn manage_model(
        &self,
        kind: &str,
        action: LocalEngineModelAction,
        model: &str,
    ) -> Result<Value, LocalEngineError> {
        use LocalEngineModelAction::{Delete, Load, Pull, Unload};
        let adapter = self.adapter(kind);
        let env = &self.settings.get_settings().await.environment;
        let name = &adapter.display_name;
        let Some(binary_path) = self.binary_path(adapter, env) else {
            let message = format!("{name} is not installed.");
            return Err(LocalEngineError::new(adapter, message));
        };
        let args = match (adapter.kind, action) {
            ("ollama", Pull) => vec!["pull", model],
            ("ollama", Delete) => vec!["rm", model],
            ("ollama", Unload) => vec!["stop", model],
            ("ollama", Load) => {
                self.load_in_ollama(adapter, model).await?;
                return Ok(json!({
                    "ok": true,
                    "message": format!("Loaded {model} in Ollama."),
                    "engine": self.inspect(adapter).await,
                }));
            }
            ("lm-studio", Pull) => vec!["get", model, "--yes"],
            ("lm-studio", Load) => vec!["load", model],
            ("lm-studio", Unload) => vec!["unload", model],
            ("lm-studio", Delete) => {
                return Err(LocalEngineError::new(
                    adapter,
                    "LM Studio CLI does not support deleting models via CLI; remove it in LM Studio.",
                ));
            }
            _ => {
                let action = action.as_str();
                let message = format!(
                    "{name} does not support '{action}' directly. Set the model in Launch Options and restart the engine."
                );
                return Err(LocalEngineError::new(adapter, message));
            }
        };
        let done = self.run(&binary_path, &args, MODEL_OP_TIMEOUT, env).await;
        let output = combined_output(&done);
        let action = action.as_str();
        if done.exit_code != 0 {
            let message = if output.is_empty() {
                format!("{name} {action} failed (exit {}).", done.exit_code)
            } else {
                output
            };
            return Err(LocalEngineError::new(adapter, message));
        }
        let mut result = json!({
            "ok": true,
            "message": format!("{action} succeeded for {model}."),
        });
        if let Some(output) = output_field(&output) {
            result["output"] = output;
        }
        result["engine"] = self.inspect(adapter).await;
        Ok(result)
    }
}
