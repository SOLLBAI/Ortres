//! The `sourceControl.*` methods ortresd answers, as `apps/server/src/ws.ts` wires them.
//! `signInStart`, `signInWait`, `signInCancel` and `signOut` share the pending sign-ins, which
//! live here; the Node server saves the session, since it owns the settings file.
//!
//! A payload the contract schema would reject, or would rewrite by trimming, goes back to Node,
//! which answers with its own schema error. The sign-in methods trim as Node does instead, so
//! that no sign-in starts in one process and is waited for in the other.
#![allow(dead_code)]

use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use ortres_protocol::Failure;
use ortres_protocol::message::error_defect;
use ortres_shared::feature_flags;
use ortres_shared::js_text::js_trim;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::forge::source_control_core::server_driver::SourceControlDriverServices;
use crate::forge::source_control_core::shared_definition::SourceControlDefinition;
use crate::forge::source_control_github::server_driver as github;
use crate::git_without_node::refusals::BUSY;
use crate::methods::{HandBack, hand_back, hand_back_because};
use crate::nested_defect::git_command_error_message;
use crate::node_calls::NodeCalls;
use crate::project::project_clone_git::{ProcessRepositoryGit, TrackedCloneRepository};
use crate::project::project_clone_node::{NodeProjectCloneHooks, Refresh};
use crate::project::project_clone_rpc;
use crate::project::project_clone_tracker::{
    ProjectCloneHooks, ProjectCloneTracker, SourceControlCloneProtocol,
};
use crate::project::project_publish_git::{ForgetRefs, HostPublishGit, invalidate_refs};
use crate::server_source_control_host::SourceControlHost;
use crate::source_control::built_in_drivers::{SourceControlDriverEntry, SourceControlDrivers};
use crate::source_control::server_source_control_host::git::HostGit;
use crate::source_control::source_control_repository_service::remote_url::PublishInput;
use crate::source_control::source_control_repository_service::{
    CloneInput, CloneOptions, LookupInput, Providers, RepositoryFailure,
    SourceControlRepositoryService,
};
use crate::source_control::source_control_services::{SourceControlServices, unread_settings};
use crate::source_control::source_control_sign_in::{
    SourceControlRepositoryAccountInput, SourceControlSignInInput, SourceControlSignInService,
};
use crate::vcs_branch::VcsState;
use crate::vcs_write::{NotGiven, WriteLease, WriteLock};

/// Each method with the scope its caller needs.
pub const METHODS: [(&str, &str); 11] = [
    ("sourceControl.appAccess", "orchestration:read"),
    ("sourceControl.appRepositories", "orchestration:read"),
    ("sourceControl.cloneRepository", "source-control:write"),
    ("sourceControl.lookupRepository", "orchestration:read"),
    ("sourceControl.publishRepository", "source-control:write"),
    ("sourceControl.signInCancel", "settings:write"),
    ("sourceControl.signInStart", "settings:write"),
    ("sourceControl.signInWait", "settings:write"),
    ("sourceControl.signOut", "settings:write"),
    ("sourceControl.star", "source-control:write"),
    ("sourceControl.starred", "orchestration:read"),
];

/// What runs after a publish, whether it worked or not: a failed push still leaves the remote.
pub type Published = Arc<dyn Fn(String) -> BoxFuture<'static, ()> + Send + Sync>;

/// `SourceControlServices::require_settings`: hands a request back to Node while only Node can
/// answer for `settings.json`.
pub type RequireSettings = Arc<dyn Fn() -> Result<(), Failure> + Send + Sync>;

#[derive(Clone)]
pub struct SourceControlRpc {
    pub node: Arc<NodeCalls>,
    /// Asked before a method runs, so that nothing has been done when it hands back.
    pub require_settings: RequireSettings,
    /// The same for the sign-in methods, whose answer must not change between two of them:
    /// they hand back only when ortresd was started without the app Node is set up with.
    pub require_sign_in: RequireSettings,
    pub repositories: SourceControlRepositoryService,
    pub accounts: SourceControlSignInService,
    pub published: Published,
}

fn is_trimmed(text: &str) -> bool {
    let edge = |c: char| c.is_whitespace() || c == '\u{feff}';
    !text.is_empty() && !text.starts_with(edge) && !text.ends_with(edge)
}

