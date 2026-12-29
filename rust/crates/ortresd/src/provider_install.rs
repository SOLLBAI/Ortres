//! `provider.install.*`, answered here: ortresd owns the installs of the managed Codex and
//! Antigravity runtimes whenever it started Node and no administrator's policy applies, which is
//! when Node does neither (`apps/server/src/ortresd/OrtresdInstallOwner.ts`). So a request is
//! never handed back to Node then, also not when something here fails.
//!
//! Node still checks each request against its instances, holds the runtime while it is replaced
//! or deleted, and refreshes its providers afterwards.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use futures::future::FutureExt as _;
use futures::stream::{self, BoxStream, StreamExt as _};
use ortres_protocol::{Failure, Router};
use ortres_provider::provider_core::server_provider_auth_flow::ProviderSetupError;
use serde_json::{Value, json};
use tokio::sync::watch;

use crate::node_calls::NodeCalls;
use crate::process::node_child_process_spawner::NodeChildProcessSpawner;
use crate::provider::antigravity_installation::cancel::make_antigravity_installation;
use crate::provider::antigravity_installation::{
    AntigravityInstallationHost, AntigravityInstallationOptions, AntigravityInstallationService,
};
use crate::provider::codex_installation::fiber::make_codex_installation;
use crate::provider::codex_installation::{
    CodexInstallation, CodexInstallationOptions, CodexInstallationServices, ProviderInstallPhase,
    ProviderInstallState, fetch_http_client,
};
use crate::provider::model_manifest::BUNDLED_MODEL_MANIFEST;
use crate::provider::provider_auth_rpc::read_instance;
use crate::provider::provider_installation::{InstallationError, ManagedInstallation};
use crate::provider::provider_installation_rpc;
use crate::provider::provider_installation_rpc::ProviderInstallationMethods;
use crate::provider::runtime_hold::{RuntimeHold, node_hold};

pub const START: &str = "provider.install.start";
pub const CANCEL: &str = "provider.install.cancel";
pub const SUBSCRIBE: &str = "provider.install.subscribe";
pub const REMOVE: &str = "provider.install.remove";

const INTERNAL_START: &str = "internal.providerInstall.start";
const INTERNAL_CANCEL: &str = "internal.providerInstall.cancel";
const INTERNAL_REMOVE: &str = "internal.providerInstall.remove";
const INTERNAL_SUBSCRIBE: &str = "internal.providerInstall.subscribe";

const PLAN: &str = "providerInstallPlan";
const CHANGED: &str = "providerInstallChanged";
const CALL_TIMEOUT: Duration = Duration::from_secs(10);
const CHANGED_ATTEMPTS: u32 = 6;
/// How long a request waits for the installations that start-up builds.
const READY_TIMEOUT: Duration = Duration::from_secs(60);
const CODEX: &str = "codex";
const ANTIGRAVITY: &str = "antigravity";
const TAKE_OVER_TIMEOUT: Duration = Duration::from_secs(60);

type Managed = Arc<dyn ManagedInstallation>;

#[derive(Clone)]
pub struct Installs {
    codex: Managed,
    antigravity: Managed,
    codex_runtime: Arc<CodexInstallation>,
    /// The same installs, for those who launch the runtime.
    antigravity_runtime: Arc<dyn AntigravityInstallationService>,
}

/// What `provider.install.*` answer from.
pub struct ProviderInstalls {
    node: Arc<NodeCalls>,
    installs: watch::Sender<Option<Installs>>,
}

static HOST: OnceLock<Arc<ProviderInstalls>> = OnceLock::new();

/// The installs of this process; `None` while Node owns them.
pub fn host() -> Option<Arc<ProviderInstalls>> {
    HOST.get().cloned()
}

fn owned() -> Result<Arc<ProviderInstalls>, Failure> {
    host().ok_or_else(|| Failure::Die(json!("Provider installs are not owned here")))
}

