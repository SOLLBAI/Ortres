//! The real start on a temporary home. It fills what one process has only once, so it runs in a
//! process of its own.

use std::process::Command;
use std::time::Duration;

use futures::StreamExt as _;
use ortres_orchestration::provider_session_manager::{
    OpenProviderSessionInput, ProviderSessionManagerV2Shape as _,
};
use ortres_provider::provider_core::server_provider_continuation_requests;
use ortres_provider::server_acp_session_runtime::acp_session_runtime_layer;
use ortres_provider::server_acp_session_runtime::spawn::AcpProcessHost;
use ortres_provider::server_mcp_provider_sessions;
use ortres_store::migrations::LATEST_MIGRATION_ID;
use pretty_assertions::assert_eq;
use serde_json::Value;
use tokio::sync::watch;

use super::super::acp_registry_answers::agent_tests::write_recorded_agent;
use super::super::acp_registry_catalog::{AgentRuntimes, Catalog};
use super::super::options::Mode;
use super::super::provider_services::scan_directory;
use super::super::threads::{self, Home};
use super::super::{facts, make_coordinator, native_events, own_settings, prepare_home, serve};
use super::*;
use crate::acp_registry_host::tests::test_process_host;
use crate::acp_registry_management::tests::node_program;
use crate::node_calls::NodeCallError;
use crate::orchestrator_runtime::card_methods::sweep_secret_requests;
use crate::orchestrator_runtime::run::RunningThreads;
use crate::orchestrator_runtime::takeover_rpc::Alone;
use crate::project::project_service::ProjectCreateInput;
use crate::provider::built_in_drivers::tests::{acp_agent_on, no_name, registry};
use crate::provider::drivers::antigravity_driver::driver_tests::{Fixture, soon};
use crate::provider::provider_instance_registry::Scope;
use crate::server_settings_codec::patch::decode_server_patch;
use crate::server_update_settings::Update;
use crate::storage_cleanup::{Kind, Report, Trigger};
use crate::watch_directory_replacements::AbortOnDrop;
use crate::without_node::session_instances::tests::providers;

const CHILD_HOME: &str = "ORTRES_TEST_WORK_START_HOME";
const DONE: &str = "<the start was walked through>";
const LIMIT: Duration = Duration::from_secs(180);

/// Stands in for the server: the test below runs it alone in a second process.
#[test]
fn server_child() {
    let Some(home) = std::env::var_os(CHILD_HOME) else {
        return;
    };
    let runtime = crate::runtime().unwrap();
    let walked = async { tokio::time::timeout(LIMIT, walk(Path::new(&home))).await };
    runtime.block_on(walked).expect("the start hung");
    println!("{DONE}");
    runtime.shutdown_background();
}

#[test]
fn starts_the_services_of_a_home_and_answers_once_the_threads_run() {
    let home = tempfile::tempdir().unwrap();
    let module = module_path!().split_once("::").unwrap().1;
    let mut child = Command::new(std::env::current_exe().unwrap());
    child.args(["--exact", "--nocapture", &format!("{module}::server_child")]);
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("ORTRES_") {
            child.env_remove(name);
        }
    }
    // Nothing outside this machine answers, and the user's own files stay out of it.
    for name in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY"] {
        child.env(name, "http://127.0.0.1:9");
    }
    let output = child
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .env("RUST_MIN_STACK", "16777216")
        .env(CHILD_HOME, home.path())
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&output.stdout);
    let failed = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && said.contains(DONE),
        "{said}\n{failed}"
    );
}

/// The status and the error of a delivery to a hook that does not exist.
async fn deliver(origin: &str, bytes: usize) -> (u16, Value) {
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let sent = client
        .post(format!("{origin}/api/hooks/none/none"))
        .body(vec![b'a'; bytes])
        .send();
    let answer = sent.await.unwrap();
    let status = answer.status().as_u16();
    let body: Value = serde_json::from_slice(&answer.bytes().await.unwrap()).unwrap();
    (status, body["error"].clone())
}

/// Only while they are off do the workflows refuse to list their runs.
async fn are_on() -> bool {
    let hosted = WORKFLOWS.get().unwrap();
    let listed = hosted.run(async move |gate| gate.list(None).await.is_ok());
    listed.await.unwrap()
}

async fn turned(on: bool) {
    let hosted = WORKFLOWS.get().unwrap();
    println!("waits until the workflows are on: {on}");
    // Each turn tells the counts again.
    let turned = hosted.run(async move |gate| {
        let mut counts = gate.counts();
        while gate.list(None).await.is_ok() != on {
            counts.next().await;
        }
    });
    soon(turned).await.unwrap();
}

