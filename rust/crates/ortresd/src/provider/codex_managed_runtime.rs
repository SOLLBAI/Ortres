#![allow(dead_code)]

//! Port of `apps/server/src/provider/CodexManagedRuntime.ts`: the settings and environment that
//! run Codex on the ChatGPT connection Ortres holds. Codex never gets a token in them; it asks the
//! private broker for one through a helper command.

use std::sync::Arc;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_provider::provider_core::server_errors::ProviderDriverError;
use ortres_provider::provider_core::server_provider_auth_flow::{
    ProviderAuthScope, ProviderSetupError,
};
use ortres_shared::node_runtime::{HostProcess, resolve_self_invocation, self_invocation_args};
use reqwest::Url;
use serde_json::json;

use crate::net::resolve_local_origin;
use crate::provider::codex_chat_gpt_auth::CodexChatGptAuthOptions;
use crate::provider::codex_chat_gpt_auth::address::{
    ChatGptAuth, CodexChatGptAuthServices, make_codex_chat_gpt_auth,
};
use crate::provider::codex_installation::{
    CodexExecutable, CodexInstallation, CodexInstallationError,
};
use crate::provider::codex_managed_home::resolve_managed_codex_home_layout;
use crate::provider::codex_managed_token_broker::CodexManagedTokenBroker;
use crate::provider::codex_managed_token_protocol::COMMAND_TIMEOUT_MS;
use crate::provider::codex_provider::CodexSettings;
use crate::provider::drivers::codex_home_layout::ensure_shadow_auth_is_private::materialize_codex_shadow_home;
use crate::provider::drivers::codex_home_layout::{
    CodexHomeLayout, CodexSettings as CodexHomeSettings,
};
use crate::provider::drivers::codex_managed_provider::{
    CodexEffectiveRuntime, CodexManagedRuntime, CodexManagedRuntimeOptions,
    MakeCodexManagedRuntime, Scoped,
};

const DRIVER_KIND: &str = "codex";
/// Ambient CLI overrides cannot redirect a T3-owned token to a different provider.
const AMBIENT_OVERRIDES: [&str; 4] = [
    "ACCESS_TOKEN",
    "ORTRES_CODEX_LAUNCH_ARGS",
    "OPENAI_API_KEY",
    "OPENAI_BASE_URL",
];

type InstallationFuture = BoxFuture<'static, Result<CodexExecutable, CodexInstallationError>>;

/// The `CodexInstallation` methods that the managed runtime uses.
pub trait ManagedCodexInstallation: Send + Sync {
    fn resolve(&self) -> InstallationFuture;
    /// The executable stays in use until `scope` closes.
    fn acquire(&self, scope: ProviderAuthScope) -> InstallationFuture;
}

impl ManagedCodexInstallation for Arc<CodexInstallation> {
    fn resolve(&self) -> InstallationFuture {
        let installation = Arc::clone(self);
        async move { CodexInstallation::resolve(&installation).await }.boxed()
    }

    fn acquire(&self, scope: ProviderAuthScope) -> InstallationFuture {
        let installation = Arc::clone(self);
        async move {
            let lease = CodexInstallation::acquire(&installation).await?;
            let executable = lease.executable.clone();
            scope.add_finalizer(async move { drop(lease) });
            Ok(executable)
        }
        .boxed()
    }
}

/// The services `makeCodexManagedRuntime` takes from its context.
#[derive(Clone)]
pub struct CodexManagedRuntimeServices {
    pub installation: Arc<dyn ManagedCodexInstallation>,
    /// Its `access` is `chat_gpt_auth_access` over the same `auth`.
    pub broker: Arc<CodexManagedTokenBroker>,
    pub auth: CodexChatGptAuthServices,
    pub host_process: HostProcess,
    /// `HostProcess.HomeDirectory`.
    pub home: String,
    /// The next four are fields of `ServerConfig`.
    pub state_dir: String,
    pub dev_url: Option<String>,
    pub host: Option<String>,
    pub port: u16,
}

fn json_text(value: serde_json::Value) -> String {
    value.to_string()
}

fn managed_codex_launch_args(command: &str, args: &[String]) -> String {
    let (command, args) = (json_text(json!(command)), json_text(json!(args)));
    [
        r#"model_provider="openai_token_sharing""#.to_owned(),
        // Codex persists this provider ID in rollouts and needs it unchanged to resume.
        format!(
            r#"model_providers.openai_token_sharing={{name="OpenAI Token Sharing",base_url="https://api.openai.com/v1",model_catalog_url="https://api.openai.com/v1/models",wire_api="responses",requires_openai_auth=false,supports_websockets=false,auth={{command={command},args={args},timeout_ms={COMMAND_TIMEOUT_MS},refresh_interval_ms=0}}}}"#
        ),
        "features.api_key_model_discovery=true".to_owned(),
        "features.multi_agent=false".to_owned(),
        "features.multi_agent_v2=false".to_owned(),
    ]
    .map(|value| format!("-c {}", json_text(json!(value))))
    .join(" ")
}

