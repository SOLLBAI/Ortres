//! Project folders: `buildProjectGroups` (`state/projectGrouping.ts`) and the sidebar's project
//! order.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use ortres_client::locale_compare::locale_compare;
use ortres_client::store::Row;
use ortres_client::thread_sort::{
    SidebarThreadSortOrder, get_thread_sort_timestamp, to_sortable_timestamp,
};
use ortres_paths::normalize_project_path_for_comparison;
use serde_json::Value;

use super::model::{self, field};

/// The key of the folder that holds the threads without a project.
pub(super) const SCRATCH: &str = "scratch";

pub(super) struct Group<'a> {
    pub(super) key: String,
    pub(super) title: String,
    pub(super) pinned: bool,
    pub(super) archived: bool,
    /// The projects of the folder, the one it opens first.
    pub(super) project_ids: Vec<String>,
    pub(super) root: String,
    pub(super) sort_ms: i64,
    pub(super) active: Vec<&'a Row>,
    pub(super) settled: Vec<&'a Row>,
}

fn identity(project: &Row) -> Option<&Value> {
    project
        .get("repositoryIdentity")
        .filter(|identity| !identity.is_null())
}

fn root(project: &Row) -> String {
    normalize_project_path_for_comparison(project.str("workspaceRoot").unwrap_or_default())
}

fn is_repository_root(project: &Row) -> bool {
    identity(project)
        .and_then(|identity| field(identity, "rootPath"))
        .is_some_and(|path| normalize_project_path_for_comparison(path) == root(project))
}

pub fn logical_key(project: &Row, separate: bool) -> String {
    if project.get("isScratch") == Some(&Value::Bool(true)) {
        return SCRATCH.to_owned();
    }
    if separate {
        return root(project);
    }
    identity(project)
        .and_then(|identity| {
            identity
                .get("origin")
                .and_then(|origin| field(origin, "canonicalKey"))
                .or_else(|| field(identity, "canonicalKey"))
        })
        .filter(|key| !key.is_empty() && !key.contains('\0'))
        .map_or_else(|| root(project), str::to_owned)
}

/// The one value all members agree on.
fn shared<'a>(values: impl Iterator<Item = Option<&'a str>>) -> Vec<&'a str> {
    let mut unique = Vec::new();
    for value in values.flatten().map(str::trim) {
        if !value.is_empty() && !unique.contains(&value) {
            unique.push(value);
        }
    }
    unique
}

fn display_name(project: &Row) -> Option<&str> {
    let identity = identity(project)?;
    match identity.get("origin").filter(|origin| !origin.is_null()) {
        Some(origin) => field(origin, "displayName").or_else(|| field(origin, "canonicalKey")),
        None => field(identity, "displayName"),
    }
}

/// `deriveProjectGroupLabel`.
fn group_label<'a>(representative: &'a Row, members: &[&'a Row]) -> &'a str {
    let titles = shared(members.iter().map(|member| member.str("title")));
    let display_names = shared(members.iter().map(|member| display_name(member)));
    let names = shared(
        members
            .iter()
            .map(|member| field(identity(member)?, "name")),
    );
    let custom = members
        .iter()
        .any(|member| member.get("hasCustomTitle") == Some(&Value::Bool(true)));
    match (&titles[..], &display_names[..], &names[..]) {
        ([title], ..) if custom || (!display_names.contains(title) && !names.contains(title)) => {
            title
        }
        (_, [name], _) | (_, _, [name]) => name,
        _ => representative.str("title").unwrap_or_default(),
    }
}

/// `sidebarProjectSortOrder`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProjectSort {
    /// By the latest user message.
    #[default]
    Activity,
    /// By when the newest thread was made.
    Created,
    /// As the server lists them.
    Manual,
}

impl ProjectSort {
    pub(super) fn read(preferences: &Value) -> Self {
        match preferences["sidebarProjectSortOrder"].as_str() {
            Some("created_at") => Self::Created,
            Some("manual") => Self::Manual,
            _ => Self::Activity,
        }
    }
}

