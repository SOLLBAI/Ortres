//! `serverRuntimeStartup.test.ts` and `serverRuntimeStartup.autoPull.test.ts`.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use futures::FutureExt;
use futures::future::BoxFuture;
use ortres_orchestration::legacy_legacy_v1_thread_importer::LegacyV1ImportSummary;
use ortres_orchestration::provider_runtime_recovery_service::ProviderRuntimeReconciliationSummary;
use ortres_orchestration::thread_launch_service::{
    ThreadLaunchError, ThreadLaunchFailure, ThreadLaunchInput, ThreadLaunchOperation,
};
use ortres_orchestration::thread_management_service::{
    ThreadManagementError, ThreadManagementFailure,
};
use ortres_shared::server_settings::ServerSettings;
use ortres_store::active_shell_index::ShellIndexEntry;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use tokio::sync::watch;

use super::*;

/// A `Deferred<void>`.
#[derive(Clone)]
struct Signal(watch::Sender<bool>);

impl Signal {
    fn new() -> Self {
        Self(watch::Sender::new(false))
    }

    fn succeed(&self) {
        self.0.send_replace(true);
    }

    fn is_done(&self) -> bool {
        *self.0.borrow()
    }

    async fn wait(&self) {
        self.0.subscribe().wait_for(|done| *done).await.unwrap();
    }

    fn hook(&self) -> crate::server_activation::ServerActivation {
        let signal = self.clone();
        Some(Arc::new(move || {
            let signal = signal.clone();
            Box::pin(async move { signal.wait().await })
        }))
    }
}

struct OnDrop(Signal);

impl Drop for OnDrop {
    fn drop(&mut self) {
        self.0.succeed();
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Launch {
    Disabled,
    Failure,
}

struct Fake {
    settings: Value,
    project: Value,
    bootstrap: &'static str,
    launch: Launch,
    launched_instance: Mutex<Option<String>>,
    events: Mutex<Vec<Value>>,
    shells: Vec<Value>,
    pulled: Mutex<Vec<String>>,
    status_called: Signal,
    status_interrupted: Signal,
    prepared: Signal,
    commit_trial: Signal,
    worker_stopped: Signal,
    hydrated: Signal,
    calls: Mutex<Vec<&'static str>>,
}

impl Default for Fake {
    fn default() -> Self {
        let commit_trial = Signal::new();
        commit_trial.succeed();
        Self {
            settings: json!({}),
            project: Value::Null,
            bootstrap: "",
            launch: Launch::Disabled,
            launched_instance: Mutex::new(None),
            events: Mutex::new(Vec::new()),
            shells: Vec::new(),
            pulled: Mutex::new(Vec::new()),
            status_called: Signal::new(),
            status_interrupted: Signal::new(),
            prepared: Signal::new(),
            commit_trial,
            worker_stopped: Signal::new(),
            hydrated: Signal::new(),
            calls: Mutex::new(Vec::new()),
        }
    }
}

impl Fake {
    fn call(&self, name: &'static str) {
        self.calls.lock().unwrap().push(name);
    }

    fn event(&self, event_type: &str) -> Option<Value> {
        let events = self.events.lock().unwrap();
        events
            .iter()
            .find(|event| event["type"] == event_type)
            .cloned()
    }
}

fn ready<'a, T: Send + 'a>(value: T) -> BoxFuture<'a, T> {
    futures::future::ready(value).boxed()
}

impl AutoBootstrapInputs for Fake {
    fn get_settings(&self) -> BoxFuture<'_, Result<ServerSettings, StartupCause>> {
        ready(Ok(self.settings.as_object().unwrap().clone()))
    }
    fn bootstrap(
        &self,
        _input: ProjectBootstrapInput,
    ) -> BoxFuture<'_, Result<ProjectBootstrapResult, ProjectServiceError>> {
        async move {
            match self.bootstrap {
                "project-failure" => panic!("project bootstrap failed"),
                "project-refused" => Err(ProjectServiceError::Invalid(
                    crate::project::project_service::ProjectInvalidError {
                        project_id: "bootstrap-project".to_owned(),
                        detail: "refused folder".to_owned(),
                    },
                )),
                _ => Ok(ProjectBootstrapResult {
                    project: Project {
                        id: "bootstrap-project".to_owned(),
                        title: "Project".to_owned(),
                        workspace_root: "/bootstrap-project".to_owned(),
                        repository_identity: None,
                        favicon_path: None,
                        default_model_selection: Some(self.project.clone())
                            .filter(|selection| !selection.is_null()),
                        default_thread_env_mode: None,
                        auto_pull: false,
                        project_icon: None,
                        scripts: Vec::new(),
                        tracked_folders: Vec::new(),
                        pinned_at: None,
                        archived_at: None,
                        created_at: "2026-01-01T00:00:00Z".to_owned(),
                        updated_at: "2026-01-01T00:00:00Z".to_owned(),
                        deleted_at: None,
                    },
                    created: true,
                }),
            }
        }
        .boxed()
    }
    fn list_active_shell_index(&self) -> BoxFuture<'_, Result<Vec<ShellIndexEntry>, StartupCause>> {
        ready(Ok(Vec::new()))
    }
    fn launch(
        &self,
        input: ThreadLaunchInput,
    ) -> BoxFuture<'_, Result<String, ThreadLaunchFailure>> {
        *self.launched_instance.lock().unwrap() = input.model_selection["instanceId"]
            .as_str()
            .map(str::to_owned);
        ready(Err(match self.launch {
            Launch::Failure => ThreadLaunchFailure::Launch(ThreadLaunchError {
                operation: ThreadLaunchOperation::CreateThread,
                command_id: "bootstrap-command".to_owned(),
                project_id: input.project_id,
                thread_id: None,
                cause: Box::new(std::io::Error::other("test launch failure")),
            }),
            Launch::Disabled => {
                ThreadLaunchFailure::Management(ThreadManagementFailure::Management(
                    ThreadManagementError::ProviderInstanceDisabled {
                        project_id: input.project_id,
                        instance_id: "codex".to_owned(),
                    },
                ))
            }
        }))
    }
}

