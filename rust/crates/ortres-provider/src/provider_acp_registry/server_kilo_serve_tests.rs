//! Port of `packages/provider-acp-registry/src/server/kiloServe.test.ts`.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::{Mutex, PoisonError};

use pretty_assertions::assert_eq;

use super::*;
use crate::provider_adapter_input::{
    ProviderAdapterV2EnsureThreadInput, ProviderAdapterV2OpenSessionInput,
};
use crate::provider_core::server_driver_snapshot_test_support::create_input;
use crate::provider_core::server_provider_adapter::ProviderAdapterV2;
use crate::provider_opencode::server_driver::tests::{Cli, Reply, Setup, serve};

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn kilo() -> AcpRegistrySettings {
    AcpRegistrySettings {
        source: "local".to_owned(),
        command_path: r"C:\tools\bin\kilo.exe".to_owned(),
        command_args: vec!["acp".to_owned()],
        ..AcpRegistrySettings::default()
    }
}

// kiloServe.test.ts:30
#[test]
fn runs_only_a_plain_local_kilo_acp_on_the_shared_server() {
    let with = |command: &str, args: &[&str]| AcpRegistrySettings {
        command_path: command.to_owned(),
        command_args: args.iter().map(|arg| (*arg).to_owned()).collect(),
        ..kilo()
    };
    assert!(runs_kilo_serve(&kilo(), &[]));
    assert!(runs_kilo_serve(&with("kilo", &["acp"]), &[]));
    assert!(!runs_kilo_serve(&with("kilo", &["acp", "--pure"]), &[]));
    assert!(!runs_kilo_serve(&with("/bin/opencode", &["acp"]), &[]));
    assert!(!runs_kilo_serve(
        &kilo(),
        &[json!({ "name": KILO_ACP_ENV, "value": "1", "sensitive": false })],
    ));
}

