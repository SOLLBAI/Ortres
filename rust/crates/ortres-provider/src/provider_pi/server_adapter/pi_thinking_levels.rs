#![allow(dead_code)]

//! Port of `adapter.ts` lines 471-781 (#2602): `makePiAdapterV2`, what `openSession` does before
//! the session exists, starting Pi, sending a prompt and the steer status.

use std::path::Path;
use std::sync::{Arc, Mutex};

use futures::FutureExt;
use futures::future::BoxFuture;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::OnceCell;

use super::{
    PI_PROVIDER, PI_PROVIDER_CAPABILITIES_V2, PendingPromptResponse, PiAdapterServices,
    PiAdapterV2Options, PiFailure, PiGate, PiSession, PiSessionContext, StartedPi,
    decode_session_line::decode_session_line, lock, runtime::start_pi_runtime,
};
use crate::adapter_event::{ProviderAdapterV2Event, SteerStatus, SteerUpdated};
use crate::provider_adapter_error::ProviderAdapterV2Error;
use crate::provider_adapter_input::ProviderAdapterV2OpenSessionInput;
use crate::provider_core::selection_transition::turn_scoped_selection_transition;
use crate::provider_core::server_provider_adapter::{
    OrchestrationV2ProviderCapabilities, ProviderAdapterV2, ProviderAdapterV2SessionRuntime,
    ProviderSelectionTransitionInput, ProviderSelectionTransitionPlan,
};
use crate::provider_pi::settings::ToolProfile;
use crate::server_adapter_prompt_resolution::PiPromptSend;
use crate::server_gateway::unmanaged_pi_gateway_source;
use crate::server_mcp_injection::{
    BuildPiRpcLaunchInput, PiGatewayLaunch, PiLaunchArgsResolution, build_pi_rpc_launch,
    materialize_pi_t3_mcp_extension, resolve_pi_launch_args, resolve_pi_tool_profile,
};
use crate::server_mcp_session::McpProviderSessionConfig;
use crate::server_rpc::{PiRpcSpawnOptions, host_platform, make_pi_rpc_connection};

/// What `openSession` settles once and every start of Pi in the session uses again.
pub struct PiLaunchPlan {
    pub mcp_session: Option<McpProviderSessionConfig>,
    pub extension_path: String,
    pub gateway: Option<PiGatewayLaunch>,
    pub tool_profile: ToolProfile,
}

/// What `startConnection` reads.
pub struct PiStart<'a> {
    pub options: &'a PiAdapterV2Options,
    pub services: &'a PiAdapterServices,
    pub input: &'a ProviderAdapterV2OpenSessionInput,
    pub cwd: &'a str,
    pub launch_args: &'a [String],
    pub plan: &'a PiLaunchPlan,
}

