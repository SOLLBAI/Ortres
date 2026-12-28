//! The Codex driver hands out the adapter of `codex_adapter_v2`, not a stand-in.

use std::collections::HashMap;

use futures::future::BoxFuture;
use ortres_provider::provider_core::server_provider_auth_flow::ProviderAuthScope;
use ortres_shared::node_runtime::HostProcess;
use pretty_assertions::assert_eq;

use super::super::codex_driver::create_codex_provider_instance;
use super::super::codex_driver::tests::{Machine, create_input, driver_env, no_app_server};
use super::*;
use crate::provider::codex_adapter_v2::adapter_tests::create_tests::{
    RecordingFactory, adapter_env,
};
use crate::provider::codex_adapter_v2::adapter_tests::harness::Setup;
use crate::provider::codex_chat_gpt_auth::ChatGptAuthClient;
use crate::provider::codex_chat_gpt_auth::address::test_harness::Storage;
use crate::provider::codex_chat_gpt_auth::address::{
    CodexChatGptAuthServices, chat_gpt_auth_access,
};
use crate::provider::codex_installation::{CodexExecutable, CodexInstallationError};
use crate::provider::codex_managed_runtime::ManagedCodexInstallation;
use crate::provider::codex_managed_token_broker::CodexManagedTokenBroker;
use crate::provider::codex_provider::CodexSettings;
use crate::provider::codex_provider::tests::{harness, output};

struct NotInstalled;

impl ManagedCodexInstallation for NotInstalled {
    fn resolve(&self) -> BoxFuture<'static, Result<CodexExecutable, CodexInstallationError>> {
        panic!("no managed runtime expected")
    }

    fn acquire(
        &self,
        _scope: ProviderAuthScope,
    ) -> BoxFuture<'static, Result<CodexExecutable, CodexInstallationError>> {
        self.resolve()
    }
}

async fn managed_runtime() -> CodexManagedRuntimeServices {
    let storage = Storage::new().await;
    let auth = CodexChatGptAuthServices {
        client: ChatGptAuthClient::live(),
        secrets: Arc::clone(&storage.secrets),
        environment: storage.environment.clone(),
    };
    CodexManagedRuntimeServices {
        installation: Arc::new(NotInstalled),
        broker: Arc::new(CodexManagedTokenBroker::make(
            storage.environment.get_environment_id(),
            chat_gpt_auth_access(auth.clone()),
        )),
        auth,
        host_process: HostProcess {
            executable_path: "/ortres/bin/node".to_owned(),
            is_executable: false,
            arguments: Vec::new(),
            platform: "linux".to_owned(),
            environment: HashMap::new(),
        },
        home: String::new(),
        state_dir: String::new(),
        dev_url: None,
        host: None,
        port: 3773,
    }
}

#[tokio::test]
async fn the_driver_hands_out_the_adapter_that_opens_codex_sessions() {
    let directory = tempfile::tempdir().unwrap();
    let codex = harness(no_app_server(), output("", 1)).services;
    let (shared, _) = driver_env(codex.clone(), Machine::default());
    let launches = Arc::new(RecordingFactory::default());
    let env = codex_driver_env(CodexDriverServices {
        adapter: adapter_env(codex, &launches),
        snapshot: shared.snapshot,
        refresh_model_catalog: shared.refresh_model_catalog,
        current_model_catalog: shared.current_model_catalog,
        reset_credits: shared.reset_credits,
        compatibility: shared.compatibility,
        text_generation: shared.text_generation,
        managed_runtime: managed_runtime().await,
    });
    let home = directory.path().join("home").to_string_lossy().into_owned();
    let config = CodexSettings {
        home_path: home.clone(),
        ..CodexSettings::default()
    };
    let (instance, _snapshot) = create_codex_provider_instance(create_input("codex", config), env)
        .await
        .unwrap();

    let adapter = instance.orchestration_adapter;
    assert_eq!(
        (adapter.instance_id(), adapter.driver()),
        ("codex", "codex")
    );
    let opened = adapter
        .open_session(Setup::new("driver", Vec::new()).open_input())
        .await;
    assert!(opened.is_err());
    let launches = launches.0.lock().unwrap();
    assert_eq!(launches.len(), 1);
    assert_eq!(launches[0].settings.home_path, home);
}
