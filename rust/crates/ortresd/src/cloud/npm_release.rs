//! Port of `apps/server/src/cloud/npmRelease.ts`.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant};

use futures::future::BoxFuture;
use ortres_shared::cli_release::{CLI_RELEASE_NPM_PACKAGE, npm_release_database_migration};
use ortres_shared::host_process;
use ortres_shared::shell::resolve_command_path_on;
use regex::Regex;
use serde_json::Value;
use tokio::sync::{OnceCell, Semaphore};

use crate::forge::source_control_core::server_discovery::is_vcs_process_spawn_error::HostServices;
use crate::process::node_child_process_spawner::NodeChildProcessSpawner;
use crate::process_runner::{self, ProcessRunError, ProcessRunInput, ProcessRunOutput};

const CACHE_CAPACITY: usize = 32;
const CACHE_TIME_TO_LIVE: Duration = Duration::from_secs(60);
const PUBLIC_LOOKUP_TIMEOUT: Duration = Duration::from_secs(15);

/// Contract `ServerNpmRelease`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerNpmRelease {
    pub version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub database_migration: Option<i64>,
}

/// Contract `ServerNpmReleaseError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerNpmReleaseError {
    pub reason: String,
}

impl ServerNpmReleaseError {
    fn new(reason: &str) -> Self {
        Self {
            reason: reason.to_owned(),
        }
    }
}

impl fmt::Display for ServerNpmReleaseError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "Could not check the configured npm registry: {}",
            self.reason
        )
    }
}

impl std::error::Error for ServerNpmReleaseError {}

type Lookup = Result<Option<ServerNpmRelease>, ServerNpmReleaseError>;

/// `Version`'s pattern.
static VERSION: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.-]+)?$").ok());

fn is_version(text: &str) -> bool {
    VERSION
        .as_ref()
        .is_some_and(|version| version.is_match(text))
}

/// `decodeInput`: whether `spec` is a valid `ServerNpmReleaseInput`.
pub fn is_valid_spec(spec: &str) -> bool {
    spec.len() <= 64 && (spec == "latest" || spec == "nightly" || is_version(spec))
}

/// `decodeManifest`, giving the version and the manifest. npm prints a bare version string when
/// the release has no `t3code` field.
fn decode_manifest(json: &str) -> Option<(String, Value)> {
    let decoded: Value = serde_json::from_str(json).ok()?;
    let manifest = match decoded {
        Value::Array(entries) => {
            let [manifest] = <[Value; 1]>::try_from(entries).ok()?;
            manifest.is_object().then_some(manifest)?
        }
        decoded => decoded,
    };
    let version = match &manifest {
        Value::String(version) => version,
        manifest => manifest.get("version")?.as_str()?,
    };
    is_version(version).then(|| (version.to_owned(), manifest.clone()))
}

/// `decodeError`: npm's error code.
fn decode_error(json: &str) -> Option<String> {
    let decoded: Value = serde_json::from_str(json).ok()?;
    Some(decoded.get("error")?.get("code")?.as_str()?.to_owned())
}

fn to_release(spec: &str, json: &str) -> Lookup {
    let (version, manifest) = decode_manifest(json)
        .filter(|(version, _)| spec == "latest" || spec == "nightly" || version == spec)
        .ok_or_else(|| ServerNpmReleaseError::new("npm returned invalid release metadata."))?;
    Ok(Some(ServerNpmRelease {
        version,
        database_migration: npm_release_database_migration(&manifest),
    }))
}

/// `ProcessRunner.run`.
pub type RunProcess = Arc<
    dyn Fn(ProcessRunInput) -> BoxFuture<'static, Result<ProcessRunOutput, ProcessRunError>>
        + Send
        + Sync,
>;
/// `HttpClient.get`: the status and body of a URL.
pub type HttpGet =
    Arc<dyn Fn(String) -> BoxFuture<'static, Result<(u16, String), String>> + Send + Sync>;

/// What `make` reads from its environment.
#[derive(Clone)]
pub struct NpmReleaseServices {
    pub run: RunProcess,
    pub http: HttpGet,
    /// `resolveCommandPath("npm")`.
    pub npm_path: Arc<dyn Fn() -> Option<String> + Send + Sync>,
    /// The clock that expires cached lookups.
    pub now: Arc<dyn Fn() -> Instant + Send + Sync>,
}

struct CacheEntry {
    spec: String,
    result: Arc<OnceCell<(Lookup, Instant)>>,
}

/// `NpmRelease`.
pub struct NpmRelease {
    services: NpmReleaseServices,
    public_lookup_timeout: Duration,
    // npm loads the whole package history per lookup, so a burst of specs must not spawn one each.
    npm_permits: Semaphore,
    /// Least recently used first.
    cache: Mutex<Vec<CacheEntry>>,
}