/// `internal.providerInstall.*`: Node passes on what reaches it, as from an encrypted client or
/// its provider updater, so that it never installs or removes beside this owner.
pub fn internal_routes(mut router: Router) -> Router {
    for tag in [INTERNAL_START, INTERNAL_CANCEL, INTERNAL_REMOVE] {
        router = router.unary(tag, move |payload, _| {
            async move {
                let host = owned()?;
                let invalid = || Failure::Die(json!("Invalid provider install request"));
                if tag == INTERNAL_CANCEL {
                    let input = provider_installation_rpc::read_cancel(&payload);
                    let input = input.ok_or_else(invalid)?;
                    return provider_installation_rpc::cancel(&host, input).await;
                }
                let instance_id = read_instance(&payload).ok_or_else(invalid)?;
                if tag == INTERNAL_START {
                    provider_installation_rpc::start(&host, instance_id).await
                } else {
                    provider_installation_rpc::remove(&host, instance_id).await
                }
            }
            .boxed()
        });
    }
    router.stream(INTERNAL_SUBSCRIBE, |payload, _| {
        let watched = owned().and_then(|host| {
            let invalid = || Failure::Die(json!("Invalid provider install request"));
            let instance_id = read_instance(&payload).ok_or_else(invalid)?;
            Ok(provider_installation_rpc::subscribe(&host, &instance_id))
        });
        watched.unwrap_or_else(|failure| stream::once(async { Err(failure) }).boxed())
    })
}

/// Takes the installs over: resumes what is on disk, updates an older Codex and drops old
/// releases, once Node can hold a runtime.
pub fn serve(node: Arc<NodeCalls>, base_dir: PathBuf) {
    let own_browser_helper = node.answers_here();
    let host = ProviderInstalls::new(node);
    if HOST.set(Arc::clone(&host)).is_err() {
        return;
    }
    tokio::spawn(async move {
        let services = match services() {
            Ok(services) => services,
            Err(error) => {
                eprintln!("ortresd: provider installs are unavailable: {error}");
                return;
            }
        };
        let codex = CodexInstallationOptions {
            base_dir: base_dir.clone(),
            ..CodexInstallationOptions::default()
        };
        let antigravity = AntigravityInstallationOptions {
            base_dir,
            host: AntigravityInstallationHost {
                own_browser_helper,
                ..AntigravityInstallationHost::default()
            },
            ..AntigravityInstallationOptions::default()
        };
        host.build(codex, antigravity, services).await;
    });
}

fn services() -> Result<CodexInstallationServices, String> {
    let manifest = Arc::new(BUNDLED_MODEL_MANIFEST.clone()?);
    Ok(CodexInstallationServices {
        manifest_current: Arc::new(move || Arc::clone(&manifest)),
        http: fetch_http_client().map_err(|error| error.to_string())?,
        spawner: Arc::new(NodeChildProcessSpawner::default()),
        platform: ortres_shared::host_process::platform().to_owned(),
        arch: ortres_shared::host_process::architecture().to_owned(),
        environment: ortres_shared::host_process::environment()
            .into_iter()
            .filter_map(|(name, value)| value.map(|value| (name, value)))
            .collect::<HashMap<_, _>>(),
        now: Arc::new(|| {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .ok()
                .and_then(|now| i64::try_from(now.as_millis()).ok())
                .unwrap_or_default()
        }),
    })
}

/// Node serves holds only once its providers are built.
async fn wait_for_node(hold: &RuntimeHold) {
    let mut delay = Duration::from_millis(100);
    while hold().await.is_none() {
        tokio::time::sleep(delay).await;
        delay = (delay * 2).min(Duration::from_secs(5));
    }
}

/// Tells Node when an installation ends or the installed version changes.
fn watch_changes(node: Arc<NodeCalls>, driver: &'static str, installation: &Managed) {
    let key = |state: &ProviderInstallState| {
        let ended = (state.phase == ProviderInstallPhase::Succeeded)
            .then(|| state.operation_id.clone())
            .flatten();
        (state.installed_version.clone(), ended)
    };
    let mut changes = installation.changes();
    let mut last = key(&installation.state());
    tokio::spawn(async move {
        while let Some(state) = changes.next().await {
            let next = key(&state);
            if next == last {
                continue;
            }
            last = next;
            let installed = state.phase == ProviderInstallPhase::Succeeded;
            let payload = json!({ "driver": driver, "installed": installed });
            report_change(&node, payload).await;
        }
    });
}

