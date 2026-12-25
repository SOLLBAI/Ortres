//! Port of `adapter.test.ts` line 5353: "opens an authenticated OpenCode session
//! (external=$external)", from `makeOpenCodeAdapterV2` to a loopback server.

use pretty_assertions::assert_eq;

use super::super::super::task_session_id::{OpenCodeAdapterServices, make_open_code_adapter_v2};
use super::super::{
    OpenCodeAdapterV2DriverServices, create_open_code_adapter_v2, create_subscribe,
    open_open_code_session,
};
use super::*;
use crate::provider_core::server_driver::ProviderDriverCreateInput;
use crate::provider_core::server_inference_gateway::ManagedServerResolution;
use crate::provider_opencode::server_gateway::OPENCODE_GATEWAY_TOKEN_ENV;
use crate::provider_opencode::server_gateway::tests::server as inference_server;
use crate::provider_opencode::server_gateway_source::tests::access;
use crate::provider_opencode::server_open_code_runtime::resolve_open_code_variant::tests::{
    Script, runtime,
};
use crate::provider_opencode::server_open_code_sdk_client::create_opencode_client;
use crate::provider_opencode::server_open_code_sdk_client::tests::{SdkRequest, SdkServer};
use crate::server_mcp_provider_sessions;

async fn opens_an_authenticated_session(external: bool, authorization: &str) {
    // `/event` stays open without an event.
    let mut server = SdkServer::start(|request| match request.path.as_str() {
        "/event" => None,
        "/session" => Some(native_session("native-auth")),
        path if path.ends_with("/children") => Some(json!([])),
        _ => Some(json!({ "healthy": true, "version": "1.14.19" })),
    })
    .await;
    let base_dir = tempfile::tempdir().unwrap();
    let directory = base_dir.path().to_string_lossy().into_owned();
    let ready = Script {
        stdout: vec![format!("opencode server listening on {}\n", server.base_url).into_bytes()],
        ..Script::default()
    };
    let (mut runtime, spawner, _) = runtime("linux", vec![ready]);
    runtime.create_opencode_client = Arc::new(|config| create_opencode_client(&config));
    let services = OpenCodeAdapterServices {
        id_allocator: Arc::default(),
        runtime: Arc::new(runtime),
        host: OpenCodeProviderHost {
            cwd: directory.clone(),
            base_dir: directory.clone(),
            compatibility: Arc::new(|_, _| None),
            resolve_attachment_path: Arc::new(|_| None),
            resolve_extracted_text_path: None,
        },
        mcp_sessions: server_mcp_provider_sessions::layer(),
        continuation_requests: server_provider_continuation_requests::layer(),
        create_subscribe: Arc::new(create_subscribe),
        open_session: Arc::new(open_open_code_session),
        log_warning: Arc::new(|_, _| {}),
    };
    let mut settings = OpenCodeSettings::default();
    if external {
        settings.server_url.clone_from(&server.base_url);
        settings.server_password = json!("settings-password");
    }
    let adapter = make_open_code_adapter_v2(
        OpenCodeAdapterV2Options {
            instance_id: "opencode-auth".to_owned(),
            settings,
            environment: HashMap::from([(
                "OPENCODE_SERVER_PASSWORD".to_owned(),
                Some("environment-password".to_owned()),
            )]),
            gateway: None,
            server_owner: None,
            native_event_logger: None,
            flavor: None,
        },
        services,
    );
    let selection = ModelSelection {
        instance_id: "opencode-auth".to_owned(),
        model: "anthropic/claude-sonnet".to_owned(),
        options: Some(Vec::new()),
    };
    let mut runtime_policy = policy(RuntimeMode::FullAccess);
    runtime_policy.cwd = None;
    let opening = adapter.open_open_code_session(ProviderAdapterV2OpenSessionInput {
        thread_id: "thread-opencode-auth".to_owned(),
        provider_session_id: "session-opencode-auth".to_owned(),
        model_selection: selection.clone(),
        runtime_policy: runtime_policy.clone(),
        prompt_suggestions: None,
        resume_from_session: None,
        initial_native_thread_id: None,
        initial_provider_item_identity_version: None,
    });
    let session = within("the session", opening).await.unwrap();
    let ensuring = session.ensure_thread(ProviderAdapterV2EnsureThreadInput {
        thread_id: "thread-opencode-auth".to_owned(),
        title: None,
        model_selection: selection,
        runtime_policy,
        provider_session_id: None,
        existing_provider_thread: None,
        force_new_native_thread: None,
    });
    within("the thread", ensuring).await.unwrap();

    let mut requests: Vec<SdkRequest> = Vec::new();
    while !["/global/health", "/session", "/event"]
        .iter()
        .all(|path| requests.iter().any(|request| request.path == *path))
    {
        requests.push(within("a request", server.started.recv()).await.unwrap());
    }
    for request in &requests {
        assert_eq!(request.header("authorization"), Some(authorization));
    }
    let created_in: Vec<_> = requests
        .iter()
        .filter(|request| request.path == "/session" && request.method == "POST")
        .collect();
    assert_eq!(created_in.len(), 1);
    // Kilo's server reads its own name for the directory header.
    let encoded = created_in[0].header("x-opencode-directory").unwrap();
    assert_eq!(created_in[0].header("x-kilo-directory"), Some(encoded));
    let url = reqwest::Url::parse(&format!("http://localhost/?directory={encoded}")).unwrap();
    let decoded = url.query_pairs().next().unwrap().1.into_owned();
    assert_eq!(decoded, directory);
    let spawned = lock(&spawner.spawned).len();
    assert_eq!(spawned, usize::from(!external));
}

