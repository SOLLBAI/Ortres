//! Welcome page, following `WelcomePage.tsx`, `FirstRunGate.tsx` and the onboarding logic
//! files `projectImport.logic.ts`, `providerReadiness.logic.ts`, `welcomePage.logic.ts` and
//! `firstRun.logic.ts`.

mod gate;
pub mod strings;
mod view;

use std::collections::BTreeSet;

use gpui_kit::*;

use crate::shell::Shell;

pub use gate::{COMPLETED, arrived, held, passed, recovery, watch};
pub use strings as copy;
pub use view::{Picture, recorded};

pub const RECENT_PROJECT_WINDOW_MS: i64 = 30 * 24 * 60 * 60 * 1000;
pub const DEFAULT_SELECTION_MIN_THREADS: u32 = 3;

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
    available.sort_by_key(|a| a.name.to_lowercase());
    WelcomeAgents {
        checking,
        ready_count,
        found: found.into_iter().map(|(provider, _)| provider).collect(),
        available,
    }
}

pub fn is_broken_version(provider: &ProviderInfo) -> bool {
    provider.installed && provider.compatibility.as_deref() == Some("broken")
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

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum FirstRunDecision {
    #[default]
    Pending,
    App,
    Wizard,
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
    if let Some((env, root, id)) = projects.first()
        && (!bootstrap_project_created
            || bootstrap_project_id != Some(id.as_str())
            || cwd.is_none()
            || Some(env.as_str()) != primary
            || normalize_project_path(root) != normalize_project_path(cwd.unwrap_or("")))
    {
        return false;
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

pub const SCREEN_ID: &str = "U4";
pub const IMPLEMENTED: bool = true;

pub fn render(shell: &mut Shell, window: &mut Window, cx: &mut Context<Shell>) -> AnyElement {
    let view = shell.view("main", "welcome", window, cx, view::WelcomeView::new);
    view.into_any_element()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "tests.rs"]
mod tests;
