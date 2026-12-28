//! `createCodexAdapterV2`. `CD` is `apps/server/src/provider/Drivers/CodexDriver.test.ts`; a test
//! without a line covers a branch that no TypeScript case reaches.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::FutureExt as _;
use futures::future::{BoxFuture, pending, ready};
use ortres_provider::codex_launch_args::codex_app_server_args;
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_core::server_driver::ProviderDriverCreateInput;
use ortres_provider::provider_core::server_id_allocator::IdAllocatorV2;
use ortres_provider::provider_core::server_provider_adapter::ProviderAdapterV2;
use ortres_provider::provider_core::server_provider_continuation_requests;
use ortres_provider::server_mcp_provider_sessions;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::super::create::{CodexAdapterV2DriverEnv, create_codex_adapter_v2};
use super::harness::{Setup, lock, notify};
use crate::preview::port_scanner::discovery::Registration;
use crate::provider::codex_app_server_client_factory::{
    CodexAppServerClientFactory, CodexAppServerOpenInput, CodexAppServerSession,
};
use crate::provider::codex_provider::tests::{
    Answer, FakeAppServers, TestClock, answers, fake_app_servers, harness, initialize_result,
    output,
};
use crate::provider::codex_provider::{CodexProviderServices, CodexSettings};
use crate::provider::drivers::codex_driver::CodexAdapterV2Options as DriverOptions;

/// Records each launch and opens nothing.
#[derive(Default)]
pub struct RecordingFactory(pub Mutex<Vec<CodexAppServerOpenInput>>);

impl CodexAppServerClientFactory for RecordingFactory {
    fn open(
        &self,
        input: CodexAppServerOpenInput,
    ) -> BoxFuture<'_, Result<CodexAppServerSession, ProviderAdapterV2Error>> {
        let error = ProviderAdapterV2Error::OpenSession {
            driver: "codex".to_owned(),
            provider_session_id: input.provider_session_id.clone(),
            requires_sign_in: None,
            cause: None,
        };
        lock(&self.0).push(input);
        ready(Err(error)).boxed()
    }
}

pub fn adapter_env(
    codex: CodexProviderServices,
    launches: &Arc<RecordingFactory>,
) -> CodexAdapterV2DriverEnv {
    CodexAdapterV2DriverEnv {
        codex,
        host_environment: HashMap::from([("HOST_VALUE".to_owned(), "kept".to_owned())]),
        platform: "linux".to_owned(),
        gateway: None,
        client_factory: Arc::clone(launches) as Arc<dyn CodexAppServerClientFactory>,
        mcp_sessions: server_mcp_provider_sessions::make(),
        base_dir: String::new(),
        attachments_dir: String::new(),
        provider_status_cache_dir: Path::new("cache").to_path_buf(),
        id_allocator: IdAllocatorV2::default(),
        continuation_requests: server_provider_continuation_requests::layer(),
        watch_command_stops: Arc::new(|_| Registration::new(|| {})),
    }
}

struct Created {
    adapter: Arc<dyn ProviderAdapterV2>,
    launches: Arc<RecordingFactory>,
}

async fn create(
    codex: CodexProviderServices,
    config: CodexSettings,
    inference_server_id: Option<&str>,
) -> Created {
    let launches = Arc::new(RecordingFactory::default());
    let create = create_codex_adapter_v2(adapter_env(codex, &launches));
    let input = ProviderDriverCreateInput {
        instance_id: "codex-shadow".to_owned(),
        display_name: None,
        accent_color: None,
        environment: vec![json!({ "name": "OWN_VALUE", "value": "set", "sensitive": false })],
        enabled: false,
        config,
        inference_server_id: inference_server_id.map(str::to_owned),
    };
    let options = DriverOptions {
        on_usage_limits: Arc::new(|_| ready(()).boxed()),
        models: Arc::new(|| ready(Vec::new()).boxed()),
        resolve_runtime: None,
        compatibility: None,
        codex_version: Arc::new(|| ready(None).boxed()),
    };
    let Ok(adapter) = create(input, options).await else {
        panic!("the adapter was not created");
    };
    Created { adapter, launches }
}

pub fn no_app_server() -> CodexProviderServices {
    harness(
        Arc::new(|_| panic!("no app-server expected")),
        output("", 1),
    )
    .services
}

// CD:384, the adapter's own launch
#[tokio::test]
async fn opens_a_shadow_home_with_its_own_bundled_marketplace() {
    let directory = tempfile::tempdir().unwrap();
    #[cfg(windows)]
    if std::os::windows::fs::symlink_file("target", directory.path().join("probe")).is_err() {
        return;
    }
    let folder = |name: &str| directory.path().join(name).to_string_lossy().into_owned();
    let shadow_home = folder("codex shadow");
    let config = CodexSettings {
        binary_path: "codex".to_owned(),
        home_path: folder("codex home"),
        shadow_home_path: shadow_home.clone(),
        launch_args: "-c model_auto_compact_token_limit=250000".to_owned(),
        ..CodexSettings::default()
    };
    let created = create(no_app_server(), config, None).await;
    let setup = Setup::new("shadow-home", Vec::new());
    let opened = created.adapter.open_session(setup.open_input()).await;
    assert!(opened.is_err());

    let launches = lock(&created.launches.0);
    assert_eq!(launches.len(), 1);
    let launch = &launches[0];
    assert_eq!(launch.settings.home_path, shadow_home);
    assert_eq!(launch.environment["HOST_VALUE"], "kept");
    assert_eq!(launch.environment["OWN_VALUE"], "set");
    let bundled_source = [".tmp", "bundled-marketplaces", "openai-bundled"]
        .iter()
        .fold(Path::new(&shadow_home).to_path_buf(), |path, part| {
            path.join(part)
        });
    let source = json!(bundled_source.to_string_lossy());
    assert_eq!(
        codex_app_server_args(Some(&launch.settings.launch_args)),
        [
            "app-server".to_owned(),
            "-c".to_owned(),
            "thread_unload_delay_secs=0".to_owned(),
            "-c".to_owned(),
            format!("marketplaces.openai-bundled.source={source}"),
            "-c".to_owned(),
            "model_auto_compact_token_limit=250000".to_owned(),
        ]
    );
}