/// `make`.
pub fn make(services: NpmReleaseServices) -> NpmRelease {
    NpmRelease {
        services,
        public_lookup_timeout: PUBLIC_LOOKUP_TIMEOUT,
        npm_permits: Semaphore::new(2),
        cache: Mutex::new(Vec::new()),
    }
}

/// The server's environment, read per lookup: Node sends the `PATH` it repaired later.
fn environment() -> HashMap<String, String> {
    HostServices::process().environment
}

/// `layer`.
pub fn layer(http: reqwest::Client) -> NpmRelease {
    make(NpmReleaseServices {
        run: Arc::new(|input| {
            let environment = environment();
            let runner = process_runner::make(
                Arc::new(NodeChildProcessSpawner::default()),
                host_process::platform(),
                environment.clone(),
                None,
            );
            let input = ProcessRunInput {
                env: Some(environment),
                ..input
            };
            Box::pin(async move { runner.run(input).await })
        }),
        http: Arc::new(move |url| {
            let request = http.get(url);
            Box::pin(async move {
                let response = request.send().await.map_err(|error| error.to_string())?;
                let status = response.status().as_u16();
                let text = response.text().await.map_err(|error| error.to_string())?;
                Ok((status, text))
            })
        }),
        npm_path: Arc::new(|| {
            resolve_command_path_on(host_process::platform(), "npm", &environment())
        }),
        now: Arc::new(Instant::now),
    })
}

fn tag(error: &ProcessRunError) -> &'static str {
    match error {
        ProcessRunError::ProcessSpawnError(_) => "ProcessSpawnError",
        ProcessRunError::ProcessStdinError(_) => "ProcessStdinError",
        ProcessRunError::ProcessOutputLimitError(_) => "ProcessOutputLimitError",
        ProcessRunError::ProcessReadError(_) => "ProcessReadError",
        ProcessRunError::ProcessTimeoutError(_) => "ProcessTimeoutError",
    }
}

impl NpmRelease {
    async fn lookup_public(&self, spec: &str) -> Lookup {
        let unreachable = || {
            ServerNpmReleaseError::new(
                "npm is not installed and the public npm registry could not be reached.",
            )
        };
        let url = format!("https://registry.npmjs.org/{CLI_RELEASE_NPM_PACKAGE}/{spec}");
        let response =
            tokio::time::timeout(self.public_lookup_timeout, (self.services.http)(url)).await;
        match response {
            Ok(Ok((404, _))) => Ok(None),
            Ok(Ok((200..=299, json))) => to_release(spec, &json),
            _ => Err(unreachable()),
        }
    }

    async fn lookup(&self, spec: &str) -> Lookup {
        // Without npm there is no configured registry to honor, so use the public one.
        let Some(npm_path) = (self.services.npm_path)() else {
            return self.lookup_public(spec).await;
        };
        let failed = || ServerNpmReleaseError::new("npm could not complete the lookup.");
        let output = {
            let _permit = self.npm_permits.acquire().await.map_err(|_| failed())?;
            (self.services.run)(ProcessRunInput {
                command: npm_path,
                // Named fields keep the output small; the full package document grows with every
                // release.
                args: vec![
                    "view".to_owned(),
                    "--global".to_owned(),
                    "--json".to_owned(),
                    format!("{CLI_RELEASE_NPM_PACKAGE}@{spec}"),
                    "version".to_owned(),
                    "t3code".to_owned(),
                ],
                cwd: None,
                spawn_cwd: None,
                timeout: Some("15 seconds".to_owned()),
                env: None,
                stdin: None,
                on_stdout_chunk: None,
                on_spawn: None,
                max_output_bytes: Some(256 * 1024),
                output_mode: None,
                truncated_marker: None,
                timeout_behavior: None,
            })
            .await
        };
        let output = output.map_err(|error| {
            tracing::info!(tag = tag(&error), "npm release lookup failed");
            failed()
        })?;
        if output.timed_out || output.stdout_truncated || output.stdout_invalid_utf8 {
            return Err(ServerNpmReleaseError::new(
                "npm returned an incomplete response.",
            ));
        }
        if output.code != Some(0) {
            let npm_error_code = decode_error(&output.stdout);
            if npm_error_code.as_deref() == Some("E404") {
                return Ok(None);
            }
            tracing::info!(
                exit_code = output.code,
                npm_error_code,
                "npm release lookup failed"
            );
            return Err(ServerNpmReleaseError::new(
                "npm could not read release metadata.",
            ));
        }
        to_release(spec, &output.stdout)
    }