/// `SourceControlProviderKind`.
fn is_provider_kind(text: &str) -> bool {
    text.len() <= 64
        && text.starts_with(|c: char| c.is_ascii_lowercase())
        && text
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// The payload's checks; an optional field may be left out but not be `null`.
fn checked(payload: &Value) -> bool {
    payload.as_object().is_some_and(|fields| {
        fields.iter().all(|(name, value)| match name.as_str() {
            "repository" | "remoteUrl" | "destinationPath" | "cwd" | "remoteName" | "host" => {
                value.as_str().is_some_and(is_trimmed)
            }
            "provider" => value.as_str().is_some_and(is_provider_kind),
            "protocol" => matches!(value.as_str(), Some("auto" | "ssh" | "https")),
            "visibility" => matches!(value.as_str(), Some("private" | "public")),
            _ => true,
        })
    })
}

fn input<T: DeserializeOwned>(payload: Value) -> Result<T, Failure> {
    if !checked(&payload) {
        return Err(hand_back());
    }
    serde_json::from_value(payload).map_err(|_| hand_back())
}

#[derive(serde::Deserialize)]
struct Lookup {
    provider: String,
    repository: String,
    cwd: Option<String>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct CloneArguments {
    provider: Option<String>,
    repository: Option<String>,
    remote_url: Option<String>,
    destination_path: String,
    protocol: Option<SourceControlCloneProtocol>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Publish {
    cwd: String,
    provider: String,
    repository: String,
    visibility: String,
    remote_name: Option<String>,
    protocol: Option<SourceControlCloneProtocol>,
}

/// The action has already run, so an answer that cannot be encoded is a defect rather than a
/// hand-back that would run it twice.
fn encode<T: Serialize>(value: &T) -> Result<Value, Failure> {
    serde_json::to_value(value)
        .map_err(|error| Failure::Die(json!({ "name": "Error", "message": error.to_string() })))
}

/// A cause as `Schema.Defect` sends an error: its name and message, never its fields. Node nests
/// what caused it as well, which [`crate::nested_defect::defect`] does.
fn cause_defect(cause: &Value) -> Value {
    // A failure that was told as text holds the error's JSON, or else an I/O error's message.
    let parsed = cause
        .as_str()
        .and_then(|text| serde_json::from_str::<Value>(text).ok())
        .filter(Value::is_object);
    let error = parsed.as_ref().unwrap_or(cause);
    let field = |name: &str| error[name].as_str().unwrap_or_default();
    if let Some(text) = error.as_str() {
        return error_defect("PlatformError", text);
    }
    match error["_tag"].as_str() {
        Some("GitCommandError") => {
            error_defect("GitCommandError", &git_command_error_message(error))
        }
        Some(tag) => error_defect(tag, field("detail")),
        // `SourceControlProviderError` is the one cause without a tag.
        None => {
            let message = format!(
                "Source control provider {} failed in {}: {}",
                field("provider"),
                field("operation"),
                field("detail")
            );
            error_defect("SourceControlProviderError", &message)
        }
    }
}

pub(crate) fn repository_failure(failure: RepositoryFailure) -> Failure {
    let mut error = json!({
        "_tag": "SourceControlRepositoryError",
        "provider": failure.error.provider,
        "operation": failure.error.operation,
        "detail": failure.error.detail,
    });
    if let Some(cause) = failure.cause {
        error["cause"] = cause_defect(&cause);
    }
    Failure::Fail(error)
}

// Each method's future is built and boxed in a function of its own: one `match` that awaits them
// all reserves the stack for every one of them at once, and the main thread has 1 MiB on Windows.
type Answer<'a> = BoxFuture<'a, Result<Value, Failure>>;

fn lookup(payload: Value, rpc: &SourceControlRpc) -> Answer<'_> {
    Box::pin(async move {
        let input: Lookup = input(payload)?;
        let input = LookupInput {
            provider: input.provider,
            repository: input.repository,
            cwd: input.cwd,
        };
        let found = rpc.repositories.lookup_repository(&input).await;
        encode(&found.map_err(repository_failure)?)
    })
}

fn clone(payload: Value, rpc: &SourceControlRpc) -> Answer<'_> {
    Box::pin(async move {
        let input: CloneArguments = input(payload)?;
        let input = CloneInput {
            provider: input.provider,
            repository: input.repository,
            remote_url: input.remote_url,
            destination_path: input.destination_path,
            protocol: input.protocol,
        };
        let cloned = rpc
            .repositories
            .clone_repository(&input, &CloneOptions::default())
            .await
            .map_err(repository_failure)?;
        Ok(json!({
            "cwd": cloned.cwd,
            "remoteUrl": cloned.remote_url,
            "repository": encode(&cloned.repository)?,
        }))
    })
}

/// Runs `published` to its end even when the caller interrupts the publish or the refresh itself.
struct AfterPublish {
    published: Published,
    cwd: Option<String>,
}

impl AfterPublish {
    async fn run(mut self) {
        if let Some(cwd) = self.cwd.take()
            && tokio::spawn((self.published)(cwd)).await.is_err()
        {
            tracing::warn!("refreshing a published repository failed");
        }
    }
}

impl Drop for AfterPublish {
    fn drop(&mut self) {
        let Some(cwd) = self.cwd.take() else {
            return;
        };
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn((self.published)(cwd));
        }
    }
}