/// Sends one change until Node takes it, for about a minute.
async fn report_change(node: &NodeCalls, payload: Value) {
    let mut delay = Duration::from_secs(1);
    for attempt in 1..=CHANGED_ATTEMPTS {
        if node
            .call(CHANGED, payload.clone(), CALL_TIMEOUT)
            .await
            .is_ok()
        {
            return;
        }
        if attempt < CHANGED_ATTEMPTS {
            tokio::time::sleep(delay).await;
            delay *= 2;
        }
    }
    eprintln!("ortresd: Node did not take up a changed runtime");
}

fn setup_error(instance_id: &str, operation: &str, detail: &str) -> ProviderSetupError {
    ProviderSetupError {
        instance_id: instance_id.to_owned(),
        operation: operation.to_owned(),
        detail: detail.to_owned(),
        cause: None,
    }
}

fn failure(instance_id: &str, error: InstallationError) -> ProviderSetupError {
    setup_error(instance_id, &error.operation, &error.detail)
}

/// Node's checks of one request.
struct Plan {
    driver: &'static str,
    protected_paths: Vec<String>,
    update_checks: bool,
}

fn read_plan(plan: &Value) -> Option<Plan> {
    let driver = match plan.get("driver")?.as_str()? {
        CODEX => CODEX,
        ANTIGRAVITY => ANTIGRAVITY,
        _ => return None,
    };
    let protected_paths = plan
        .get("protectedPaths")?
        .as_array()?
        .iter()
        .map(|path| path.as_str().map(str::to_owned))
        .collect::<Option<Vec<_>>>()?;
    Some(Plan {
        driver,
        protected_paths,
        update_checks: plan.get("updateChecks")?.as_bool()?,
    })
}

impl ProviderInstalls {
    fn new(node: Arc<NodeCalls>) -> Arc<Self> {
        Arc::new(Self {
            node,
            installs: watch::Sender::new(None),
        })
    }

    async fn build(
        &self,
        mut codex: CodexInstallationOptions,
        mut antigravity: AntigravityInstallationOptions,
        services: CodexInstallationServices,
    ) {
        let codex_hold = node_hold(Arc::clone(&self.node), CODEX);
        wait_for_node(&codex_hold).await;
        codex.hold = Some(codex_hold);
        antigravity.hold = Some(node_hold(Arc::clone(&self.node), ANTIGRAVITY));
        let codex_runtime = make_codex_installation(codex, services.clone()).await;
        let codex: Managed = Arc::new(Arc::clone(&codex_runtime));
        watch_changes(Arc::clone(&self.node), CODEX, &codex);
        let antigravity: Arc<dyn AntigravityInstallationService> =
            Arc::new(make_antigravity_installation(antigravity, services).await);
        let antigravity_runtime = Arc::clone(&antigravity);
        let antigravity: Managed = Arc::new(antigravity);
        watch_changes(Arc::clone(&self.node), ANTIGRAVITY, &antigravity);
        self.installs.send_replace(Some(Installs {
            codex,
            antigravity,
            codex_runtime,
            antigravity_runtime,
        }));
    }

    /// Waits while they are taken over, which Node must let happen first.
    async fn taken_over(&self) -> Option<Installs> {
        let mut installs = self.installs.subscribe();
        let ready = installs.wait_for(Option::is_some);
        let ready = tokio::time::timeout(TAKE_OVER_TIMEOUT, ready).await;
        let installs = ready.ok()?.ok()?;
        installs.clone()
    }

    pub(crate) async fn antigravity_runtime(
        &self,
    ) -> Option<Arc<dyn AntigravityInstallationService>> {
        Some(self.taken_over().await?.antigravity_runtime)
    }

