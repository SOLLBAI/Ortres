#![allow(dead_code)]
//! Port of `packages/provider-opencode/src/server/v2/OpenCode2Service.ts`.
//! `@opencode/client`'s `Service` and the version probe's command runner are passed in.

use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

use ortres_shared::agent_scope::AgentScopeShape;
use ortres_shared::host_process;
use ortres_shared::shell::resolve_command_path::{SpawnCommandOptions, resolve_spawn_command};
use ortres_shared::shell::{
    CommandAvailabilityOptions, CommandResolutionCache, resolve_command_path,
};
use reqwest::Url;
use serde::Deserialize;

use crate::provider_opencode::server_open_code_runtime::OpenCodeRuntimeError;
use crate::provider_opencode::server_open_code_runtime_environment::ProcessEnv;
use crate::provider_opencode::server_version_probe::{RunCommandFn, probe_open_code_binary};

pub type ServiceFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// `Service` from `@opencode/client/effect/service`; `file` is the local registration.
pub trait OpenCodeService: Send + Sync {
    /// Resolves to the registered URL; with a version, only for a service running it.
    fn discover(&self, file: String, version: Option<String>) -> ServiceFuture<Option<String>>;
    /// Stops it, handing persistent terminals to the next process (`pty: "handoff"`).
    fn stop(&self, file: String) -> ServiceFuture<Result<(), String>>;
    /// An `env` entry of `None` is unset at spawn.
    fn ensure(
        &self,
        file: String,
        command: Vec<String>,
        env: ProcessEnv,
    ) -> ServiceFuture<Result<(), String>>;
}

#[derive(Deserialize)]
struct ServiceConfig {
    env: Option<HashMap<String, String>>,
}

fn decode_service_config(text: &str) -> Option<ServiceConfig> {
    serde_json::from_str(text).ok()
}

fn is_registered_service(registered_url: &str, server_url: &str) -> bool {
    let (Ok(registered), Ok(configured)) = (Url::parse(registered_url), Url::parse(server_url))
    else {
        return false;
    };
    if registered.scheme() != configured.scheme() || registered.port() != configured.port() {
        return false;
    }
    let registered = registered.host_str().unwrap_or_default();
    let configured = configured.host_str().unwrap_or_default();
    // A wildcard listener covers only its own address family's loopback; `localhost` could be either.
    registered == configured
        || (registered == "0.0.0.0" && configured == "127.0.0.1")
        || (registered == "[::]" && configured == "[::1]")
}

fn text(path: PathBuf) -> String {
    path.to_string_lossy().into_owned()
}

pub struct ReplaceOutdatedServiceInput {
    pub binary_path: String,
    pub server_url: String,
    pub environment: ProcessEnv,
}