fn publish(payload: Value, rpc: &SourceControlRpc) -> Answer<'_> {
    Box::pin(async move {
        let input: Publish = input(payload)?;
        let input = PublishInput {
            cwd: input.cwd,
            provider: input.provider,
            repository: input.repository,
            visibility: input.visibility,
            remote_name: input.remote_name,
            protocol: input.protocol,
        };
        // The forge has the repository before git first runs, so a git ortresd cannot start (or
        // will not, where `GIT_CONFIG_COUNT` is inherited) has to show now.
        let branch = rpc.repositories.git.status_branch(input.cwd.clone());
        let provider = input.provider.clone();
        let no_repository = "This folder is not a Git repository that can be published.";
        let refused = |left: HandBack, detail: &str| {
            if !rpc.node.answers_here() {
                return hand_back_because(left);
            }
            Failure::Fail(json!({
                "_tag": "SourceControlRepositoryError",
                "provider": provider,
                "operation": "publishRepository",
                "detail": detail,
            }))
        };
        if branch.await.is_err() {
            return Err(refused(HandBack::NoGit, no_repository));
        }
        // Adding the remote needs Node's lock, and the forge has the repository by then: without
        // Node, or outside a repository, Node answers before anything is created.
        let lease = WriteLease::ask(&rpc.node, &input.cwd, WriteLock::Repository)
            .await
            .map_err(|why| match why {
                NotGiven::Busy => refused(HandBack::Lease, BUSY),
                NotGiven::Refused => refused(HandBack::Lease, no_repository),
            })?;
        let after = AfterPublish {
            published: Arc::clone(&rpc.published),
            cwd: Some(input.cwd.clone()),
        };
        let published = rpc.repositories.publish_repository(&input).await;
        lease.release().await;
        after.run().await;
        let published = published.map_err(repository_failure)?;
        Ok(json!({
            "repository": encode(&published.repository)?,
            "remoteName": published.remote_name,
            "remoteUrl": published.remote_url,
            "branch": published.branch,
            "status": published.status,
        }))
    })
}

/// `SourceControlSignInInput` as the schema decodes it, trimmed.
fn sign_in_input(payload: &Value) -> Result<SourceControlSignInInput, Failure> {
    let field = |name: &str| payload.get(name).and_then(Value::as_str).map(js_trim);
    let provider = field("provider").filter(|provider| is_provider_kind(provider));
    let host = field("host").filter(|host| !host.is_empty());
    match (provider, host) {
        (Some(provider), Some(host)) => Ok(SourceControlSignInInput {
            provider: provider.to_owned(),
            host: host.to_owned(),
        }),
        _ => Err(hand_back()),
    }
}

#[derive(Clone, Copy)]
enum SignIn {
    Start,
    Wait,
    Cancel,
    Out,
}

fn sign_in(step: SignIn, payload: Value, rpc: &SourceControlRpc) -> Answer<'_> {
    Box::pin(async move {
        (rpc.require_sign_in)()?;
        let input = sign_in_input(&payload)?;
        let accounts = &rpc.accounts;
        let answer = match step {
            SignIn::Start => accounts.start(input).await,
            SignIn::Wait => accounts.wait(input).await,
            SignIn::Cancel => accounts.cancel(input).await.map(|()| Value::Null),
            SignIn::Out => accounts.sign_out(input).await.map(|()| Value::Null),
        };
        answer.map_err(Failure::Fail)
    })
}

