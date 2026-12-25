//! `authenticate` of `packages/provider-acp-registry/src/server/auth.ts`, run for Node. Node's flow
//! shows the sign-in and takes the answers; the agent, its sign-in terminal and the page it asks to
//! open are this process's. Terminal input and credentials pass through: never log a payload.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, Weak};

use futures::future::{BoxFuture, join_all, ready};
use futures::{FutureExt as _, StreamExt as _, stream};
use ortres_protocol::Failure;
use ortres_protocol::server::ChunkStream;
use ortres_provider::provider_acp::server_adapter::acp_session_scope::lock;
use ortres_provider::provider_acp_registry::server_acp_registry_support::AcpRegistryError;
use ortres_provider::provider_acp_registry::server_acp_registry_support::paths::AcpRegistryInspection;
use ortres_provider::provider_acp_registry::server_acp_registry_support::with_cline_thinking::ResolvedAcpRegistryAgent;
use ortres_provider::provider_acp_registry::server_auth::{
    AcpRegistryAuthCatalog, AcpRegistryAuthOptions, AcpRegistryAuthServices,
    make_acp_registry_sign_in,
};
use ortres_provider::provider_acp_registry::server_probe::acp_registry_probe_result::AcpRegistryCatalog;
use ortres_provider::provider_acp_registry::server_runtime_factories::AcpRegistryRuntimes;
use ortres_provider::provider_core::server_provider_auth_flow::{
    Controller, ProviderAuthInteraction, ProviderAuthRespondInput, ProviderAuthResponse,
    ProviderAuthScope, ProviderAuthStartOptions, ProviderAuthState, ProviderSetupError,
};
use ortres_provider::settings::AcpRegistrySettings;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Asked, Connection, decode, failed};

#[path = "acp_registry_sign_in_pty.rs"]
mod pty;

/// The one owner of each flow: the server this process signs in for.
const OWNER: &str = "server";

/// The sign-ins of one connection.
pub(super) type SignIns = Arc<Mutex<Table>>;

#[derive(Default)]
pub(super) struct Table {
    closed: bool,
    /// Those that take answers, by the id Node gave each.
    running: HashMap<String, Arc<SignIn>>,
    /// Those whose agent may still run, with that id, by the order they started in.
    scopes: BTreeMap<u64, (String, ProviderAuthScope)>,
    next: u64,
}

/// The sign-in tables of this process. A table lives as long as one of its scopes.
static TABLES: Mutex<Vec<Weak<Mutex<Table>>>> = Mutex::new(Vec::new());

pub(super) fn make_sign_ins() -> SignIns {
    let sign_ins = SignIns::default();
    let mut tables = lock(&TABLES);
    tables.retain(|table| table.strong_count() > 0);
    tables.push(Arc::downgrade(&sign_ins));
    sign_ins
}

/// A scope that `close` and `stop` wait for: its first finalizer, which runs last, takes it out.
fn open_scope(sign_ins: &SignIns, id: &str) -> Result<ProviderAuthScope, Failure> {
    let scope = ProviderAuthScope::make();
    let mut table = lock(sign_ins);
    if table.closed {
        return Err(Failure::Die(json!("ortresd is stopping")));
    }
    let key = table.next;
    table.next += 1;
    table.scopes.insert(key, (id.to_owned(), scope.clone()));
    let ended = Arc::clone(sign_ins);
    scope.add_finalizer(async move {
        lock(&ended).scopes.remove(&key);
    });
    Ok(scope)
}

async fn close_scopes(scopes: Vec<ProviderAuthScope>) {
    join_all(scopes.iter().map(ProviderAuthScope::close)).await;
}

fn stop_all(sign_ins: &SignIns) -> Vec<ProviderAuthScope> {
    let mut table = lock(sign_ins);
    table.closed = true;
    let scopes = table.scopes.values();
    scopes.map(|(_, scope)| scope.clone()).collect()
}

/// Ends every sign-in of this process, starts no more, and waits until their agents are gone.
pub(super) async fn close_all() {
    let tables: Vec<SignIns> = lock(&TABLES).iter().filter_map(Weak::upgrade).collect();
    close_scopes(tables.iter().flat_map(stop_all).collect()).await;
}

