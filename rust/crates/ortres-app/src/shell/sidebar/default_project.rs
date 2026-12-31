//! The project "New thread" opens while a default thread environment is set
//! (`resolveDefaultProjectRef` of `useHandleNewThread.ts`).

use ortres_client::store::Row;
use ortres_client::thread_sort::{SidebarThreadSortOrder, get_thread_sort_timestamp};

use super::{actions::encode, model};
use crate::live::EnvironmentView;

/// The new-thread path on `preferred`: the project last worked in where it is on that machine,
/// else that machine's first. `None` where it has no project, so the usual choice stays.
pub(crate) fn new_thread_path(environments: &[EnvironmentView], preferred: &str) -> Option<String> {
    let open = |row: &&Row| row.str("archivedAt").is_none();
    let snapshots = || {
        environments.iter().filter_map(|environment| {
            let snapshot = environment.shell.as_ref()?.snapshot.as_ref()?;
            Some((environment.id.as_str(), snapshot))
        })
    };
    let (_, there) = snapshots().find(|(id, _)| *id == preferred)?;
    let last = snapshots()
        .flat_map(|(_, snapshot)| snapshot.threads.iter())
        .filter(open)
        .filter(|thread| model::is_listed(thread))
        .max_by_key(|thread| {
            let input = model::sort_input(thread);
            get_thread_sort_timestamp(&input, SidebarThreadSortOrder::UpdatedAt)
        })
        .and_then(|thread| thread.str("projectId"));
    let mut projects = there.projects.iter().filter(open);
    let project = projects
        .clone()
        .find(|project| Some(project.id()) == last)
        .or_else(|| projects.next())?;
    Some(format!(
        "/new?project={}&environment={}",
        encode(project.id()),
        encode(preferred)
    ))
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;
    use std::sync::Arc;

    use ortres_client::store::{ShellSnapshot, ShellState, ShellStatus};
    use serde_json::{Value, json};

    use super::*;

    fn environment(id: &str, projects: &[&str], threads: &[(&str, u8)]) -> EnvironmentView {
        let row = |value: Value| Row::from(value);
        let snapshot = ShellSnapshot {
            projects: projects
                .iter()
                .map(|id| row(json!({ "id": id })))
                .collect::<Vec<_>>()
                .into(),
            threads: threads
                .iter()
                .map(|(project, day)| {
                    let at = format!("2026-12-{day:02}T00:00:00.000Z");
                    row(json!({
                        "id": format!("t-{project}"), "projectId": project, "archivedAt": null,
                        "lineage": { "parentThreadId": null, "relationshipToParent": null },
                        "createdAt": at, "updatedAt": at, "latestUserMessageAt": at,
                    }))
                })
                .collect::<Vec<_>>()
                .into(),
            ..ShellSnapshot::default()
        };
        EnvironmentView {
            id: id.to_owned(),
            label: None,
            shell: Some(Arc::new(ShellState {
                snapshot: Some(snapshot),
                status: ShellStatus::Live,
                error: None,
            })),
            config: None,
            connected: true,
        }
    }

    #[test]
    fn a_new_thread_starts_on_the_default_environment() {
        let environments = [
            environment("here", &["a"], &[("a", 20)]),
            environment("there", &["b", "c"], &[("c", 10)]),
        ];
        let path = |preferred| new_thread_path(&environments, preferred);
        // The project last worked in is elsewhere, so the default machine's first one opens.
        assert_eq!(
            path("there").as_deref(),
            Some("/new?project=b&environment=there")
        );
        assert_eq!(path("gone"), None);
        let environments = [
            environment("here", &["a"], &[("a", 1)]),
            environment("there", &["b", "c"], &[("c", 10)]),
        ];
        assert_eq!(
            new_thread_path(&environments, "there").as_deref(),
            Some("/new?project=c&environment=there")
        );
    }
}
