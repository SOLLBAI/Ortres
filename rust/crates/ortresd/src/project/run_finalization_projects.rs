#![allow(dead_code)]

//! What `layerObserver` of `apps/server/src/orchestration-v2/RunFinalizationService.ts` asks of
//! `ProjectService` and `ProjectEnrichmentService`.

use std::sync::Arc;

use futures::future::BoxFuture;
use ortres_orchestration::provider_commit_batch::BoxError;
use ortres_orchestration::run_finalization_service::RunFinalizationProjects;

use crate::project::project_enrichment_service::{ProjectEnrichmentService, RepositoryIdentity};
use crate::project::project_service::ProjectService;

pub struct ProjectServices {
    pub projects: Arc<ProjectService>,
    pub enrichment: Arc<ProjectEnrichmentService>,
}

impl RunFinalizationProjects for ProjectServices {
    fn get_by_id<'a>(
        &'a self,
        project_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, BoxError>> {
        Box::pin(async move {
            match self.projects.get_by_id(project_id, false).await {
                Ok(project) => Ok(project.map(|project| project.workspace_root)),
                Err(error) => Err(Arc::new(error) as BoxError),
            }
        })
    }

    fn read_repository_identity<'a>(
        &'a self,
        workspace_root: &'a str,
    ) -> BoxFuture<'a, Option<RepositoryIdentity>> {
        Box::pin(self.enrichment.read_repository_identity(workspace_root))
    }

    fn refresh_repository_identity<'a>(&'a self, workspace_root: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(self.enrichment.refresh_repository_identity(workspace_root))
    }
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    clippy::panic,
    clippy::result_large_err,
    clippy::unwrap_used
)]
mod tests {
    //! The cases of `RunFinalizationService.test.ts` that resolve a repository's identity.

    use std::sync::atomic::{AtomicBool, Ordering};

    use futures::FutureExt;
    use ortres_orchestration::run_finalization_service::{
        CheckpointContext, RunFinalizationCaches, RunFinalizationObserver,
        RunFinalizationProjections, RunFinalizationRefreshInput, RunFinalizationVcsStatus,
        ThreadShell, layer_observer,
    };
    use ortres_store::control_reads::ProjectionStoreV2Error;
    use pretty_assertions::assert_eq;
    use serde_json::{Value, json};
    use tokio::sync::Notify;

    use super::*;
    use crate::project::project_enrichment_service::RepositoryIdentityResolver;
    use crate::project::project_service::ProjectCreateInput;
    use crate::project::project_service::test_fixture::{Fixture, Icons, git, temp_directory};
    use crate::project::repository_identity::{self, RepositoryIdentityResolverOptions};

    const PROJECT: &str = "project-identity-refresh";

    struct OnDefaultBranch;

    impl RunFinalizationCaches for OnDefaultBranch {
        fn refresh<'a>(&'a self, _cwd: &'a str) -> BoxFuture<'a, ()> {
            Box::pin(async {})
        }

        fn refresh_after_turn<'a>(&'a self, _project_id: &'a str) -> BoxFuture<'a, ()> {
            Box::pin(async {})
        }
    }