#[tokio::test]
async fn a_linked_instance_does_not_share_its_sessions() {
    for (server, shares) in [(None, true), (Some("local"), false)] {
        let created = create(no_app_server(), CodexSettings::default(), server).await;
        assert_eq!(created.adapter.instance_id(), "codex-shadow");
        assert!(lock(&created.launches.0).is_empty());
        let capabilities = created.adapter.get_capabilities().await.unwrap();
        assert_eq!(
            capabilities["sessions"]["supportsMultipleProviderThreadsPerSession"],
            shares
        );
    }
}

async fn deleting(answer: Answer) -> (Arc<dyn ProviderAdapterV2>, FakeAppServers, TestClock) {
    let (open, servers) = fake_app_servers(answer);
    let codex = harness(open, output("", 1));
    let config = CodexSettings {
        binary_path: "codex".to_owned(),
        home_path: "/codex-home".to_owned(),
        ..CodexSettings::default()
    };
    let created = create(codex.services, config, None).await;
    (created.adapter, servers, codex.clock)
}

fn deletes(answer: Value) -> Answer {
    Arc::new(move |frame| {
        let response = match frame["method"].as_str() {
            Some("initialize") => json!({ "result": initialize_result("/codex-home") }),
            Some("thread/delete") if frame["params"] == json!({ "threadId": "native-1" }) => {
                answer.clone()
            }
            _ => json!({ "error": { "code": -32601, "message": "unknown method" } }),
        };
        ready(response).boxed()
    })
}

#[tokio::test]
async fn deletes_a_native_thread_with_no_session_open() {
    let gone = json!({ "code": -32600, "message": "thread not found: native-1" });
    for answer in [json!({ "result": {} }), json!({ "error": gone })] {
        let (adapter, servers, _) = deleting(deletes(answer)).await;
        let delete = adapter.delete_native_thread("native-1".to_owned()).unwrap();
        // Asking whether Codex can delete threads must not delete one.
        assert!(lock(&servers).is_empty());
        delete.await.unwrap();
        let servers = lock(&servers);
        assert_eq!(servers.len(), 1);
        assert!(servers[0].closed.load(Ordering::SeqCst));
        // As `path.resolve` does, Windows adds the drive.
        let home = std::path::absolute("/codex-home").unwrap();
        let home = home.to_string_lossy().into_owned();
        let home = ("CODEX_HOME".to_owned(), home);
        assert!(servers[0].command.env.as_ref().unwrap().contains(&home));
    }
}

#[tokio::test]
async fn reports_a_native_thread_it_could_not_delete() {
    let refused = answers(json!({ "initialize": initialize_result("/codex-home") }));
    let (adapter, _servers, _) = deleting(refused).await;
    let delete = adapter.delete_native_thread("native-1".to_owned()).unwrap();
    let error = delete.await.unwrap_err().to_cause();
    assert_eq!(error["_tag"], "ProviderAdapterDeleteNativeThreadError");
    assert_eq!(error["nativeThreadId"], "native-1");
    assert_eq!(error["cause"]["code"], -32601);

    let silent: Answer = Arc::new(|_| pending().boxed());
    let (adapter, servers, clock) = deleting(silent).await;
    let delete = adapter.delete_native_thread("native-1".to_owned()).unwrap();
    let deleted = tokio::spawn(delete);
    clock.adjust(Duration::from_secs(30)).await;
    let error = deleted.await.unwrap().unwrap_err().to_cause();
    assert_eq!(error["cause"]["_tag"], "TimeoutError");
    assert!(lock(&servers)[0].closed.load(Ordering::SeqCst));
}

#[tokio::test]
async fn reports_only_the_usage_windows_that_changed() {
    let limits = |used: u64| {
        json!({ "rateLimits": {
            "limitId": "codex",
            "primary": {
                "usedPercent": used, "resetsAt": 2_000_100_000, "windowDurationMins": 300,
            },
            "secondary": {
                "usedPercent": 5, "resetsAt": 2_000_200_000, "windowDurationMins": 10_080,
            },
        } })
    };
    let entries = [20, 20, 30].map(|used| notify("account/rateLimits/updated", limits(used)));
    let mut setup = Setup::new("usage", entries.into());
    let (reports, mut reported) = mpsc::unbounded_channel();
    setup.change_options = Some(Box::new(move |options| {
        options.on_usage_limits = Some(Arc::new(move |report| {
            reports.send(report).unwrap();
            ready(()).boxed()
        }));
    }));
    let _harness = setup.open().await.unwrap();
    let mut used = Vec::new();
    for _ in 0..2 {
        let report = reported.recv().await.unwrap();
        assert_eq!(report.complete, None);
        let windows = report.windows.iter().map(|window| window.used_percent);
        used.push(windows.collect::<Vec<_>>());
    }
    assert_eq!(used, [vec![20.0, 5.0], vec![30.0]]);
}
