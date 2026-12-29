//! Port of `packages/source-control-azure-devops/src/server/driver.ts`.
#![allow(dead_code)]

use std::path::PathBuf;
use std::sync::Arc;

use crate::forge::source_control_azure_devops::server_azure_dev_ops_cli::normalize_default_branch::{
    AzureDevOpsCli, RunProcess, azure_cli_invocation,
};
use crate::forge::source_control_azure_devops::server_azure_dev_ops_issue_tracker as issue_tracker;
use crate::forge::source_control_azure_devops::server_azure_dev_ops_pull_request_cli::is_reviewer_name as pull_request_cli;
use crate::forge::source_control_azure_devops::server_azure_dev_ops_pull_request_cli::provider::AzureDevOpsPullRequestProvider;
use crate::forge::source_control_azure_devops::server_azure_dev_ops_source_control_provider as source_control_provider;
use crate::forge::source_control_azure_devops::shared_definition::KIND;
use crate::forge::source_control_core::server_discovery::SourceControlProviderDiscoverySpec;
use crate::forge::source_control_core::server_discovery::is_vcs_process_spawn_error::HostServices;
use crate::forge::source_control_core::server_driver::{
    SourceControlDriver, SourceControlDriverInstance, define_source_control_driver,
    with_own_services,
};
use crate::forge::source_control_core::shared_definition::SourceControlDefinition;
use crate::server_azure_cli_launcher::AzureCliInstallLocation;
use crate::server_source_control_host::SourceControlHost;

/// `AzureDevOpsCli.layer`: the one way to start `az` behind everything in an instance.
fn services(host: Arc<dyn SourceControlHost>, server: &HostServices) -> Arc<AzureDevOpsCli> {
    let run: RunProcess = Arc::new(move |input| {
        let host = Arc::clone(&host);
        Box::pin(async move { host.run(input).await })
    });
    let invocation = azure_cli_invocation(
        &server.platform,
        &server.environment,
        &|name, platform, environment| (server.resolve_executable)(name, platform, environment),
        &AzureCliInstallLocation::default_value(),
    );
    Arc::new(AzureDevOpsCli::make(run, invocation))
}

fn make_instance(
    cli: Arc<AzureDevOpsCli>,
    host: Arc<dyn SourceControlHost>,
    temp_dir: PathBuf,
) -> SourceControlDriverInstance {
    let pull_requests = Arc::new(pull_request_cli::make(Arc::clone(&cli)));
    SourceControlDriverInstance {
        source_control: Arc::new(source_control_provider::make(Arc::clone(&cli), host)),
        discovery: SourceControlProviderDiscoverySpec::Cli(source_control_provider::discovery()),
        pull_requests: Some(Arc::new(AzureDevOpsPullRequestProvider::make(
            pull_requests,
        ))),
        issues: Some(Arc::new(issue_tracker::make(cli, temp_dir))),
        fetch_media: None,
        sign_in: None,
        is_repository_starred: None,
        star_repository: None,
    }
}

/// `makeInstance` on a server of the caller's.
pub fn instance_over(
    host: Arc<dyn SourceControlHost>,
    server: &HostServices,
    temp_dir: PathBuf,
) -> SourceControlDriverInstance {
    make_instance(services(Arc::clone(&host), server), host, temp_dir)
}

