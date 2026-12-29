//! Lines 313 to the end: the browser, the ordered phases, and `make`.

use std::any::Any;
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use futures::FutureExt;
use ortres_store::payload_scalars::format_iso_millis;
use serde_json::{Value, json};
use tokio::sync::watch;
use tracing::Instrument;

use super::{
    AutoBootstrapWelcomeTargets, CommandGate, ScopedTask, ServerRuntimeMode,
    ServerRuntimeStartupError, StartupCause, StartupConfig, StartupInputs, auto_pull_projects,
    make_command_gate, resolve_auto_bootstrap_welcome_targets, resolve_welcome_base,
};
use crate::compile_cache::flush_compile_cache;
use crate::net::resolve_local_origin;
use crate::server_activation::ServerActivation;

/// `resolveStartupBrowserTarget`.
async fn resolve_startup_browser_target(
    config: &StartupConfig,
    inputs: &dyn StartupInputs,
) -> Result<String, StartupCause> {
    let base_target = match &config.dev_url {
        Some(dev_url) => dev_url.clone(),
        None => resolve_local_origin(config.host.as_deref(), config.port),
    };
    if config.mode == ServerRuntimeMode::Desktop {
        Ok(base_target)
    } else {
        inputs.issue_startup_pairing_url(&base_target).await
    }
}

/// Prints the one-time admin pairing URL to stdout only; logger records reach trace files and
/// collectors.
fn announce_startup_pairing_url(inputs: &dyn StartupInputs, pairing_url: &str) {
    tracing::info!("Authentication required. Open Ortres using the pairing URL.");
    inputs.console_log(&format!("  pairingUrl: {pairing_url}"));
}

/// `maybeOpenBrowser`.
async fn maybe_open_browser(config: &StartupConfig, inputs: &dyn StartupInputs, target: &str) {
    if config.no_browser {
        return;
    }
    // The error records the command line, which carries the pairing token: it stays unlogged.
    if inputs.launch_browser(target).await.is_err() {
        tracing::info!(
            hint = "Open the pairing URL above in your browser.",
            "browser auto-open unavailable"
        );
    }
}

/// `runStartupPhase`.
fn run_startup_phase<F: Future>(
    phase: &'static str,
    effect: F,
) -> tracing::instrument::Instrumented<F> {
    effect.instrument(tracing::info_span!(
        "server.startup.phase",
        "startup.phase" = phase
    ))
}

/// `options.activate`, `options.awaitAuxiliaryParked` and `options.abort`.
pub type StartupHook = ServerActivation;
type AbortHook = Option<
    Arc<dyn Fn(ServerRuntimeStartupError) -> futures::future::BoxFuture<'static, ()> + Send + Sync>,
>;

/// `StartupOptions`, and the `ServerActivation` that `make` reads from its context.
#[derive(Clone, Default)]
pub struct StartupOptions {
    pub activation: ServerActivation,
    pub activate: StartupHook,
    pub await_auxiliary_parked: StartupHook,
    /// It only signals: waiting here for `shutdown` would wait for itself.
    pub abort: AbortHook,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `startEffectWorkerWithRelay`: the worker is interrupted when the relay does not start.
pub async fn start_effect_worker_with_relay<E>(
    activation: ServerActivation,
    run_worker: impl Future<Output = ()> + Send + 'static,
    start_relay: impl Future<Output = Result<(), E>>,
    worker_fiber_ref: &Mutex<Option<ScopedTask>>,
) -> Result<(), E> {
    struct Owned<'a>(Option<&'a Mutex<Option<ScopedTask>>>);
    impl Drop for Owned<'_> {
        fn drop(&mut self) {
            if let Some(worker_fiber_ref) = self.0 {
                lock(worker_fiber_ref).take();
            }
        }
    }

    let (worker_fiber, parked) = ScopedTask::parked(activation, run_worker);
    *lock(worker_fiber_ref) = Some(worker_fiber);
    let mut owned = Owned(Some(worker_fiber_ref));
    let _ = parked.await;
    let started = start_relay.await;
    if started.is_err() {
        let worker_fiber = lock(worker_fiber_ref).take();
        if let Some(worker_fiber) = worker_fiber {
            worker_fiber.interrupt().await;
        }
    }
    owned.0 = None;
    started
}