pub(super) struct SignIn {
    controller: Controller,
    instance_id: String,
    flow_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SignInPayload {
    sign_in_id: String,
    instance_id: String,
    settings: AcpRegistrySettings,
    cwd: String,
    /// The server's own, merged with the instance's.
    environment: HashMap<String, String>,
    method_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StopPayload {
    sign_in_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RespondPayload {
    sign_in_id: String,
    interaction_id: String,
    response: ProviderAuthResponse,
}

/// Sign-in resolves its agent through Node, and leaves finding the methods to it.
struct SignInCatalog {
    asked: Arc<Asked>,
    sign_in_id: String,
}

impl AcpRegistryCatalog for SignInCatalog {
    fn resolve<'a>(
        &'a self,
        settings: &'a AcpRegistrySettings,
        cwd: &'a str,
        environment: &'a HashMap<String, String>,
    ) -> BoxFuture<'a, Result<ResolvedAcpRegistryAgent, AcpRegistryError>> {
        self.asked
            .ask(Some(&self.sign_in_id), settings, cwd, environment)
            .boxed()
    }
}

impl AcpRegistryAuthCatalog for SignInCatalog {
    fn inspect<'a>(
        &'a self,
        _settings: &'a AcpRegistrySettings,
        _environment: &'a HashMap<String, String>,
    ) -> BoxFuture<'a, Result<AcpRegistryInspection, AcpRegistryError>> {
        ready(Err(AcpRegistryError {
            reason: "runner_unavailable".to_owned(),
            detail: "The server inspects ACP agents.".to_owned(),
        }))
        .boxed()
    }
}

/// Ends the sign-in, with its agent and terminal, when Node drops the stream.
struct Running {
    scope: ProviderAuthScope,
    sign_ins: SignIns,
    id: Option<String>,
}

impl Drop for Running {
    fn drop(&mut self) {
        if let Some(id) = &self.id {
            lock(&self.sign_ins).running.remove(id);
        }
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let scope = self.scope.clone();
            runtime.spawn(async move { scope.close().await });
        }
    }
}

fn setup_failure(error: &ProviderSetupError) -> Failure {
    Failure::Fail(json!({
        "_tag": "ProviderSetupError",
        "instanceId": error.instance_id,
        "operation": error.operation,
        "detail": error.detail,
    }))
}

/// `Interaction` for each step the user sees, `Verifying` when it waits for the agent again, then
/// the end or the error.
pub(super) fn sign_in(connection: Arc<Connection>, payload: Value) -> ChunkStream {
    let payload: SignInPayload = match decode("signIn", payload) {
        Ok(payload) => payload,
        Err(failure) => return failed(failure),
    };
    stream::once(start(connection, payload))
        .flat_map(|started| match started {
            Ok((controller, running)) => steps(&controller, running),
            Err(failure) => failed(failure),
        })
        .boxed()
}

async fn start(
    connection: Arc<Connection>,
    payload: SignInPayload,
) -> Result<(Controller, (Running, String)), Failure> {
    let mut running = Running {
        scope: open_scope(&connection.sign_ins, &payload.sign_in_id)?,
        sign_ins: Arc::clone(&connection.sign_ins),
        id: None,
    };
    let controller = make_acp_registry_sign_in(
        AcpRegistryAuthOptions {
            instance_id: payload.instance_id.clone(),
            settings: payload.settings,
            cwd: payload.cwd,
            environment: payload.environment,
            on_changed: Arc::new(|_| ready(()).boxed()),
        },
        AcpRegistryAuthServices {
            catalog: Arc::new(SignInCatalog {
                asked: Arc::clone(&connection.asked),
                sign_in_id: payload.sign_in_id.clone(),
            }),
            runtimes: Arc::new(AcpRegistryRuntimes::new(connection.process.clone())),
            pty: Some(Arc::new(pty::SignInPty::native(&running.scope))),
            coordinator: Some(connection.coordinator.clone()),
        },
        payload.method_id.clone(),
        &running.scope,
    );
    let options = ProviderAuthStartOptions {
        method_id: Some(payload.method_id),
        ..ProviderAuthStartOptions::default()
    };
    let started = controller.start(OWNER, options).await;
    let started = started.map_err(|error| setup_failure(&error))?;
    let Some(flow_id) = started.flow_id else {
        return Err(Failure::Die(json!("The sign-in has no flow")));
    };
    {
        let mut table = lock(&connection.sign_ins);
        if table.running.contains_key(&payload.sign_in_id) {
            return Err(Failure::Die(json!("This sign-in already runs")));
        }
        let sign_in = SignIn {
            controller: controller.clone(),
            instance_id: payload.instance_id.clone(),
            flow_id,
        };
        table
            .running
            .insert(payload.sign_in_id.clone(), Arc::new(sign_in));
    }
    running.id = Some(payload.sign_in_id);
    Ok((controller, (running, payload.instance_id)))
}