fn app_access(payload: Value, rpc: &SourceControlRpc) -> Answer<'_> {
    Box::pin(async move {
        let input: SourceControlRepositoryAccountInput = input(payload)?;
        // The contract has no error for this method, so a failure is a defect.
        rpc.accounts.access(input).await.map_err(Failure::Die)
    })
}

fn app_repositories(payload: Value, rpc: &SourceControlRpc) -> Answer<'_> {
    Box::pin(async move {
        let input: SourceControlSignInInput = input(payload)?;
        rpc.accounts
            .repositories(input)
            .await
            .map_err(Failure::Fail)
    })
}

fn defect(message: String) -> Failure {
    Failure::Die(json!({ "name": "Error", "message": message }))
}

fn starred(payload: Value, rpc: &SourceControlRpc) -> Answer<'_> {
    Box::pin(async move {
        let input: SourceControlRepositoryAccountInput = input(payload)?;
        let starred = rpc.accounts.starred(input).await.map_err(defect)?;
        Ok(Value::Bool(starred))
    })
}

fn star(payload: Value, rpc: &SourceControlRpc) -> Answer<'_> {
    Box::pin(async move {
        let input: SourceControlRepositoryAccountInput = input(payload)?;
        let starred = rpc.accounts.star(input).await.map_err(defect)?;
        Ok(Value::Bool(starred))
    })
}

/// Answers one of [`METHODS`]; the caller has checked the scope.
pub fn call<'a>(method: &str, payload: Value, rpc: &'a SourceControlRpc) -> Answer<'a> {
    // Sign-in reads only the saved sessions, never a settings value ortresd cannot answer.
    match method {
        "sourceControl.signInStart" => return sign_in(SignIn::Start, payload, rpc),
        "sourceControl.signInWait" => return sign_in(SignIn::Wait, payload, rpc),
        "sourceControl.signInCancel" => return sign_in(SignIn::Cancel, payload, rpc),
        "sourceControl.signOut" => return sign_in(SignIn::Out, payload, rpc),
        _ => {}
    }
    if let Err(left) = (rpc.require_settings)() {
        let failure = unread_settings::refusal(method, &payload, left);
        return Box::pin(async { Err(failure) });
    }
    match method {
        "sourceControl.appAccess" => app_access(payload, rpc),
        "sourceControl.appRepositories" => app_repositories(payload, rpc),
        "sourceControl.cloneRepository" => clone(payload, rpc),
        "sourceControl.lookupRepository" => lookup(payload, rpc),
        "sourceControl.publishRepository" => publish(payload, rpc),
        "sourceControl.star" => star(payload, rpc),
        "sourceControl.starred" => starred(payload, rpc),
        _ => Box::pin(async { Err(hand_back()) }),
    }
}

/// `project_clone_rpc::call`. Only a start reads settings: Node prepares the one refused here and
/// gives it to this tracker (`internal.projectClones.start`), so that there is one list of clones.
pub fn clone_call<'a>(
    method: &str,
    payload: Value,
    rpc: &SourceControlRpc,
    clones: &'a ProjectCloneTracker,
    hooks: Arc<dyn ProjectCloneHooks>,
) -> Answer<'a> {
    if method == "projectClone.start"
        && let Err(left) = (rpc.require_settings)()
    {
        let failure = unread_settings::refusal(method, &payload, left);
        return Box::pin(async { Err(failure) });
    }
    project_clone_rpc::call(method, payload, clones, hooks)
}

/// GitHub's entry ahead of the other drivers, so its app sign-in answers the account methods.
async fn with_github(
    drivers: &SourceControlDrivers,
    definition: SourceControlDefinition,
    host: Arc<dyn SourceControlHost>,
    node: Arc<NodeCalls>,
) -> SourceControlDrivers {
    let driver = github::driver(definition, node);
    let instance = (driver.make)(SourceControlDriverServices { host }).await;
    std::iter::once(SourceControlDriverEntry { driver, instance })
        .chain(drivers.iter().cloned())
        .collect::<Vec<_>>()
        .into()
}

/// The GitHub app `driver` would sign in with, were it built now.
fn github_app_client_id() -> Option<String> {
    let environment = ortres_shared::host_process::environment();
    feature_flags::layer(&environment).0.github_app_client_id
}