/// `runOrderedV2StartupPhases`.
async fn run_ordered_v2_startup_phases<Recovery, Bootstrap>(
    import_legacy_shells: impl Future<Output = Result<(), StartupCause>>,
    recover: impl Future<Output = Result<Recovery, StartupCause>>,
    recover_delegated_tasks: impl Future<Output = Result<(), StartupCause>>,
    start_effect_worker: impl Future<Output = Result<(), StartupCause>>,
    auto_bootstrap: impl Future<Output = Result<Bootstrap, StartupCause>>,
) -> Result<(Recovery, Bootstrap), StartupCause> {
    import_legacy_shells.await?;
    let recovery = recover.await?;
    recover_delegated_tasks.await?;
    start_effect_worker.await?;
    let bootstrap = auto_bootstrap.await?;
    Ok((recovery, bootstrap))
}

/// What the layer's scope holds.
#[derive(Default)]
struct Scope {
    /// `None` once closed: a task forked after that is interrupted at once.
    forks: Mutex<Option<Vec<ScopedTask>>>,
    effect_worker_fiber: Mutex<Option<ScopedTask>>,
}

pub(super) struct Startup {
    config: StartupConfig,
    inputs: Arc<dyn StartupInputs>,
    options: StartupOptions,
    pub(super) command_gate: Arc<CommandGate>,
    http_listening: watch::Sender<bool>,
    scope: Scope,
}

impl Startup {
    /// `forkParked`.
    async fn fork_parked(&self, effect: impl Future<Output = ()> + Send + 'static) {
        let (task, parked) = ScopedTask::parked(self.options.activation.clone(), effect);
        if let Some(forks) = lock(&self.scope.forks).as_mut() {
            forks.push(task);
        }
        let _ = parked.await;
    }

    fn publish(&self, event_type: &str, payload: Value) {
        self.inputs.publish_lifecycle_event(json!({
            "version": 1,
            "type": event_type,
            "payload": payload,
        }));
    }

    fn publish_legacy_migration(&self, status: &str, total_thread_count: i64) {
        self.publish(
            "legacyThreadMigration",
            json!({ "status": status, "totalThreadCount": total_thread_count }),
        );
    }

