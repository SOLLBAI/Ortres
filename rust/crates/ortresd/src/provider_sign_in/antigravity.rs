//! The sign-ins of Antigravity, whose sign-in program this process alone runs: it opens the link,
//! takes the code and signs out. Node keeps the provider and its sessions, so after a change it is
//! asked to read the new account.

use std::collections::HashMap;
use std::sync::Arc;

use futures::future::{BoxFuture, FutureExt as _, ready};
use futures::stream::BoxStream;
use ortres_protocol::server::ChunkStream;
use ortres_protocol::{Failure, Router};
use ortres_provider::provider_acp::server_adapter::acp_session_runtime_options::AcpSessionRuntimeLayer;
use ortres_provider::provider_core::server_provider_auth_flow::{
    ProviderAuthRespondInput, ProviderAuthScope, ProviderAuthStartOptions, ProviderAuthState,
};
use ortres_provider::server_acp_session_runtime::runtime::acp_session_runtime_layer;
use ortres_shared::host_process;
use ortres_shared::node_runtime::HostProcess;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::{Gate, Link, Registration, SetupFuture, SetupResult, SignIns, decode, failed};
use crate::antigravity_auth_support::rule_copies_json::AntigravityProfileServices;
use crate::antigravity_auth_support::{
    AntigravityAuthConfig, AntigravityAuthMethod, antigravity_auth_config_issue,
    resolve_antigravity_instance_directories,
};
use crate::antigravity_skills::resolve_antigravity_user_home;
use crate::provider::antigravity_auth::{AntigravityAuth, make_antigravity_auth};
use crate::provider::drivers::antigravity_driver::code::{
    DisposableRuntime, OnAuthenticated, sign_in_options,
};
use crate::provider::drivers::antigravity_driver::{
    AntigravityDriverSettings, AntigravityLaunch, AntigravityLaunchServices, InstallationSource,
    RuntimeFactory,
};
use crate::provider::provider_auth_service::{ProviderAuthController, holding};

const REGISTER: &str = "internal.providerAuth.registerAntigravity";
const SIGNED_IN_ELSEWHERE: &str = "internal.providerAuth.signedInElsewhere";

pub(super) type Auth = AntigravityAuth<DisposableRuntime>;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RegisterPayload {
    registration_id: String,
    #[serde(flatten)]
    launch: LaunchPayload,
}

/// What Node has an agent of an instance started with: by a sign-in, and by a thread that runs
/// here (`orchestrator_runtime/node_antigravity.rs`). No `Debug`: it can hold secrets.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LaunchPayload {
    instance_id: String,
    state_dir: String,
    auth_method: AntigravityAuthMethod,
    api_key: String,
    gcp_project: String,
    gcp_location: String,
    binary_path: String,
    /// The server's own, merged with the instance's.
    environment: HashMap<String, String>,
    /// What Node runs, which the browser helper of the profile needs.
    executable_path: String,
    is_executable: bool,
}

/// What a launch takes from this process.
pub(crate) struct Services {
    installation: InstallationSource,
    pub(crate) profile: AntigravityProfileServices,
    session_runtime: AcpSessionRuntimeLayer,
}

impl Services {
    /// `None` where Node keeps the installations.
    pub(crate) fn host(session_runtime: AcpSessionRuntimeLayer) -> Option<Self> {
        let installs = crate::provider_install::host()?;
        Some(Self {
            installation: Arc::new(move || {
                let installs = Arc::clone(&installs);
                async move { installs.antigravity_runtime().await }.boxed()
            }),
            profile: AntigravityProfileServices::current(),
            session_runtime,
        })
    }
}

fn register(sign_ins: &SignIns, payload: Value) -> ChunkStream {
    let Some(services) = Services::host(acp_session_runtime_layer((sign_ins.process)())) else {
        return failed(Failure::Die(json!("Provider installs are not owned here")));
    };
    register_with(sign_ins, payload, services)
}