/// `startConnection`.
pub async fn start_connection(
    start: PiStart<'_>,
    session_path: Option<&str>,
) -> Result<StartedPi, PiFailure> {
    let PiStart {
        options,
        services,
        input,
        cwd,
        launch_args,
        plan,
    } = start;
    let mut environment = options.environment.clone();
    // `PortScanner.AGENT_THREAD_ENV`.
    environment.insert("ORTRES_THREAD_ID".to_owned(), input.thread_id.clone());
    let launch = build_pi_rpc_launch(&BuildPiRpcLaunchInput {
        launch_args: launch_args.to_vec(),
        environment,
        mcp_session: plan.mcp_session.clone(),
        extension_path: Some(plan.extension_path.clone()),
        gateway: plan.gateway.clone(),
        session_path: session_path.map(str::to_owned),
        runtime_mode: serde_json::to_value(input.runtime_policy.runtime_mode)
            .ok()
            .and_then(|mode| mode.as_str().map(str::to_owned)),
        tool_profile: Some(plan.tool_profile.clone()),
        ..BuildPiRpcLaunchInput::default()
    });
    let default_binary = options
        .default_binary
        .clone()
        .unwrap_or_else(|| "pi".to_owned());
    let binary = if options.settings.binary_path.is_empty() {
        default_binary.clone()
    } else {
        options.settings.binary_path.clone()
    };
    let scoped = services
        .agent_scope
        .wrap(
            binary,
            launch.args,
            default_binary,
            Some(input.thread_id.clone()),
            Some(launch.env.clone()),
            None,
            None,
        )
        .await;
    let stop_scope = stop_scope_once(services, scoped.unit.clone());
    let connection = make_pi_rpc_connection(
        &services.resolve_spawn,
        &PiRpcSpawnOptions {
            command: scoped.command,
            args: scoped.args,
            cwd: Some(cwd.to_owned()),
            env: launch.env,
        },
        host_platform(),
    )
    .await;
    let connection = match connection {
        Ok(connection) => Arc::new(connection),
        Err(error) => {
            stop_scope().await;
            return Err(error.into());
        }
    };
    // Its tools carry ORTRES_THREAD_ID, so port discovery must scan while Pi runs.
    let release = Arc::new(Mutex::new(
        services.host.track_agent.as_ref().map(|track| track()),
    ));
    // Detached children can keep stdout open after Pi exits.
    let watcher = scoped.unit.is_some().then(|| {
        let connection = Arc::clone(&connection);
        let stop_scope = Arc::clone(&stop_scope);
        tokio::spawn(async move {
            // Either way Pi is gone, which is all this waits for.
            let _ = connection.exited().await;
            stop_scope().await;
        })
        .abort_handle()
    });
    let owned = Arc::clone(&connection);
    let close = Arc::new(move || -> BoxFuture<'static, ()> {
        let (connection, release, stop_scope, watcher) = (
            Arc::clone(&owned),
            Arc::clone(&release),
            Arc::clone(&stop_scope),
            watcher.clone(),
        );
        async move {
            if let Some(watcher) = watcher {
                watcher.abort();
            }
            let release = lock(&release).take();
            if let Some(release) = release {
                release();
            }
            connection.terminate().await;
            // Detached work is reaped after Pi ended.
            stop_scope().await;
        }
        .boxed()
    });
    Ok(StartedPi {
        connection,
        close,
        t3_extension: launch.t3_extension,
    })
}

/// `Effect.cached(agentScope.stop(scopeUnit))`.
fn stop_scope_once(
    services: &PiAdapterServices,
    unit: Option<String>,
) -> Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync> {
    let scope = Arc::clone(&services.agent_scope);
    let stopped = Arc::new(OnceCell::new());
    Arc::new(move || {
        let (scope, stopped, unit) = (Arc::clone(&scope), Arc::clone(&stopped), unit.clone());
        async move {
            let Some(unit) = unit else { return };
            stopped.get_or_init(|| scope.stop(unit)).await;
        }
        .boxed()
    })
}

/// `sessionHeaderNamesCwd`: a workspace handoff restarts Pi in a new cwd, but the session header
/// still names the old one.
pub async fn session_header_names_cwd(session_file: &str, cwd: &str) -> bool {
    let Ok(file) = tokio::fs::File::open(session_file).await else {
        return true;
    };
    let mut header = Vec::new();
    match BufReader::new(file).read_until(b'\n', &mut header).await {
        Ok(0) | Err(_) => return true,
        Ok(_) => {}
    }
    while header
        .last()
        .is_some_and(|byte| matches!(byte, b'\n' | b'\r'))
    {
        header.pop();
    }
    let decoded = decode_session_line(&header);
    let Some(session_cwd) = decoded.as_ref().and_then(|line| line["cwd"].as_str()) else {
        return true;
    };
    session_cwd == cwd || session_cwd == real_path(cwd).await
}