    async fn run(self: Arc<Self>) -> Result<(), StartupCause> {
        let inputs = &*self.inputs;
        let config = &self.config;

        tracing::debug!("startup phase: starting keybindings runtime");
        run_startup_phase("keybindings.start", async {
            if let Err(error) = inputs.start_keybindings().await {
                tracing::warn!(%error, "failed to start keybindings runtime");
            }
        })
        .await;

        tracing::debug!("startup phase: starting server settings runtime");
        run_startup_phase("settings.start", async {
            if let Err(error) = inputs.start_server_settings().await {
                tracing::warn!(%error, "failed to start server settings runtime");
            }
        })
        .await;

        let (cwd, project_name) = resolve_welcome_base(config);
        let environment = inputs.get_descriptor().await;
        let legacy_migration_thread_count = inputs.pending_thread_count().await?;
        if legacy_migration_thread_count > 0 {
            self.publish_legacy_migration("running", legacy_migration_thread_count);
        }
        let (recovery, bootstrap_targets) = run_ordered_v2_startup_phases(
            run_startup_phase("orchestration-v2.legacy-v1.import-shells", async {
                let summary = inputs.reconcile_shells().await?;
                if summary.imported_thread_count != 0 {
                    tracing::info!(?summary, "Imported legacy v1 thread shells");
                }
                Ok(())
            }),
            run_startup_phase("orchestration-v2.recovery", inputs.recover()),
            run_startup_phase(
                "orchestration-v2.delegated-tasks.recover",
                inputs.recover_delegated_tasks(),
            ),
            run_startup_phase(
                "orchestration-v2.effect-worker.start",
                start_effect_worker_with_relay(
                    self.options.activation.clone(),
                    inputs.run_effect_worker(),
                    inputs.start_relay(),
                    &self.scope.effect_worker_fiber,
                ),
            ),
            async {
                if !config.auto_bootstrap_project_from_cwd {
                    return Ok(AutoBootstrapWelcomeTargets::default());
                }
                run_startup_phase(
                    "welcome.autobootstrap",
                    resolve_auto_bootstrap_welcome_targets(&config.cwd, inputs),
                )
                .await
            },
        )
        .await?;
        tracing::info!(?recovery, "V2 orchestration recovery completed");

        // Runs after activation: the status check fetches every enabled project's remote, and
        // awaiting it here held command readiness for that long.
        let auto_pull = Arc::clone(&self.inputs);
        self.fork_parked(async move {
            let loaded: Result<(), StartupCause> = run_startup_phase("projects.auto-pull", async {
                let projects = auto_pull.list_shells().await?;
                let settings = auto_pull.get_settings().await?;
                auto_pull_projects(&*auto_pull, &projects, &settings).await;
                Ok(())
            })
            .await;
            if let Err(cause) = loaded {
                tracing::warn!(%cause, "Failed to load projects for automatic pull");
            }
        })
        .await;

        let startup = Arc::clone(&self);
        self.fork_parked(async move {
            let summary = startup.inputs.import_pending_transcripts().await;
            if summary.imported_thread_count != 0 {
                tracing::info!(?summary, "Hydrated legacy v1 thread transcripts");
            }
            if legacy_migration_thread_count > 0 {
                startup.publish_legacy_migration("complete", legacy_migration_thread_count);
            }
        })
        .await;

        let startup = Arc::clone(&self);
        self.fork_parked(async move {
            if let Err(error) = startup.present().await {
                tracing::debug!(%error, "startup access output failed");
            }
        })
        .await;

        tracing::debug!("startup phase: waiting for http listener");
        run_startup_phase("http.wait", async {
            // The sender lives as long as `self`.
            let _ = self
                .http_listening
                .subscribe()
                .wait_for(|listening| *listening)
                .await;
        })
        .await;
        run_startup_phase("auxiliary-roots.parked", async {
            if let Some(parked) = &self.options.await_auxiliary_parked {
                parked().await;
            }
        })
        .await;

        let update_outcome = inputs.prepare_trial(&config.base_dir).await?;

        tracing::debug!(
            environment_id = environment["environmentId"].as_str(),
            cwd,
            project_name,
            bootstrap_project_id = bootstrap_targets.bootstrap_project_id,
            bootstrap_thread_id = bootstrap_targets.bootstrap_thread_id,
            "startup phase: publishing welcome event"
        );
        run_startup_phase("welcome.publish", async {
            let mut payload = json!({
                "environment": environment.clone(),
                "cwd": cwd,
                "projectName": project_name,
            });
            if let Some(project_id) = bootstrap_targets.bootstrap_project_id {
                payload["bootstrapProjectId"] = Value::from(project_id);
            }
            if let Some(thread_id) = bootstrap_targets.bootstrap_thread_id {
                payload["bootstrapThreadId"] = Value::from(thread_id);
            }
            self.publish("welcome", payload);
        })
        .await;

        if let Some(activate) = &self.options.activate {
            activate().await;
        }
        tracing::debug!("Accepting commands");
        self.command_gate.signal_command_ready();
        tracing::debug!("startup phase: publishing ready event");
        run_startup_phase("ready.publish", async {
            let mut payload = json!({
                "at": format_iso_millis(inputs.date_time_now()),
                "environment": environment,
            });
            if let Some(update_outcome) = update_outcome {
                payload["updateOutcome"] = update_outcome;
            }
            self.publish("ready", payload);
        })
        .await;
        tracing::debug!("startup phase: complete");
        flush_compile_cache();
        Ok(())
    }

    /// The headless access output, or the pairing URL and the browser.
    async fn present(&self) -> Result<(), StartupCause> {
        let inputs = &*self.inputs;
        if self.config.headless {
            tracing::debug!("startup phase: headless access info");
            let output = inputs.headless_serve_output().await?;
            run_startup_phase("headless.output", async { inputs.console_log(&output) }).await;
        } else {
            tracing::debug!("startup phase: browser open check");
            let target = resolve_startup_browser_target(&self.config, inputs).await?;
            if self.config.mode != ServerRuntimeMode::Desktop {
                announce_startup_pairing_url(inputs, &target);
            }
            run_startup_phase(
                "browser.open",
                maybe_open_browser(&self.config, inputs, &target),
            )
            .await;
        }
        Ok(())
    }

    fn shutting_down(config: &StartupConfig) -> ServerRuntimeStartupError {
        ServerRuntimeStartupError::new(config, "Server runtime is shutting down.")
    }
}

fn panic_message(payload: &(dyn Any + Send)) -> &str {
    payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("the startup task panicked")
}

/// `ServerRuntimeStartup`. `shutdown` runs the finalizer; dropping it only interrupts.
pub struct ServerRuntimeStartup {
    pub(super) startup: Arc<Startup>,
    /// `None` once shutdown has begun.
    task: Mutex<Option<ScopedTask>>,
}

impl ServerRuntimeStartup {
    pub async fn await_command_ready(&self) -> Result<(), ServerRuntimeStartupError> {
        self.startup.command_gate.await_command_ready().await
    }

    pub fn mark_http_listening(&self) {
        self.startup.http_listening.send_replace(true);
    }