impl StartupInputs for Fake {
    fn start_keybindings(&self) -> BoxFuture<'_, Result<(), StartupCause>> {
        ready(Ok(()))
    }
    fn start_server_settings(&self) -> BoxFuture<'_, Result<(), StartupCause>> {
        ready(Ok(()))
    }
    fn get_descriptor(&self) -> BoxFuture<'_, Value> {
        ready(json!({ "environmentId": "bootstrap-environment" }))
    }
    fn publish_lifecycle_event(&self, event: Value) {
        self.events.lock().unwrap().push(event);
    }
    fn pending_thread_count(&self) -> BoxFuture<'_, Result<i64, StartupCause>> {
        ready(Ok(0))
    }
    fn reconcile_shells(&self) -> BoxFuture<'_, Result<LegacyV1ImportSummary, StartupCause>> {
        ready(Ok(LegacyV1ImportSummary::default()))
    }
    fn import_pending_transcripts(&self) -> BoxFuture<'_, LegacyV1ImportSummary> {
        self.hydrated.succeed();
        ready(LegacyV1ImportSummary::default())
    }
    fn recover(&self) -> BoxFuture<'_, Result<ProviderRuntimeReconciliationSummary, StartupCause>> {
        ready(Ok(ProviderRuntimeReconciliationSummary::default()))
    }
    fn prepare_for_shutdown(&self) -> BoxFuture<'_, Result<(), StartupCause>> {
        self.call("prepare_for_shutdown");
        ready(Err("cannot prepare".into()))
    }
    fn reconcile_on_shutdown(
        &self,
    ) -> BoxFuture<'_, Result<ProviderRuntimeReconciliationSummary, StartupCause>> {
        self.call("reconcile_on_shutdown");
        ready(Ok(ProviderRuntimeReconciliationSummary::default()))
    }
    fn shutdown_provider_sessions(&self) -> BoxFuture<'_, Result<(), StartupCause>> {
        self.call("shutdown_provider_sessions");
        ready(Ok(()))
    }
    fn recover_delegated_tasks(&self) -> BoxFuture<'_, Result<(), StartupCause>> {
        ready(Ok(()))
    }
    fn run_effect_worker(&self) -> BoxFuture<'static, ()> {
        let stopped = OnDrop(self.worker_stopped.clone());
        async move {
            let _stopped = stopped;
            futures::future::pending::<()>().await;
        }
        .boxed()
    }
    fn start_relay(&self) -> BoxFuture<'_, Result<(), StartupCause>> {
        ready(Ok(()))
    }
    fn list_shells(&self) -> BoxFuture<'_, Result<Vec<Value>, StartupCause>> {
        ready(Ok(self.shells.clone()))
    }
    fn status_details<'a>(&'a self, cwd: &'a str) -> BoxFuture<'a, Result<Value, StartupCause>> {
        async move {
            if cwd == "/auto-pull-project" {
                let _interrupted = OnDrop(self.status_interrupted.clone());
                self.status_called.succeed();
                futures::future::pending::<()>().await;
            }
            Ok(json!({
                "isRepo": true,
                "isDefaultBranch": cwd != "/feature",
                "hasUpstream": true,
                "hasWorkingTreeChanges": cwd == "/dirty",
                "aheadCount": i64::from(cwd == "/ahead"),
                "behindCount": i64::from(cwd != "/current"),
            }))
        }
        .boxed()
    }
    fn pull_current_branch<'a>(
        &'a self,
        cwd: &'a str,
    ) -> BoxFuture<'a, Result<Value, StartupCause>> {
        self.pulled.lock().unwrap().push(cwd.to_owned());
        ready(Ok(json!({ "status": "pulled", "refName": "main" })))
    }
    fn headless_serve_output(&self) -> BoxFuture<'_, Result<String, StartupCause>> {
        ready(Ok(String::new()))
    }
    fn issue_startup_pairing_url<'a>(
        &'a self,
        base_url: &'a str,
    ) -> BoxFuture<'a, Result<String, StartupCause>> {
        ready(Ok(base_url.to_owned()))
    }
    fn launch_browser<'a>(&'a self, _target: &'a str) -> BoxFuture<'a, Result<(), StartupCause>> {
        ready(Ok(()))
    }
    fn console_log(&self, _line: &str) {}
    fn prepare_trial<'a>(
        &'a self,
        _base_dir: &'a str,
    ) -> BoxFuture<'a, Result<Option<Value>, StartupCause>> {
        async move {
            self.prepared.succeed();
            self.commit_trial.wait().await;
            Ok(None)
        }
        .boxed()
    }
    fn date_time_now(&self) -> i64 {
        0
    }
}

