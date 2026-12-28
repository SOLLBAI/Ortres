//! Port of `apps/server/src/sourceControl/SourceControlDiscovery.ts`.
//!
//! The provider registry's `discover` and the login shell rescan are inputs.

use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::future::{BoxFuture, join_all};
use serde::{Serialize, Serializer};
use tokio::sync::Mutex;

use crate::forge::source_control_core::server_discovery::is_vcs_process_spawn_error::{
    HostServices, failed_probe_hint,
};
use crate::forge::source_control_core::server_discovery::{
    SourceControlProviderDiscoveryItem, detail_from_cause, first_non_empty_line,
    is_executable_on_path,
};
use crate::node_calls::NodeCallError;
use crate::server_source_control_host::{SourceControlHost, SourceControlProcessInput};

/// How long one login shell rescan serves thread views, the palette and mobile.
const PATH_REFRESH_TTL: Duration = Duration::from_secs(10);

struct VcsProbe {
    kind: &'static str,
    label: &'static str,
    executable: &'static str,
    version_args: &'static [&'static str],
    implemented: bool,
    install_hint: &'static str,
}

const VCS_PROBES: [VcsProbe; 2] = [
    VcsProbe {
        kind: "git",
        label: "Git",
        executable: "git",
        version_args: &["--version"],
        implemented: true,
        install_hint: "Install Git from https://git-scm.com/downloads or with your package manager.",
    },
    VcsProbe {
        kind: "jj",
        label: "Jujutsu",
        executable: "jj",
        version_args: &["--version"],
        implemented: false,
        install_hint: "Install Jujutsu with `brew install jj` or from https://github.com/jj-vcs/jj.",
    },
];

/// `Schema.Option` on the wire.
fn effect_option<S: Serializer>(value: &Option<String>, serializer: S) -> Result<S::Ok, S::Error> {
    match value {
        Some(value) => serde_json::json!({ "_tag": "Some", "value": value }),
        None => serde_json::json!({ "_tag": "None" }),
    }
    .serialize(serializer)
}

/// `VcsDiscoveryItem`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VcsDiscoveryItem {
    pub kind: &'static str,
    pub label: &'static str,
    pub executable: &'static str,
    pub implemented: bool,
    pub status: &'static str,
    #[serde(serialize_with = "effect_option")]
    pub version: Option<String>,
    pub install_hint: String,
    #[serde(serialize_with = "effect_option")]
    pub detail: Option<String>,
}

/// `SourceControlDiscoveryResult`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceControlDiscoveryResult {
    pub version_control_systems: Vec<VcsDiscoveryItem>,
    pub source_control_providers: Vec<SourceControlProviderDiscoveryItem>,
}

pub struct SourceControlDiscoveryServices {
    pub cwd: String,
    /// `VcsProcess.run`.
    pub process: Arc<dyn SourceControlHost>,
    /// Read per probe, so a refreshed PATH is seen.
    pub host: Arc<dyn Fn() -> HostServices + Send + Sync>,
    /// The monotonic clock the rescan window is measured on.
    pub clock: Arc<dyn Fn() -> Instant + Send + Sync>,
    /// `refreshPathFromLoginShell`, which Node runs: an error means it was not asked.
    pub refresh_path: Arc<dyn Fn() -> BoxFuture<'static, Result<(), NodeCallError>> + Send + Sync>,
    /// `SourceControlProviderRegistry.discover`.
    pub source_control_providers:
        Arc<dyn Fn() -> BoxFuture<'static, Vec<SourceControlProviderDiscoveryItem>> + Send + Sync>,
}

pub struct SourceControlDiscovery {
    services: SourceControlDiscoveryServices,
    refreshed_at: Mutex<Option<Instant>>,
}

impl SourceControlDiscovery {
    pub fn new(services: SourceControlDiscoveryServices) -> Self {
        Self {
            services,
            refreshed_at: Mutex::new(None),
        }
    }

    /// Discovery re-reads the login shell so a tool installed since launch resolves here and in
    /// every later spawn.
    async fn refresh_path(&self) -> Result<(), NodeCallError> {
        let mut refreshed_at = self.refreshed_at.lock().await;
        let now = (self.services.clock)();
        if refreshed_at.is_some_and(|at| now.duration_since(at) < PATH_REFRESH_TTL) {
            return Ok(());
        }
        (self.services.refresh_path)().await?;
        *refreshed_at = Some((self.services.clock)());
        Ok(())
    }

    async fn probe(&self, input: &VcsProbe) -> VcsDiscoveryItem {
        let item = |status, version, install_hint, detail| VcsDiscoveryItem {
            kind: input.kind,
            label: input.label,
            executable: input.executable,
            implemented: input.implemented,
            status,
            version,
            install_hint,
            detail,
        };
        let host = (self.services.host)();
        if !is_executable_on_path(&host, input.executable) {
            return item("missing", None, input.install_hint.to_owned(), None);
        }
        let version_args: Vec<String> =
            input.version_args.iter().map(|arg| (*arg).into()).collect();
        let result = self
            .services
            .process
            .run(SourceControlProcessInput {
                operation: "source-control.discovery.probe".to_owned(),
                command: input.executable.to_owned(),
                args: version_args.clone(),
                cwd: self.services.cwd.clone(),
                spawn_cwd: None,
                stdin: None,
                on_stdout_chunk: None,
                env: None,
                allow_non_zero_exit: None,
                timeout_ms: Some(5_000),
                max_output_bytes: Some(8_000),
                output_mode: None,
                append_truncation_marker: Some(true),
                classify_failure: None,
                concurrency: None,
                not_found_detail: None,
            })
            .await;
        match result {
            Ok(output) => item(
                "available",
                first_non_empty_line(&output.stdout)
                    .or_else(|| first_non_empty_line(&output.stderr)),
                input.install_hint.to_owned(),
                None,
            ),
            Err(cause) => {
                let hint = failed_probe_hint(
                    &host,
                    input.executable,
                    &version_args,
                    input.install_hint,
                    &cause,
                )
                .await;
                item("missing", None, hint, detail_from_cause(&cause))
            }
        }
    }