    pub(crate) async fn codex_runtime(&self) -> Option<Arc<CodexInstallation>> {
        Some(self.taken_over().await?.codex_runtime)
    }

    async fn plan(&self, instance_id: &str, operation: &str) -> Result<Plan, ProviderSetupError> {
        let unread = || {
            let detail = "Could not read provider installation settings.";
            setup_error(instance_id, operation, detail)
        };
        let payload = json!({ "instanceId": instance_id, "operation": operation });
        let answer = self.node.call(PLAN, payload, CALL_TIMEOUT).await;
        let answer = answer.map_err(|_| unread())?;
        if let Some(refused) = answer.get("refused") {
            let text = |key| refused.get(key).and_then(Value::as_str);
            return Err(match (text("operation"), text("detail")) {
                (Some(operation), Some(detail)) => setup_error(instance_id, operation, detail),
                _ => unread(),
            });
        }
        answer.get("plan").and_then(read_plan).ok_or_else(unread)
    }

    /// The checks of `operation`, and the installation they are for.
    async fn managed(
        &self,
        instance_id: &str,
        operation: &str,
    ) -> Result<(Plan, Managed), ProviderSetupError> {
        let plan = self.plan(instance_id, operation).await?;
        let mut installs = self.installs.subscribe();
        let installs = tokio::time::timeout(READY_TIMEOUT, installs.wait_for(Option::is_some))
            .await
            .ok()
            .and_then(Result::ok)
            .and_then(|installs| installs.clone())
            .ok_or_else(|| {
                let detail = "Provider installs are still starting. Try again.";
                setup_error(instance_id, operation, detail)
            })?;
        let installation = if plan.driver == CODEX {
            installs.codex
        } else {
            installs.antigravity
        };
        Ok((plan, installation))
    }
}

impl ProviderInstallationMethods for Arc<ProviderInstalls> {
    async fn start(&self, instance_id: &str) -> Result<ProviderInstallState, ProviderSetupError> {
        let (_, installation) = self.managed(instance_id, "install").await?;
        let started = installation.start().await;
        started.map_err(|error| failure(instance_id, error))
    }

    async fn cancel(
        &self,
        instance_id: &str,
        operation_id: &str,
    ) -> Result<ProviderInstallState, ProviderSetupError> {
        let (_, installation) = self.managed(instance_id, "cancel-install").await?;
        let cancelled = installation.cancel(operation_id).await;
        cancelled.map_err(|error| failure(instance_id, error))
    }

    fn subscribe(
        &self,
        instance_id: &str,
    ) -> BoxStream<'static, Result<ProviderInstallState, ProviderSetupError>> {
        let host = Arc::clone(self);
        let instance_id = instance_id.to_owned();
        let observing = async move {
            let managed = host.managed(&instance_id, "observe-install").await;
            let (plan, installation) = match managed {
                Ok(managed) => managed,
                Err(error) => return stream::once(async { Err(error) }).boxed(),
            };
            if plan.update_checks {
                let installation = Arc::clone(&installation);
                tokio::spawn(async move { installation.check_for_update().await });
            }
            installation.changes().map(Ok).boxed()
        };
        observing.flatten_stream().boxed()
    }

    async fn remove(&self, instance_id: &str) -> Result<ProviderInstallState, ProviderSetupError> {
        let (plan, installation) = self.managed(instance_id, "remove-install").await?;
        // A removal that has begun runs to its end, also when the caller goes away.
        let removing = tokio::spawn(async move {
            let removed = installation.remove(&plan.protected_paths).await;
            removed.map(|()| installation.state())
        });
        match removing.await {
            Ok(removed) => removed.map_err(|error| failure(instance_id, error)),
            Err(_) => Err(setup_error(
                instance_id,
                "remove",
                "Could not remove the managed runtime. Check for open processes and try again.",
            )),
        }
    }
}

// The fake packages need execute bits, symbolic links and `tar` as macOS and Linux have them.
#[cfg(all(test, unix))]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "provider_install_tests.rs"]
mod tests;