    impl RunFinalizationVcsStatus for OnDefaultBranch {
        fn refresh_local_status<'a>(
            &'a self,
            _cwd: &'a str,
        ) -> BoxFuture<'a, Result<Value, BoxError>> {
            let status = json!({
                "isRepo": true,
                "hasPrimaryRemote": true,
                "isDefaultRef": true,
                "refName": "main",
                "hasWorkingTreeChanges": false,
                "workingTree": { "files": [], "insertions": 0, "deletions": 0 },
            });
            Box::pin(async { Ok(status) })
        }

        fn refresh_pull_request_status<'a>(
            &'a self,
            _cwd: &'a str,
        ) -> BoxFuture<'a, Result<(), BoxError>> {
            panic!("the default branch has no pull request")
        }
    }

    impl RunFinalizationProjections for OnDefaultBranch {
        fn get_checkpoint_context<'a>(
            &'a self,
            _thread_id: &'a str,
        ) -> BoxFuture<'a, Result<CheckpointContext, ProjectionStoreV2Error>> {
            panic!("only a finalization reads checkpoints")
        }

        fn get_thread_shell<'a>(
            &'a self,
            _thread_id: &'a str,
        ) -> BoxFuture<'a, Result<Option<ThreadShell>, ProjectionStoreV2Error>> {
            let shell = ThreadShell {
                project_id: PROJECT.to_owned(),
                branch: Some("main".to_owned()),
                active_run_id: None,
            };
            Box::pin(async { Ok(Some(shell)) })
        }
    }

    /// `layerIdentityRefresh`, with the project at `workspace_root`.
    async fn identity_refresh(
        workspace_root: &str,
        resolver: Arc<dyn RepositoryIdentityResolver>,
    ) -> (Arc<ProjectEnrichmentService>, impl RunFinalizationObserver) {
        let fixture = Fixture::with_metadata(resolver, Arc::new(Icons(Box::new(|_| Ok(None)))));
        let projects = Arc::new(fixture.service());
        let created = projects.create(ProjectCreateInput {
            command_id: "command:project".to_owned(),
            project_id: PROJECT.to_owned(),
            title: "Project".to_owned(),
            workspace_root: workspace_root.to_owned(),
            ..Default::default()
        });
        let enrichment = Arc::clone(&fixture.deps.project_enrichment);
        // Reading the new project asks for its identity too; that answer is not the refresh's.
        let mut changes = enrichment.subscribe_changes();
        created.await.unwrap();
        assert_eq!(
            changes.take().await.unwrap().enrichment.repository_identity,
            None
        );
        let services = Arc::new(ProjectServices {
            projects,
            enrichment: Arc::clone(&enrichment),
        });
        let rest = Arc::new(OnDefaultBranch);
        let observer = layer_observer(rest.clone(), rest.clone(), rest, services);
        (enrichment, observer)
    }

    fn completed_run(workspace_root: &str) -> RunFinalizationRefreshInput {
        RunFinalizationRefreshInput {
            cwd: workspace_root.to_owned(),
            thread_id: "thread-identity-refresh".to_owned(),
            run_id: "completed-run".to_owned(),
        }
    }

    #[tokio::test]
    async fn resolves_the_identity_of_a_project_whose_remote_was_added_during_the_turn() {
        let (_folder, workspace_root) = temp_directory("t3-run-finalization-identity-test-");
        git(&workspace_root, &["init"]);
        let resolver =
            repository_identity::make(RepositoryIdentityResolverOptions::default()).unwrap();
        let (enrichment, observer) = identity_refresh(&workspace_root, Arc::new(resolver)).await;
        // A shell read before the turn caches the folder as having no repository.
        let before = enrichment.read_repository_identity(&workspace_root).await;
        assert_eq!(before, None);

        let url = "https://github.com/t3-triage/example-29929.git";
        git(&workspace_root, &["remote", "add", "origin", url]);
        let mut changes = enrichment.subscribe_changes();
        let refresh = completed_run(&workspace_root);
        observer.refresh(&refresh).await.unwrap();

        let change = changes.take().await.unwrap();
        let identity = change.enrichment.repository_identity;
        assert_eq!(
            identity.unwrap()["locator"]["remoteUrl"],
            url,
            "the project's repository identity is still null after the turn added a remote"
        );
    }

    /// Knows no repository until a refresh, which waits for `release`.
    #[derive(Default)]
    struct SlowResolver {
        release: Notify,
        remote_added: AtomicBool,
    }

    impl RepositoryIdentityResolver for SlowResolver {
        fn resolve<'a>(
            &'a self,
            _workspace_root: &'a str,
            refresh: bool,
        ) -> BoxFuture<'a, Result<Option<RepositoryIdentity>, String>> {
            Box::pin(async move {
                if refresh {
                    self.release.notified().await;
                    self.remote_added.store(true, Ordering::SeqCst);
                }
                Ok(self.remote_added.load(Ordering::SeqCst).then(|| {
                    json!({
                        "canonicalKey": "example.test/stubbed-identity",
                        "locator": {
                            "source": "git-remote",
                            "remoteName": "origin",
                            "remoteUrl": "https://example.test/stubbed-identity.git",
                        },
                    })
                }))
            })
        }
    }

    #[tokio::test]
    async fn returns_from_the_post_turn_refresh_while_the_identity_resolver_is_still_running() {
        let workspace_root = "/repo-stubbed-identity";
        let resolver = Arc::new(SlowResolver::default());
        let (enrichment, observer) =
            identity_refresh(workspace_root, Arc::clone(&resolver) as _).await;
        let before = enrichment.read_repository_identity(workspace_root).await;
        assert_eq!(before, None);
        let mut changes = enrichment.subscribe_changes();
        let refresh = completed_run(workspace_root);
        observer
            .refresh(&refresh)
            .now_or_never()
            .expect(
                "turn finalization waited on the identity resolver, blocking the thread's next turn",
            )
            .unwrap();

        resolver.release.notify_one();
        let change = changes.take().await.unwrap();
        let identity = change.enrichment.repository_identity.unwrap();
        assert_eq!(identity["canonicalKey"], "example.test/stubbed-identity");
    }
}