/// `fileSystem.realPath`, or the path itself when it cannot be resolved.
async fn real_path(path: &str) -> String {
    let Ok(real) = tokio::fs::canonicalize(Path::new(path)).await else {
        return path.to_owned();
    };
    let real = real.to_string_lossy().into_owned();
    // Windows canonical paths are verbatim ones; Pi writes the plain form.
    if let Some(share) = real.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{share}");
    }
    match real.strip_prefix(r"\\?\") {
        Some(plain) => plain.to_owned(),
        None => real,
    }
}

impl PiSession {
    /// `sessionHeaderNamesCwd`, in this session's cwd.
    pub async fn session_header_names_cwd(&self, session_file: &str) -> bool {
        session_header_names_cwd(session_file, &self.cwd).await
    }

    /// `startConnection()` again, for a session that is already open.
    pub async fn restart_connection(&self) -> Result<StartedPi, PiFailure> {
        start_connection(
            PiStart {
                options: &self.options,
                services: &self.services,
                input: &self.input,
                cwd: &self.cwd,
                launch_args: &self.resolved_launch_args,
                plan: &self.launch,
            },
            None,
        )
        .await
    }

    /// `sendPrompt`.
    pub async fn send_prompt(&self, prompt: PiPromptSend) -> Result<(), PiFailure> {
        let (connection, record, id) = {
            let mut state = self.state();
            if state.native_compacting {
                state.held_prompts.push(prompt);
                return Ok(());
            }
            let id = format!("t3-prompt-{}", state.next_prompt_id);
            state.next_prompt_id += 1;
            let mut record = prompt.record.clone();
            if let Value::Object(record) = &mut record {
                record.insert("id".to_owned(), json!(id));
            }
            if state.pending_prompt_responses_drained.is_none() {
                state.pending_prompt_responses_drained = Some(PiGate::new());
            }
            // Listed before it is sent: the pump can read the answer before `send` returns.
            state.pending_prompt_responses.push(PendingPromptResponse {
                id: id.clone(),
                prompt,
            });
            (Arc::clone(&state.started.connection), record, id)
        };
        let sent = connection.send(&record).await;
        if sent.is_err() {
            let drained = {
                let mut state = self.state();
                state
                    .pending_prompt_responses
                    .retain(|pending| pending.id != id);
                if state.pending_prompt_responses.is_empty() {
                    state.pending_prompt_responses_drained.take()
                } else {
                    None
                }
            };
            // Nothing will answer, so whoever waits for the answers must not wait for this one.
            if let Some(drained) = drained {
                drained.succeed();
            }
        }
        Ok(sent?)
    }

    /// `emitSteerStatus`.
    pub fn emit_steer_status(
        &self,
        turn: &super::ActivePiTurn,
        message_id: &str,
        status: SteerStatus,
    ) {
        self.emit(ProviderAdapterV2Event::SteerUpdated(SteerUpdated {
            driver: self.driver.clone(),
            thread_id: turn.turn_input.thread_id.clone(),
            run_id: turn.turn_input.run_id.clone(),
            message_id: message_id.to_owned(),
            status,
        }));
    }
}

/// `makePiAdapterV2`.
pub fn make_pi_adapter_v2(
    options: PiAdapterV2Options,
    services: PiAdapterServices,
) -> Arc<dyn ProviderAdapterV2> {
    let driver = options
        .driver_kind
        .clone()
        .unwrap_or_else(|| PI_PROVIDER.to_owned());
    Arc::new(PiAdapter {
        options: Arc::new(options),
        services,
        driver,
    })
}

struct PiAdapter {
    options: Arc<PiAdapterV2Options>,
    services: PiAdapterServices,
    driver: String,
}

impl ProviderAdapterV2 for PiAdapter {
    fn instance_id(&self) -> &str {
        &self.options.instance_id
    }

    fn driver(&self) -> &str {
        &self.driver
    }

