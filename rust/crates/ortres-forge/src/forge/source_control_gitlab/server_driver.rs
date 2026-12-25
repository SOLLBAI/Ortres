//! Port of `packages/source-control-gitlab/src/server/driver.ts`.
#![allow(dead_code)]

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::forge::source_control_core::server_discovery::is_vcs_process_spawn_error::HostServices;
use crate::forge::source_control_core::server_discovery::{
    ProcessRun, SourceControlProviderDiscoverySpec,
};
use crate::forge::source_control_core::server_driver::{
    SourceControlDriver, SourceControlDriverInstance, define_source_control_driver,
    with_own_services,
};
use crate::forge::source_control_core::shared_definition::SourceControlDefinition;
use crate::forge::source_control_gitlab::server_git_lab_cli::git_lab_cli::GitLabCli;
use crate::forge::source_control_gitlab::server_git_lab_issue_tracker as issue_tracker;
use crate::forge::source_control_gitlab::server_git_lab_pull_request_cli::git_lab_unknown_label_error::GitLabPullRequestCli;
use crate::forge::source_control_gitlab::server_git_lab_pull_request_provider as pull_request_provider;
use crate::forge::source_control_gitlab::server_git_lab_source_control_provider as source_control_provider;
use crate::forge::source_control_gitlab::shared_definition::KIND;
use crate::server_source_control_host::SourceControlHost;

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX)
        })
}

/// `GitLabCli.layer`: the one way to start `glab` behind everything in an instance.
fn services(host: Arc<dyn SourceControlHost>, server: &HostServices) -> Arc<GitLabCli> {
    let run: ProcessRun = Arc::new(move |input| {
        let host = Arc::clone(&host);
        Box::pin(async move { host.run(input).await })
    });
    Arc::new(GitLabCli::layer(run, server.environment.clone()))
}

fn make_instance(
    gitlab: Arc<GitLabCli>,
    host: Arc<dyn SourceControlHost>,
) -> SourceControlDriverInstance {
    let pull_requests = Arc::new(GitLabPullRequestCli::layer(Arc::clone(&gitlab)));
    SourceControlDriverInstance {
        source_control: Arc::new(source_control_provider::make(Arc::clone(&gitlab), host)),
        discovery: SourceControlProviderDiscoverySpec::Cli(source_control_provider::discovery()),
        pull_requests: Some(Arc::new(pull_request_provider::make(
            pull_requests,
            Arc::new(now_ms),
        ))),
        issues: Some(Arc::new(issue_tracker::make(gitlab))),
        fetch_media: None,
        sign_in: None,
        is_repository_starred: None,
        star_repository: None,
    }
}

/// `driver`. `definition` is GitLab's entry in the definition registry.
pub fn driver(definition: SourceControlDefinition) -> SourceControlDriver {
    define_source_control_driver(SourceControlDriver {
        kind: KIND.to_owned(),
        definition,
        make: Arc::new(|given| {
            let host = Arc::clone(&given.host);
            Box::pin(with_own_services(
                move |gitlab| async move { make_instance(gitlab, given.host) },
                move || async move { services(host, &HostServices::process()) },
            ))
        }),
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;
    use crate::forge::source_control_bitbucket::server_bitbucket_api::origin_of::test_layer::TestHost;
    use crate::forge::source_control_core::server_driver::SourceControlDriverServices;
    use crate::forge::source_control_definitions::registry::built_in_source_control_definitions;
    use crate::forge::source_control_gitlab::server_git_lab_pull_request_provider::GitLabPullRequestProvider;
    use crate::server_source_control_host::SourceControlProcessOutput;
    use crate::server_source_control_provider::GetDefaultBranchInput;

    /// Panics on `run`.
    fn host() -> Arc<TestHost> {
        Arc::new(TestHost {
            settings: Mutex::default(),
            remote_url: String::new(),
            origin_urls: String::new(),
            local_branches: Vec::new(),
            calls: Mutex::default(),
        })
    }

    #[tokio::test]
    async fn the_driver_builds_an_instance_without_running_the_cli() {
        let definition = built_in_source_control_definitions()
            .unwrap()
            .find(KIND)
            .unwrap()
            .definition()
            .clone();
        let driver = driver(definition);
        assert_eq!(driver.kind, "gitlab");
        assert_eq!(driver.definition.kind, "gitlab");
        let instance = (driver.make)(SourceControlDriverServices { host: host() }).await;
        assert_eq!(instance.source_control.kind(), "gitlab");
        assert!(
            instance
                .pull_requests
                .is_some_and(|api| api.is::<GitLabPullRequestProvider>())
        );
        assert!(instance.issues.is_some());
        let SourceControlProviderDiscoverySpec::Cli(discovery) = &instance.discovery else {
            panic!("expected a CLI");
        };
        assert_eq!(discovery.kind, "gitlab");
    }

    #[tokio::test]
    async fn pull_requests_and_repositories_share_one_glab() {
        let commands: Arc<Mutex<Vec<String>>> = Arc::default();
        let seen = Arc::clone(&commands);
        let run: ProcessRun = Arc::new(move |input| {
            seen.lock().unwrap().push(input.command);
            Box::pin(async {
                Ok(SourceControlProcessOutput {
                    exit_code: json!(0),
                    stdout: json!({ "username": "ada", "default_branch": "trunk" }).to_string(),
                    stderr: String::new(),
                    stdout_truncated: false,
                    stderr_truncated: false,
                    stdout_invalid_utf8: None,
                    stderr_invalid_utf8: None,
                })
            })
        });
        let instance = make_instance(Arc::new(GitLabCli::layer(run, HashMap::new())), host());
        let pull_requests = instance
            .pull_requests
            .as_ref()
            .and_then(|api| api.downcast_ref::<GitLabPullRequestProvider>())
            .unwrap();
        let viewer = pull_requests.get_viewer("/repo", Some("gitlab.com")).await;
        assert_eq!(viewer.unwrap(), "ada");
        let branch = instance
            .source_control
            .get_default_branch(GetDefaultBranchInput {
                cwd: "/repo".to_owned(),
                context: None,
            })
            .await;
        assert_eq!(branch.unwrap().as_deref(), Some("trunk"));
        assert_eq!(*commands.lock().unwrap(), ["glab", "glab"]);
    }
}