/// Replaces the way the TUI's restart does, which hands persistent terminals to the new process.
/// `opencode service restart` shuts them down instead.
pub async fn replace_outdated_service(
    run_command: &RunCommandFn,
    service: &Arc<dyn OpenCodeService>,
    agent_scope: &dyn AgentScopeShape,
    input: ReplaceOutdatedServiceInput,
) -> Result<(), OpenCodeRuntimeError> {
    let environment: HashMap<String, String> = input
        .environment
        .iter()
        .filter_map(|(name, value)| Some((name.clone(), value.clone()?)))
        .collect();
    let probed = probe_open_code_binary(run_command, &input.binary_path, &environment)
        .await
        .map_err(|error| OpenCodeRuntimeError::new(&error.operation, error.detail))?;
    if probed.generation != "v2" {
        return Ok(());
    }

    let home = environment
        .get("HOME")
        .cloned()
        .unwrap_or_else(host_process::home_directory);
    let state_home = environment
        .get("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(&home).join(".local").join("state"));
    let file = text(state_home.join("opencode").join("service.json"));
    // `Service.incumbent` would send the local service's password to the configured URL, which may
    // be another machine. `discover` only contacts the address in the local registration.
    let Some(url) = service.discover(file.clone(), None).await else {
        return Ok(());
    };
    if !is_registered_service(&url, &input.server_url) {
        return Ok(());
    }

    // Configured variables below can change PATH, which a bare name would then resolve against.
    let options = CommandAvailabilityOptions {
        env: Some(environment.clone()),
        extend_env: None,
    };
    let Some(executable) = resolve_command_path(
        &input.binary_path,
        Some(&options),
        &mut CommandResolutionCache::new(),
    ) else {
        return Ok(());
    };
    // A scope of its own keeps the service alive when Ortres's systemd unit stops.
    let launch = agent_scope
        .wrap(
            executable,
            vec!["serve".to_string(), "--service".to_string()],
            "opencode-service".to_string(),
            None,
            Some(environment.clone()),
            Some(true),
            Some(true),
        )
        .await;
    let command = resolve_spawn_command(
        &launch.command,
        &launch.args,
        &SpawnCommandOptions {
            env: Some(environment.clone()),
            extend_env: Some(true),
            bypass_npm_shim: Some(true),
        },
    );
    // The service spawns without a shell; stopping it first would leave nothing running.
    if command.shell {
        return Ok(());
    }

    let config_directory = environment
        .get("OPENCODE_CONFIG_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            environment
                .get("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| Path::new(&home).join(".config"))
                .join("opencode")
        });
    let config = tokio::fs::read_to_string(config_directory.join("service.json"))
        .await
        .ok()
        .and_then(|config| decode_service_config(&config));
    // The CLI passes configured variables but never lets them move the registration file.
    let mut configured = config.and_then(|config| config.env).unwrap_or_default();
    configured.remove("XDG_STATE_HOME");
    let mut env: ProcessEnv = environment
        .into_iter()
        .chain(configured)
        .map(|(name, value)| (name, Some(value)))
        .collect();

    let version = Some(probed.version);
    if service.discover(file.clone(), version).await.is_some() {
        return Ok(());
    }

    // T3 Desktop's backend sets this; unset overrides the inherited value at spawn.
    env.insert("ELECTRON_RUN_AS_NODE".to_string(), None);
    let mut argv = vec![command.command];
    argv.extend(command.args);
    // `ensure` with a version would kill every new service whose version never matches the probe,
    // and being interrupted between the stop and the start would leave no service running.
    let service = Arc::clone(service);
    let failed = |cause: String| {
        OpenCodeRuntimeError::with_cause(
            "replaceOutdatedService",
            "Failed to replace the outdated OpenCode service.",
            cause,
        )
    };
    tokio::spawn(async move {
        service.stop(file.clone()).await?;
        service.ensure(file, argv, env).await
    })
    .await
    .map_err(|error| failed(error.to_string()))?
    .map_err(failed)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use ortres_shared::agent_scope::AgentScope;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Fake {
        /// Answers to `discover` without and with a version.
        replies: Mutex<(Option<String>, Option<String>)>,
        discovered: Mutex<Vec<(String, Option<String>)>>,
        stopped: Mutex<Vec<String>>,
        ensured: Mutex<Vec<(String, Vec<String>, ProcessEnv)>>,
    }

    impl OpenCodeService for Fake {
        fn discover(&self, file: String, version: Option<String>) -> ServiceFuture<Option<String>> {
            let replies = self.replies.lock().expect("replies").clone();
            let reply = if version.is_none() {
                replies.0
            } else {
                replies.1
            };
            self.discovered.lock().expect("log").push((file, version));
            Box::pin(async move { reply })
        }
        fn stop(&self, file: String) -> ServiceFuture<Result<(), String>> {
            self.stopped.lock().expect("log").push(file);
            Box::pin(async { Ok(()) })
        }
        fn ensure(
            &self,
            file: String,
            command: Vec<String>,
            env: ProcessEnv,
        ) -> ServiceFuture<Result<(), String>> {
            self.ensured.lock().expect("log").push((file, command, env));
            Box::pin(async { Ok(()) })
        }
    }

    #[tokio::test]
    async fn replaces_only_this_installs_2x_service_keeping_its_configured_env() {
        let home = tempfile::tempdir().expect("tempdir");
        let bin_directory = home.path().join("bin");
        std::fs::create_dir(&bin_directory).expect("bin");
        let binary_name = if cfg!(windows) {
            "opencode.exe"
        } else {
            "opencode"
        };
        let binary = bin_directory.join(binary_name);
        std::fs::write(&binary, "").expect("binary");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755))
                .expect("chmod");
        }
        let home_text = text(home.path().to_path_buf());
        let environment: ProcessEnv = [
            ("HOME", home_text.clone()),
            ("PATH", text(bin_directory.clone())),
            ("OPENCODE_CONFIG_DIR", home_text.clone()),
            ("ELECTRON_RUN_AS_NODE", "1".to_string()),
        ]
        .into_iter()
        .map(|(name, value)| (name.to_string(), Some(value)))
        .collect();
        std::fs::write(
            home.path().join("service.json"),
            r#"{"env":{"PATH":"/nowhere","XDG_STATE_HOME":"/elsewhere"}}"#,
        )
        .expect("config");
        let file = text(
            home.path()
                .join(".local")
                .join("state")
                .join("opencode")
                .join("service.json"),
        );
        let fake = Arc::new(Fake::default());
        let service: Arc<dyn OpenCodeService> = Arc::clone(&fake) as _;
        let run = async |binary_version: &'static str, server_url: &str| {
            let run_command: RunCommandFn =
                Arc::new(move |_, _, _| Box::pin(async move { Ok(binary_version.to_string()) }));
            replace_outdated_service(
                &run_command,
                &service,
                &AgentScope,
                ReplaceOutdatedServiceInput {
                    binary_path: "opencode".to_string(),
                    server_url: server_url.to_string(),
                    environment: environment.clone(),
                },
            )
            .await
            .expect("replace");
        };
        let replies = |unversioned: Option<&str>, versioned: Option<&str>| {
            *fake.replies.lock().expect("replies") = (
                unversioned.map(str::to_string),
                versioned.map(str::to_string),
            );
        };
        let local = "http://127.0.0.1:49374";
        let outdated = Some("http://0.0.0.0:49374");

        replies(outdated, None);
        run("opencode v1.18.32", local).await;
        assert!(fake.discovered.lock().expect("log").is_empty());

        for elsewhere in [
            "http://192.168.1.5:49374",
            "http://127.0.0.1:49999",
            "http://[::1]:49374",
            "http://localhost:49374",
        ] {
            run("opencode v2.2.5", elsewhere).await;
        }
        assert_eq!(
            fake.discovered.lock().expect("log")[0],
            (file.clone(), None)
        );
        replies(Some("http://0.0.0.0"), Some("http://0.0.0.0"));
        run("opencode v2.2.5", "https://127.0.0.1").await;
        assert!(fake.ensured.lock().expect("log").is_empty());

        replies(None, None);
        run("opencode v2.2.5", local).await;
        assert!(fake.ensured.lock().expect("log").is_empty());

        replies(outdated, outdated);
        run("opencode v2.2.5", local).await;
        assert!(fake.stopped.lock().expect("log").is_empty());

        replies(outdated, None);
        run("opencode v2.2.5", local).await;
        assert_eq!(
            *fake.stopped.lock().expect("log"),
            std::slice::from_ref(&file)
        );
        let mut expected = environment.clone();
        expected.insert("PATH".to_string(), Some("/nowhere".to_string()));
        expected.insert("ELECTRON_RUN_AS_NODE".to_string(), None);
        let ensured = fake.ensured.lock().expect("log").clone();
        assert_eq!(ensured.len(), 1);
        assert_eq!(ensured[0].0, file);
        assert_eq!(ensured[0].1[0].to_lowercase(), text(binary).to_lowercase());
        assert_eq!(ensured[0].1[1..], ["serve", "--service"]);
        assert_eq!(ensured[0].2, expected);
    }
}