    fn get_capabilities(
        &self,
    ) -> BoxFuture<'static, Result<OrchestrationV2ProviderCapabilities, ProviderAdapterV2Error>>
    {
        let driver = self.driver.clone();
        async move {
            serde_json::from_value(PI_PROVIDER_CAPABILITIES_V2.clone())
                .map_err(|_| ProviderAdapterV2Error::Capabilities { driver })
        }
        .boxed()
    }

    fn plan_selection_transition(
        &self,
        _input: ProviderSelectionTransitionInput,
    ) -> BoxFuture<'static, Result<ProviderSelectionTransitionPlan, ProviderAdapterV2Error>> {
        let driver = self.driver.clone();
        async move {
            serde_json::to_value(turn_scoped_selection_transition()).map_err(|error| {
                ProviderAdapterV2Error::Protocol {
                    driver,
                    detail: error.to_string(),
                    reason: None,
                    payload: None,
                    cause: None,
                }
            })
        }
        .boxed()
    }

    fn open_session(
        &self,
        input: ProviderAdapterV2OpenSessionInput,
    ) -> BoxFuture<'static, Result<Arc<dyn ProviderAdapterV2SessionRuntime>, ProviderAdapterV2Error>>
    {
        open_session(
            Arc::clone(&self.options),
            self.services.clone(),
            self.driver.clone(),
            input,
        )
        .boxed()
    }
}

/// `openSession`.
async fn open_session(
    options: Arc<PiAdapterV2Options>,
    services: PiAdapterServices,
    driver: String,
    input: ProviderAdapterV2OpenSessionInput,
) -> Result<Arc<dyn ProviderAdapterV2SessionRuntime>, ProviderAdapterV2Error> {
    let cwd = input
        .runtime_policy
        .cwd
        .clone()
        .unwrap_or_else(|| services.host.cwd.clone());
    let mcp_session = services.mcp_sessions.read(&input.thread_id);
    let provider_session_id = input.provider_session_id.clone();
    let open_error = |cause: Value| ProviderAdapterV2Error::OpenSession {
        driver: driver.clone(),
        provider_session_id: provider_session_id.clone(),
        requires_sign_in: None,
        cause: Some(Box::new(cause)),
    };
    // The permission hook is loaded without MCP credentials too; otherwise Supervised would be
    // unrestricted.
    let extension_path = materialize_pi_t3_mcp_extension(&services.host.provider_status_cache_dir)
        .map_err(|error| open_error(PiFailure::from(error).to_cause()))?;
    let launch_args = match resolve_pi_launch_args(&options.settings.launch_args) {
        PiLaunchArgsResolution::Ok { args } => args,
        PiLaunchArgsResolution::Err { message } => {
            return Err(ProviderAdapterV2Error::Protocol {
                driver,
                detail: message,
                reason: None,
                payload: None,
                cause: None,
            });
        }
    };
    let gateway = options
        .gateway
        .clone()
        .unwrap_or_else(unmanaged_pi_gateway_source)
        .for_session(mcp_session.as_ref())
        .await;
    let launch = Arc::new(PiLaunchPlan {
        mcp_session,
        extension_path,
        gateway,
        tool_profile: resolve_pi_tool_profile(
            options.settings.tool_profile.clone(),
            options.linked_to_inference_server,
        ),
    });
    // Spawning on a session from another cwd would skip the handoff fork in `register_thread`.
    let initial_session_path = match input.initial_native_thread_id.as_deref() {
        Some(path) if session_header_names_cwd(path, &cwd).await => Some(path.to_owned()),
        _ => None,
    };
    let started = start_connection(
        PiStart {
            options: &options,
            services: &services,
            input: &input,
            cwd: &cwd,
            launch_args: &launch_args,
            plan: &launch,
        },
        initial_session_path.as_deref(),
    )
    .await
    .map_err(|cause| open_error(cause.to_cause()))?;
    Ok(start_pi_runtime(PiSession::new(PiSessionContext {
        options,
        services,
        input,
        cwd,
        resolved_launch_args: launch_args,
        initial_session_path,
        started,
        launch,
    })))
}
