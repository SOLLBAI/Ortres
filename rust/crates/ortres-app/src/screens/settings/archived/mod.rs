//! Settings → Archived, following the web panel `ArchivedThreadsPanel.tsx`.
//!
//! The screen reads only recorded snapshot data from `fixture.json`, keeps every mutation in
//! `perform_action` (one callback for unarchive/delete plus one refresh callback), and draws only
//! the rows near the current scroll position. Colours, type sizes and radii come from `Theme`
//! (F2) and controls from `crate::ui` (F3).

pub mod strings;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;

use gpui_kit::component::IconName;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::Value;

use crate::theme::Theme;
use crate::ui::{
    ButtonSize, ButtonVariant, IconButton, SettingsPageContainer, SettingsRow, SettingsSection,
    Spinner, SpinnerSize, SpinnerTone, ToastData, ToastPosition, ToastStack, ToastType,
};

pub use strings as copy;

/// The chunk size used by the web panel.
pub const ARCHIVED_ROW_CHUNK_SIZE: usize = 50;
/// Estimated height of one archived row in pixels, matching the web panel.
pub const ESTIMATED_ARCHIVED_ROW_PX: f32 = 67.0;
/// How far outside the viewport a chunk stays mounted, matching the web panel.
pub const ARCHIVED_OVERSCAN_PX: f32 = 1200.0;

/// The archived actions shown by the panel and its context menu.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ArchiveAction {
    Unarchive,
    Delete,
}

impl ArchiveAction {
    pub fn label(self) -> &'static str {
        match self {
            Self::Unarchive => copy::UNARCHIVE,
            Self::Delete => copy::DELETE,
        }
    }

    pub fn thread_label(self, title: &str) -> String {
        match self {
            Self::Unarchive => copy::UNARCHIVE_THREAD.replace("{title}", title),
            Self::Delete => copy::DELETE_THREAD.replace("{title}", title),
        }
    }

    pub fn failure_title(self) -> &'static str {
        match self {
            Self::Unarchive => copy::FAILED_TO_UNARCHIVE,
            Self::Delete => copy::FAILED_TO_DELETE,
        }
    }

    pub fn destructive(self) -> bool {
        matches!(self, Self::Delete)
    }
}

/// The normalized result of one archive command. The web helpers
/// `isAtomCommandInterrupted`, `settlePromise` and `squashAtomCommandFailure` are not present in
/// `rust/crates/ortres-client` or `rust/crates/ortres-types`; the screen receives their normalized
/// outcome through this callback instead of copying them.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum ActionOutcome {
    Success,
    Failure(String),
    Interrupted,
}

pub type OnArchiveAction =
    Arc<dyn Fn(&ArchivedThread, ArchiveAction) -> ActionOutcome + Send + Sync>;