/// What `runtime.resolve` works with.
struct Runtime {
    services: CodexManagedRuntimeServices,
    options: CodexManagedRuntimeOptions,
    auth: ChatGptAuth,
    home_layout: CodexHomeLayout,
    home_path: String,
    /// Ends a running sign-in when the provider instance goes away.
    _scope: Scoped,
}

impl Runtime {
    fn failure(&self, operation: &str, detail: &str) -> ProviderSetupError {
        ProviderSetupError {
            instance_id: self.options.instance_id.clone(),
            operation: operation.to_owned(),
            detail: detail.to_owned(),
            cause: None,
        }
    }

    async fn resolve(
        &self,
        scope: ProviderAuthScope,
    ) -> Result<CodexEffectiveRuntime, ProviderSetupError> {
        let unprepared = || self.failure("runtime", "Could not prepare the managed Codex runtime.");
        // Establish renewal availability before auth.access can consume a refresh token.
        let endpoint = self.services.broker.endpoint().map_err(|_| {
            self.failure(
                "runtime",
                "Could not prepare the private managed Codex token listener. Restart T3 and retry.",
            )
        })?;
        let acquired = self.services.installation.acquire(scope).await;
        let executable = acquired.map_err(|_| {
            self.failure("install", "Set up managed Codex before starting a session.")
        })?;
        let credentials = self.auth.access().await?;
        let profile_key = self.auth.profile_key(&credentials);
        let invocation = resolve_self_invocation(&self.services.host_process);
        let auth_args = self_invocation_args(
            &invocation,
            &[
                "__managed-chatgpt-token".to_owned(),
                endpoint,
                self.options.instance_id.clone(),
                self.services
                    .auth
                    .environment
                    .get_environment_id()
                    .to_owned(),
                profile_key.clone(),
            ],
        );
        materialize_codex_shadow_home(&self.home_layout)
            .map_err(|cause| self.failure("runtime", &cause.message()))?;
        std::fs::create_dir_all(&self.home_path).map_err(|_| unprepared())?;
        let mut environment = self.options.environment.clone();
        environment.insert("CODEX_HOME".to_owned(), self.home_path.clone());
        for name in AMBIENT_OVERRIDES {
            environment.remove(name);
        }
        let config: CodexSettings = serde_json::from_value(json!({
            "enabled": self.options.enabled,
            "setupMode": "managed",
            "binaryPath": executable.executable_path,
            "homePath": self.home_path,
            "launchArgs": managed_codex_launch_args(&invocation.command, &auth_args),
        }))
        .map_err(|_| unprepared())?;
        Ok(CodexEffectiveRuntime {
            config,
            environment,
            revision: profile_key,
        })
    }
}

async fn make_runtime(
    services: CodexManagedRuntimeServices,
    options: CodexManagedRuntimeOptions,
) -> Result<CodexManagedRuntime, ProviderDriverError> {
    let failure = |detail: &str, cause: String| ProviderDriverError {
        driver: DRIVER_KIND.to_owned(),
        instance_id: options.instance_id.clone(),
        detail: detail.to_owned(),
        cause: Some(cause),
    };
    let origin = services
        .dev_url
        .clone()
        .unwrap_or_else(|| resolve_local_origin(services.host.as_deref(), services.port));
    let welcome = Url::parse(&origin).and_then(|origin| origin.join("/welcome"));
    let welcome = welcome
        .map_err(|cause| failure("The server's own address is invalid.", cause.to_string()))?;
    let scope = Scoped::make();
    let auth = make_codex_chat_gpt_auth(
        CodexChatGptAuthOptions {
            instance_id: options.instance_id.clone(),
            discovery_url: None,
            resource: None,
            default_return_url: Some(welcome.into()),
            reconnect_profile: None,
            expected_profile_key: None,
        },
        services.auth.clone(),
        &scope.0,
    )
    .await
    .map_err(|cause| failure("Could not prepare managed Codex.", cause.detail))?;
    let home_layout = resolve_managed_codex_home_layout(
        &services.state_dir,
        &options.instance_id,
        &CodexHomeSettings {
            home_path: options.config.home_path.clone(),
            shadow_home_path: options.config.shadow_home_path.clone(),
        },
        &services.home,
    );
    let home_path = home_layout
        .effective_home_path
        .clone()
        .unwrap_or_else(|| home_layout.shared_home_path.clone());
    let installation = Arc::clone(&services.installation);
    let runtime = Arc::new(Runtime {
        services,
        options,
        auth,
        home_layout: home_layout.clone(),
        home_path: home_path.clone(),
        _scope: scope,
    });
    Ok(CodexManagedRuntime {
        auth: (&runtime.auth).into(),
        resolve: Arc::new(move |scope| {
            let runtime = Arc::clone(&runtime);
            async move { runtime.resolve(scope).await }.boxed()
        }),
        resolve_installation: Arc::new(move || installation.resolve()),
        home_path,
        home_layout,
    })
}

/// `makeCodexManagedRuntime`, as the Codex driver takes it.
pub fn make_codex_managed_runtime(
    services: CodexManagedRuntimeServices,
) -> MakeCodexManagedRuntime {
    Arc::new(move |options| make_runtime(services.clone(), options).boxed())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "codex_managed_runtime_tests.rs"]
mod tests;