fn config(mode: ServerRuntimeMode, cwd: &str, auto_bootstrap: bool) -> StartupConfig {
    StartupConfig {
        mode,
        host: Some("localhost".to_owned()),
        port: 3773,
        cwd: cwd.to_owned(),
        base_dir: cwd.to_owned(),
        dev_url: None,
        no_browser: true,
        headless: false,
        auto_bootstrap_project_from_cwd: auto_bootstrap,
    }
}

fn startup_error() -> ServerRuntimeStartupError {
    ServerRuntimeStartupError {
        mode: ServerRuntimeMode::Web,
        host: Some("127.0.0.1".to_owned()),
        port: 3773,
        cause: "test startup failure".to_owned(),
    }
}

#[tokio::test]
async fn keeps_bootstrap_launch_failures_separate_from_project_failures() {
    for scenario in [
        "disabled-codex",
        "disabled-default",
        "launch-failure",
        "project-failure",
        "project-refused",
    ] {
        let instance_id = if scenario == "disabled-default" {
            "custom"
        } else {
            "codex"
        };
        let selection = if scenario == "disabled-default" {
            json!({ "instanceId": instance_id, "model": "custom-model" })
        } else {
            Value::Null
        };
        let fake = Arc::new(Fake {
            settings: json!({
                "defaultModelSelection": selection,
                "providerInstances": {
                    instance_id: { "driver": "codex", "enabled": false, "config": {} },
                },
            }),
            project: selection,
            bootstrap: scenario,
            launch: if scenario == "launch-failure" {
                Launch::Failure
            } else {
                Launch::Disabled
            },
            ..Fake::default()
        });
        let startup = layer_with_options(
            config(ServerRuntimeMode::Web, "/bootstrap-project", true),
            fake.clone(),
            StartupOptions {
                activation: Signal::new().hook(),
                ..StartupOptions::default()
            },
        );
        startup.mark_http_listening();
        let ready = startup.await_command_ready().await;
        assert_eq!(ready.is_ok(), scenario != "project-failure", "{scenario}");
        let welcome = fake.event("welcome");
        if scenario == "project-failure" {
            assert_eq!(welcome, None);
        } else {
            let payload = welcome.expect(scenario)["payload"].clone();
            let expected = (scenario != "project-refused").then_some("bootstrap-project");
            assert_eq!(
                payload["bootstrapProjectId"].as_str(),
                expected,
                "{scenario}"
            );
            assert_eq!(payload.get("bootstrapThreadId"), None, "{scenario}");
            let launched = fake.launched_instance.lock().unwrap().clone();
            assert_eq!(
                launched.as_deref(),
                expected.map(|_| instance_id),
                "{scenario}"
            );
        }
        startup.shutdown().await;
    }
}

