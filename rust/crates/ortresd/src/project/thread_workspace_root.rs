#![allow(dead_code)]

//! Port of `apps/server/src/project/threadWorkspaceRoot.ts`.

use super::project_service::ProjectService;
use super::scratch_thread_promotion::ThreadShells;

/// The directory a thread works in, or `None` when the thread or its project is gone, or cannot be
/// read.
pub async fn thread_workspace_root(
    threads: &dyn ThreadShells,
    projects: &ProjectService,
    thread_id: &str,
) -> Option<String> {
    let shell = threads.get_thread_shell(thread_id).await.ok()??;
    let worktree_path = shell["worktreePath"].as_str();
    if let Some(worktree_path) = worktree_path.filter(|path| !path.is_empty()) {
        return Some(worktree_path.to_owned());
    }
    let project_id = shell["projectId"].as_str().unwrap_or_default();
    let project = projects.get_by_id(project_id, false).await.ok()??;
    Some(project.workspace_root)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use futures::future::BoxFuture;
    use ortres_orchestration::event_sink::write_effect::WriteCause;
    use pretty_assertions::assert_eq;
    use serde_json::{Value, json};

    use super::super::project_service::ProjectCreateInput;
    use super::super::project_service::test_fixture::Fixture;
    use super::*;

    /// `Err` is a read that fails.
    struct Shell(Result<Option<Value>, &'static str>);

    impl ThreadShells for Shell {
        fn get_thread_shell<'a>(
            &'a self,
            _thread_id: &'a str,
        ) -> BoxFuture<'a, Result<Option<Value>, WriteCause>> {
            Box::pin(async move { self.0.clone().map_err(WriteCause::from) })
        }
    }

    fn shell(project_id: &str, worktree_path: Option<&str>) -> Shell {
        Shell(Ok(Some(
            json!({ "projectId": project_id, "worktreePath": worktree_path }),
        )))
    }

    #[tokio::test]
    async fn answers_the_worktree_else_the_project_root_else_nothing() {
        let projects = Fixture::new().service();
        projects
            .create(ProjectCreateInput {
                command_id: "create:a".to_owned(),
                project_id: "project:a".to_owned(),
                title: "A".to_owned(),
                workspace_root: "/work/a".to_owned(),
                ..Default::default()
            })
            .await
            .unwrap();
        let cases = [
            (shell("project:a", Some("/work/tree")), Some("/work/tree")),
            (shell("project:a", None), Some("/work/a")),
            (shell("project:a", Some("")), Some("/work/a")),
            (shell("project:gone", None), None),
            (Shell(Ok(None)), None),
            (Shell(Err("the database is closed")), None),
        ];

        for (threads, expected) in cases {
            let root = thread_workspace_root(&threads, &projects, "thread:a").await;
            assert_eq!(root.as_deref(), expected);
        }
    }
}
