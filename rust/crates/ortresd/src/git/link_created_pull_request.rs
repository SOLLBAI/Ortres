#![allow(dead_code)]

//! Port of `apps/server/src/git/linkCreatedPullRequest.ts`.

use futures::future::BoxFuture;
use serde_json::{Value, json};

use crate::forge::source_control_core::shared_definition::http_url::SourceControlDefinitionRegistry;
use crate::project::project_enrichment_service::RepositoryIdentityResolver;
use crate::pull_request::pull_request_service::filter_options_limit::{
    host_identity, identity_of, selector_identity,
};
use crate::pull_request::pull_request_service::pull_request_merge_event::ProjectShells;
use crate::refresh_pushed_pull_requests::PushedThreads;
use crate::server_source_control_provider::RepositoryIdentity;

/// `OrchestratorV2`, whose errors are JSON here.
pub trait PullRequestThreads: PushedThreads {
    /// `dispatch`, without its result.
    fn dispatch(&self, command: Value) -> BoxFuture<'_, Result<(), Value>>;
}

pub struct CreatedPullRequestServices<'a> {
    pub threads: &'a dyn PullRequestThreads,
    pub projects: &'a dyn ProjectShells,
    pub identities: &'a dyn RepositoryIdentityResolver,
    pub definitions: &'a SourceControlDefinitionRegistry,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatedPullRequestKey {
    pub host: String,
    pub repository: String,
    pub number: u64,
    pub url: String,
}

/// `pr` is that of the `GitRunStackedActionResult`. `identity` is of the repository the action ran
/// in, which a tracked repository does not share with its project.
pub fn created_pull_request_key(
    definitions: &SourceControlDefinitionRegistry,
    pr: &Value,
    identity: Option<&RepositoryIdentity>,
) -> Option<CreatedPullRequestKey> {
    if !matches!(pr["status"].as_str(), Some("created" | "opened_existing")) {
        return None;
    }
    let number = pr["number"].as_u64()?;
    let url = pr["url"].as_str().filter(|url| !url.is_empty())?.to_owned();
    if let Some(parsed) = definitions.parse_change_request_url(&url) {
        return Some(CreatedPullRequestKey {
            host: parsed.link.host,
            repository: parsed.link.repository,
            number: parsed.link.number,
            url,
        });
    }
    let identity = identity?;
    let kind = identity.provider.as_deref()?;
    let repository = definitions.repository_selector(Some(&selector_identity(identity)))?;
    Some(CreatedPullRequestKey {
        host: definitions.change_request_host(Some(&host_identity(identity)), Some(kind))?,
        repository: repository.to_lowercase(),
        number,
        url,
    })
}

/// The input of `linkCreatedPullRequest`.
#[derive(Debug, Clone, Copy)]
pub struct CreatedPullRequest<'a> {
    pub thread_id: &'a str,
    /// Where the action ran.
    pub cwd: &'a str,
    /// `pr` of the `GitRunStackedActionResult`.
    pub pr: &'a Value,
}

/// Never fails: the git action already succeeded and its result is on its way to the client, so a
/// link that cannot be made is logged and dropped. `command_id` is asked only for a link that is
/// made.
pub async fn link_created_pull_request(
    services: CreatedPullRequestServices<'_>,
    input: CreatedPullRequest<'_>,
    command_id: impl FnOnce() -> String + Send,
) {
    if link(services, input, command_id).await.is_err() {
        tracing::warn!(
            thread_id = input.thread_id,
            "failed to link created pull request to thread"
        );
    }
}