#[tokio::test]
async fn opens_an_authenticated_session_on_an_external_server() {
    // opencode:settings-password
    let authorization = "Basic b3BlbmNvZGU6c2V0dGluZ3MtcGFzc3dvcmQ=";
    opens_an_authenticated_session(true, authorization).await;
}

#[tokio::test]
async fn opens_an_authenticated_session_on_its_own_server() {
    // opencode:environment-password
    let authorization = "Basic b3BlbmNvZGU6ZW52aXJvbm1lbnQtcGFzc3dvcmQ=";
    opens_an_authenticated_session(false, authorization).await;
}

// No TS counterpart: `makeOpenCodeAdapterV2Driver` with T3's inference gateway.
#[tokio::test]
async fn the_driver_runs_its_own_server_on_the_instances_gateway_credential() {
    let server = SdkServer::start(|request| match request.path.as_str() {
        "/event" => None,
        "/session" => Some(native_session("native-gateway")),
        path if path.ends_with("/children") => Some(json!([])),
        _ => Some(json!({ "healthy": true, "version": "1.14.19" })),
    })
    .await;
    let base_dir = tempfile::tempdir().unwrap();
    let directory = base_dir.path().to_string_lossy().into_owned();
    let ready = Script {
        stdout: vec![format!("opencode server listening on {}\n", server.base_url).into_bytes()],
        ..Script::default()
    };
    let (mut runtime, spawner, _) = runtime("linux", vec![ready]);
    runtime.create_opencode_client = Arc::new(|config| create_opencode_client(&config));
    let (asks, mut asked) = mpsc::unbounded_channel();
    let managed = ManagedServerResolution::Managed {
        server: inference_server(),
    };
    let (gateway_access, mut revoked) = access(Some(managed), asks);
    let adapter = create_open_code_adapter_v2(
        OPENCODE_FLAVOR,
        &ProviderDriverCreateInput {
            instance_id: "opencode_local".to_owned(),
            display_name: None,
            accent_color: None,
            environment: Vec::new(),
            enabled: true,
            config: OpenCodeSettings::default(),
            inference_server_id: Some("rtx".to_owned()),
        },
        &OpenCodeAdapterV2DriverServices {
            id_allocator: Arc::default(),
            runtime: Arc::new(runtime),
            host: OpenCodeProviderHost {
                cwd: directory.clone(),
                base_dir: directory.clone(),
                compatibility: Arc::new(|_, _| None),
                resolve_attachment_path: Arc::new(|_| None),
                resolve_extracted_text_path: None,
            },
            mcp_sessions: server_mcp_provider_sessions::layer(),
            continuation_requests: server_provider_continuation_requests::layer(),
            log_warning: Arc::new(|_, _| {}),
            native_event_logger: None,
            gateway_access: Some(gateway_access),
            server_owner: None,
            host_environment: HashMap::new(),
            home: directory.clone(),
            platform: "linux".to_owned(),
        },
    );
    let selection = ModelSelection {
        instance_id: "opencode_local".to_owned(),
        model: "t3-rtx/tiny".to_owned(),
        options: None,
    };
    let opening = adapter.open_open_code_session(ProviderAdapterV2OpenSessionInput {
        thread_id: "thread-gateway".to_owned(),
        provider_session_id: "session-gateway".to_owned(),
        model_selection: selection.clone(),
        runtime_policy: policy(RuntimeMode::FullAccess),
        prompt_suggestions: None,
        resume_from_session: None,
        initial_native_thread_id: None,
        initial_provider_item_identity_version: None,
    });
    let session = within("the session", opening).await.unwrap();
    let ensuring = session.ensure_thread(ProviderAdapterV2EnsureThreadInput {
        thread_id: "thread-gateway".to_owned(),
        title: None,
        model_selection: selection,
        runtime_policy: policy(RuntimeMode::FullAccess),
        provider_session_id: None,
        existing_provider_thread: None,
        force_new_native_thread: None,
    });
    within("the thread", ensuring).await.unwrap();

    let environment = lock(&spawner.spawned)[0].env.clone().unwrap();
    assert_eq!(
        environment[OPENCODE_GATEWAY_TOKEN_ENV].as_deref(),
        Some("held:opencode_local")
    );
    let config = environment["OPENCODE_CONFIG_CONTENT"].as_deref().unwrap();
    assert!(config.contains("t3-rtx") && !config.contains("held:"));
    let thread_of = within("the attribution", asked.recv()).await.unwrap();
    assert_eq!(
        thread_of("native-gateway").as_deref(),
        Some("thread-gateway")
    );
    assert_eq!(thread_of("another-session"), None);
    assert!(revoked.try_recv().is_err());

    drop(session);
    let released = within("the attribution's end", revoked.recv()).await;
    assert_eq!(released, Some("attribution"));
    within("the server's end", adapter.close()).await;
    let released = within("the credential's end", revoked.recv()).await;
    assert_eq!(released, Some("credential"));
}
