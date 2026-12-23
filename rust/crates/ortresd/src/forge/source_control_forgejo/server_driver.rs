//! Port of `packages/source-control-forgejo/src/server/driver.ts`.
//!
//! `SourceControlDriver` in `source_control_core::server_driver` still carries its services as
//! JSON, which cannot hold these, so an instance is typed here.
#![allow(dead_code)]

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::forge::source_control_forgejo::server_forgejo_cli::{ForgejoCli, ForgejoKeysConfig};
use crate::forge::source_control_forgejo::server_forgejo_issue_tracker::{Api, ForgejoIssueTracker};
use crate::forge::source_control_forgejo::server_forgejo_pull_request_provider::ForgejoPullRequestProvider;
use crate::forge::source_control_forgejo::server_forgejo_source_control_provider::unfiltered_pulls_max_age_ms::{
    self as source_control_provider, ForgejoCliService, ForgejoSourceControlProvider,
    LiveForgejoCli,
};
use crate::forge::source_control_forgejo::server_forgejo_source_control_provider::{GetAccount, cli_list_logins, make_discovery};
use crate::forge::source_control_core::server_discovery::is_vcs_process_spawn_error::HostServices;
use crate::forge::source_control_core::server_discovery::{
    ProcessRun, SourceControlProviderDiscoverySpec,
};
use crate::server_source_control_host::SourceControlHost;

/// What `makeInstance` builds.
pub struct ForgejoDriverInstance {
    pub source_control: ForgejoSourceControlProvider,
    pub discovery: SourceControlProviderDiscoverySpec,
    pub pull_requests: ForgejoPullRequestProvider,
    pub issues: ForgejoIssueTracker,
}

/// `services`: the one CLI, with its one authentication lock, behind everything in an instance.
fn services(host: Arc<dyn SourceControlHost>, keys_config: ForgejoKeysConfig) -> LiveForgejoCli {
    LiveForgejoCli {
        cli: Arc::new(ForgejoCli::make(host, keys_config)),
        auth_lock: Arc::default(),
    }
}

fn make_instance(
    services: LiveForgejoCli,
    host: Arc<dyn SourceControlHost>,
    discovery_host: Arc<HostServices>,
) -> ForgejoDriverInstance {
    let home_directory = services.cli.home.clone();
    let list_logins = cli_list_logins(Arc::clone(&services.cli));
    let (cli, auth_lock) = (Arc::clone(&services.cli), Arc::clone(&services.auth_lock));
    let get_account: GetAccount = Arc::new(move |cwd, base_url| {
        let (cli, auth_lock) = (Arc::clone(&cli), Arc::clone(&auth_lock));
        Box::pin(async move {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.as_millis());
            cli.get_account(&cwd, &base_url, &auth_lock, now).await
        })
    });
    let runner = Arc::clone(&host);
    let process: ProcessRun = Arc::new(move |input| {
        let runner = Arc::clone(&runner);
        Box::pin(async move { runner.run(input).await })
    });
    let services = Arc::new(services);
    let caller = Arc::clone(&services);
    let api: Api = Arc::new(move |input| caller.api(input, None));
    ForgejoDriverInstance {
        source_control: source_control_provider::make(services, host),
        discovery: make_discovery(
            Some(list_logins),
            Some(get_account),
            process,
            discovery_host,
            home_directory,
        ),
        pull_requests: ForgejoPullRequestProvider::make(Arc::clone(&api)),
        issues: ForgejoIssueTracker::make(api),
    }
}

/// `driver.make`. The driver's kind and definition are `shared_definition`'s.
pub fn make(
    host: Arc<dyn SourceControlHost>,
    keys_config: ForgejoKeysConfig,
    discovery_host: Arc<HostServices>,
) -> ForgejoDriverInstance {
    let own = services(Arc::clone(&host), keys_config);
    make_instance(own, host, discovery_host)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::Mutex;

    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;
    use crate::forge::source_control_forgejo::server_forgejo_source_control_provider::unfiltered_pulls_max_age_ms::tests::{
        ProcessHost, live_cli, output,
    };
    use crate::server_source_control_host::{
        SourceControlProcessInput, SourceControlProcessOutput,
    };
    use crate::server_source_control_provider::{GetDefaultBranchInput, SourceControlProvider};

    fn answer(input: &SourceControlProcessInput) -> SourceControlProcessOutput {
        match (input.command.as_str(), input.args[0].as_str()) {
            ("git", _) if input.args[1] == "-v" => {
                output("origin\thttp://forgejo.local:3000/maria/project.git (fetch)\n")
            }
            ("git", _) => output("http://forgejo.local:3000/maria/project.git\n"),
            ("gt", "auth") => output(
                json!([{
                    "host": "http://forgejo.local:3000",
                    "user": "maria",
                    "active": true,
                    "credential_available": true,
                }])
                .to_string(),
            ),
            ("gt", "api") => {
                let body = if input.args.last().unwrap().ends_with("user") {
                    json!({ "id": 1, "login": "maria" })
                } else {
                    json!({
                        "full_name": "maria/project",
                        "clone_url": "http://forgejo.local:3000/maria/project.git",
                        "ssh_url": "git@forgejo.local:maria/project.git",
                        "default_branch": "trunk",
                    })
                };
                SourceControlProcessOutput {
                    stderr: "HTTP/1.1 200 OK\n".to_string(),
                    ..output(body.to_string())
                }
            }
            _ => output(""),
        }
    }

    #[tokio::test]
    async fn everything_in_an_instance_reads_through_the_same_cli() {
        let folder = tempfile::tempdir().unwrap();
        let requests: Arc<Mutex<Vec<String>>> = Arc::default();
        let seen = Arc::clone(&requests);
        let services = live_cli(
            folder.path(),
            Box::new(move |input| {
                if input.args[0] == "api" {
                    seen.lock()
                        .unwrap()
                        .push(input.args.last().unwrap().clone());
                }
                answer(&input)
            }),
        );
        let instance = make_instance(
            services,
            Arc::new(ProcessHost(Box::new(|input| answer(&input)))),
            Arc::new(HostServices {
                platform: "linux".to_string(),
                architecture: "x64".to_string(),
                environment: Default::default(),
                resolve_executable: Arc::new(|_, _, _| None),
            }),
        );

        let SourceControlProviderDiscoverySpec::ManagedCli(discovery) = &instance.discovery else {
            panic!("expected a managed CLI");
        };
        assert_eq!(discovery.kind, "forgejo");
        let pull_requests = &instance.pull_requests;
        let viewer = pull_requests.get_viewer("/repo", None, None).await;
        assert_eq!(viewer.unwrap(), "maria");
        let viewer = instance
            .issues
            .get_viewer("/repo", "forgejo.local:3000")
            .await;
        assert_eq!(viewer.unwrap(), "maria");
        let branch = instance
            .source_control
            .get_default_branch(GetDefaultBranchInput {
                cwd: "/repo".to_string(),
                ..Default::default()
            })
            .await;
        assert_eq!(branch.unwrap().as_deref(), Some("trunk"));
        assert_eq!(requests.lock().unwrap().len(), 3);
    }
}