    pub async fn enqueue_command<A, E>(
        &self,
        effect: impl Future<Output = Result<A, E>> + Send + 'static,
    ) -> Result<A, E>
    where
        A: Send + 'static,
        E: From<ServerRuntimeStartupError> + Send + 'static,
    {
        self.startup.command_gate.enqueue_command(effect).await
    }

    /// Closes the layer's scope: what startup forked is interrupted, then orchestration stops.
    pub async fn shutdown(&self) {
        let task = lock(&self.task).take();
        let Some(task) = task else {
            return;
        };
        task.interrupt().await;
        let startup = &*self.startup;
        let forks = lock(&startup.scope.forks).take();
        for fork in forks.into_iter().flatten().rev() {
            fork.interrupt().await;
        }
        async {
            startup
                .command_gate
                .fail_command_ready(Startup::shutting_down(&startup.config));
            let worker_fiber = lock(&startup.scope.effect_worker_fiber).take();
            if let Some(worker_fiber) = worker_fiber {
                worker_fiber.interrupt().await;
            }
            let inputs = &*startup.inputs;
            let reconciled = AssertUnwindSafe(async {
                let prepared = AssertUnwindSafe(inputs.prepare_for_shutdown())
                    .catch_unwind()
                    .await;
                let stopped = inputs.shutdown_provider_sessions().await;
                match prepared {
                    Ok(prepared) => prepared?,
                    Err(defect) => return Err(panic_message(&*defect).into()),
                }
                stopped?;
                inputs.reconcile_on_shutdown().await
            })
            .catch_unwind()
            .await;
            match reconciled {
                Ok(Ok(reconciliation)) => tracing::info!(
                    ?reconciliation,
                    "V2 orchestration shutdown reconciliation completed"
                ),
                Ok(Err(cause)) => tracing::warn!(
                    %cause,
                    "V2 orchestration shutdown reconciliation failed"
                ),
                Err(defect) => tracing::warn!(
                    cause = panic_message(&*defect),
                    "V2 orchestration shutdown reconciliation failed"
                ),
            }
        }
        .instrument(tracing::info_span!("server.shutdown"))
        .await;
        startup.command_gate.close();
    }
}

impl Drop for ServerRuntimeStartup {
    fn drop(&mut self) {
        // Also after a `shutdown` that was cut off.
        lock(&self.task).take();
        let startup = &self.startup;
        startup
            .command_gate
            .fail_command_ready(Startup::shutting_down(&startup.config));
        lock(&startup.scope.forks).take();
        lock(&startup.scope.effect_worker_fiber).take();
        startup.command_gate.close();
    }
}

/// `make`: forks the startup and answers at once.
fn make(
    config: StartupConfig,
    inputs: Arc<dyn StartupInputs>,
    options: StartupOptions,
) -> ServerRuntimeStartup {
    let command_gate = Arc::new(make_command_gate(Startup::shutting_down(&config)));
    let startup = Arc::new(Startup {
        config,
        inputs,
        options,
        command_gate,
        http_listening: watch::Sender::new(false),
        scope: Scope {
            forks: Mutex::new(Some(Vec::new())),
            effect_worker_fiber: Mutex::new(None),
        },
    });
    let running = Arc::clone(&startup);
    let span = tracing::info_span!(
        parent: None,
        "server.startup",
        "server.mode" = startup.config.mode.as_str(),
        "server.port" = startup.config.port,
        "server.host" = startup.config.host.as_deref().unwrap_or("default"),
    );
    let task = ScopedTask::spawn(
        async move {
            let exit = AssertUnwindSafe(Arc::clone(&running).run())
                .catch_unwind()
                .await;
            let cause = match exit {
                Ok(Ok(())) => return,
                Ok(Err(cause)) => cause.to_string(),
                Err(defect) => panic_message(&*defect).to_owned(),
            };
            tracing::error!(cause, "server runtime startup failed");
            let error = ServerRuntimeStartupError::new(&running.config, cause);
            running.command_gate.fail_command_ready(error.clone());
            if let Some(abort) = &running.options.abort {
                abort(error).await;
            }
        }
        .instrument(span),
    );
    ServerRuntimeStartup {
        startup,
        task: Mutex::new(Some(task)),
    }
}

/// `layerWithOptions`.
pub fn layer_with_options(
    config: StartupConfig,
    inputs: Arc<dyn StartupInputs>,
    options: StartupOptions,
) -> ServerRuntimeStartup {
    make(config, inputs, options)
}