fn register_with(sign_ins: &SignIns, payload: Value, services: Services) -> ChunkStream {
    let payload: RegisterPayload = match decode(REGISTER, payload) {
        Ok(payload) => payload,
        Err(failure) => return failed(failure),
    };
    let (requests, asked) = mpsc::unbounded_channel();
    let _ = requests.send(json!({ "_tag": "Registered" }));
    let link = Link::new(requests);
    let registration_id = payload.registration_id;
    let launch = launch_of(payload.launch, services);
    let instance_id = launch.instance_id.clone();
    let auth = make_auth(launch, &link);
    let scope = ProviderAuthScope::make();
    scope.add_finalizer({
        let auth = auth.clone();
        async move { auth.close().await }
    });
    let registration = Arc::new(Registration {
        id: registration_id,
        instance_id: instance_id.clone(),
        auth: Arc::new(RemoteAntigravityAuth {
            instance_id,
            auth: auth.clone(),
            link: Arc::clone(&link),
            gate: Gate::default(),
        }),
        link,
        controller: None,
        antigravity: Some(auth),
        chat_gpt: None,
        scope,
    });
    sign_ins.enter(registration, asked)
}

pub(crate) fn launch_of(payload: LaunchPayload, services: Services) -> AntigravityLaunch {
    let platform = host_process::platform().to_owned();
    let auth = AntigravityAuthConfig {
        auth_method: payload.auth_method,
        api_key: payload.api_key.clone(),
        gcp_project: payload.gcp_project.clone(),
        gcp_location: payload.gcp_location.clone(),
    };
    let environment = payload.environment;
    AntigravityLaunch {
        auth_config_issue: antigravity_auth_config_issue(&auth),
        user_home: resolve_antigravity_user_home(
            &platform,
            &environment,
            &host_process::home_directory(),
        ),
        directories: resolve_antigravity_instance_directories(
            &payload.state_dir,
            &payload.instance_id,
        ),
        auth,
        settings: AntigravityDriverSettings {
            enabled: true,
            auth_method: payload.auth_method,
            api_key: json!(payload.api_key),
            gcp_project: payload.gcp_project,
            gcp_location: payload.gcp_location,
            binary_path: payload.binary_path,
            custom_models: json!([]),
        },
        process_environment: environment,
        instance_id: payload.instance_id,
        services: AntigravityLaunchServices {
            installation: services.installation,
            profile: AntigravityProfileServices {
                host: HostProcess {
                    executable_path: payload.executable_path,
                    is_executable: payload.is_executable,
                    ..services.profile.host.clone()
                },
                ..services.profile
            },
            session_runtime: services.session_runtime,
        },
    }
}

/// The sign-in of the driver, which tells Node of each change of the stored account.
fn make_auth(launch: AntigravityLaunch, link: &Arc<Link>) -> Auth {
    let factory = RuntimeFactory {
        launch: Arc::new(launch),
        // Node's sessions find a missing sign-in themselves.
        on_auth_required: Arc::new(|| ready(()).boxed()),
    };
    let on_authenticated: OnAuthenticated = {
        let link = Arc::clone(link);
        Arc::new(move |_, _| changed(Arc::clone(&link), true))
    };
    let link = Arc::clone(link);
    make_antigravity_auth(sign_in_options(
        &factory,
        on_authenticated,
        Arc::new(move || changed(Arc::clone(&link), false)),
    ))
}

fn changed(link: Arc<Link>, authenticated: bool) -> BoxFuture<'static, ()> {
    async move {
        let changed = json!({ "authenticated": authenticated });
        // Node says itself what went wrong, and the account did change.
        let _ = link.ask("Changed", changed).answer().await;
    }
    .boxed()
}

/// The sign-in of this process, with Node's sessions kept out while it changes.
#[derive(Clone)]
struct RemoteAntigravityAuth {
    instance_id: String,
    auth: Auth,
    link: Arc<Link>,
    gate: Gate,
}

impl RemoteAntigravityAuth {
    async fn close_gate(&self, operation: &str) -> SetupResult<()> {
        let mut gate = self.gate.lock().await;
        if gate.is_none() {
            let mut closed = self.link.ask("Begin", json!({ "operation": operation }));
            let answer = closed.answer().await;
            answer.map_err(|refusal| refusal.setup(&self.instance_id, operation))?;
            *gate = Some(closed);
        }
        Ok(())
    }