    /// The cached or running lookup of `spec`, or a new one.
    fn cached(&self, spec: &str) -> Arc<OnceCell<(Lookup, Instant)>> {
        let now = (self.services.now)();
        let mut cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        let found = cache.iter().position(|entry| entry.spec == spec);
        let live = found.map(|index| cache.remove(index)).filter(|entry| {
            entry
                .result
                .get()
                .is_none_or(|(_, expires_at)| now < *expires_at)
        });
        let entry = live.unwrap_or_else(|| CacheEntry {
            spec: spec.to_owned(),
            result: Arc::default(),
        });
        let result = Arc::clone(&entry.result);
        cache.push(entry);
        if cache.len() > CACHE_CAPACITY {
            cache.remove(0);
        }
        result
    }

    pub async fn get(&self, spec: &str) -> Lookup {
        if !is_valid_spec(spec) {
            return Err(ServerNpmReleaseError::new(
                "Invalid release version or track.",
            ));
        }
        let entry = self.cached(spec);
        let (result, _) = entry
            .get_or_init(|| async {
                let result = self.lookup(spec).await;
                (result, (self.services.now)() + CACHE_TIME_TO_LIVE)
            })
            .await;
        result.clone()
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
    use std::sync::atomic::{AtomicUsize, Ordering};

    use pretty_assertions::assert_eq;
    use serde_json::json;
    use tokio::sync::{Notify, mpsc};

    use super::*;
    use crate::process_runner::ProcessSpawnError;

    const VERSION: &str = "0.1.5-nightly.20261030.1";

    fn output(stdout: &str, code: i32) -> ProcessRunOutput {
        ProcessRunOutput {
            stdout: stdout.to_owned(),
            stderr: String::new(),
            code: Some(code),
            timed_out: false,
            stdout_truncated: false,
            stderr_truncated: false,
            stdout_invalid_utf8: false,
            stderr_invalid_utf8: false,
        }
    }

    /// npm is installed, and public npm must not be reached.
    fn services(
        run: impl Fn(ProcessRunInput) -> Result<ProcessRunOutput, ProcessRunError>
        + Send
        + Sync
        + 'static,
    ) -> NpmReleaseServices {
        let start = Instant::now();
        NpmReleaseServices {
            run: Arc::new(move |input| {
                let result = run(input);
                Box::pin(async move { result })
            }),
            http: Arc::new(|_| panic!("a configured npm lookup must not fall back to public npm")),
            npm_path: Arc::new(|| Some("/bin/npm".to_owned())),
            now: Arc::new(move || start),
        }
    }

    #[tokio::test]
    async fn reads_a_release_through_npm_and_retains_migration_metadata() {
        let manifest = json!({ "version": VERSION, "t3code": { "databaseMigration": 42 } });
        for (spec, stdout, migration) in [
            (VERSION, manifest.clone(), Some(42)),
            ("nightly", json!([manifest]), Some(42)),
            ("latest", json!(VERSION), None),
        ] {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let recorded = Arc::clone(&calls);
            let mut services = services(move |input| {
                recorded.lock().unwrap().push(input);
                Ok(output(&stdout.to_string(), 0))
            });
            let clock = Arc::new(Mutex::new(Instant::now()));
            let read = Arc::clone(&clock);
            services.now = Arc::new(move || *read.lock().unwrap());
            let service = make(services);
            let expected = Ok(Some(ServerNpmRelease {
                version: VERSION.to_owned(),
                database_migration: migration,
            }));
            assert_eq!(service.get(spec).await, expected);
            assert_eq!(service.get(spec).await, expected);
            {
                let calls = calls.lock().unwrap();
                assert_eq!(calls.len(), 1);
                assert_eq!(calls[0].command, "/bin/npm");
                assert_eq!(
                    calls[0].args,
                    [
                        "view",
                        "--global",
                        "--json",
                        &format!("ortres@{spec}"),
                        "version",
                        "t3code"
                    ]
                );
                assert_eq!(calls[0].max_output_bytes, Some(256 * 1024));
            }
            *clock.lock().unwrap() += Duration::from_secs(60);
            assert_eq!(service.get(spec).await, expected);
            assert_eq!(calls.lock().unwrap().len(), 2);
        }
    }

    #[tokio::test]
    async fn treats_a_registry_404_as_unpublished_without_trying_another_registry() {
        let service = make(services(|_| Ok(output(r#"{"error":{"code":"E404"}}"#, 1))));
        assert_eq!(service.get(VERSION).await, Ok(None));
    }

    #[tokio::test]
    async fn reports_an_unavailable_lookup_rather_than_an_unpublished_release() {
        let spawn_failure = ProcessRunError::ProcessSpawnError(ProcessSpawnError {
            command: "npm".to_owned(),
            argument_count: 6,
            cwd: None,
            spawn_cwd: None,
            resolved_command: None,
            resolved_argument_count: None,
            shell: None,
            cause: json!("EACCES"),
        });
        let release = json!({ "version": VERSION }).to_string();
        let mut truncated = output(&release, 0);
        truncated.stdout_truncated = true;
        let mut timed_out = output(&release, 0);
        timed_out.timed_out = true;
        for (result, reason) in [
            (
                Ok(output("not json", 0)),
                "npm returned invalid release metadata.",
            ),
            (
                Ok(output(
                    r#"{"error":{"code":"E401","detail":"sensitive"}}"#,
                    1,
                )),
                "npm could not read release metadata.",
            ),
            (
                Ok(output(r#"{"version":"9.9.9"}"#, 0)),
                "npm returned invalid release metadata.",
            ),
            (
                Ok(output("[]", 0)),
                "npm returned invalid release metadata.",
            ),
            (Ok(output("", 9009)), "npm could not read release metadata."),
            (Ok(truncated), "npm returned an incomplete response."),
            (Ok(timed_out), "npm returned an incomplete response."),
            (Err(spawn_failure), "npm could not complete the lookup."),
        ] {
            let service = make(services(move |_| result.clone()));
            let error = service.get(VERSION).await.unwrap_err();
            assert_eq!(
                error.to_string(),
                format!("Could not check the configured npm registry: {reason}")
            );
        }
    }

    #[tokio::test]
    async fn falls_back_to_public_npm_only_when_npm_is_not_installed() {
        let urls = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&urls);
        let mut services = services(|_| panic!("npm is not installed"));
        services.npm_path = Arc::new(|| None);
        services.http = Arc::new(move |url| {
            recorded.lock().unwrap().push(url.clone());
            Box::pin(async move {
                if url.ends_with("/nightly") {
                    let manifest =
                        json!({ "version": VERSION, "t3code": { "databaseMigration": 42 } });
                    Ok((200, manifest.to_string()))
                } else if url.ends_with("/latest") {
                    std::future::pending().await
                } else {
                    Ok((404, "{}".to_owned()))
                }
            })
        });
        let mut service = make(services);
        assert_eq!(service.public_lookup_timeout, Duration::from_secs(15));
        assert_eq!(
            service.get("nightly").await,
            Ok(Some(ServerNpmRelease {
                version: VERSION.to_owned(),
                database_migration: Some(42),
            }))
        );
        assert_eq!(service.get("9.9.9").await, Ok(None));
        // The body never ends, so any timeout is reached.
        service.public_lookup_timeout = Duration::from_millis(1);
        assert_eq!(
            service.get("latest").await.unwrap_err().reason,
            "npm is not installed and the public npm registry could not be reached."
        );
        assert_eq!(
            *urls.lock().unwrap(),
            [
                "https://registry.npmjs.org/ortres/nightly",
                "https://registry.npmjs.org/ortres/9.9.9",
                "https://registry.npmjs.org/ortres/latest",
            ]
        );
    }

    #[tokio::test]
    async fn runs_at_most_two_npm_lookups_at_once() {
        let (started, mut starts) = mpsc::unbounded_channel();
        let release = Arc::new(Notify::new());
        let running = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let mut services = services(|_| panic!("replaced below"));
        services.run = {
            let (release, peak) = (Arc::clone(&release), Arc::clone(&peak));
            Arc::new(move |_| {
                let (started, release) = (started.clone(), Arc::clone(&release));
                let (running, peak) = (Arc::clone(&running), Arc::clone(&peak));
                Box::pin(async move {
                    let now_running = running.fetch_add(1, Ordering::SeqCst) + 1;
                    peak.fetch_max(now_running, Ordering::SeqCst);
                    started.send(()).unwrap();
                    release.notified().await;
                    running.fetch_sub(1, Ordering::SeqCst);
                    Ok(output(r#"{"error":{"code":"E404"}}"#, 1))
                })
            })
        };
        let service = make(services);
        let lookups = async {
            tokio::join!(
                service.get("1.0.0"),
                service.get("1.0.1"),
                service.get("1.0.2")
            )
        };
        let let_them_finish = async {
            starts.recv().await.unwrap();
            starts.recv().await.unwrap();
            for _ in 0..3 {
                release.notify_one();
                tokio::task::yield_now().await;
            }
            starts.recv().await.unwrap();
            release.notify_one();
        };
        let (found, ()) = tokio::join!(lookups, let_them_finish);
        assert_eq!(found, (Ok(None), Ok(None), Ok(None)));
        assert_eq!(peak.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn rejects_invalid_release_specs_before_spawning_npm() {
        let service = make(services(|_| panic!("invalid specs must not spawn npm")));
        for spec in [
            "--registry=https://example.com",
            "../other",
            "other-package@latest",
            "*",
            "",
        ] {
            assert_eq!(
                service.get(spec).await.unwrap_err().reason,
                "Invalid release version or track."
            );
        }
    }
}