#[tokio::test]
async fn interrupts_the_effect_worker_when_awareness_relay_startup_fails() {
    let worker_interrupted = Signal::new();
    let worker_fiber_ref = Mutex::new(None);
    let guard = OnDrop(worker_interrupted.clone());

    let exit = start_effect_worker_with_relay(
        None,
        async move {
            let _guard = guard;
            futures::future::pending::<()>().await;
        },
        async {
            tokio::task::yield_now().await;
            Err("awareness relay startup failed")
        },
        &worker_fiber_ref,
    )
    .await;

    assert!(exit.is_err());
    assert!(worker_interrupted.is_done());
    assert!(worker_fiber_ref.lock().unwrap().is_none());
}

#[tokio::test]
async fn queues_commands_until_startup_signals_readiness() {
    let gate = Arc::new(make_command_gate(startup_error()));
    let count = Arc::new(AtomicUsize::new(0));
    let queued = tokio::spawn({
        let gate = gate.clone();
        let count = count.clone();
        async move {
            gate.enqueue_command(async move {
                Ok::<_, ServerRuntimeStartupError>(count.fetch_add(1, Ordering::SeqCst) + 1)
            })
            .await
        }
    });

    tokio::task::yield_now().await;
    assert_eq!(count.load(Ordering::SeqCst), 0);
    gate.signal_command_ready();
    assert_eq!(queued.await.unwrap(), Ok(1));
}

#[tokio::test]
async fn enqueue_command_fails_queued_work_when_readiness_fails() {
    let command_gate = Arc::new(make_command_gate(startup_error()));
    let ran = Arc::new(AtomicBool::new(false));
    let queued = tokio::spawn({
        let command_gate = command_gate.clone();
        let ran = ran.clone();
        async move {
            command_gate
                .enqueue_command(async move {
                    ran.store(true, Ordering::SeqCst);
                    Ok::<_, ServerRuntimeStartupError>("should-not-run")
                })
                .await
        }
    });

    tokio::task::yield_now().await;
    command_gate.fail_command_ready(startup_error());

    let error = queued.await.unwrap().expect_err("readiness failed");
    assert_eq!(
        error.to_string(),
        "Server runtime startup failed before command readiness."
    );
    assert!(!ran.load(Ordering::SeqCst));
}