    async fn open_gate(&self) {
        self.auth.until_idle().await;
        let mut gate = self.gate.lock().await;
        if self.auth.is_idle().await {
            *gate = None;
        }
    }

    /// Once the sign-in is over, without keeping the caller.
    fn open_gate_later(&self) {
        let auth = self.clone();
        tokio::spawn(async move { auth.open_gate().await });
    }

    fn stop(&self, operation: &'static str) -> SetupFuture<()> {
        let auth = self.clone();
        async move {
            // The change before this one may have opened it meanwhile.
            auth.close_gate(operation).await?;
            let stopped = auth.link.ask("StopSessions", json!({})).answer().await;
            stopped
                .map(|_| ())
                .map_err(|refusal| refusal.setup(&auth.instance_id, "stopSessions"))
        }
        .boxed()
    }
}

impl ProviderAuthController for RemoteAntigravityAuth {
    fn is_logout_prompt(&self, text: &str, has_attachments: bool) -> bool {
        ProviderAuthController::is_logout_prompt(&self.auth, text, has_attachments)
    }

    fn stop_sessions(&self) -> Option<SetupFuture<()>> {
        Some(self.stop("start"))
    }

    fn respond(
        &self,
        owner_session_id: String,
        input: ProviderAuthRespondInput,
    ) -> SetupFuture<Option<ProviderAuthState>> {
        ProviderAuthController::respond(&self.auth, owner_session_id, input)
    }

    fn start(&self, owner_session_id: String, options: ProviderAuthStartOptions) -> SetupFuture {
        let auth = self.clone();
        // To its end, so that a caller that goes away does not leave the gate closed.
        holding((), async move {
            auth.close_gate("start").await?;
            let started =
                ProviderAuthController::start(&auth.auth, owner_session_id, options).await;
            auth.open_gate_later();
            started
        })
        .boxed()
    }

    fn complete(
        &self,
        owner_session_id: String,
        flow_id: String,
        callback_url: String,
    ) -> SetupFuture {
        ProviderAuthController::complete(&self.auth, owner_session_id, flow_id, callback_url)
    }

    fn cancel(&self, owner_session_id: String, flow_id: String) -> SetupFuture {
        let auth = self.clone();
        holding((), async move {
            let cancelled =
                ProviderAuthController::cancel(&auth.auth, owner_session_id, flow_id).await?;
            // Before the answer, after which the user may start a session.
            auth.open_gate().await;
            Ok(cancelled)
        })
        .boxed()
    }

    fn logout(&self, _stop_sessions: SetupFuture<()>) -> SetupFuture {
        let auth = self.clone();
        holding((), async move {
            auth.close_gate("logout").await?;
            let signed_out = ProviderAuthController::logout(&auth.auth, auth.stop("logout")).await;
            auth.open_gate().await;
            signed_out
        })
        .boxed()
    }

    fn subscribe(&self, owner_session_id: &str) -> BoxStream<'static, ProviderAuthState> {
        ProviderAuthController::subscribe(&self.auth, owner_session_id)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SignedInPayload {
    registration_id: String,
}

/// `onSignedInElsewhere`, of a session that Node started.
async fn signed_in_elsewhere(sign_ins: &SignIns, payload: Value) -> Result<Value, Failure> {
    let SignedInPayload { registration_id } = decode(SIGNED_IN_ELSEWHERE, payload)?;
    let registration = sign_ins.registration(&registration_id)?;
    if let Some(auth) = &registration.antigravity {
        auth.on_signed_in_elsewhere().await;
    }
    Ok(Value::Null)
}

pub(super) fn internal_routes(router: Router, sign_ins: &SignIns) -> Router {
    let registering = sign_ins.clone();
    let signed_in = sign_ins.clone();
    router
        .stream(REGISTER, move |payload, _| register(&registering, payload))
        .unary(SIGNED_IN_ELSEWHERE, move |payload, _| {
            let sign_ins = signed_in.clone();
            async move { signed_in_elsewhere(&sign_ins, payload).await }.boxed()
        })
}

#[cfg(test)]
#[path = "antigravity_tests.rs"]
mod tests;