/// `driver`. `definition` is Azure DevOps's entry in the definition registry.
pub fn driver(definition: SourceControlDefinition) -> SourceControlDriver {
    define_source_control_driver(SourceControlDriver {
        kind: KIND.to_owned(),
        definition,
        make: Arc::new(|given| {
            let host = Arc::clone(&given.host);
            Box::pin(with_own_services(
                move |cli| async move { make_instance(cli, given.host, std::env::temp_dir()) },
                move || async move { services(host, &HostServices::process()) },
            ))
        }),
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::Mutex;

    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;
    use crate::forge::source_control_azure_devops::server_azure_dev_ops_cli::normalize_default_branch::AzureCliInvocation;
    use crate::forge::source_control_bitbucket::server_bitbucket_api::origin_of::test_layer::TestHost;
    use crate::forge::source_control_core::server_driver::SourceControlDriverServices;
    use crate::forge::source_control_definitions::registry::built_in_source_control_definitions;
    use crate::server_source_control_host::SourceControlProcessOutput;
    use crate::server_source_control_provider::{
        GetDefaultBranchInput, SourceControlProviderContext, SourceControlProviderInfo,
    };

    const REMOTE: &str = "https://dev.azure.com/acme/Project/_git/Repo";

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
        assert_eq!(driver.kind, "azure-devops");
        assert_eq!(driver.definition.kind, "azure-devops");
        let instance = (driver.make)(SourceControlDriverServices { host: host() }).await;
        assert_eq!(instance.source_control.kind(), "azure-devops");
        assert!(
            instance
                .pull_requests
                .is_some_and(|api| api.is::<AzureDevOpsPullRequestProvider>())
        );
        assert!(instance.issues.is_some());
        let SourceControlProviderDiscoverySpec::Cli(discovery) = &instance.discovery else {
            panic!("expected a CLI");
        };
        assert_eq!(discovery.kind, "azure-devops");
    }

    #[tokio::test]
    async fn pull_requests_and_repositories_start_az_the_same_way() {
        let runs: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
        let seen = Arc::clone(&runs);
        let run: RunProcess = Arc::new(move |input| {
            seen.lock()
                .unwrap()
                .push((input.command, input.args[0].clone()));
            let answer = if input.args.iter().any(|arg| arg == "account") {
                json!({ "name": "ada@example.com", "type": "user" })
            } else {
                json!({
                    "id": "1",
                    "name": "Repo",
                    "defaultBranch": "refs/heads/trunk",
                    "remoteUrl": REMOTE,
                    "webUrl": REMOTE,
                    "sshUrl": "git@ssh.dev.azure.com:v3/acme/Project/Repo",
                    "project": { "name": "Project" },
                })
            };
            Box::pin(async move {
                Ok(SourceControlProcessOutput {
                    exit_code: json!(0),
                    stdout: answer.to_string(),
                    stderr: String::new(),
                    stdout_truncated: false,
                    stderr_truncated: false,
                    stdout_invalid_utf8: None,
                    stderr_invalid_utf8: None,
                })
            })
        });
        let invocation = AzureCliInvocation {
            command: "python".to_owned(),
            args: vec!["-X".to_owned()],
            env: None,
        };
        let instance = make_instance(
            Arc::new(AzureDevOpsCli::make(run, invocation)),
            host(),
            PathBuf::new(),
        );
        let pull_requests = instance
            .pull_requests
            .as_ref()
            .and_then(|api| api.downcast_ref::<AzureDevOpsPullRequestProvider>())
            .unwrap();
        let viewer = pull_requests.get_viewer("/repo").await;
        assert_eq!(viewer.unwrap(), "ada@example.com");
        let branch = instance
            .source_control
            .get_default_branch(GetDefaultBranchInput {
                cwd: "/repo".to_owned(),
                context: Some(SourceControlProviderContext {
                    provider: SourceControlProviderInfo {
                        kind: KIND.to_owned(),
                        name: "Azure DevOps".to_owned(),
                        base_url: "https://dev.azure.com".to_owned(),
                    },
                    remote_name: "origin".to_owned(),
                    remote_url: REMOTE.to_owned(),
                    requested_host: None,
                }),
            })
            .await;
        assert_eq!(branch.unwrap().as_deref(), Some("trunk"));
        let runs = runs.lock().unwrap();
        assert_eq!(runs.len(), 2);
        assert!(
            runs.iter()
                .all(|(command, first)| command == "python" && first == "-X")
        );
    }
}