    pub async fn discover(&self) -> Result<SourceControlDiscoveryResult, NodeCallError> {
        self.refresh_path().await?;
        let version_control_systems =
            join_all(VCS_PROBES.iter().map(|probe| self.probe(probe))).await;
        let source_control_providers = (self.services.source_control_providers)().await;
        Ok(SourceControlDiscoveryResult {
            version_control_systems,
            source_control_providers,
        })
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::source_control::test_host::ProbeHost;
    use serde_json::{Value, json};
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn discovery(
        platform: &'static str,
        fail: fn(&str) -> Option<Value>,
    ) -> (SourceControlDiscovery, Arc<AtomicUsize>, Arc<AtomicUsize>) {
        let refreshes = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&refreshes);
        let start = Instant::now();
        let elapsed = Arc::new(AtomicUsize::new(0));
        let seconds = Arc::clone(&elapsed);
        let discovery = SourceControlDiscovery::new(SourceControlDiscoveryServices {
            clock: Arc::new(move || {
                start + Duration::from_secs(seconds.load(Ordering::SeqCst) as u64)
            }),
            cwd: "/repo".to_owned(),
            process: Arc::new(ProbeHost::versions(fail)),
            host: Arc::new(move || HostServices {
                platform: platform.to_owned(),
                architecture: "arm64".to_owned(),
                environment: HashMap::new(),
                resolve_executable: Arc::new(|command, _, _| {
                    Some(format!("/usr/local/bin/{command}"))
                }),
            }),
            refresh_path: Arc::new(move || {
                counted.fetch_add(1, Ordering::SeqCst);
                Box::pin(std::future::ready(Ok(())))
            }),
            source_control_providers: Arc::new(|| Box::pin(std::future::ready(Vec::new()))),
        });
        (discovery, refreshes, elapsed)
    }

    #[tokio::test]
    async fn reports_each_version_control_system_with_its_version() {
        let (discovery, _, _) = discovery("linux", |_| None);
        let result = discovery.discover().await.expect("discovered");
        let items: Vec<_> = result
            .version_control_systems
            .iter()
            .map(|item| (item.kind, item.status, item.version.clone()))
            .collect();
        assert_eq!(
            items,
            [
                ("git", "available", Some("git version test".to_owned())),
                ("jj", "available", Some("jj version test".to_owned())),
            ]
        );
        assert_eq!(
            serde_json::to_value(&result.version_control_systems[0]).expect("json")["version"],
            json!({ "_tag": "Some", "value": "git version test" })
        );
    }

    #[tokio::test]
    async fn explains_a_version_probe_that_failed_instead_of_advising_an_install() {
        let (discovery, _, _) = discovery("linux", |command| {
            (command == "git").then(|| {
                json!({
                    "_tag": "VcsProcessExitError",
                    "exitCode": 1,
                    "message": "broken-cli: bad install",
                })
            })
        });
        let result = discovery.discover().await.expect("discovered");
        let git = &result.version_control_systems[0];
        assert_eq!(git.status, "missing");
        assert!(!git.install_hint.contains("Install Git from"));
        assert!(
            git.install_hint
                .contains("`git --version` exited with status 1")
        );
        assert_eq!(git.detail.as_deref(), Some("broken-cli: bad install"));
    }

    #[tokio::test]
    async fn names_incompatible_executables_only_on_macos() {
        let wrong_cpu: fn(&str) -> Option<Value> =
            |_| Some(json!({ "_tag": "VcsProcessSpawnError", "cause": { "errno": -86 } }));
        for platform in ["darwin", "linux"] {
            let (discovery, _, _) = discovery(platform, wrong_cpu);
            for item in discovery
                .discover()
                .await
                .expect("discovered")
                .version_control_systems
            {
                assert_eq!(item.status, "missing");
                let advice = format!(
                    "`/usr/local/bin/{}` is built for another CPU architecture, so this arm64 machine cannot run it. Remove or replace it.",
                    item.executable
                );
                assert_eq!(item.install_hint.contains(&advice), platform == "darwin");
            }
        }
    }

    #[tokio::test]
    async fn rescans_the_login_shell_once_per_short_window() {
        let (discovery, refreshes, elapsed) = discovery("linux", |_| None);
        discovery.discover().await.expect("discovered");
        discovery.discover().await.expect("discovered");
        assert_eq!(refreshes.load(Ordering::SeqCst), 1);
        elapsed.fetch_add(PATH_REFRESH_TTL.as_secs() as usize, Ordering::SeqCst);
        discovery.discover().await.expect("discovered");
        assert_eq!(refreshes.load(Ordering::SeqCst), 2);
    }
}