async fn set_workflows(settings: &SettingsService, on: bool) {
    let update = Update {
        patch: decode_server_patch(&json!({ "workflowsEnabled": on })).unwrap(),
        instance_mutation: None,
    };
    settings.update(update).await.unwrap();
}

async fn sweeps_on_its_own_and_on_a_changed_policy(
    reports: &mut watch::Receiver<Option<Report>>,
    settings: &SettingsService,
) {
    let has_logs = |report: &Report| report.entries.iter().any(|entry| entry.kind == Kind::Logs);
    println!("waits for the first sweep");
    let first = soon(reports.wait_for(Option::is_some)).await;
    let first = first.unwrap().clone().unwrap();
    assert_eq!(first.trigger, Trigger::Automatic);
    assert!(!has_logs(&first));

    let patch = json!({ "storageCleanup": { "logsAfterDays": 30 } });
    let update = Update {
        patch: decode_server_patch(&patch).unwrap(),
        instance_mutation: None,
    };
    settings.update(update).await.unwrap();
    println!("waits for the sweep of the changed policy");
    soon(reports.changed()).await.unwrap();
    let second = reports.borrow_and_update().clone().unwrap();
    assert_eq!(second.trigger, Trigger::Automatic);
    assert!(has_logs(&second));
}

async fn closes_the_sessions_of_an_instance<Asked>(
    threads: &RunningThreads,
    cwd: &Path,
    ask: &impl Fn(&'static str, Value) -> Asked,
) where
    Asked: Future<Output = Result<Value, NodeCallError>>,
{
    let selection = json!({ "instanceId": "lab", "model": "default" });
    let create = json!({
        "type": "thread.create",
        "createdBy": "user",
        "creationSource": "web",
        "commandId": "create-thread",
        "threadId": "thread",
        "projectId": "plain",
        "title": "Thread",
        "modelSelection": selection,
        "runtimeMode": "full-access",
        "interactionMode": "default",
        "branch": null,
        "worktreePath": null,
    });
    threads.runtime.threads.dispatch(&create).await.unwrap();
    let policy = json!({
        "runtimeMode": "full-access",
        "interactionMode": "default",
        "cwd": cwd,
    });
    let sessions = &threads.runtime.provider_sessions;
    let opening = sessions.open(OpenProviderSessionInput {
        thread_id: "thread".to_owned(),
        provider_session_id: "session".to_owned(),
        model_selection: serde_json::from_value(selection).unwrap(),
        runtime_policy: serde_json::from_value(policy).unwrap(),
        resume_from_session: None,
        initial_native_thread_id: None,
        initial_provider_item_identity_version: None,
        on_waiting_for_capacity: None,
    });
    println!("waits for the session of the agent");
    let opened = tokio::time::timeout(Duration::from_secs(60), opening).await;
    let asked = cwd.parent().unwrap().join("agent/requests.ndjson");
    let asked = std::fs::read_to_string(asked);
    let opened = opened.unwrap_or_else(|_| panic!("the session hangs, the agent got {asked:?}"));
    assert!(opened.is_ok());
    for (instance_id, stays) in [("other", true), ("lab", false)] {
        let about = json!({ "instanceId": instance_id });
        let closed = ask("acpManagementCloseSessions", about).await;
        assert_eq!(closed, Ok(Value::Null));
        assert_eq!(sessions.is_live("session"), stays);
    }
}

async fn scans_the_project_of_a_removed_worktree(threads: &RunningThreads, base_dir: &Path) {
    let worktree = base_dir.join("worktrees").join("plain").join("removed");
    let worktree = text(&worktree).unwrap();
    assert_eq!(scan_directory(worktree.to_owned()).await, worktree);
    let create = json!({
        "type": "thread.create",
        "createdBy": "user",
        "creationSource": "web",
        "commandId": "create-removed",
        "threadId": "removed",
        "projectId": "plain",
        "title": "Removed",
        "modelSelection": { "instanceId": "lab", "model": "default" },
        "runtimeMode": "full-access",
        "interactionMode": "default",
        "branch": "ortres/removed",
        "worktreePath": worktree,
    });
    threads.runtime.threads.dispatch(&create).await.unwrap();
    let project = threads.projects.get_by_id("plain", false).await;
    let root = project.unwrap().unwrap().workspace_root;
    assert_eq!(scan_directory(worktree.to_owned()).await, root);
}

/// What the agent of [`closes_the_sessions_of_an_instance`] was asked.
async fn logs_what_the_agent_was_asked(state_dir: &Path, providers: Scope) {
    let path = state_dir.join("logs/provider/events.thread.log");
    println!("waits for {}", path.display());
    // What an agent tells is on its way to the log for a while.
    soon(async {
        while !path.exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    providers.close().await;
    let written = std::fs::read_to_string(path).unwrap();
    assert!(written.contains(r#""method":"initialize""#), "{written}");
}

async fn walk(home: &Path) {
    let options = Options {
        mode: Mode::Web,
        base_dir: home.join("base"),
        cwd: home.join("work"),
        host: None,
        private_network_only: false,
        port: Some(0),
        static_dir: None,
        dev_server: None,
        mtls: None,
        tailscale_serve_port: None,
        bootstraps_project: false,
        opens_browser: false,
        is_headless: false,
        log_level: tracing::level_filters::LevelFilter::OFF,
        is_supervised: false,
        desktop_bootstrap: None,
    };
    let mut held = None;
    let listen = prepare_home(&options, &mut held, &mut None).await.unwrap();
    ortres_fs::collation::sort_alone(&listen.collation_locale);
    let logging = Scope::default();
    native_events::start(Path::new(&listen.state_dir), &logging).await;
    let mut prepared = crate::prepare().await.unwrap();
    let (registered, registration) = watch::channel(None);
    let catalog = Arc::new(Catalog::new(&options.base_dir).unwrap());
    let agents_of_registry = (Arc::clone(&catalog), make_coordinator());
    let owned = own_settings(
        &options,
        &prepared,
        registration,
        agents_of_registry,
        &Arc::default(),
    )
    .await;
    let (settings, credentials, _devices, _desktop) = owned.unwrap();
    let node = Arc::clone(prepared.vcs.node());
    crate::terminal_without_node::start_terminals(&node, &options.base_dir).unwrap();
    let address = serve(&listen, None, &mut prepared).await.unwrap();
    // An open session waits for its credential.
    let state_dir = Path::new(&listen.state_dir);
    credentials.open(state_dir, address).unwrap();
    let origin = format!("http://127.0.0.1:{}", address.port());
    let parts = crate::server_get_config::parts().await.unwrap();
    parts.set_interfaces(facts::network_interfaces());
    let held_back = (503, json!("not_ready"));
    assert_eq!(deliver(&origin, 1).await, held_back);

    start(&options, &prepared, &settings).await.unwrap();
    assert!(SCHEDULED_TASKS.get().is_some());
    assert!(peer::rpc::owned().is_some());
    // The tasks are here, and the threads that they start are not.
    assert_eq!(deliver(&origin, 1).await, held_back);

    let ask = |tag: &'static str, payload: Value| {
        let node = Arc::clone(&node);
        async move { node.call(tag, payload, Duration::from_secs(30)).await }
    };
    let folder = |id: &str| ask("scheduledTaskProjectFolder", json!({ "projectId": id }));
    assert_eq!(folder("plain").await, Err(NodeCallError::NotConnected));

    let fixture = Fixture::new();
    let program = node_program();
    let (driver, entry) = match &program {
        Some(program) => {
            let runtimes = AgentRuntimes {
                catalog: Arc::clone(&catalog),
                host: test_process_host(),
            };
            let state = home.join("agent");
            std::fs::create_dir(&state).unwrap();
            let config = json!({
                "source": "local",
                "commandPath": program,
                "commandArgs": [write_recorded_agent(home), "storied", state],
            });
            (
                acp_agent_on(&fixture, catalog, Arc::new(runtimes)),
                json!({ "driver": "acpRegistry", "enabled": true, "config": config }),
            )
        }
        None => (
            no_name(&fixture).0,
            json!({ "driver": "noname", "enabled": false }),
        ),
    };
    let (services, _scope) = registry(driver, entry).await;
    let providers = Arc::new(providers(services.registry));
    registered.send_replace(Some(Arc::clone(&providers)));
    let alone = Alone {
        mcp_sessions: server_mcp_provider_sessions::make(),
        continuation_requests: server_provider_continuation_requests::layer(),
        auth: providers.auth.clone(),
        // This test binary cannot start an agent for the threads as ortresd does.
        session_runtimes: Arc::new(|host| {
            let test = test_process_host();
            acp_session_runtime_layer(AcpProcessHost {
                new_session: test.new_session,
                process_watch: test.process_watch,
                ..host
            })
        }),
    };
    let running = Home {
        base_dir: &options.base_dir,
        cwd: &options.cwd,
        migration_head: LATEST_MIGRATION_ID,
    };
    assert_eq!(scan_directory("/work".to_owned()).await, "/work");
    let _instances = threads::start(running, &node, &providers, alone)
        .await
        .unwrap();
    let threads = run::running().unwrap();
    let mut reports = storage_cleanup::reports();
    let activated = std::future::ready(()).boxed();
    let cleaning = start_over_threads(&options, &prepared, &settings, activated).await;
    let _cleaning = cleaning
        .unwrap()
        .expect("the storage cleanup did not start");
    sweeps_on_its_own_and_on_a_changed_policy(&mut reports, &settings).await;
    assert!(!are_on().await);
    let _following = AbortOnDrop(tokio::spawn(follow(settings.clone())));
    set_workflows(&settings, true).await;
    turned(true).await;
    set_workflows(&settings, false).await;
    turned(false).await;
    assert_eq!(ask("scheduledTaskReady", json!({})).await, Ok(Value::Null));
    let lab = json!({ "instanceId": "lab" });
    let closed = ask("acpManagementCloseSessions", lab).await;
    assert_eq!(closed, Ok(Value::Null));
    let unknown = (404, json!("hook_not_found"));
    assert_eq!(deliver(&origin, 1).await, unknown);
    // Through the public listener too, which must not turn the refusal into a broken connection.
    let too_large = (413, json!("body_too_large"));
    assert_eq!(deliver(&origin, 1024 * 1024 + 1).await, too_large);

    for id in ["plain", "repository"] {
        let root = home.join(id);
        std::fs::create_dir(&root).unwrap();
        if id == "repository" {
            let made = Command::new("git").arg("init").arg(&root).output().unwrap();
            assert!(made.status.success());
        }
        let project = ProjectCreateInput {
            command_id: format!("create-{id}"),
            project_id: id.to_owned(),
            title: id.to_owned(),
            workspace_root: text(&root).unwrap().to_owned(),
            ..ProjectCreateInput::default()
        };
        threads.projects.create(project).await.unwrap();
    }
    if program.is_some() {
        scans_the_project_of_a_removed_worktree(&threads, &options.base_dir).await;
        closes_the_sessions_of_an_instance(&threads, &home.join("plain"), &ask).await;
        logs_what_the_agent_was_asked(Path::new(&listen.state_dir), logging).await;
    } else {
        eprintln!("SKIPPED: an open session needs node");
    }
    let answer =
        |scratch: bool, non_git: bool| Ok(json!({ "scratch": scratch, "nonGit": non_git }));
    assert_eq!(folder("plain").await, answer(false, true));
    assert_eq!(folder("repository").await, answer(false, false));
    assert_eq!(folder("missing").await, answer(false, false));
    let folders = &threads.tools.managed_folders;
    let scratch = folders.ensure_scratch_project().await.unwrap();
    assert_eq!(folder(&scratch.project_id).await.unwrap()["scratch"], true);

    // What an earlier run left goes at the start, not only at the first answer.
    let expired = "fedcba9876543210fedcba9876543210";
    let old = json!({ "projectId": "plain", "value": "made-up", "savedAt": 0 });
    let secrets = ServerSecretStore::open(&listen.secrets_dir).unwrap();
    let left = format!("secret-request-{expired}");
    secrets.set(&left, old.to_string().as_bytes()).unwrap();
    sweep_secret_requests(Path::new(&listen.secrets_dir));
    assert!(secrets.get(&left).unwrap().is_none());

    let id = "0123456789abcdef0123456789abcdef";
    let stored = json!({ "projectId": "plain", "value": "made-up", "savedAt": now_millis() });
    let name = format!("secret-request-{id}");
    secrets.set(&name, stored.to_string().as_bytes()).unwrap();
    let consume = |project: &str| {
        let payload = json!({ "ref": format!("secret-ref:{id}"), "projectId": project });
        ask("scheduledTaskConsumeSecret", payload)
    };
    let gone = Ok(json!({
        "error": "That secretRef was already used or does not exist. Ask the user again with request_secret."
    }));
    assert_eq!(consume("repository").await, gone);
    assert_eq!(consume("plain").await, Ok(json!({ "secret": "made-up" })));
    assert_eq!(consume("plain").await, gone);

    run::begin_stop();
    WORKFLOWS.close().await;
    run::stop().await;
}