struct Seen {
    interaction: Option<ProviderAuthInteraction>,
    verifying: bool,
    over: bool,
}

/// The values of one state of the flow that Node has not had yet.
fn step(
    seen: &mut Seen,
    state: ProviderAuthState,
    instance_id: &str,
) -> Vec<Result<Vec<Value>, Failure>> {
    match state.phase.as_str() {
        "starting" => Vec::new(),
        "waiting" => match state.interaction {
            Some(interaction) if seen.interaction.as_ref() != Some(&interaction) => {
                let value = json!({ "_tag": "Interaction", "interaction": interaction });
                seen.interaction = Some(interaction);
                seen.verifying = false;
                vec![Ok(vec![value])]
            }
            _ => Vec::new(),
        },
        "verifying" if !seen.verifying => {
            seen.verifying = true;
            // Node's flow drops the page here, so the agent may ask for the same one again.
            seen.interaction = None;
            vec![Ok(vec![json!({ "_tag": "Verifying" })])]
        }
        "verifying" => Vec::new(),
        "succeeded" => {
            seen.over = true;
            Vec::new()
        }
        _ => {
            seen.over = true;
            let error = ProviderSetupError {
                instance_id: instance_id.to_owned(),
                operation: "start".to_owned(),
                detail: state
                    .message
                    .unwrap_or_else(|| "Sign-in failed. Start again.".to_owned()),
            };
            vec![Err(setup_failure(&error))]
        }
    }
}

fn steps(controller: &Controller, (running, instance_id): (Running, String)) -> ChunkStream {
    let states = controller.subscribe(OWNER).boxed();
    let seen = Seen {
        interaction: None,
        verifying: false,
        over: false,
    };
    stream::unfold(
        (states, seen, running, instance_id),
        |(mut states, mut seen, running, instance_id)| async move {
            if seen.over {
                return None;
            }
            let state = states.next().await?;
            let values = step(&mut seen, state, &instance_id);
            Some((stream::iter(values), (states, seen, running, instance_id)))
        },
    )
    .flatten()
    .boxed()
}

pub(super) async fn respond(sign_ins: &SignIns, payload: Value) -> Result<Value, Failure> {
    let payload: RespondPayload = decode("signInRespond", payload)?;
    let sign_in = lock(sign_ins).running.get(&payload.sign_in_id).cloned();
    let Some(sign_in) = sign_in else {
        return Err(Failure::Die(json!("No such sign-in runs")));
    };
    let input = ProviderAuthRespondInput {
        instance_id: sign_in.instance_id.clone(),
        flow_id: sign_in.flow_id.clone(),
        interaction_id: payload.interaction_id,
        response: payload.response,
    };
    let answered = sign_in.controller.respond(OWNER, input).await;
    answered.map_err(|error| setup_failure(&error))?;
    Ok(Value::Null)
}

/// Ends the sign-in and answers once its agent and terminal are gone, also when Node gave it up
/// before or it is over.
pub(super) async fn stop(sign_ins: &SignIns, payload: Value) -> Result<Value, Failure> {
    let StopPayload { sign_in_id } = decode("signInStop", payload)?;
    let scopes = {
        let table = lock(sign_ins);
        let of_this = table.scopes.values().filter(|(id, _)| *id == sign_in_id);
        of_this.map(|(_, scope)| scope.clone()).collect()
    };
    close_scopes(scopes).await;
    Ok(Value::Null)
}

#[cfg(test)]
#[path = "acp_registry_sign_in_tests.rs"]
mod tests;