// kiloServe.test.ts:47
#[test]
fn turns_kilos_snapshots_off_keeping_the_users_config() {
    let config = |value: Option<&str>| {
        let environment = value
            .map(|value| (KILO_CONFIG_CONTENT_ENV.to_owned(), value.to_owned()))
            .into_iter()
            .collect();
        without_kilo_snapshots(environment)
            .remove(KILO_CONFIG_CONTENT_ENV)
            .expect("config")
    };
    assert_eq!(config(None), r#"{"snapshot":false}"#);
    assert_eq!(
        config(Some(r#"{"model":"a/b"}"#)),
        r#"{"snapshot":false,"model":"a/b"}"#
    );
    assert_eq!(config(Some(r#"{"snapshot":true}"#)), r#"{"snapshot":true}"#);
    assert_eq!(config(Some("not json")), "not json");
}

// kiloServe.test.ts:58, on the instance `AcpRegistryDriver` would create.
#[tokio::test]
async fn resumes_threads_started_over_acp_on_one_server_as_the_same_driver() {
    let answers: Reply = Arc::new(|path, _| (path != "/event").then(|| (200, "{}".to_owned())));
    let url = serve(answers).await;
    let read = Arc::<Mutex<Vec<String>>>::default();
    let moved = Arc::<Mutex<Vec<String>>>::default();
    let mut setup = Setup::v2();
    setup.cli = Cli::printing("7.10.0");
    setup.cli.server = Some(url);
    let mut open_code = setup.env();
    let sessions = Arc::clone(&read);
    let mut runtime = (*open_code.adapter.runtime).clone();
    runtime.create_opencode_client = Arc::new(move |_| {
        let read = Arc::clone(&sessions);
        Arc::new(move |operation, argument| {
            let data = match operation {
                "session.get" => {
                    let id = argument.as_ref().expect("argument")["sessionID"]
                        .as_str()
                        .expect("session")
                        .to_owned();
                    let directory = if id == "ses_second" {
                        "/an/older/folder"
                    } else {
                        "/one/shared/folder/"
                    };
                    lock(&read).push(id.clone());
                    json!({ "id": id, "directory": directory, "time": { "created": 1, "updated": 1 } })
                }
                "session.children" | "session.messages" => json!([]),
                "global.health" => json!({ "healthy": true, "version": "7.10.0" }),
                _ => json!({}),
            };
            Box::pin(std::future::ready(Ok(json!({ "data": data }))))
        })
    });
    open_code.adapter.runtime = Arc::new(runtime);
    let posted = Arc::clone(&moved);
    let env = KiloServeEnv {
        open_code,
        post_json: Arc::new(move |url, _, body| {
            if url.ends_with("/move-session") {
                lock(&posted).push(body);
            }
            async { Ok(204) }.boxed()
        }),
        provider_status_cache_dir: tempfile::tempdir()
            .expect("cache")
            .path()
            .to_string_lossy()
            .into_owned(),
    };
    let mut input = create_input("kilo-code", kilo());
    input.display_name = Some("Kilo Code".to_owned());
    // A value of the user's own also keeps Ortres from listing models with the fake path.
    input.environment =
        vec![json!({ "name": KILO_CONFIG_CONTENT_ENV, "value": "{}", "sensitive": false })];
    let (instance, _snapshot) = create_kilo_serve_instance(input, env)
        .await
        .expect("instance");
    assert_eq!(instance.driver_kind, "acpRegistry");
    assert_eq!(
        instance.continuation_identity.continuation_key,
        "acpRegistry:instance:kilo-code"
    );
    let policy = json!({
        "runtimeMode": "full-access",
        "interactionMode": "default",
        "cwd": "/one/shared/folder",
    });
    let selection = json!({ "instanceId": "kilo-code", "model": "free/coder" });
    let adapter = instance
        .orchestration_adapter
        .downcast_ref::<Arc<dyn ProviderAdapterV2>>()
        .expect("adapter");
    let mut drivers = Vec::new();
    for native in ["ses_first", "ses_second"] {
        let thread = format!("thread-{native}");
        let session = adapter
            .open_session(ProviderAdapterV2OpenSessionInput {
                thread_id: thread.clone(),
                provider_session_id: format!("session-{native}"),
                model_selection: serde_json::from_value(selection.clone()).expect("selection"),
                runtime_policy: serde_json::from_value(policy.clone()).expect("policy"),
                prompt_suggestions: None,
                resume_from_session: None,
                initial_native_thread_id: None,
                initial_provider_item_identity_version: None,
            })
            .await
            .expect("session");
        assert_eq!(
            session.will_share_process_with("/one/shared/folder"),
            Some(true)
        );
        let started = session
            .ensure_thread(ProviderAdapterV2EnsureThreadInput {
                thread_id: thread,
                title: None,
                model_selection: serde_json::from_value(selection.clone()).expect("selection"),
                runtime_policy: serde_json::from_value(policy.clone()).expect("policy"),
                provider_session_id: None,
                existing_provider_thread: Some(json!({
                    "driver": "acpRegistry",
                    "nativeThreadRef": {
                        "driver": "acpRegistry", "nativeId": native, "strength": "strong",
                    },
                })),
                force_new_native_thread: None,
            })
            .await
            .expect("thread");
        let started = json!(started);
        drivers.push(format!(
            "{} {}",
            started["driver"].as_str().unwrap_or_default(),
            started["nativeThreadRef"]["driver"]
                .as_str()
                .unwrap_or_default()
        ));
    }
    assert_eq!(*lock(&read), ["ses_first", "ses_second"]);
    assert_eq!(drivers, ["acpRegistry acpRegistry"; 2]);
    assert_eq!(
        *lock(&moved),
        [r#"{"sessionID":"ses_second","destination":{"directory":"/one/shared/folder"}}"#]
    );
    assert_eq!(*lock(&setup.cli.starts), ["start-1.x"]);
}
