//! Home with projects is a new thread in the project last worked in, as `_chat.index.tsx` has it.

use std::cmp::Reverse;

use ortres_client::store::Row;
use ortres_client::thread_sort::{
    SidebarThreadSortOrder, get_thread_sort_timestamp, to_sortable_timestamp,
};

use super::sidebar::{self, model};
use crate::live::EnvironmentView;

/// `sortScopedProjectsForSidebar(.., "updated_at")[0]` as the new-thread path for it. The app's
/// own computer comes first in `environments`; a project elsewhere names its computer.
pub fn draft_path(environments: &[EnvironmentView]) -> Option<String> {
    let mut found = Vec::new();
    for (index, environment) in environments.iter().enumerate() {
        let shell = environment.shell.as_ref();
        let Some(snapshot) = shell.and_then(|shell| shell.snapshot.as_ref()) else {
            continue;
        };
        let open = |row: &&Row| row.str("archivedAt").is_none();
        for project in snapshot.projects.iter().filter(open) {
            let at = snapshot
                .threads
                .iter()
                .filter(open)
                .filter(|thread| model::is_listed(thread))
                .filter(|thread| thread.str("projectId") == Some(project.id()))
                .filter_map(|thread| {
                    let input = model::sort_input(thread);
                    get_thread_sort_timestamp(&input, SidebarThreadSortOrder::UpdatedAt)
                })
                .max()
                .or_else(|| {
                    let changed = project.str("updatedAt").or_else(|| project.str("createdAt"));
                    to_sortable_timestamp(changed)
                });
            let title = project.str("title").unwrap_or_default();
            let elsewhere = (index > 0).then_some(environment.id.as_str());
            found.push((Reverse(at), title, environment.id.as_str(), project.id(), elsewhere));
        }
    }
    let (.., project, elsewhere) = found.into_iter().min()?;
    let path = format!("/new?project={}", sidebar::encode(project));
    Some(match elsewhere {
        Some(environment) => format!("{path}&environment={}", sidebar::encode(environment)),
        None => path,
    })
}

#[cfg(test)]
#[path = "home_tests.rs"]
mod tests;