pub type OnRefresh = Arc<dyn Fn() + Send + Sync>;

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum ScopeKind {
    #[default]
    All,
    Project,
    Checkout,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScopeMember {
    pub environment_id: String,
    pub id: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettingsScope {
    pub kind: ScopeKind,
    pub members: Vec<ScopeMember>,
    pub environment_ids: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScopeEnvironment {
    pub environment_id: String,
    pub label: String,
    pub display_url: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectRef {
    pub environment_id: String,
    pub project_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogicalProjectGroup {
    pub project_key: String,
    pub display_name: String,
    pub member_project_refs: Vec<ProjectRef>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArchivedProject {
    pub id: String,
    pub title: String,
    pub environment_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapshotThread {
    pub id: String,
    pub project_id: String,
    pub title: String,
    pub archived_at: Option<String>,
    pub created_at: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ArchivedSnapshot {
    pub projects: Vec<SnapshotProject>,
    pub threads: Vec<SnapshotThread>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapshotProject {
    pub id: String,
    pub title: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArchivedSnapshotEntry {
    pub environment_id: String,
    pub snapshot: ArchivedSnapshot,
}

/// A thread presented by its snapshot. `presentThreadShell` is not available in
/// `rust/crates/ortres-client` or `rust/crates/ortres-types` (the desktop sidebar has its own
/// copy); the fixture therefore carries the presented fields the panel reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArchivedThread {
    pub id: String,
    pub project_id: String,
    pub environment_id: String,
    pub title: String,
    pub archived_at: Option<String>,
    pub created_at: String,
    pub environment_label: String,
}

impl ArchivedThread {
    pub fn scoped_key(&self) -> String {
        format!("{}:{}", self.environment_id, self.id)
    }

    pub fn archived_timestamp(&self) -> &str {
        self.archived_at.as_deref().unwrap_or(&self.created_at)
    }

    pub fn description(&self, has_multiple_environments: bool, now_ms: u64) -> String {
        let archived = relative_label(self.archived_timestamp(), now_ms).unwrap_or_default();
        let created = relative_label(&self.created_at, now_ms).unwrap_or_default();
        let prefix = if has_multiple_environments {
            format!("{} · ", self.environment_label)
        } else {
            String::new()
        };
        format!(
            "{prefix}{} {archived} · {} {created}",
            copy::ARCHIVED,
            copy::CREATED
        )
    }
}

/// One project's archived rows, ready to draw.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArchivedGroup {
    pub key: String,
    pub project: ArchivedProject,
    pub title: String,
    pub threads: Vec<ArchivedThread>,
    pub first_row: usize,
}

/// The visible state the panel presents.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ArchivedViewState {
    Loading,
    Empty,
    Failed,
    NoPermission,
    Disconnected,
    Ready,
}

#[derive(Clone, Debug)]
pub struct ArchivedModel {
    pub scope: SettingsScope,
    pub environments: Vec<ScopeEnvironment>,
    pub project_groups: Vec<LogicalProjectGroup>,
    pub snapshots: Vec<ArchivedSnapshotEntry>,
    pub is_loading: bool,
    pub error: Option<String>,
    pub can_write: bool,
    pub can_read: bool,
    pub disconnected: bool,
    pub now_ms: u64,
    pub pending_keys: BTreeSet<String>,
    pub toasts: Vec<ToastData>,
}

impl ArchivedModel {
    pub fn from_fixture(value: &Value) -> Self {
        let scope = value
            .get("scope")
            .cloned()
            .unwrap_or_else(|| serde_json::json!({}));
        let kind = match scope.get("kind").and_then(Value::as_str) {
            Some("project") => ScopeKind::Project,
            Some("checkout") => ScopeKind::Checkout,
            _ => ScopeKind::All,
        };
        let members = scope
            .get("members")
            .and_then(Value::as_array)
            .map(|members| {
                members
                    .iter()
                    .filter_map(|member| {
                        Some(ScopeMember {
                            environment_id: member
                                .get("environmentId")
                                .and_then(Value::as_str)?
                                .to_owned(),
                            id: member.get("id").and_then(Value::as_str)?.to_owned(),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let environment_ids = scope
            .get("environmentIds")
            .and_then(Value::as_array)
            .map(|ids| {
                ids.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let environments = value
            .get("environments")
            .and_then(Value::as_array)
            .map(|environments| {
                environments
                    .iter()
                    .filter_map(|environment| {
                        Some(ScopeEnvironment {
                            environment_id: environment
                                .get("environmentId")
                                .and_then(Value::as_str)?
                                .to_owned(),
                            label: environment.get("label").and_then(Value::as_str)?.to_owned(),
                            display_url: environment
                                .get("displayUrl")
                                .and_then(Value::as_str)
                                .filter(|url| !url.is_empty())
                                .map(str::to_owned),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let project_groups = value
            .get("projectGroups")
            .and_then(Value::as_array)
            .map(|groups| {
                groups
                    .iter()
                    .filter_map(|group| {
                        let member_project_refs = group
                            .get("memberProjectRefs")
                            .and_then(Value::as_array)?
                            .iter()
                            .filter_map(|reference| {
                                Some(ProjectRef {
                                    environment_id: reference
                                        .get("environmentId")
                                        .and_then(Value::as_str)?
                                        .to_owned(),
                                    project_id: reference
                                        .get("projectId")
                                        .and_then(Value::as_str)?
                                        .to_owned(),
                                })
                            })
                            .collect();
                        Some(LogicalProjectGroup {
                            project_key: group
                                .get("projectKey")
                                .and_then(Value::as_str)?
                                .to_owned(),
                            display_name: group
                                .get("displayName")
                                .and_then(Value::as_str)?
                                .to_owned(),
                            member_project_refs,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let snapshots = value
            .get("snapshots")
            .and_then(Value::as_array)
            .map(|entries| {
                entries
                    .iter()
                    .filter_map(|entry| {
                        let environment_id = entry
                            .get("environmentId")
                            .and_then(Value::as_str)?
                            .to_owned();
                        let snapshot = entry.get("snapshot")?;
                        let projects = snapshot
                            .get("projects")
                            .and_then(Value::as_array)
                            .map(|projects| {
                                projects
                                    .iter()
                                    .filter_map(|project| {
                                        Some(SnapshotProject {
                                            id: project
                                                .get("id")
                                                .and_then(Value::as_str)?
                                                .to_owned(),
                                            title: project
                                                .get("title")
                                                .and_then(Value::as_str)?
                                                .to_owned(),
                                        })
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        let threads = snapshot
                            .get("threads")
                            .and_then(Value::as_array)
                            .map(|threads| {
                                threads
                                    .iter()
                                    .filter_map(|thread| {
                                        Some(SnapshotThread {
                                            id: thread
                                                .get("id")
                                                .and_then(Value::as_str)?
                                                .to_owned(),
                                            project_id: thread
                                                .get("projectId")
                                                .and_then(Value::as_str)?
                                                .to_owned(),
                                            title: thread
                                                .get("title")
                                                .and_then(Value::as_str)?
                                                .to_owned(),
                                            archived_at: thread
                                                .get("archivedAt")
                                                .and_then(Value::as_str)
                                                .map(str::to_owned),
                                            created_at: thread
                                                .get("createdAt")
                                                .and_then(Value::as_str)?
                                                .to_owned(),
                                        })
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        Some(ArchivedSnapshotEntry {
                            environment_id,
                            snapshot: ArchivedSnapshot { projects, threads },
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        Self {
            scope: SettingsScope {
                kind,
                members,
                environment_ids,
            },
            environments,
            project_groups,
            snapshots,
            is_loading: value
                .get("isLoading")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            error: value
                .get("error")
                .and_then(Value::as_str)
                .map(str::to_owned),
            can_write: value
                .get("canWrite")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            can_read: value
                .get("canRead")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            disconnected: value
                .get("disconnected")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            now_ms: value.get("nowMs").and_then(Value::as_u64).unwrap_or(0),
            pending_keys: BTreeSet::new(),
            toasts: Vec::new(),
        }
    }

    pub fn recorded() -> Self {
        Self::from_fixture(
            &serde_json::from_str(include_str!("fixture.json")).unwrap_or(Value::Null),
        )
    }

    pub fn view_state(&self) -> ArchivedViewState {
        if self.is_loading {
            ArchivedViewState::Loading
        } else if self.disconnected {
            ArchivedViewState::Disconnected
        } else if let Some(_) = self.error {
            ArchivedViewState::Failed
        } else if !self.can_read {
            ArchivedViewState::NoPermission
        } else if self.groups().is_empty() {
            ArchivedViewState::Empty
        } else {
            ArchivedViewState::Ready
        }
    }

    fn environment_label(&self, environment_id: &str) -> String {
        let environment = self
            .environments
            .iter()
            .find(|environment| environment.environment_id == environment_id);
        let Some(environment) = environment else {
            return environment_id.to_owned();
        };
        let labels = scope_environment_labels(environment, &self.environments);
        if labels.secondary.is_empty() {
            labels.primary
        } else {
            format!("{} ({})", labels.primary, labels.secondary)
        }
    }

    pub fn groups(&self) -> Vec<ArchivedGroup> {
        let selected_project_keys = match self.scope.kind {
            ScopeKind::Project | ScopeKind::Checkout => Some(
                self.scope
                    .members
                    .iter()
                    .map(|member| format!("{}:{}", member.environment_id, member.id))
                    .collect::<HashSet<_>>(),
            ),
            ScopeKind::All => None,
        };
        let mut projects_by_environment_and_id: Vec<(String, ArchivedProject)> = Vec::new();
        let mut project_index: HashMap<String, usize> = HashMap::new();
        for entry in &self.snapshots {
            for project in &entry.snapshot.projects {
                let physical_key = format!("{}:{}", entry.environment_id, project.id);
                if selected_project_keys
                    .as_ref()
                    .is_some_and(|keys| !keys.contains(&physical_key))
                {
                    continue;
                }
                let project = ArchivedProject {
                    id: project.id.clone(),
                    title: project.title.clone(),
                    environment_id: entry.environment_id.clone(),
                };
                project_index.insert(physical_key.clone(), projects_by_environment_and_id.len());
                projects_by_environment_and_id.push((physical_key, project));
            }
        }
        let environment_labels: HashMap<String, String> = self
            .environments
            .iter()
            .map(|environment| {
                (
                    environment.environment_id.clone(),
                    self.environment_label(&environment.environment_id),
                )
            })
            .collect();
        let threads: Vec<ArchivedThread> = self
            .snapshots
            .iter()
            .flat_map(|entry| {
                entry.snapshot.threads.iter().map(|thread| ArchivedThread {
                    id: thread.id.clone(),
                    project_id: thread.project_id.clone(),
                    environment_id: entry.environment_id.clone(),
                    title: thread.title.clone(),
                    archived_at: thread.archived_at.clone(),
                    created_at: thread.created_at.clone(),
                    environment_label: environment_labels
                        .get(&entry.environment_id)
                        .cloned()
                        .unwrap_or_else(|| entry.environment_id.clone()),
                })
            })
            .collect();
        let has_multiple_environments = threads
            .iter()
            .filter(|thread| {
                project_index
                    .contains_key(&format!("{}:{}", thread.environment_id, thread.project_id))
            })
            .map(|thread| thread.environment_id.as_str())
            .collect::<HashSet<_>>()
            .len()
            > 1;
        let logical_groups_by_project_key: HashMap<String, &LogicalProjectGroup> = self
            .project_groups
            .iter()
            .flat_map(|group| {
                group.member_project_refs.iter().map(move |member| {
                    (
                        format!("{}:{}", member.environment_id, member.project_id),
                        group,
                    )
                })
            })
            .collect();
        let mut groups: Vec<ArchivedGroup> = Vec::new();
        let mut group_index: HashMap<String, usize> = HashMap::new();
        for (physical_project_key, project) in &projects_by_environment_and_id {
            let project_threads: Vec<ArchivedThread> = threads
                .iter()
                .filter(|thread| {
                    thread.project_id == project.id
                        && thread.environment_id == project.environment_id
                })
                .cloned()
                .collect();
            if project_threads.is_empty() {
                continue;
            }
            let logical_group = if has_multiple_environments {
                logical_groups_by_project_key
                    .get(physical_project_key)
                    .copied()
            } else {
                None
            };
            let group_key = logical_group
                .map(|group| group.project_key.clone())
                .unwrap_or_else(|| physical_project_key.clone());
            let title = logical_group
                .map(|group| group.display_name.clone())
                .unwrap_or_else(|| project.title.clone());
            if let Some(index) = group_index.get(&group_key).copied() {
                groups[index].threads.extend(project_threads);
            } else {
                group_index.insert(group_key.clone(), groups.len());
                groups.push(ArchivedGroup {
                    key: group_key,
                    project: project.clone(),
                    title,
                    threads: project_threads,
                    first_row: 0,
                });
            }
        }
        let mut first_row = 0;
        for group in &mut groups {
            group.threads.sort_by(|left, right| {
                let left_key = left.archived_at.as_deref().unwrap_or(&left.created_at);
                let right_key = right.archived_at.as_deref().unwrap_or(&right.created_at);
                right_key.cmp(left_key).then_with(|| right.id.cmp(&left.id))
            });
            group.first_row = first_row;
            first_row += group.threads.len();
        }
        groups
    }

    pub fn total_rows(&self) -> usize {
        self.groups().iter().map(|group| group.threads.len()).sum()
    }

    pub fn is_pending(&self, thread: &ArchivedThread) -> bool {
        self.pending_keys.contains(&thread.scoped_key())
    }

    pub fn context_menu_items() -> Vec<(&'static str, ArchiveAction, bool)> {
        vec![
            (copy::UNARCHIVE, ArchiveAction::Unarchive, false),
            (copy::DELETE, ArchiveAction::Delete, true),
        ]
    }

    fn push_failure(&mut self, title: &str, error: &str) {
        let id = format!("archived-toast-{}", self.toasts.len());
        let description = if error.is_empty() {
            copy::AN_ERROR_OCCURRED.to_owned()
        } else {
            error.to_owned()
        };
        self.toasts.push(
            ToastData::new(id, title.to_owned())
                .type_(ToastType::Error)
                .description(description),
        );
    }

    /// The one action path: pending guard, callback, refresh on success, failure toast, and
    /// pending cleanup in every outcome.
    pub fn perform_action(
        &mut self,
        thread: &ArchivedThread,
        action: ArchiveAction,
        on_action: &OnArchiveAction,
        on_refresh: &OnRefresh,
    ) {
        if !self.can_write {
            return;
        }
        let key = thread.scoped_key();
        if self.pending_keys.contains(&key) {
            return;
        }
        self.pending_keys.insert(key.clone());
        let outcome = on_action(thread, action);
        match outcome {
            ActionOutcome::Success => on_refresh(),
            ActionOutcome::Failure(error) => self.push_failure(action.failure_title(), &error),
            ActionOutcome::Interrupted => {}
        }
        self.pending_keys.remove(&key);
    }

    pub fn report_context_failure(&mut self, error: &str) {
        self.push_failure(copy::ARCHIVED_THREAD_ACTION_FAILED, error);
    }
}

/// Port of `settingsScopeEnvironmentLabels` from `settingsScopeAxis.ts`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnvironmentLabels {
    pub primary: String,
    pub secondary: String,
}

pub fn scope_environment_labels(
    environment: &ScopeEnvironment,
    environments: &[ScopeEnvironment],
) -> EnvironmentLabels {
    let duplicates: Vec<&ScopeEnvironment> = environments
        .iter()
        .filter(|other| {
            other.environment_id != environment.environment_id && other.label == environment.label
        })
        .collect();
    let address = environment_address(environment);
    let secondary = if duplicates
        .iter()
        .any(|other| environment_address(other) == address)
    {
        environment
            .display_url
            .clone()
            .unwrap_or_else(|| environment.environment_id.clone())
    } else {
        address
    };
    EnvironmentLabels {
        primary: environment.label.clone(),
        secondary: if duplicates.is_empty() {
            String::new()
        } else {
            secondary
        },
    }
}

fn environment_address(environment: &ScopeEnvironment) -> String {
    let Some(url) = environment.display_url.as_deref() else {
        return environment.environment_id.clone();
    };
    let rest = url.split_once("://").map(|(_, rest)| rest).unwrap_or(url);
    let authority = rest.split('/').next().unwrap_or(rest);
    let authority = authority.rsplit('@').next().unwrap_or(authority);
    if authority.is_empty() {
        url.to_owned()
    } else {
        authority.to_owned()
    }
}

/// Rows near the viewport, with the same 1200px overscan as the web panel.
pub fn visible_row_range(scroll_top: f32, viewport_height: f32, total_rows: usize) -> Range<usize> {
    if total_rows == 0 {
        return 0..0;
    }
    let top = (scroll_top - ARCHIVED_OVERSCAN_PX).max(0.0);
    let bottom = (scroll_top + viewport_height + ARCHIVED_OVERSCAN_PX).max(0.0);
    let first = ((top / ESTIMATED_ARCHIVED_ROW_PX).floor() as usize).min(total_rows);
    let last = ((bottom / ESTIMATED_ARCHIVED_ROW_PX).ceil() as usize).min(total_rows);
    if last <= first {
        first..first
    } else {
        first..last
    }
}

/// Parse the UTC ISO timestamps in the recorded fixture.
pub fn parse_iso_millis(iso: &str) -> Option<u64> {
    let (date, time) = iso.strip_suffix('Z')?.split_once('T')?;
    let mut date_parts = date.split('-');
    let year: i64 = date_parts.next()?.parse().ok()?;
    let month: i64 = date_parts.next()?.parse().ok()?;
    let day: i64 = date_parts.next()?.parse().ok()?;
    let mut time_parts = time.split(':');
    let hour: i64 = time_parts.next()?.parse().ok()?;
    let minute: i64 = time_parts.next()?.parse().ok()?;
    let seconds_part = time_parts.next()?;
    let seconds: i64 = seconds_part.split('.').next()?.parse().ok()?;
    let millis: i64 = seconds_part
        .split_once('.')
        .map(|(_, fraction)| {
            let digits: String = fraction.chars().take(3).collect();
            format!("{digits:0<3}").parse::<i64>().unwrap_or(0)
        })
        .unwrap_or(0);
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&minute)
        || !(0..=59).contains(&seconds)
    {
        return None;
    }
    let days = days_from_civil(year, month, day);
    let total_ms =
        days * 86_400_000 + hour * 3_600_000 + minute * 60_000 + seconds * 1_000 + millis;
    u64::try_from(total_ms).ok()
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = year - i64::from(month <= 2);
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let month_index = month + if month > 2 { -3 } else { 9 };
    let day_of_year = (153 * month_index + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

pub fn relative_label(timestamp: &str, now_ms: u64) -> Option<String> {
    let then = parse_iso_millis(timestamp)?;
    let elapsed = now_ms.saturating_sub(then);
    let seconds = elapsed / 1_000;
    if seconds < 60 {
        return Some(copy::JUST_NOW.to_owned());
    }
    let minutes = seconds / 60;
    if minutes < 60 {
        return Some(copy::MINUTES_AGO.replace("{count}", &minutes.to_string()));
    }
    let hours = minutes / 60;
    if hours < 24 {
        return Some(copy::HOURS_AGO.replace("{count}", &hours.to_string()));
    }
    let days = hours / 24;
    Some(copy::DAYS_AGO.replace("{count}", &days.to_string()))
}

pub struct ArchivedScreen {
    theme: Theme,
    model: ArchivedModel,
    on_action: OnArchiveAction,
    on_refresh: OnRefresh,
    scroll_top: f32,
    viewport_height: f32,
}

impl ArchivedScreen {
    pub fn new(
        theme: Theme,
        model: ArchivedModel,
        on_action: OnArchiveAction,
        on_refresh: OnRefresh,
    ) -> Self {
        Self {
            theme,
            model,
            on_action,
            on_refresh,
            scroll_top: 0.0,
            viewport_height: 720.0,
        }
    }

    pub fn model(&self) -> &ArchivedModel {
        &self.model
    }

    pub fn scroll_top(&self) -> f32 {
        self.scroll_top
    }

    pub fn scroll_to(&mut self, scroll_top: f32) {
        self.scroll_top = scroll_top.max(0.0);
    }

    pub fn scroll_by(&mut self, delta: f32) {
        self.scroll_top = (self.scroll_top + delta).max(0.0);
    }

    pub fn page_down(&mut self) {
        self.scroll_by(self.viewport_height * 0.9);
    }

    pub fn page_up(&mut self) {
        self.scroll_by(-self.viewport_height * 0.9);
    }

    pub fn home(&mut self) {
        self.scroll_to(0.0);
    }

    pub fn end(&mut self) {
        let max_scroll = (self.model.total_rows() as f32 * ESTIMATED_ARCHIVED_ROW_PX
            - self.viewport_height)
            .max(0.0);
        self.scroll_to(max_scroll);
    }

    pub fn visible_range(&self) -> Range<usize> {
        visible_row_range(
            self.scroll_top,
            self.viewport_height,
            self.model.total_rows(),
        )
    }

    fn act(&mut self, thread: ArchivedThread, action: ArchiveAction, cx: &mut Context<Self>) {
        self.model
            .perform_action(&thread, action, &self.on_action, &self.on_refresh);
        cx.notify();
    }

    fn action_button(
        &self,
        thread: &ArchivedThread,
        action: ArchiveAction,
        cx: &mut Context<Self>,
    ) -> IconButton {
        let key = thread.scoped_key();
        let pending = self.model.is_pending(thread);
        let disabled = pending || !self.model.can_write;
        let icon = match action {
            ArchiveAction::Unarchive => IconName::Undo,
            ArchiveAction::Delete => IconName::Delete,
        };
        let variant = if action.destructive() {
            ButtonVariant::DestructiveOutline
        } else {
            ButtonVariant::Outline
        };
        let thread_for_click = thread.clone();
        IconButton::new(format!("archived-{action:?}-{key}"), icon)
            .label(action.thread_label(&thread.title))
            .tooltip(action.label())
            .variant(variant)
            .size(ButtonSize::IconSm)
            .disabled(disabled)
            .on_click(
                cx.listener(move |this: &mut Self, _: &ClickEvent, _: &mut Window, cx| {
                    this.act(thread_for_click.clone(), action, cx);
                }),
            )
    }
}

impl Render for ArchivedScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme.clone();
        let state = self.model.view_state();
        let mut page = SettingsPageContainer::new("settings-archived-page");

        if state == ArchivedViewState::Ready {
            let groups = self.model.groups();
            let range = visible_row_range(
                self.scroll_top,
                self.viewport_height,
                groups.iter().map(|group| group.threads.len()).sum(),
            );
            let has_multiple_environments = groups
                .iter()
                .flat_map(|group| group.threads.iter())
                .map(|thread| thread.environment_id.as_str())
                .collect::<HashSet<_>>()
                .len()
                > 1;
            for (index, group) in groups.iter().enumerate() {
                let mut section = SettingsSection::new(
                    if index == 0 {
                        copy::ARCHIVE_SEARCH_TARGET.to_owned()
                    } else {
                        format!("archived-{}", group.key)
                    },
                    group.title.clone(),
                )
                .icon(IconName::Folder);
                let mut rows_in_section = 0usize;
                for (offset, thread) in group.threads.iter().enumerate() {
                    let row_index = group.first_row + offset;
                    if !range.contains(&row_index) {
                        continue;
                    }
                    rows_in_section += 1;
                    let control = div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(self.action_button(thread, ArchiveAction::Unarchive, cx))
                        .child(self.action_button(thread, ArchiveAction::Delete, cx));
                    let row = SettingsRow::new(
                        format!("archived-row-{}:{}", thread.environment_id, thread.id),
                        thread.title.clone(),
                    )
                    .description(thread.description(has_multiple_environments, self.model.now_ms))
                    .control(control);
                    section = section.child(row);
                }
                if rows_in_section > 0 {
                    page = page.child(section);
                }
            }
        } else {
            let (title, description, loading) = match state {
                ArchivedViewState::Loading => (
                    copy::LOADING_ARCHIVED_THREADS,
                    copy::CHECKING_CONNECTED_ENVIRONMENTS.to_owned(),
                    true,
                ),
                ArchivedViewState::Empty => (
                    copy::NO_ARCHIVED_THREADS,
                    copy::ARCHIVED_THREADS_APPEAR_HERE.to_owned(),
                    false,
                ),
                ArchivedViewState::Failed
                | ArchivedViewState::NoPermission
                | ArchivedViewState::Disconnected => (
                    copy::COULD_NOT_LOAD_ARCHIVED_THREADS,
                    self.model
                        .error
                        .clone()
                        .unwrap_or_else(|| copy::ARCHIVED_THREADS_APPEAR_HERE.to_owned()),
                    false,
                ),
                ArchivedViewState::Ready => unreachable!(),
            };
            let mut row = SettingsRow::new("archived-state-row", title);
            row = row.description(description);
            if loading {
                row = row.control(
                    Spinner::new("archived-loading")
                        .size(SpinnerSize::Sm)
                        .tone(SpinnerTone::Muted),
                );
            }
            let section = SettingsSection::new(copy::ARCHIVE_SEARCH_TARGET, copy::ARCHIVED_THREADS)
                .icon(IconName::Folder)
                .child(row);
            page = page.child(section);
        }

        let mut root = div()
            .id("settings-archived")
            .size_full()
            .bg(theme.colors.background)
            .text_color(theme.colors.foreground)
            .text_size(theme.typography.interface_size)
            .child(
                div()
                    .max_w(px(760.0))
                    .mx_auto()
                    .p_8()
                    .flex()
                    .flex_col()
                    .gap_6()
                    .child(page),
            );
        if !self.model.toasts.is_empty() {
            let mut stack = ToastStack::new("archived-toasts", ToastPosition::BottomRight);
            for toast in &self.model.toasts {
                stack = stack.toast(toast.clone());
            }
            root = root.child(stack);
        }
        root
    }
}

/// Opens a window showing the recorded Settings → Archived screen.
pub fn open_screen(
    cx: &mut App,
    theme: Theme,
    model: ArchivedModel,
    on_action: OnArchiveAction,
    on_refresh: OnRefresh,
) -> Task<Result<(AnyWindowHandle, Entity<ArchivedScreen>)>> {
    gpui_kit::open_window(WindowOptions::default(), cx, move |_, cx| {
        let theme = theme.clone();
        crate::theme::apply_to_gpui_kit(&theme, cx);
        let model = model.clone();
        let on_action = Arc::clone(&on_action);
        let on_refresh = Arc::clone(&on_refresh);
        cx.new(move |_| ArchivedScreen::new(theme, model, on_action, on_refresh))
    })
}

/// The screen is written against recorded data. It opens the web app until it reads the server.
pub const SCREEN_ID: &str = "S8";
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