async fn link(
    services: CreatedPullRequestServices<'_>,
    input: CreatedPullRequest<'_>,
    command_id: impl FnOnce() -> String + Send,
) -> Result<(), Value> {
    let Some(thread) = services.threads.get_thread_shell(input.thread_id).await? else {
        return Ok(());
    };
    let project_id = thread["projectId"].as_str().unwrap_or_default();
    let project = services.projects.get_shell(project_id.to_owned()).await?;
    let resolved = services.identities.resolve(input.cwd, false).await;
    let identity = match resolved.map_err(Value::String)? {
        Some(identity) => identity_of(&json!({ "repositoryIdentity": identity })),
        None => project.as_ref().and_then(identity_of),
    };
    let key = created_pull_request_key(services.definitions, input.pr, identity.as_ref());
    let Some(key) = key else { return Ok(()) };
    let command = json!({
        "type": "thread.pull-request.link",
        "commandId": command_id(),
        "threadId": input.thread_id,
        "host": key.host,
        "repository": key.repository,
        "number": key.number,
        "url": key.url,
        "source": "created",
    });
    services.threads.dispatch(command).await
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::Mutex;

    use pretty_assertions::assert_eq;

    use super::*;
    use crate::source_control::source_control_definitions::source_control_definitions;

    const PROJECT_ID: &str = "project-1";
    const THREAD_ID: &str = "thread-1";

    fn project() -> Value {
        json!({
            "id": PROJECT_ID,
            "title": "Project",
            "workspaceRoot": "/workspace/project",
            "defaultModelSelection": null,
            "scripts": [],
            "repositoryIdentity": {
                "canonicalKey": "github.acme.test/platform/api",
                "locator": {
                    "source": "git-remote",
                    "remoteName": "origin",
                    "remoteUrl": "git@github.acme.test:Platform/API.git",
                },
                "provider": "github",
                "displayName": "Platform/API",
                "owner": "Platform",
                "name": "API",
            },
            "createdAt": "2026-08-01T00:00:00.000Z",
            "updatedAt": "2026-08-01T00:00:00.000Z",
        })
    }

    struct Fakes {
        thread: Result<Option<Value>, Value>,
        dispatched: Mutex<Vec<Value>>,
        refuses: bool,
    }

    impl Default for Fakes {
        fn default() -> Self {
            Self {
                thread: Ok(Some(json!({ "id": THREAD_ID, "projectId": PROJECT_ID }))),
                dispatched: Mutex::default(),
                refuses: false,
            }
        }
    }

    impl PushedThreads for Fakes {
        fn get_thread_shell<'a>(
            &'a self,
            _: &'a str,
        ) -> BoxFuture<'a, Result<Option<Value>, Value>> {
            Box::pin(std::future::ready(self.thread.clone()))
        }
    }

    impl PullRequestThreads for Fakes {
        fn dispatch(&self, command: Value) -> BoxFuture<'_, Result<(), Value>> {
            Box::pin(async move {
                self.dispatched.lock().unwrap().push(command);
                if self.refuses {
                    return Err(json!({ "_tag": "OrchestratorDispatchError" }));
                }
                Ok(())
            })
        }
    }

    impl ProjectShells for Fakes {
        fn list_shells(
            &self,
            _: Option<Vec<String>>,
        ) -> BoxFuture<'static, Result<Vec<Value>, Value>> {
            panic!("not asked")
        }

        fn get_shell(&self, id: String) -> BoxFuture<'static, Result<Option<Value>, Value>> {
            let found = (id == PROJECT_ID).then(project);
            Box::pin(std::future::ready(Ok(found)))
        }
    }

    impl RepositoryIdentityResolver for Fakes {
        /// Only the tracked repository answers: anywhere else falls back to the project's identity.
        fn resolve<'a>(
            &'a self,
            cwd: &'a str,
            _refresh: bool,
        ) -> BoxFuture<'a, Result<Option<Value>, String>> {
            let tracked = (cwd == "/work/tracked").then(|| {
                let mut identity = project()["repositoryIdentity"].take();
                identity["canonicalKey"] = json!("github.acme.test/platform/tracked");
                identity["locator"]["remoteUrl"] =
                    json!("git@github.acme.test:Platform/Tracked.git");
                identity["displayName"] = json!("Platform/Tracked");
                identity["name"] = json!("Tracked");
                identity
            });
            Box::pin(std::future::ready(Ok(tracked)))
        }
    }

    impl Fakes {
        async fn link(&self, cwd: &str, pr: Value) -> Vec<Value> {
            let definitions = source_control_definitions().unwrap();
            let services = CreatedPullRequestServices {
                threads: self,
                projects: self,
                identities: self,
                definitions: &definitions,
            };
            let input = CreatedPullRequest {
                thread_id: THREAD_ID,
                cwd,
                pr: &pr,
            };
            let command_id = || "server:pr-created-link:test".to_owned();
            link_created_pull_request(services, input, command_id).await;
            std::mem::take(&mut *self.dispatched.lock().unwrap())
        }
    }

    fn key(pr: Value, project: Option<&Value>) -> Option<CreatedPullRequestKey> {
        let definitions = source_control_definitions().unwrap();
        created_pull_request_key(&definitions, &pr, project.and_then(identity_of).as_ref())
    }

    #[test]
    fn reads_host_and_repository_from_the_url_when_it_is_recognisable() {
        let url = "https://github.com/Other/Fork/pull/12";
        assert_eq!(
            key(
                json!({ "status": "created", "number": 12, "url": url }),
                Some(&project())
            ),
            Some(CreatedPullRequestKey {
                host: "github.com".to_owned(),
                repository: "other/fork".to_owned(),
                number: 12,
                url: url.to_owned(),
            })
        );
    }

    #[test]
    fn falls_back_to_the_projects_host_and_repository_for_an_unreadable_url() {
        let url = "https://ghe.internal/x/3";
        assert_eq!(
            key(
                json!({ "status": "opened_existing", "number": 3, "url": url }),
                Some(&project())
            ),
            Some(CreatedPullRequestKey {
                host: "github.acme.test".to_owned(),
                repository: "platform/api".to_owned(),
                number: 3,
                url: url.to_owned(),
            })
        );
        let created = json!({ "status": "created", "number": 3, "url": url });
        assert_eq!(key(created, None), None);
    }

    #[test]
    fn an_action_that_opened_no_pull_request_has_no_key() {
        let url = "https://github.com/Other/Fork/pull/12";
        for pr in [
            json!({ "status": "skipped_not_requested" }),
            json!({ "status": "skipped_not_requested", "number": 12, "url": url }),
            json!({ "status": "created", "url": url }),
            json!({ "status": "created", "number": 12 }),
            json!({ "status": "created", "number": 12, "url": "" }),
        ] {
            assert_eq!(key(pr.clone(), Some(&project())), None, "{pr}");
        }
    }

    #[tokio::test]
    async fn links_a_created_pull_request_to_the_thread_with_source_created() {
        let fakes = Fakes::default();
        let url = "https://github.com/t3tools/t3code/pull/42";
        assert_eq!(
            fakes
                .link(
                    "/work/project",
                    json!({ "status": "created", "number": 42, "url": url })
                )
                .await,
            [json!({
                "type": "thread.pull-request.link",
                "commandId": "server:pr-created-link:test",
                "threadId": THREAD_ID,
                "host": "github.com",
                "repository": "t3tools/t3code",
                "number": 42,
                "url": url,
                "source": "created",
            })]
        );
        // An unreadable URL is keyed by the repository the action ran in, not the project's.
        let unreadable =
            json!({ "status": "created", "number": 7, "url": "https://ghe.internal/x/7" });
        let linked = fakes.link("/work/tracked", unreadable.clone()).await;
        assert_eq!(linked[0]["repository"], "platform/tracked");
        let linked = fakes.link("/work/project", unreadable).await;
        assert_eq!(linked[0]["repository"], "platform/api");
    }

    #[tokio::test]
    async fn a_link_that_cannot_be_made_is_dropped() {
        let pr = json!({
            "status": "created",
            "number": 42,
            "url": "https://github.com/t3tools/t3code/pull/42",
        });
        for thread in [
            Ok(None),
            Err(json!({ "_tag": "OrchestratorProjectionError" })),
        ] {
            let fakes = Fakes {
                thread,
                ..Fakes::default()
            };
            assert_eq!(
                fakes.link("/work/project", pr.clone()).await,
                [] as [Value; 0]
            );
        }
        let refused = Fakes {
            refuses: true,
            ..Fakes::default()
        };
        assert_eq!(refused.link("/work/project", pr).await.len(), 1);
    }
}
