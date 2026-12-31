//! Welcome page, following `WelcomePage.tsx`, `FirstRunGate.tsx` and the onboarding logic
//! files `projectImport.logic.ts`, `providerReadiness.logic.ts`, `welcomePage.logic.ts`,
//! `firstRun.logic.ts` and `CodexSetupSection.logic.ts`.

pub mod strings;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::Value;

use crate::theme::Theme;
use crate::ui::{
    Badge, BadgeSize, BadgeVariant, Button, ButtonSize, ButtonVariant, Skeleton, SkeletonShape,
};

pub use strings as copy;

pub const RECENT_PROJECT_WINDOW_MS: i64 = 30 * 24 * 60 * 60 * 1000;
pub const DEFAULT_SELECTION_MIN_THREADS: u32 = 3;
pub const FIRST_RUN_DECISION_TIMEOUT_MS: u64 = 4_000;

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum ActionOutcome {
    Success,
    Failure(String),
    Interrupted,
}

pub type OnWelcomeCommand = Arc<dyn Fn(&WelcomeCommand) -> ActionOutcome + Send + Sync>;

#[derive(Clone, Debug, PartialEq)]
pub enum WelcomeCommand {
    RefreshProviders {
        environment_id: String,
    },
    UpsertProvider {
        environment_id: String,
        instance_id: String,
        enabled: bool,
    },
    ScanProjects {
        environment_id: String,
    },
    OpenTerminal {
        environment_id: String,
        instance_id: String,
        command: String,
    },
    ImportProjects {
        environment_id: String,
        paths: Vec<String>,
    },
    CompleteOnboarding,
    OpenSettings {
        section: String,
    },
    SignInConnect,
    CheckConnect,
    RetrySettings,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Candidate {
    pub environment_id: String,
    pub path: String,
    pub title: String,
    pub git_remote_key: Option<String>,
    pub git_repository: Option<String>,
    pub has_git: bool,
    pub thread_count: u32,
    pub last_active_at: Option<String>,
    pub project_id: Option<String>,
}

impl Candidate {
    pub fn key(&self) -> String {
        onboarding_project_key(&self.environment_id, &self.path)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct OnboardingProjectGroup {
    pub key: String,
    pub label: String,
    pub repository: Option<String>,
    pub candidates: Vec<Candidate>,
    pub thread_count: u32,
    pub last_active_at: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SplitPath {
    pub name: String,
    pub parent: String,
}

pub fn normalize_project_path(path: &str) -> String {
    let replaced = path.replace('\\', "/");
    let trimmed = replaced.trim_end_matches('/');
    if cfg!(windows) {
        trimmed.to_ascii_lowercase()
    } else {
        trimmed.to_owned()
    }
}

pub fn partition_onboarding_projects(
    candidates: &[Candidate],
    now_ms: i64,
) -> (Vec<Candidate>, Vec<Candidate>) {
    let cutoff = now_ms - RECENT_PROJECT_WINDOW_MS;
    let recent = candidates
        .iter()
        .filter(|candidate| {
            if !candidate.has_git || candidate.thread_count < DEFAULT_SELECTION_MIN_THREADS {
                return false;
            }
            let Some(last_active) = &candidate.last_active_at else {
                return false;
            };
            let Some(ts) = parse_iso_ms(last_active) else {
                return false;
            };
            ts >= cutoff && ts <= now_ms
        })
        .cloned()
        .collect();
    (candidates.to_vec(), recent)
}

fn parse_iso_ms(value: &str) -> Option<i64> {
    let date = value.get(0..10)?;
    let mut parts = date.split('-');
    let year: i64 = parts.next()?.parse().ok()?;
    let month: i64 = parts.next()?.parse().ok()?;
    let day: i64 = parts.next()?.parse().ok()?;
    let days = days_from_civil(year, month, day);
    let time = value.get(11..19).unwrap_or("00:00:00");
    let mut time_parts = time.split(':');
    let hour: i64 = time_parts.next()?.parse().ok()?;
    let minute: i64 = time_parts.next()?.parse().ok()?;
    let second: i64 = time_parts.next()?.parse().ok()?;
    Some(days * 86_400_000 + (hour * 3600 + minute * 60 + second) * 1000)
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = month + if month > 2 { -3 } else { 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn latest_activity(left: Option<&str>, right: Option<&str>) -> Option<String> {
    match (left, right) {
        (None, right) => right.map(str::to_owned),
        (left, None) => left.map(str::to_owned),
        (Some(left), Some(right)) => Some(if left > right { left } else { right }.to_owned()),
    }
}

pub fn group_onboarding_projects(
    candidates: &[Candidate],
) -> (Vec<OnboardingProjectGroup>, Vec<Candidate>) {
    let mut groups: Vec<OnboardingProjectGroup> = Vec::new();
    let mut other: Vec<Candidate> = Vec::new();
    for candidate in candidates {
        if !candidate.has_git {
            other.push(candidate.clone());
            continue;
        }
        let key = match &candidate.git_remote_key {
            Some(remote) => format!("remote:{remote}"),
            None => format!("path:{}", candidate.path),
        };
        if let Some(group) = groups.iter_mut().find(|group| group.key == key) {
            group.thread_count += candidate.thread_count;
            group.last_active_at = latest_activity(
                group.last_active_at.as_deref(),
                candidate.last_active_at.as_deref(),
            );
            group.candidates.push(candidate.clone());
        } else {
            groups.push(OnboardingProjectGroup {
                key,
                label: candidate
                    .git_repository
                    .clone()
                    .unwrap_or_else(|| candidate.title.clone()),
                repository: candidate.git_repository.clone(),
                candidates: vec![candidate.clone()],
                thread_count: candidate.thread_count,
                last_active_at: candidate.last_active_at.clone(),
            });
        }
    }
    groups.sort_by(|left, right| {
        if left.last_active_at == right.last_active_at {
            return left.label.to_lowercase().cmp(&right.label.to_lowercase());
        }
        match (&left.last_active_at, &right.last_active_at) {
            (Some(l), Some(r)) => r.cmp(l),
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, None) => std::cmp::Ordering::Equal,
        }
    });
    (groups, other)
}

pub fn resolve_onboarding_project_id(
    projects: &[(String, String, String)],
    environment_id: &str,
    candidate: &Candidate,
) -> Option<String> {
    if let Some(id) = &candidate.project_id {
        return Some(id.clone());
    }
    let normalized = normalize_project_path(&candidate.path);
    projects
        .iter()
        .find(|(env, root, _)| env == environment_id && normalize_project_path(root) == normalized)
        .map(|(_, _, id)| id.clone())
}

pub fn is_new_onboarding_project(
    projects: &[(String, String, String)],
    environment_id: &str,
    candidate: &Candidate,
) -> bool {
    if candidate.project_id.is_some() {
        return false;
    }
    let roots: BTreeSet<String> = projects
        .iter()
        .map(|(env, root, _)| format!("{env}\0{}", normalize_project_path(root)))
        .collect();
    let path = normalize_project_path(&candidate.path);
    path.is_empty() || !roots.contains(&format!("{environment_id}\0{path}"))
}

pub fn resolve_onboarding_landing_project<T>(
    selection: &[String],
    projects_with_history: &BTreeMap<String, T>,
    completed: &BTreeMap<String, T>,
) -> Option<T>
where
    T: Clone,
{
    for path in selection {
        if let Some(project) = projects_with_history.get(path) {
            return Some(project.clone());
        }
    }
    for path in selection {
        if let Some(project) = completed.get(path) {
            return Some(project.clone());
        }
    }
    None
}

pub fn split_onboarding_project_path(path: &str) -> SplitPath {
    let bytes = path.as_bytes();
    let drive_root = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'/' || bytes[2] == b'\\')
        && path[3..].chars().all(|c| c == '/' || c == '\\');
    let unc = path.starts_with("\\\\") && path.trim_matches('\\').split('\\').count() == 2;
    if drive_root || unc {
        return SplitPath {
            name: path.to_owned(),
            parent: String::new(),
        };
    }
    let trimmed = path.trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        return SplitPath {
            name: path.to_owned(),
            parent: String::new(),
        };
    }
    match trimmed.rfind(['/', '\\']) {
        None => SplitPath {
            name: trimmed.to_owned(),
            parent: String::new(),
        },
        Some(index) => SplitPath {
            name: trimmed[index + 1..].to_owned(),
            parent: trimmed[..=index].to_owned(),
        },
    }
}

pub fn onboarding_project_key(environment_id: &str, path: &str) -> String {
    format!("[\"{environment_id}\",\"{path}\"]")
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProviderInfo {
    pub instance_id: String,
    pub driver: String,
    pub name: String,
    pub enabled: bool,
    pub installed: bool,
    pub status: String,
    pub auth_status: String,
    pub compatibility: Option<String>,
    pub setup_mode: String,
    pub binary_path: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ProviderState {
    Checking,
    Disabled,
    Install,
    SignIn,
    Ready,
    Attention,
}

impl ProviderState {
    pub fn is_found(self) -> bool {
        matches!(self, Self::Ready | Self::SignIn | Self::Attention)
    }
    fn rank(self) -> u8 {
        match self {
            Self::Ready => 0,
            Self::SignIn => 1,
            Self::Attention => 2,
            _ => 3,
        }
    }
}

pub fn provider_state(provider: &ProviderInfo) -> ProviderState {
    if !provider.enabled || provider.status == "disabled" {
        return ProviderState::Disabled;
    }
    if !provider.installed && provider.status == "warning" && provider.auth_status == "unknown" {
        return ProviderState::Checking;
    }
    if !provider.installed {
        return ProviderState::Install;
    }
    if provider.auth_status == "unauthenticated" {
        return ProviderState::SignIn;
    }
    if provider.status == "ready" {
        ProviderState::Ready
    } else {
        ProviderState::Attention
    }
}

pub fn welcome_agent_state(provider: &ProviderInfo) -> ProviderState {
    if !provider.enabled || provider.status == "disabled" {
        return ProviderState::Disabled;
    }
    let state = provider_state(provider);
    if state == ProviderState::Ready && provider.compatibility.as_deref() == Some("broken") {
        return ProviderState::Attention;
    }
    if state == ProviderState::Checking && provider.driver == "acpRegistry" {
        return ProviderState::Attention;
    }
    state
}

#[derive(Clone, Debug, PartialEq)]
pub struct WelcomeAgents {
    pub checking: bool,
    pub ready_count: usize,
    pub found: Vec<ProviderInfo>,
    pub available: Vec<ProviderInfo>,
}

pub fn group_welcome_agents(providers: &[ProviderInfo]) -> WelcomeAgents {
    let mut found: Vec<(ProviderInfo, ProviderState)> = Vec::new();
    let mut available = Vec::new();
    let mut checking = false;
    let mut ready_count = 0;
    for provider in providers {
        let state = welcome_agent_state(provider);
        if state == ProviderState::Ready {
            ready_count += 1;
        }
        if state == ProviderState::Checking {
            checking = true;
        }
        if state.is_found() {
            found.push((provider.clone(), state));
        } else {
            available.push(provider.clone());
        }
    }
    found.sort_by(|(a, a_state), (b, b_state)| {
        a_state
            .rank()
            .cmp(&b_state.rank())
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    available.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    WelcomeAgents {
        checking,
        ready_count,
        found: found.into_iter().map(|(provider, _)| provider).collect(),
        available,
    }
}

pub fn turned_on_instance(provider: &ProviderInfo) -> ProviderInfo {
    ProviderInfo {
        enabled: true,
        status: if provider.status == "disabled" {
            "warning".into()
        } else {
            provider.status.clone()
        },
        ..provider.clone()
    }
}

pub fn is_broken_version(provider: &ProviderInfo) -> bool {
    provider.installed && provider.compatibility.as_deref() == Some("broken")
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CliTerminalStep {
    Wait,
    Open,
    Done,
}

pub fn cli_terminal_step(provider: &ProviderInfo) -> CliTerminalStep {
    if provider.setup_mode == "managed" {
        return CliTerminalStep::Wait;
    }
    let state = welcome_agent_state(provider);
    if state == ProviderState::Checking {
        return CliTerminalStep::Wait;
    }
    if is_broken_version(provider) {
        return CliTerminalStep::Done;
    }
    if provider.installed && provider.auth_status == "authenticated" {
        return CliTerminalStep::Done;
    }
    if matches!(
        state,
        ProviderState::Install | ProviderState::SignIn | ProviderState::Attention
    ) {
        CliTerminalStep::Open
    } else {
        CliTerminalStep::Done
    }
}

pub fn codex_needs_setup(provider: &ProviderInfo) -> bool {
    if provider.driver != "codex"
        || provider.auth_status == "authenticated"
        || is_broken_version(provider)
    {
        return false;
    }
    matches!(
        welcome_agent_state(provider),
        ProviderState::Install | ProviderState::SignIn | ProviderState::Attention
    )
}

pub fn welcome_offers_phone(
    is_primary: bool,
    cloud: bool,
    can_share: bool,
    denied: &[String],
) -> bool {
    is_primary
        && cloud
        && can_share
        && !denied
            .iter()
            .any(|capability| capability == "remoteClients" || capability == "connect")
}

pub fn codex_card_provider<'a>(
    providers: &'a [ProviderInfo],
    instance_id: Option<&str>,
    last: Option<&'a ProviderInfo>,
) -> Option<&'a ProviderInfo> {
    let id = instance_id?;
    let provider = providers
        .iter()
        .find(|provider| provider.instance_id == id)
        .or_else(|| last.filter(|last| last.instance_id == id))?;
    (codex_needs_setup(provider) || welcome_agent_state(provider) == ProviderState::Checking)
        .then_some(provider)
}

fn safe_shell_binary(path: &str) -> bool {
    !path.is_empty()
        && path
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '/' | ':' | '\\' | '-'))
}

pub fn quote_provider_binary(binary_path: &str, fallback: &str, platform: &str) -> String {
    if safe_shell_binary(binary_path) && (platform == "windows" || !binary_path.contains('\\')) {
        return binary_path.to_owned();
    }
    if platform == "windows" {
        return format!("& '{}'", binary_path.replace('\'', "''"));
    }
    if platform == "darwin" || platform == "linux" {
        if binary_path.starts_with("~/") || binary_path.starts_with("~\\") {
            return format!("~/'{}'", binary_path[2..].replace('\'', "'\"'\"'"));
        }
        return format!("'{}'", binary_path.replace('\'', "'\"'\"'"));
    }
    fallback.to_owned()
}

pub fn resolve_install_command(driver: &str, platform: &str) -> Option<String> {
    let windows = platform == "windows";
    Some(match driver {
        "claudeAgent" => if windows {
            copy::QUOTE_CLAUDE_WINDOWS
        } else {
            copy::QUOTE_CLAUDE_POSIX
        }
        .to_owned(),
        "codex" => if windows {
            copy::QUOTE_CODEX_WINDOWS
        } else {
            copy::QUOTE_CODEX_POSIX
        }
        .to_owned(),
        _ => return None,
    })
}

pub fn resolve_login_command(provider: &ProviderInfo, platform: &str) -> Option<String> {
    match provider.driver.as_str() {
        "claudeAgent" => Some(format!(
            "{} auth login",
            quote_provider_binary(&provider.binary_path, "claude", platform)
        )),
        "codex" => Some(format!(
            "{} login",
            quote_provider_binary(&provider.binary_path, "codex", platform)
        )),
        other => Some(other.to_owned()),
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum FirstRunDecision {
    #[default]
    Pending,
    App,
    Wizard,
}

impl FirstRunDecision {
    pub fn from_str(value: &str) -> Self {
        match value {
            "app" => Self::App,
            "wizard" => Self::Wizard,
            _ => Self::Pending,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct FirstRunGateState {
    pub decision: FirstRunDecision,
    pub stalled: bool,
}

#[derive(Clone, Copy, Debug)]
pub enum FirstRunEvent {
    Evidence(FirstRunDecision),
    Timeout,
}

pub fn transition_first_run_gate_state(
    state: FirstRunGateState,
    event: FirstRunEvent,
) -> FirstRunGateState {
    match event {
        FirstRunEvent::Timeout => {
            if state.decision == FirstRunDecision::Pending && !state.stalled {
                FirstRunGateState {
                    stalled: true,
                    ..state
                }
            } else {
                state
            }
        }
        FirstRunEvent::Evidence(decision) => {
            if decision == FirstRunDecision::Pending || state.decision == decision {
                state
            } else {
                FirstRunGateState {
                    decision,
                    stalled: false,
                }
            }
        }
    }
}

pub fn is_first_run_workspace_provenance_authoritative(
    welcome_received: bool,
    bootstrap_status: Option<&str>,
) -> bool {
    welcome_received && bootstrap_status != Some("pending")
}

#[derive(Clone, Debug)]
pub struct FirstRunDecisionInput {
    pub enabled: bool,
    pub hydrated: bool,
    pub completed: bool,
    pub bootstrapped: bool,
    pub authoritative: bool,
    pub workspace_authoritative: bool,
    pub workspace_provenance_authoritative: bool,
    pub catalog_ready: bool,
    pub server_config_available: bool,
    pub workspace_fresh: bool,
    pub project_count: usize,
    pub thread_count: usize,
}

pub fn resolve_first_run_decision(input: &FirstRunDecisionInput) -> (FirstRunDecision, bool) {
    if !input.enabled || (input.hydrated && input.completed) {
        return (FirstRunDecision::App, false);
    }
    if !input.hydrated {
        return (FirstRunDecision::Pending, false);
    }
    if input.project_count > 1 || input.thread_count > 1 {
        return (
            FirstRunDecision::App,
            input.bootstrapped
                && input.authoritative
                && input.workspace_authoritative
                && input.catalog_ready
                && input.server_config_available,
        );
    }
    if !input.bootstrapped
        || !input.authoritative
        || !input.workspace_provenance_authoritative
        || !input.catalog_ready
        || !input.server_config_available
    {
        return (FirstRunDecision::Pending, false);
    }
    if input.workspace_fresh {
        (FirstRunDecision::Wizard, false)
    } else {
        (FirstRunDecision::App, input.workspace_authoritative)
    }
}

pub fn resolve_hosted_first_run_decision(hydrated: bool) -> (FirstRunDecision, bool) {
    (
        if hydrated {
            FirstRunDecision::App
        } else {
            FirstRunDecision::Pending
        },
        false,
    )
}

pub fn is_fresh_first_run_workspace(
    primary: Option<&str>,
    cwd: Option<&str>,
    bootstrap_project_id: Option<&str>,
    bootstrap_project_created: bool,
    projects: &[(String, String, String)],
    bootstrap_thread_id: Option<&str>,
    bootstrap_thread_created: bool,
    threads: &[(String, String, String, bool)],
    bootstrap_thread_project_id: Option<&str>,
) -> bool {
    if projects.len() > 1 || threads.len() > 1 {
        return false;
    }
    if let Some((env, root, id)) = projects.first() {
        if !bootstrap_project_created
            || bootstrap_project_id != Some(id.as_str())
            || cwd.is_none()
            || Some(env.as_str()) != primary
            || normalize_project_path(root) != normalize_project_path(cwd.unwrap_or(""))
        {
            return false;
        }
    }
    let Some((thread_env, thread_project, thread_id, has_runtime)) = threads.first() else {
        return true;
    };
    let Some((_, _, project_id)) = projects.first() else {
        return false;
    };
    bootstrap_thread_created
        && bootstrap_thread_id == Some(thread_id.as_str())
        && Some(thread_env.as_str()) == primary
        && Some(thread_project.as_str()) == Some(project_id.as_str())
        && bootstrap_thread_project_id == Some(project_id.as_str())
        && !has_runtime
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ImportSelection {
    pub known_keys: BTreeSet<String>,
    pub keys: BTreeSet<String>,
    pub opted_out: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ScanState {
    pub pending: bool,
    pub error: Option<String>,
    pub truncated: bool,
    pub loaded: bool,
    pub candidates: Vec<Candidate>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PhoneState {
    pub signed_in: bool,
    pub link_loaded: bool,
    pub link_pending: bool,
    pub link_error: Option<String>,
    pub loaded: bool,
    pub load_failed: bool,
    pub shared: bool,
    pub reachability: Option<String>,
}

impl PhoneState {
    pub fn connect_state(&self) -> &'static str {
        if self.signed_in && !self.link_loaded && self.link_pending {
            return "checking";
        }
        if self.signed_in && self.link_error.is_some() {
            return "error";
        }
        if self.signed_in && self.reachability.as_deref() == Some("reachable") {
            return "reachable";
        }
        if self.signed_in && self.shared && self.reachability.is_none() {
            return "on";
        }
        if self.signed_in {
            return if self.shared {
                "unreachable"
            } else {
                "signed-in"
            };
        }
        "sign-in"
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WelcomeViewState {
    Loading,
    Empty,
    Failed,
    NoPermission,
    Disconnected,
    RecoverySettings,
    RecoveryConnection,
    Ready,
}

#[derive(Clone, Debug)]
pub struct WelcomeModel {
    pub environment_id: String,
    pub environment_label: String,
    pub is_primary: bool,
    pub cloud: bool,
    pub can_share: bool,
    pub denied_capabilities: Vec<String>,
    pub can_operate_terminal: bool,
    pub can_manage_providers: bool,
    pub acp_allowed: bool,
    pub history_import_allowed: bool,
    pub history_import_enabled: bool,
    pub can_write_import: bool,
    pub scan: ScanState,
    pub projects: Vec<(String, String, String)>,
    pub selection: Option<ImportSelection>,
    pub providers: Vec<ProviderInfo>,
    pub settings_platform: String,
    pub now_ms: i64,
    pub phone: PhoneState,
    pub phone_open: bool,
    pub more_open: bool,
    pub review_open: bool,
    pub scanning: bool,
    pub importing: bool,
    pub started: bool,
    pub completed_paths: BTreeMap<String, String>,
    pub gate: FirstRunDecisionInput,
    pub gate_state: FirstRunGateState,
    pub settings_read_failed: bool,
    pub retrying_settings: bool,
    pub pending_keys: BTreeSet<String>,
}

fn text(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_owned)
}
fn flag(value: &Value, key: &str, default: bool) -> bool {
    value.get(key).and_then(Value::as_bool).unwrap_or(default)
}

impl WelcomeModel {
    pub fn from_fixture(value: &Value) -> Self {
        let scan = value.get("scan").cloned().unwrap_or(Value::Null);
        let data = scan.get("data").cloned().unwrap_or(Value::Null);
        let candidates = data
            .get("candidates")
            .and_then(Value::as_array)
            .map(|entries| {
                entries
                    .iter()
                    .filter_map(|entry| {
                        let git = entry.get("git").filter(|git| !git.is_null());
                        Some(Candidate {
                            environment_id: text(value, "environmentId")?,
                            path: text(entry, "path")?,
                            title: text(entry, "title").unwrap_or_default(),
                            has_git: git.is_some(),
                            git_remote_key: git.and_then(|git| text(git, "remoteKey")),
                            git_repository: git.and_then(|git| text(git, "repository")),
                            thread_count: entry
                                .get("threadCount")
                                .and_then(Value::as_u64)
                                .unwrap_or(0) as u32,
                            last_active_at: text(entry, "lastActiveAt"),
                            project_id: text(entry, "projectId"),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let projects = value
            .get("projects")
            .and_then(Value::as_array)
            .map(|entries| {
                entries
                    .iter()
                    .filter_map(|entry| {
                        Some((
                            text(entry, "environmentId")?,
                            text(entry, "workspaceRoot")?,
                            text(entry, "id")?,
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let selection = value
            .get("importSelection")
            .filter(|selection| selection.is_object())
            .map(|selection| ImportSelection {
                known_keys: selection
                    .get("knownKeys")
                    .and_then(Value::as_array)
                    .map(|keys| {
                        keys.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default(),
                keys: selection
                    .get("keys")
                    .and_then(Value::as_array)
                    .map(|keys| {
                        keys.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default(),
                opted_out: flag(selection, "optedOut", false),
            });
        let providers = value
            .get("providers")
            .and_then(Value::as_array)
            .map(|entries| {
                entries
                    .iter()
                    .filter_map(|entry| {
                        Some(ProviderInfo {
                            instance_id: text(entry, "instanceId")?,
                            driver: text(entry, "driver")?,
                            name: text(entry, "name")?,
                            enabled: flag(entry, "enabled", true),
                            installed: flag(entry, "installed", false),
                            status: text(entry, "status").unwrap_or_else(|| "warning".into()),
                            auth_status: text(entry, "authStatus")
                                .unwrap_or_else(|| "unknown".into()),
                            compatibility: text(entry, "compatibility"),
                            setup_mode: text(entry, "setupMode")
                                .unwrap_or_else(|| "existing".into()),
                            binary_path: text(entry, "binaryPath").unwrap_or_default(),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let phone_value = value.get("phone").cloned().unwrap_or(Value::Null);
        let phone = PhoneState {
            signed_in: flag(&phone_value, "signedIn", false),
            link_loaded: flag(&phone_value, "linkLoaded", false),
            link_pending: flag(&phone_value, "linkPending", false),
            link_error: text(&phone_value, "linkError"),
            loaded: flag(&phone_value, "loaded", true),
            load_failed: flag(&phone_value, "loadFailed", false),
            shared: flag(&phone_value, "shared", false),
            reachability: text(&phone_value, "reachability"),
        };
        let gate_value = value.get("gate").cloned().unwrap_or(Value::Null);
        let gate = FirstRunDecisionInput {
            enabled: flag(&gate_value, "enabled", true),
            hydrated: flag(&gate_value, "hydrated", true),
            completed: flag(&gate_value, "completed", false),
            bootstrapped: flag(&gate_value, "bootstrapped", false),
            authoritative: flag(&gate_value, "authoritative", false),
            workspace_authoritative: flag(&gate_value, "workspaceAuthoritative", false),
            workspace_provenance_authoritative: flag(
                &gate_value,
                "workspaceProvenanceAuthoritative",
                false,
            ),
            catalog_ready: flag(&gate_value, "catalogReady", false),
            server_config_available: flag(&gate_value, "serverConfigAvailable", false),
            workspace_fresh: flag(&gate_value, "workspaceFresh", false),
            project_count: gate_value
                .get("projectCount")
                .and_then(Value::as_u64)
                .unwrap_or(0) as usize,
            thread_count: gate_value
                .get("threadCount")
                .and_then(Value::as_u64)
                .unwrap_or(0) as usize,
        };
        let gate_state = FirstRunGateState {
            decision: FirstRunDecision::from_str(
                &text(&gate_value, "decision").unwrap_or_else(|| "pending".into()),
            ),
            stalled: flag(&gate_value, "stalled", false),
        };
        let now_ms = text(value, "now")
            .and_then(|now| parse_iso_ms(&now))
            .unwrap_or(0);
        Self {
            environment_id: text(value, "environmentId").unwrap_or_default(),
            environment_label: text(value, "environmentLabel")
                .unwrap_or_else(|| copy::THIS_COMPUTER.into()),
            is_primary: flag(value, "isPrimary", false),
            cloud: flag(value, "cloud", false),
            can_share: flag(value, "canShare", false),
            denied_capabilities: value
                .get("policy")
                .and_then(|policy| policy.get("deniedCapabilities"))
                .and_then(Value::as_array)
                .map(|entries| {
                    entries
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default(),
            can_operate_terminal: flag(value, "canOperateTerminal", true),
            can_manage_providers: flag(value, "canManageProviders", true),
            acp_allowed: flag(value, "acpAllowed", false),
            history_import_allowed: flag(value, "historyImportAllowed", true),
            history_import_enabled: flag(value, "historyImportEnabled", false),
            can_write_import: flag(value, "canWriteImport", true),
            scan: ScanState {
                pending: flag(&scan, "isPending", false),
                error: text(&scan, "error"),
                truncated: flag(&scan, "truncated", false),
                loaded: scan.get("data").map(|d| !d.is_null()).unwrap_or(false),
                candidates,
            },
            projects,
            selection,
            providers,
            settings_platform: "linux".into(),
            now_ms,
            phone,
            phone_open: false,
            more_open: false,
            review_open: false,
            scanning: false,
            importing: false,
            started: false,
            completed_paths: BTreeMap::new(),
            gate,
            gate_state,
            settings_read_failed: flag(&gate_value, "settingsReadFailed", false),
            retrying_settings: flag(&gate_value, "retrying", false),
            pending_keys: BTreeSet::new(),
        }
    }

    pub fn recorded() -> Self {
        Self::from_fixture(
            &serde_json::from_str(include_str!("fixture.json")).unwrap_or(Value::Null),
        )
    }

    pub fn view_state(&self) -> WelcomeViewState {
        if self.settings_read_failed {
            return WelcomeViewState::RecoverySettings;
        }
        let (decision, _) = resolve_first_run_decision(&self.gate);
        let effective = if self.gate_state.decision == FirstRunDecision::Pending {
            decision
        } else {
            self.gate_state.decision
        };
        if effective == FirstRunDecision::Pending {
            return if self.gate_state.stalled {
                WelcomeViewState::RecoveryConnection
            } else {
                WelcomeViewState::Loading
            };
        }
        if self.providers.is_empty() && self.scan.candidates.is_empty() && !self.scan.pending {
            return if self.scan.error.is_some() {
                WelcomeViewState::Failed
            } else {
                WelcomeViewState::Empty
            };
        }
        if self.scan.error.is_some() && self.scan.candidates.is_empty() {
            return WelcomeViewState::Failed;
        }
        if !self.can_operate_terminal && !self.can_manage_providers && !self.can_write_import {
            return WelcomeViewState::NoPermission;
        }
        if self
            .providers
            .iter()
            .all(|provider| !provider.enabled && provider.status == "disabled")
            && !self.phone.signed_in
            && self.scan.candidates.is_empty()
        {
            return WelcomeViewState::Disconnected;
        }
        WelcomeViewState::Ready
    }

    pub fn agents(&self) -> WelcomeAgents {
        group_welcome_agents(&self.providers)
    }

    pub fn show_phone(&self) -> bool {
        welcome_offers_phone(
            self.is_primary,
            self.cloud,
            self.can_share,
            &self.denied_capabilities,
        )
    }

    pub fn shown_more(&self, found_count: usize, checking: bool) -> bool {
        self.more_open || (found_count == 0 && !checking)
    }

    pub fn perform_command(
        &mut self,
        key: &str,
        command: &WelcomeCommand,
        on_command: &OnWelcomeCommand,
    ) -> ActionOutcome {
        if self.pending_keys.contains(key) {
            return ActionOutcome::Interrupted;
        }
        self.pending_keys.insert(key.to_owned());
        let outcome = on_command(command);
        self.pending_keys.remove(key);
        outcome
    }

    pub fn turn_on_provider(
        &mut self,
        instance_id: &str,
        on_command: &OnWelcomeCommand,
    ) -> ActionOutcome {
        if !self.can_manage_providers {
            return ActionOutcome::Interrupted;
        }
        let outcome = self.perform_command(
            &format!("turn-on:{instance_id}"),
            &WelcomeCommand::UpsertProvider {
                environment_id: self.environment_id.clone(),
                instance_id: instance_id.to_owned(),
                enabled: true,
            },
            on_command,
        );
        if outcome == ActionOutcome::Success {
            if let Some(provider) = self
                .providers
                .iter_mut()
                .find(|provider| provider.instance_id == instance_id)
            {
                *provider = turned_on_instance(provider);
            }
        }
        outcome
    }

    pub fn provider_action(&self, provider: &ProviderInfo) -> &'static str {
        let state = welcome_agent_state(provider);
        if state == ProviderState::Disabled {
            return copy::TURN_ON;
        }
        if is_broken_version(provider) {
            return copy::UPDATE;
        }
        if codex_needs_setup(provider) {
            return copy::SET_UP;
        }
        if provider.installed && matches!(state, ProviderState::Install | ProviderState::SignIn) {
            return if state == ProviderState::SignIn {
                copy::SIGN_IN
            } else {
                copy::INSTALL
            };
        }
        match state {
            ProviderState::SignIn => copy::SIGN_IN,
            ProviderState::Attention => copy::DETAILS,
            _ => copy::SET_UP,
        }
    }

    pub fn run_provider_action(
        &mut self,
        instance_id: &str,
        on_command: &OnWelcomeCommand,
    ) -> ActionOutcome {
        let Some(provider) = self
            .providers
            .iter()
            .find(|provider| provider.instance_id == instance_id)
            .cloned()
        else {
            return ActionOutcome::Interrupted;
        };
        let state = welcome_agent_state(&provider);
        if state == ProviderState::Disabled {
            return self.turn_on_provider(instance_id, on_command);
        }
        if codex_needs_setup(&provider) || is_broken_version(&provider) {
            return self.perform_command(
                &format!("settings:{instance_id}"),
                &WelcomeCommand::OpenSettings {
                    section: "providers".into(),
                },
                on_command,
            );
        }
        let command = if provider.installed {
            resolve_login_command(&provider, &self.settings_platform)
        } else {
            resolve_install_command(&provider.driver, &self.settings_platform)
        };
        match command {
            Some(command) => {
                if !self.can_operate_terminal {
                    return ActionOutcome::Interrupted;
                }
                self.perform_command(
                    &format!("terminal:{instance_id}"),
                    &WelcomeCommand::OpenTerminal {
                        environment_id: self.environment_id.clone(),
                        instance_id: instance_id.to_owned(),
                        command,
                    },
                    on_command,
                )
            }
            None => self.perform_command(
                &format!("settings:{instance_id}"),
                &WelcomeCommand::OpenSettings {
                    section: "providers".into(),
                },
                on_command,
            ),
        }
    }

    pub fn enable_history_import(&mut self, on_command: &OnWelcomeCommand) -> ActionOutcome {
        if !self.history_import_allowed {
            return self.perform_command(
                "open-settings",
                &WelcomeCommand::OpenSettings {
                    section: "maintenance".into(),
                },
                on_command,
            );
        }
        let outcome = self.perform_command(
            "scan-projects",
            &WelcomeCommand::ScanProjects {
                environment_id: self.environment_id.clone(),
            },
            on_command,
        );
        if outcome == ActionOutcome::Success {
            self.history_import_enabled = true;
            self.scan.pending = true;
            self.selection = Some(ImportSelection {
                opted_out: true,
                ..Default::default()
            });
        }
        outcome
    }

    pub fn scan_error(&mut self, error: String) {
        self.scan.pending = false;
        self.scan.error = Some(error);
    }

    pub fn recent_candidates(&self) -> Vec<Candidate> {
        let (_, recent) = partition_onboarding_projects(&self.scan.candidates, self.now_ms);
        recent
            .into_iter()
            .filter(|candidate| {
                is_new_onboarding_project(&self.projects, &candidate.environment_id, candidate)
            })
            .collect()
    }

    pub fn selected_candidates(&self) -> Vec<Candidate> {
        let Some(selection) = &self.selection else {
            let recent: BTreeSet<String> = self
                .recent_candidates()
                .iter()
                .map(Candidate::key)
                .collect();
            return self
                .scan
                .candidates
                .iter()
                .filter(|candidate| recent.contains(&candidate.key()))
                .cloned()
                .collect();
        };
        if selection.opted_out {
            return Vec::new();
        }
        self.scan
            .candidates
            .iter()
            .filter(|candidate| {
                let key = candidate.key();
                if selection.known_keys.contains(&key) {
                    selection.keys.contains(&key)
                } else {
                    self.recent_candidates()
                        .iter()
                        .any(|recent| recent.key() == key)
                }
            })
            .cloned()
            .collect()
    }

    pub fn default_keys(&self) -> Vec<String> {
        let recent: Vec<String> = self
            .recent_candidates()
            .iter()
            .map(Candidate::key)
            .collect();
        if !recent.is_empty() {
            return recent;
        }
        let fresh: Vec<String> = self
            .scan
            .candidates
            .iter()
            .filter(|candidate| {
                is_new_onboarding_project(&self.projects, &candidate.environment_id, candidate)
            })
            .map(Candidate::key)
            .collect();
        if !fresh.is_empty() {
            return fresh;
        }
        self.scan.candidates.iter().map(Candidate::key).collect()
    }

    pub fn set_selected_keys(&mut self, keys: BTreeSet<String>, opted_out: bool) {
        self.selection = Some(ImportSelection {
            known_keys: self.scan.candidates.iter().map(Candidate::key).collect(),
            keys,
            opted_out,
        });
    }

    pub fn toggle_candidate(&mut self, key: &str) {
        let mut keys: BTreeSet<String> = self
            .selected_candidates()
            .iter()
            .map(Candidate::key)
            .collect();
        if !keys.remove(key) {
            keys.insert(key.to_owned());
        }
        self.set_selected_keys(keys, false);
    }

    pub fn select_all_candidates(&mut self, checked: bool) {
        let keys = if checked {
            self.default_keys().into_iter().collect()
        } else {
            BTreeSet::new()
        };
        self.set_selected_keys(keys, !checked);
    }

    pub fn selected_checked(&mut self, key: &str) -> bool {
        self.selected_candidates()
            .iter()
            .any(|candidate| candidate.key() == key)
    }

    pub fn new_selected_count(&self) -> usize {
        if !self.can_write_import {
            return 0;
        }
        self.selected_candidates()
            .iter()
            .filter(|candidate| {
                is_new_onboarding_project(&self.projects, &candidate.environment_id, candidate)
            })
            .count()
    }

    pub fn start(&mut self, on_command: &OnWelcomeCommand) -> ActionOutcome {
        if self.importing {
            return ActionOutcome::Interrupted;
        }
        let selected = if self.can_write_import {
            self.selected_candidates()
        } else {
            Vec::new()
        };
        if selected.is_empty() {
            return self.finish_after_import(None, on_command);
        }
        self.importing = true;
        let paths: Vec<String> = selected
            .iter()
            .map(|candidate| candidate.path.clone())
            .collect();
        let outcome = self.perform_command(
            "start-import",
            &WelcomeCommand::ImportProjects {
                environment_id: self.environment_id.clone(),
                paths,
            },
            on_command,
        );
        if outcome == ActionOutcome::Success {
            for candidate in &selected {
                self.completed_paths
                    .insert(candidate.key(), candidate.path.clone());
            }
            self.finish_after_import(None, on_command)
        } else {
            self.importing = false;
            outcome
        }
    }

    fn finish_after_import(
        &mut self,
        _project: Option<String>,
        on_command: &OnWelcomeCommand,
    ) -> ActionOutcome {
        self.importing = true;
        let selection: Vec<String> = self
            .selected_candidates()
            .iter()
            .map(Candidate::key)
            .collect();
        let _landing =
            resolve_onboarding_landing_project(&selection, &BTreeMap::new(), &self.completed_paths);
        let outcome =
            self.perform_command("finish", &WelcomeCommand::CompleteOnboarding, on_command);
        if outcome == ActionOutcome::Success {
            self.started = true;
            self.importing = false;
        } else {
            self.importing = false;
        }
        outcome
    }

    pub fn gate_transition(&mut self, event: FirstRunEvent) {
        self.gate_state = transition_first_run_gate_state(self.gate_state, event);
    }

    pub fn retry_recovery(&mut self, on_command: &OnWelcomeCommand) -> ActionOutcome {
        let command = if self.settings_read_failed {
            WelcomeCommand::RetrySettings
        } else {
            WelcomeCommand::CompleteOnboarding
        };
        self.perform_command("retry", &command, on_command)
    }
}

pub struct WelcomeScreen {
    theme: Theme,
    model: WelcomeModel,
    on_command: OnWelcomeCommand,
}

impl WelcomeScreen {
    pub fn new(theme: Theme, model: WelcomeModel, on_command: OnWelcomeCommand) -> Self {
        Self {
            theme,
            model,
            on_command,
        }
    }

    fn recovery(&self, cx: &mut Context<Self>, settings: bool) -> AnyElement {
        let mut body = div()
            .flex()
            .flex_col()
            .items_center()
            .gap_2()
            .p_8()
            .text_center();
        body = body
            .child(
                div()
                    .text_lg()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(if settings {
                        copy::COULD_NOT_READ_SETTINGS
                    } else {
                        copy::STILL_CONNECTING
                    }),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(self.theme.colors.muted_foreground)
                    .child(if settings {
                        copy::SETTINGS_COULD_NOT_LOAD
                    } else {
                        copy::CANNOT_CONFIRM_WORKSPACE
                    }),
            )
            .child(
                Button::new("welcome-retry")
                    .label(if settings { copy::RETRY } else { copy::RELOAD })
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Sm)
                    .disabled(self.model.retrying_settings)
                    .on_click(cx.listener(
                        |this: &mut Self, _: &ClickEvent, _: &mut Window, cx| {
                            let _ = this.model.retry_recovery(&this.on_command.clone());
                            cx.notify();
                        },
                    )),
            );
        body.into_any_element()
    }

    fn agents_section(&self, cx: &mut Context<Self>) -> AnyElement {
        let agents = self.model.agents();
        let mut section = div()
            .flex()
            .flex_col()
            .gap_2()
            .py_4()
            .border_t_1()
            .border_color(self.theme.colors.border);
        section = section.child(
            div()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .child(copy::AGENTS),
        );
        if agents.checking && agents.found.is_empty() {
            section = section.child(
                div()
                    .text_sm()
                    .text_color(self.theme.colors.muted_foreground)
                    .child(copy::CHECKING_LABEL.replace("{label}", &self.model.environment_label)),
            );
        }
        for provider in agents.found.iter().chain(agents.available.iter()) {
            let id = provider.instance_id.clone();
            let state = welcome_agent_state(provider);
            let installed_note = if !provider.installed {
                copy::NOT_INSTALLED
            } else {
                ""
            };
            let mut row = div().flex().items_center().gap_3().py_2();
            row = row.child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .child(div().text_sm().child(provider.name.clone()))
                    .when(!installed_note.is_empty(), |this| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(self.theme.colors.muted_foreground)
                                .child(installed_note),
                        )
                    }),
            );
            if state == ProviderState::Checking {
                row = row.child(
                    Badge::new(format!("welcome-checking-{id}"), copy::CHECKING)
                        .variant(BadgeVariant::Secondary)
                        .size(BadgeSize::Sm),
                );
            } else if state == ProviderState::Disabled {
                row = row.child(
                    Badge::new(format!("welcome-disabled-{id}"), "Off")
                        .variant(BadgeVariant::Secondary)
                        .size(BadgeSize::Sm),
                );
            }
            let label = self.model.provider_action(provider);
            let action = if state == ProviderState::Disabled {
                Button::new(format!("welcome-action-{id}"))
                    .label(label)
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Xs)
                    .disabled(!self.model.can_manage_providers)
                    .on_click(cx.listener(
                        move |this: &mut Self, _: &ClickEvent, _: &mut Window, cx| {
                            let _ = this.model.turn_on_provider(&id, &this.on_command.clone());
                            cx.notify();
                        },
                    ))
            } else if state == ProviderState::Checking {
                Button::new(format!("welcome-action-{id}"))
                    .label(label)
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Xs)
                    .disabled(!self.model.can_manage_providers)
                    .on_click(cx.listener(
                        move |this: &mut Self, _: &ClickEvent, _: &mut Window, cx| {
                            let _ = this
                                .model
                                .run_provider_action(&id, &this.on_command.clone());
                            cx.notify();
                        },
                    ))
            } else {
                Button::new(format!("welcome-action-{id}"))
                    .label(label)
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Xs)
                    .on_click(cx.listener(
                        move |this: &mut Self, _: &ClickEvent, _: &mut Window, cx| {
                            let _ = this
                                .model
                                .run_provider_action(&id, &this.on_command.clone());
                            cx.notify();
                        },
                    ))
            };
            row = row.child(action);
            section = section.child(row);
        }
        if !agents.available.is_empty() {
            let title = if agents.found.is_empty() {
                copy::SET_UP_AN_AGENT
            } else {
                copy::ADD_MORE_AGENTS
            };
            section = section.child(
                div()
                    .text_xs()
                    .text_color(self.theme.colors.muted_foreground)
                    .child(title),
            );
        }
        if self.model.acp_allowed {
            section = section.child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .text_sm()
                            .flex_1()
                            .text_color(self.theme.colors.muted_foreground)
                            .child(copy::MORE_AGENTS_ACP),
                    )
                    .child(
                        Button::new("welcome-browse")
                            .label(copy::BROWSE)
                            .variant(ButtonVariant::Outline)
                            .size(ButtonSize::Xs)
                            .disabled(!self.model.can_manage_providers),
                    ),
            );
        }
        if !self.model.can_operate_terminal {
            section = section.child(
                div()
                    .text_xs()
                    .text_color(self.theme.colors.muted_foreground)
                    .child(copy::CANNOT_CONTROL_TERMINALS),
            );
        }
        if !self.model.can_manage_providers {
            section = section.child(
                div()
                    .text_xs()
                    .text_color(self.theme.colors.muted_foreground)
                    .child(copy::CANNOT_MANAGE_AGENTS),
            );
        }
        section.into_any_element()
    }

    fn projects_section(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut section = div()
            .flex()
            .flex_col()
            .gap_2()
            .py_4()
            .border_t_1()
            .border_color(self.theme.colors.border);
        section = section.child(
            div()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .child(copy::PROJECTS),
        );
        if !self.model.history_import_enabled && !self.model.scan.loaded {
            let message = if self.model.history_import_allowed {
                copy::HISTORY_IMPORT_PROMPT
            } else {
                copy::HISTORY_IMPORT_OFF
            };
            section = section.child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .text_xs()
                            .flex_1()
                            .text_color(self.theme.colors.muted_foreground)
                            .child(message),
                    )
                    .child(if self.model.history_import_allowed {
                        Button::new("welcome-scan")
                            .label(copy::SCAN_THIS_COMPUTER)
                            .variant(ButtonVariant::Ghost)
                            .size(ButtonSize::Xs)
                            .disabled(self.model.importing)
                            .on_click(cx.listener(
                                |this: &mut Self, _: &ClickEvent, _: &mut Window, cx| {
                                    let _ =
                                        this.model.enable_history_import(&this.on_command.clone());
                                    cx.notify();
                                },
                            ))
                    } else {
                        Button::new("welcome-open-settings")
                            .label(copy::OPEN_SETTINGS)
                            .variant(ButtonVariant::Outline)
                            .size(ButtonSize::Xs)
                    }),
            );
            return section.into_any_element();
        }
        if self.model.scan.pending && self.model.scan.candidates.is_empty() {
            section = section.child(
                div()
                    .text_sm()
                    .text_color(self.theme.colors.muted_foreground)
                    .child(
                        copy::LOOKING_FOR_PROJECTS
                            .replace("{sources}", "Claude Code, Codex, and Pi"),
                    ),
            );
            return section.into_any_element();
        }
        if let Some(error) = &self.model.scan.error {
            if self.model.scan.candidates.is_empty() {
                section = section.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .child(
                            div()
                                .text_sm()
                                .text_color(self.theme.colors.muted_foreground)
                                .child(copy::COULD_NOT_CHECK_PROJECTS.replace("{error}", error)),
                        )
                        .child(
                            Button::new("welcome-retry-projects")
                                .label(copy::RETRY)
                                .variant(ButtonVariant::Ghost)
                                .size(ButtonSize::Sm),
                        ),
                );
                return section.into_any_element();
            }
        }
        let candidates = &self.model.scan.candidates;
        if candidates.is_empty() {
            if self.model.scan.truncated {
                section = section.child(
                    div()
                        .text_xs()
                        .text_color(self.theme.colors.muted_foreground)
                        .child(copy::SCAN_LIMIT),
                );
            }
            return section.into_any_element();
        }
        let selected = self.model.selected_candidates();
        let checked = self.model.can_write_import && !selected.is_empty();
        let default_keys = self.model.default_keys();
        let selected_keys: BTreeSet<String> = selected.iter().map(Candidate::key).collect();
        let partial = selected.len() > 0
            && selected.len() < candidates.len()
            && !(selected.len() == default_keys.len()
                && default_keys.iter().all(|key| selected_keys.contains(key)));
        let title = if checked {
            if selected.len() == 1 {
                copy::IMPORT_ONE_PROJECT.replace("{count}", "1")
            } else {
                copy::IMPORT_COUNT_PROJECTS.replace("{count}", &selected.len().to_string())
            }
        } else {
            copy::IMPORT_PROJECTS.to_owned()
        };
        let mut header = div().flex().items_center().gap_3().py_1();
        header = header.child(
            Button::new("welcome-import-all")
                .label(title)
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::Sm)
                .disabled(self.model.importing || !self.model.can_write_import)
                .on_click(cx.listener(
                    move |this: &mut Self, _: &ClickEvent, _: &mut Window, cx| {
                        this.model.select_all_candidates(!checked);
                        cx.notify();
                    },
                )),
        );
        let _ = partial;
        header = header.child(
            div()
                .text_xs()
                .text_color(self.theme.colors.muted_foreground)
                .child(copy::FROM_HISTORY.replace("{sources}", "Claude Code, Codex, and Pi")),
        );
        if self.model.can_write_import {
            let label = if self.model.showing_review() {
                copy::HIDE.to_owned()
            } else {
                copy::REVIEW_ALL.replace("{count}", &candidates.len().to_string())
            };
            header = header.child(
                Button::new("welcome-review")
                    .label(label)
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::Xs)
                    .on_click(cx.listener(
                        |this: &mut Self, _: &ClickEvent, _: &mut Window, cx| {
                            this.model.review_open = !this.model.review_open;
                            cx.notify();
                        },
                    )),
            );
        }
        section = section.child(header);
        if self.model.can_write_import && self.model.review_open {
            let mut review = div().flex().flex_col().gap_2();
            review = review.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_xs()
                    .text_color(self.theme.colors.muted_foreground)
                    .child(
                        copy::SELECTED_OF_TOTAL
                            .replace("{selected}", &selected.len().to_string())
                            .replace("{total}", &candidates.len().to_string()),
                    )
                    .child(
                        Button::new("welcome-select-all")
                            .label(copy::SELECT_ALL)
                            .variant(ButtonVariant::Ghost)
                            .size(ButtonSize::Xs)
                            .on_click(cx.listener(
                                |this: &mut Self, _: &ClickEvent, _: &mut Window, cx| {
                                    this.model.set_selected_keys(
                                        this.model
                                            .scan
                                            .candidates
                                            .iter()
                                            .map(Candidate::key)
                                            .collect(),
                                        false,
                                    );
                                    cx.notify();
                                },
                            )),
                    )
                    .child(
                        Button::new("welcome-select-none")
                            .label(copy::SELECT_NONE)
                            .variant(ButtonVariant::Ghost)
                            .size(ButtonSize::Xs)
                            .on_click(cx.listener(
                                |this: &mut Self, _: &ClickEvent, _: &mut Window, cx| {
                                    this.model.set_selected_keys(BTreeSet::new(), false);
                                    cx.notify();
                                },
                            )),
                    ),
            );
            let (groups, other) = group_onboarding_projects(candidates);
            for group in groups {
                let keys: Vec<String> = group.candidates.iter().map(Candidate::key).collect();
                let all_selected = keys.iter().all(|key| selected_keys.contains(key));
                let first = keys[0].clone();
                review = review.child(
                    Button::new(format!("welcome-group-{}", group.key))
                        .label(format!("{} Â· {}", group.label, group.thread_count))
                        .variant(if all_selected {
                            ButtonVariant::Secondary
                        } else {
                            ButtonVariant::Ghost
                        })
                        .size(ButtonSize::Xs)
                        .on_click(cx.listener(
                            move |this: &mut Self, _: &ClickEvent, _: &mut Window, cx| {
                                this.model.toggle_candidate(&first);
                                cx.notify();
                            },
                        )),
                );
            }
            if !other.is_empty() {
                review = review.child(
                    div()
                        .text_xs()
                        .text_color(self.theme.colors.muted_foreground)
                        .child(copy::OTHER_FOLDERS),
                );
                for candidate in other {
                    let key = candidate.key();
                    let split = split_onboarding_project_path(&candidate.path);
                    let label = format!(
                        "{} Â· {} Â· {}",
                        split.name, split.parent, candidate.thread_count
                    );
                    let checked = selected_keys.contains(&key);
                    review = review.child(
                        Button::new(format!("welcome-candidate-{key}"))
                            .label(if checked {
                                format!("âœ“ {label}")
                            } else {
                                label
                            })
                            .variant(if checked {
                                ButtonVariant::Secondary
                            } else {
                                ButtonVariant::Ghost
                            })
                            .size(ButtonSize::Xs)
                            .on_click(cx.listener(
                                move |this: &mut Self, _: &ClickEvent, _: &mut Window, cx| {
                                    this.model.toggle_candidate(&key);
                                    cx.notify();
                                },
                            )),
                    );
                }
            }
            section = section.child(review);
        }
        if let Some(error) = &self.model.scan.error {
            section = section.child(
                div()
                    .text_sm()
                    .text_color(self.theme.colors.warning)
                    .child(copy::COULD_NOT_CHECK_AGAIN.replace("{error}", error)),
            );
        }
        if self.model.scan.truncated {
            section = section.child(
                div()
                    .text_xs()
                    .text_color(self.theme.colors.muted_foreground)
                    .child(copy::SCAN_LIMIT),
            );
        }
        if !self.model.can_write_import {
            section = section.child(
                div()
                    .text_sm()
                    .text_color(self.theme.colors.destructive)
                    .child(copy::IMPORT_PERMISSION),
            );
        }
        section.into_any_element()
    }

    fn phone_section(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut section = div()
            .flex()
            .flex_col()
            .gap_2()
            .py_4()
            .border_t_1()
            .border_color(self.theme.colors.border);
        section = section.child(
            div()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .child(copy::PHONE),
        );
        let header = div()
            .flex()
            .items_center()
            .gap_3()
            .child(div().text_sm().flex_1().child(copy::USE_PHONE))
            .child(
                Button::new("welcome-phone-toggle")
                    .label(if self.model.phone_open {
                        copy::HIDE
                    } else {
                        copy::SET_UP
                    })
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::Xs)
                    .on_click(cx.listener(
                        |this: &mut Self, _: &ClickEvent, _: &mut Window, cx| {
                            this.model.phone_open = !this.model.phone_open;
                            cx.notify();
                        },
                    )),
            );
        section = section.child(header);
        if self.model.phone_open {
            let mut body = div().flex().flex_col().gap_2().pl_4();
            body = body.child(div().text_sm().child("1  ").child(copy::SCAN_PHONE));
            let state = self.model.phone.connect_state();
            let (text, action) = match state {
                "checking" => (copy::CHECKING_CONNECT.to_owned(), None),
                "error" => (
                    copy::COULD_NOT_CHECK_CONNECT.to_owned(),
                    Some(copy::CHECK_ORTES_CONNECT),
                ),
                "reachable" => (copy::PHONE_REACHABLE.to_owned(), None),
                "on" => (copy::CONNECT_ON.to_owned(), None),
                "unreachable" => (
                    copy::CONNECT_UNREACHABLE.to_owned(),
                    Some(copy::CHECK_ORTES_CONNECT),
                ),
                "signed-in" => (copy::SIGNED_IN_SHARE.to_owned(), Some(copy::SET_UP_CONNECT)),
                _ => (
                    copy::SIGN_IN_CONNECT.to_owned(),
                    Some(if self.model.phone.load_failed {
                        copy::RETRY_SIGN_IN
                    } else {
                        copy::SIGN_IN_TO_CONNECT
                    }),
                ),
            };
            body = body.child(div().text_sm().child(format!("2  {text}")));
            if let Some(label) = action {
                body = body.child(
                    Button::new("welcome-connect-action")
                        .label(label)
                        .variant(ButtonVariant::Outline)
                        .size(ButtonSize::Xs)
                        .disabled(self.model.pending_keys.contains("connect"))
                        .on_click(cx.listener(
                            |this: &mut Self, _: &ClickEvent, _: &mut Window, cx| {
                                let command = if this.model.phone.signed_in {
                                    WelcomeCommand::CheckConnect
                                } else {
                                    WelcomeCommand::SignInConnect
                                };
                                let _ = this.model.perform_command(
                                    "connect",
                                    &command,
                                    &this.on_command.clone(),
                                );
                                cx.notify();
                            },
                        )),
                );
            }
            section = section.child(body);
        }
        section.into_any_element()
    }
}

impl WelcomeModel {
    pub fn showing_review(&self) -> bool {
        self.review_open
    }
}

impl Render for WelcomeScreen {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme.clone();
        let state = self.model.view_state();
        let content = match state {
            WelcomeViewState::RecoverySettings => self.recovery(cx, true),
            WelcomeViewState::RecoveryConnection => self.recovery(cx, false),
            WelcomeViewState::Loading => div()
                .flex()
                .flex_col()
                .gap_3()
                .child(
                    Skeleton::new("welcome-skeleton-1")
                        .shape(SkeletonShape::Block)
                        .size(px(260.), px(24.)),
                )
                .child(
                    Skeleton::new("welcome-skeleton-2")
                        .shape(SkeletonShape::Block)
                        .size(px(200.), px(24.)),
                )
                .into_any_element(),
            WelcomeViewState::Empty => div()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .text_lg()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(copy::WELCOME_TO_ORTES),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(theme.colors.muted_foreground)
                        .child(copy::SETTING_UP.replace("{label}", &self.model.environment_label)),
                )
                .child(self.agents_section(cx))
                .into_any_element(),
            WelcomeViewState::Failed => div()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .text_lg()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(copy::WELCOME_TO_ORTES),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(theme.colors.warning)
                        .child(self.model.scan.error.clone().unwrap_or_default()),
                )
                .child(self.projects_section(cx))
                .into_any_element(),
            WelcomeViewState::NoPermission | WelcomeViewState::Disconnected => div()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .text_lg()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(copy::WELCOME_TO_ORTES),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(theme.colors.muted_foreground)
                        .child(copy::CANNOT_MANAGE_AGENTS),
                )
                .child(self.agents_section(cx))
                .into_any_element(),
            WelcomeViewState::Ready => {
                let agents = self.model.agents();
                let agent_ready = agents.ready_count > 0;
                let selected = self.model.selected_candidates();
                let new_count = self.model.new_selected_count();
                let start_label = if self.model.importing {
                    if selected.is_empty() {
                        copy::STARTING.to_owned()
                    } else {
                        copy::IMPORTING.to_owned()
                    }
                } else if new_count > 0 {
                    if new_count == 1 {
                        copy::IMPORT_PROJECT_AND_START.replace("{count}", "1")
                    } else {
                        copy::IMPORT_PROJECTS_AND_START.replace("{count}", &new_count.to_string())
                    }
                } else if !selected.is_empty() {
                    copy::IMPORT_THREADS_AND_START.to_owned()
                } else {
                    copy::START.to_owned()
                };
                let mut page = div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_lg()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(copy::WELCOME_TO_ORTES),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(theme.colors.muted_foreground)
                            .child(
                                copy::SETTING_UP.replace("{label}", &self.model.environment_label),
                            ),
                    )
                    .child(self.agents_section(cx))
                    .child(self.projects_section(cx));
                if self.model.show_phone() {
                    page = page.child(self.phone_section(cx));
                }
                let mut footer = div().flex().items_center().justify_between().gap_3().pt_4();
                if !agent_ready {
                    footer = footer.child(
                        Button::new("welcome-start-without")
                            .label(copy::START_WITHOUT_AGENT)
                            .variant(ButtonVariant::GhostMuted)
                            .size(ButtonSize::Sm)
                            .disabled(self.model.importing),
                    );
                }
                let mut right = div().flex().items_center().gap_3();
                if !agent_ready {
                    right = right.child(
                        div()
                            .text_xs()
                            .text_color(theme.colors.muted_foreground)
                            .child(copy::SET_UP_ONE_AGENT),
                    );
                }
                right = right.child(
                    Button::new("welcome-start")
                        .label(start_label)
                        .variant(ButtonVariant::Default)
                        .size(ButtonSize::Sm)
                        .disabled(
                            (!agent_ready
                                && self.model.scan.candidates.is_empty()
                                && !self.model.history_import_enabled)
                                || self.model.importing,
                        )
                        .on_click(cx.listener(
                            |this: &mut Self, _: &ClickEvent, _: &mut Window, cx| {
                                let _ = this.model.start(&this.on_command.clone());
                                cx.notify();
                            },
                        )),
                );
                footer = footer.child(right);
                page.child(footer).into_any_element()
            }
        };
        div()
            .id("welcome-screen")
            .size_full()
            .bg(theme.colors.background)
            .text_color(theme.colors.foreground)
            .text_size(theme.typography.interface_size)
            .flex()
            .justify_center()
            .p_6()
            .child(div().w_full().max_w(px(820.)).child(content))
    }
}

pub fn open_screen(
    cx: &mut App,
    theme: Theme,
    model: WelcomeModel,
    on_command: OnWelcomeCommand,
) -> Task<Result<(AnyWindowHandle, Entity<WelcomeScreen>)>> {
    gpui_kit::open_window(WindowOptions::default(), cx, move |_, cx| {
        let theme = theme.clone();
        crate::theme::apply_to_gpui_kit(&theme, cx);
        let model = model.clone();
        let on_command = Arc::clone(&on_command);
        cx.new(move |_| WelcomeScreen::new(theme, model, on_command))
    })
}

/// The screen is written against recorded data. It opens the web app until it reads the server.
pub const SCREEN_ID: &str = "U4";
pub const IMPLEMENTED: bool = false;

pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut gpui_kit::Window,
    cx: &mut gpui_kit::Context<crate::shell::Shell>,
) -> gpui_kit::AnyElement {
    crate::shell::render_placeholder(shell, window, cx)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "tests.rs"]
mod tests;