#[tokio::test]
async fn automatic_pull_only_updates_enabled_behind_clean_default_branch_checkouts() {
    let fake = Fake::default();
    let projects = |roots: &[&str]| {
        roots
            .iter()
            .map(|root| json!({ "id": root, "workspaceRoot": root }))
            .collect::<Vec<_>>()
    };
    let overrides = |entries: &[(&str, bool)]| {
        let entries: serde_json::Map<String, Value> = entries
            .iter()
            .map(|(root, pull)| ((*root).to_owned(), json!({ "defaultAutoPull": pull })))
            .collect();
        json!({ "defaultAutoPull": false, "projectSettingsOverrides": entries })
            .as_object()
            .unwrap()
            .clone()
    };

    auto_pull_projects(
        &fake,
        &projects(&[
            "/clean",
            "/current",
            "/dirty",
            "/ahead",
            "/feature",
            "/disabled",
        ]),
        &overrides(&[
            ("/clean", true),
            ("/current", true),
            ("/dirty", true),
            ("/ahead", true),
            ("/feature", true),
            ("/disabled", false),
        ]),
    )
    .await;
    assert_eq!(*fake.pulled.lock().unwrap(), ["/clean"]);

    fake.pulled.lock().unwrap().clear();
    let mut settings = overrides(&[("/opted-out", false)]);
    settings.insert("defaultAutoPull".to_owned(), Value::Bool(true));
    auto_pull_projects(
        &fake,
        &projects(&["/inherited", "/opted-out", "/dirty"]),
        &settings,
    )
    .await;
    assert_eq!(*fake.pulled.lock().unwrap(), ["/inherited"]);
}

#[tokio::test]
async fn parks_automatic_pull_until_activation_without_delaying_command_readiness() {
    let activation = Signal::new();
    let commit_trial = Signal::new();
    let fake = Arc::new(Fake {
        settings: json!({ "defaultAutoPull": true }),
        shells: vec![json!({ "id": "auto-pull-project", "workspaceRoot": "/auto-pull-project" })],
        commit_trial: commit_trial.clone(),
        ..Fake::default()
    });
    let activate = activation.clone();
    let startup = layer_with_options(
        config(ServerRuntimeMode::Desktop, "/auto-pull-project", false),
        fake.clone(),
        StartupOptions {
            activation: activation.hook(),
            activate: Some(Arc::new(move || {
                activate.succeed();
                futures::future::ready(()).boxed()
            })),
            ..StartupOptions::default()
        },
    );
    startup.mark_http_listening();

    tokio::select! {
        () = fake.prepared.wait() => {}
        () = fake.status_called.wait() => {}
    }
    assert!(!activation.is_done());
    assert!(!fake.status_called.is_done());
    assert!(fake.prepared.is_done());

    commit_trial.succeed();
    activation.wait().await;
    fake.status_called.wait().await;
    startup.await_command_ready().await.unwrap();

    startup.shutdown().await;
    assert!(fake.status_interrupted.is_done());
    assert!(fake.worker_stopped.is_done());
    // A failed preparation still stops the sessions, and skips the reconciliation.
    assert_eq!(
        *fake.calls.lock().unwrap(),
        ["prepare_for_shutdown", "shutdown_provider_sessions"]
    );
    let refused: Result<(), ServerRuntimeStartupError> =
        startup.enqueue_command(async { Ok(()) }).await;
    assert!(refused.is_err());
}

#[tokio::test]
async fn dropping_the_startup_stops_what_it_forked_and_fails_waiting_commands() {
    let fake = Arc::new(Fake::default());
    let startup = layer_with_options(
        config(ServerRuntimeMode::Desktop, "/project", false),
        fake.clone(),
        StartupOptions::default(),
    );
    let gate = startup.startup.command_gate.clone();
    let waiting = tokio::spawn({
        let gate = gate.clone();
        async move { gate.await_command_ready().await }
    });
    // The HTTP listener never answers, so startup holds here with its forks running.
    fake.hydrated.wait().await;
    drop(startup);
    fake.worker_stopped.wait().await;
    assert!(waiting.await.unwrap().is_err());
}