/// Projects of one repository share a folder (`buildProjectGroups`), in the chosen order.
pub(super) fn groups<'a>(
    projects: &[Row],
    visible: &[&'a Row],
    no_project: &str,
    separate: bool,
    sort: ProjectSort,
    preferred: &HashSet<String>,
) -> (Vec<Group<'a>>, HashMap<String, usize>) {
    let mut keys = Vec::new();
    let mut members: HashMap<String, Vec<&Row>> = HashMap::new();
    for project in projects {
        let key = logical_key(project, separate);
        if !members.contains_key(&key) {
            keys.push(key.clone());
        }
        members.entry(key).or_default().push(project);
    }
    let mut group_of: HashMap<String, usize> = HashMap::new();
    let mut groups = Vec::with_capacity(keys.len());
    let mut fallback = Vec::with_capacity(keys.len());
    for (index, key) in keys.into_iter().enumerate() {
        let members = members.remove(&key).unwrap_or_default();
        // `buildProjectGroups`: the preferred machine's member first, else any.
        let lead = |wanted: &dyn Fn(&Row) -> bool| {
            let mut held = members.iter().copied().filter(|member| wanted(member));
            held.clone()
                .find(|member| is_repository_root(member))
                .or_else(|| held.next())
        };
        let Some(representative) =
            lead(&|member| preferred.contains(member.id())).or_else(|| lead(&|_| true))
        else {
            continue;
        };
        for member in &members {
            group_of.insert(member.id().to_owned(), index);
        }
        let title = if key == SCRATCH {
            no_project.to_owned()
        } else if members.len() > 1 {
            group_label(representative, &members).to_owned()
        } else {
            representative.str("title").unwrap_or_default().to_owned()
        };
        let made = representative.str("createdAt");
        let changed = match sort {
            ProjectSort::Created => made,
            _ => representative.str("updatedAt").or(made),
        };
        fallback.push(to_sortable_timestamp(changed).unwrap_or(i64::MIN));
        groups.push(Group {
            key,
            title,
            pinned: members.iter().any(|m| m.str("pinnedAt").is_some()),
            archived: members.iter().all(|m| m.str("archivedAt").is_some()),
            project_ids: std::iter::once(representative)
                .chain(
                    members
                        .iter()
                        .copied()
                        .filter(|m| m.id() != representative.id()),
                )
                .map(|member| member.id().to_owned())
                .collect(),
            root: representative
                .str("workspaceRoot")
                .unwrap_or_default()
                .to_owned(),
            sort_ms: i64::MIN,
            active: Vec::new(),
            settled: Vec::new(),
        });
    }
    let mut has_threads = vec![false; groups.len()];
    for thread in visible {
        let Some(&index) = group_of.get(thread.str("projectId").unwrap_or_default()) else {
            continue;
        };
        let order = match sort {
            ProjectSort::Created => SidebarThreadSortOrder::CreatedAt,
            _ => SidebarThreadSortOrder::UpdatedAt,
        };
        let at = get_thread_sort_timestamp(&model::sort_input(thread), order);
        has_threads[index] = true;
        groups[index].sort_ms = groups[index].sort_ms.max(at.unwrap_or(i64::MIN));
    }
    for (index, group) in groups.iter_mut().enumerate() {
        if !has_threads[index] {
            group.sort_ms = fallback[index];
        }
    }
    if sort == ProjectSort::Manual {
        // Latest sorts first, so a falling number keeps the order the server sent.
        for (at, group) in (0..).zip(&mut groups) {
            group.sort_ms = i64::MAX - at;
        }
    }
    (groups, group_of)
}

/// Pinned projects lead and archived ones trail (`pickableProjectGroups`).
pub(super) fn group_order(left: &Group<'_>, right: &Group<'_>) -> Ordering {
    let rank = |group: &Group<'_>| match (group.archived, group.pinned) {
        (true, _) => 2,
        (false, true) => 0,
        (false, false) => 1,
    };
    rank(left)
        .cmp(&rank(right))
        .then_with(|| right.sort_ms.cmp(&left.sort_ms))
        .then_with(|| locale_compare(&left.title, &right.title))
        .then_with(|| locale_compare(&left.key, &right.key))
}