/// What `AppState` keeps for these methods and the project clone ones.
pub struct SourceControlState {
    pub rpc: SourceControlRpc,
    pub clones: ProjectCloneTracker,
    pub clone_hooks: NodeProjectCloneHooks,
}

pub struct SourceControlStateInputs {
    pub node: Arc<NodeCalls>,
    pub vcs: Arc<VcsState>,
    /// The Git executable.
    pub git: String,
    /// `ServerConfig.cwd`.
    pub cwd: String,
    /// The home directory `~` means.
    pub home: String,
}

/// The production wiring over the services `source_control_services::make` built.
pub async fn production(
    services: Arc<SourceControlServices>,
    inputs: SourceControlStateInputs,
) -> Result<SourceControlState, String> {
    let SourceControlStateInputs {
        node,
        vcs,
        git,
        cwd,
        home,
    } = inputs;
    let definition = services
        .definitions
        .definitions()
        .iter()
        .find(|host| host.definition().kind == "github")
        .map(|host| host.definition().clone())
        .ok_or("No source control definition for github.")?;
    // Read before the driver reads it: Node may repair the flags after this process started.
    let configured = github_app_client_id();
    let require_sign_in: RequireSettings = Arc::new(move || {
        if github_app_client_id() == configured {
            Ok(())
        } else {
            Err(hand_back_because(HandBack::Unsupported))
        }
    });
    let drivers = Box::pin(with_github(
        &services.drivers,
        definition,
        Arc::clone(&services.host),
        Arc::clone(&node),
    ))
    .await;

    let host_git = Arc::new(HostGit::new(git.clone(), Arc::clone(&services.definitions)));
    let publish = Arc::new(HostPublishGit::new(
        git.clone(),
        host_git,
        Arc::clone(&node),
    ));
    let caches = Arc::clone(&vcs);
    let forget: ForgetRefs = Arc::new(move |cwd| caches.status_caches().forget_refs(cwd));
    let process = Arc::new(ProcessRepositoryGit::new(
        git,
        publish,
        invalidate_refs(Arc::clone(&node), forget),
    ));
    let providers = Arc::clone(&services.providers);
    let providers: Providers = Arc::new(move |kind: &str| providers.get(kind));
    let repositories = SourceControlRepositoryService {
        cwd,
        home,
        git: Arc::clone(&process) as _,
        providers,
        lfs_poll_interval: Duration::from_secs(2),
    };

    let identities = Arc::clone(&services.repository_identities);
    let refresh: Refresh = Arc::new(move |cwd| {
        let (identities, vcs) = (Arc::clone(&identities), Arc::clone(&vcs));
        Box::pin(async move {
            identities.resolve(&cwd, true).await;
            // The folder was empty when its project was created: "no repository" and no icon.
            if let Ok(threads) = crate::orchestrator_runtime::run::running() {
                threads.project_enrichment.invalidate([cwd.as_str()]);
                threads.project_enrichment.request(&cwd);
            }
            vcs.status_caches().forget_refs(&cwd);
            // Forked, as `refreshGitStatus` is in ws.ts.
            tokio::spawn(async move {
                if crate::vcs_status::owner::refresh_status(&vcs, cwd, false)
                    .await
                    .is_err()
                {
                    eprintln!("ortresd: refreshing git status failed");
                }
            });
        })
    });
    let clone_hooks = NodeProjectCloneHooks::new(Arc::clone(&node), refresh);
    let hooks = clone_hooks.clone();
    let published: Published = Arc::new(move |cwd| {
        let hooks = hooks.clone();
        Box::pin(async move { hooks.published(cwd).await })
    });

    let clones = ProjectCloneTracker::with_system_clock(Arc::new(TrackedCloneRepository {
        service: repositories.clone(),
        git: process,
    }));
    let settings = Arc::clone(&services);
    Ok(SourceControlState {
        rpc: SourceControlRpc {
            node,
            require_settings: Arc::new(move || settings.require_settings()),
            require_sign_in,
            repositories,
            accounts: SourceControlSignInService::new(drivers),
            published,
        },
        clones,
        clone_hooks,
    })
}

#[cfg(test)]
#[path = "source_control_rpc_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "golden_tests.rs"]
mod golden_tests;
