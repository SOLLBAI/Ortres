//! The cases of `apps/server/src/provider/Drivers/ClaudeMaintenance.test.ts`. The files are in
//! memory, so a case for one platform runs on every host.

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use futures::{FutureExt as _, StreamExt as _};
use ortres_types::server::ServerProvider;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::super::is_win_get_claude_command_path::{BoxFuture, ProbeOutput};
use super::super::make_cached_provider_maintenance_resolution::{
    enrich_provider_snapshot_with_version_advisory, invalidate_latest_provider_version,
};
use super::*;
use crate::provider_core::server_managed_provider::{
    EnrichSnapshotInput, ManagedProviderHost, ManagedServerProviderInput, RefreshOnInterval,
    make_managed_server_provider,
};
use crate::provider_core::server_provider_latest_versions::ProviderLatestVersions;

const NOW: &str = "2026-10-31T00:00:00.000Z";

fn snapshot() -> ServerProvider {
    serde_json::from_value(json!({
        "instanceId": "claude", "driver": "claudeAgent", "enabled": true, "installed": true,
        "version": "2.1.314", "status": "ready", "auth": { "status": "authenticated" },
        "checkedAt": NOW, "models": [], "slashCommands": [], "skills": [],
    }))
    .unwrap()
}

fn slashes(path: &str) -> String {
    path.replace('\\', "/")
}

struct Host {
    platform: &'static str,
    environment: HashMap<String, String>,
    binary_path: String,
    real_binary_path: String,
    npm_path: Option<String>,
    files: Mutex<HashMap<String, String>>,
    npm_probes: Mutex<Vec<Vec<String>>>,
    installation_reads: AtomicUsize,
}

impl Host {
    fn write(&self, path: &str, contents: &str) {
        let mut files = self.files.lock().unwrap();
        files.insert(slashes(path), contents.to_owned());
    }
}

impl ResolverServices for Host {
    fn host_platform(&self) -> String {
        self.platform.to_owned()
    }

    fn host_environment(&self) -> HashMap<String, String> {
        self.environment.clone()
    }

    fn resolve_command_path(&self, command: &str, _: &HashMap<String, String>) -> Option<String> {
        if command == "npm" {
            return self.npm_path.clone();
        }
        (command == self.binary_path).then(|| command.to_owned())
    }

    fn exists(&self, path: &str) -> bool {
        self.read_file_string(path).is_some()
    }

    fn file_size(&self, path: &str) -> Option<u64> {
        Some(self.read_file_string(path)?.len() as u64)
    }

    fn read_file_string(&self, path: &str) -> Option<String> {
        self.files.lock().unwrap().get(&slashes(path)).cloned()
    }

    fn real_path(&self, path: &str) -> Option<String> {
        if path == self.binary_path {
            self.installation_reads.fetch_add(1, Ordering::SeqCst);
            return Some(self.real_binary_path.clone());
        }
        Some(path.to_owned())
    }

    fn spawn(
        &self,
        command: &str,
        args: &[String],
        _: &HashMap<String, String>,
    ) -> BoxFuture<Result<ProbeOutput, String>> {
        assert_eq!(
            Some(command),
            self.npm_path.as_deref(),
            "version checks may only ask npm"
        );
        self.npm_probes.lock().unwrap().push(args.to_vec());
        let stdout = json!({ "@anthropic-ai/claude-code": { "latest": "2.1.316" } });
        Box::pin(async move {
            Ok(ProbeOutput {
                stdout: stdout.to_string().into_bytes(),
                exit_code: 1,
            })
        })
    }
}

impl ClaudeMaintenanceServices for Host {
    fn read_directory(&self, path: &str) -> Option<Vec<String>> {
        let directory = format!("{}/", slashes(path));
        let files = self.files.lock().unwrap();
        let names = files
            .keys()
            .filter_map(|file| file.strip_prefix(&directory));
        Some(names.map(str::to_owned).collect())
    }
}

type Respond = Box<dyn Fn(&str) -> Option<(u16, String)> + Send + Sync>;

/// Answers every request with `respond`, or never when it returns `None`.
struct Client {
    requests: Mutex<Vec<String>>,
    respond: Respond,
    deadline: Duration,
}

impl RegistryClient for Client {
    fn get(&self, url: String, _: &'static str) -> BoxFuture<Result<(u16, String), String>> {
        let answer = (self.respond)(&url);
        self.requests.lock().unwrap().push(url);
        Box::pin(async move {
            match answer {
                Some(answer) => Ok(answer),
                None => std::future::pending().await,
            }
        })
    }

    fn deadline(&self) -> Duration {
        self.deadline
    }
}

fn client(respond: impl Fn(&str) -> Option<(u16, String)> + Send + Sync + 'static) -> Arc<Client> {
    Arc::new(Client {
        requests: Mutex::default(),
        respond: Box::new(respond),
        deadline: Duration::from_secs(4),
    })
}

/// `stable` for the stable channel, `latest` for the other.
fn channels(stable: &'static str, latest: &'static str) -> Arc<Client> {
    client(move |url| {
        let version = if url.ends_with("/stable") {
            stable
        } else {
            latest
        };
        Some((200, version.to_owned()))
    })
}

struct Fixture {
    host: Arc<Host>,
    settings_path: String,
    managed_directory: String,
}

fn fixture(install: &str, platform: &'static str, program_files: Option<&str>) -> Fixture {
    let root = if cfg!(windows) {
        "C:/fixture"
    } else {
        "/fixture"
    };
    // The npm runs in progress are shared by the whole process, so each fixture has its own npm.
    static FIXTURES: AtomicUsize = AtomicUsize::new(0);
    let directory = format!("{root}/{}", FIXTURES.fetch_add(1, Ordering::SeqCst));
    let binary_path = match (install, platform) {
        ("npm", _) => format!("{directory}/lib/node_modules/@anthropic-ai/claude-code/cli.js"),
        (_, "win32") => format!("{directory}/.local/bin/claude.exe"),
        _ => format!("{directory}/.local/bin/claude"),
    };
    // Unix native installs link the launcher to a versioned binary; Windows places a real .exe.
    let real_binary_path = match install {
        "native" if platform != "win32" => {
            format!("{directory}/.local/share/claude/versions/2.1.314")
        }
        "xdgNative" => format!("{directory}/xdg/data/claude/versions/2.1.314"),
        _ => binary_path.clone(),
    };
    let managed_directory = match platform {
        "win32" => format!("{}/ClaudeCode", program_files.unwrap_or("C:/Program Files")),
        "darwin" => "/Library/Application Support/ClaudeCode".to_owned(),
        _ => "/etc/claude-code".to_owned(),
    };
    let mut environment = HashMap::from([
        ("PATH".to_owned(), String::new()),
        (
            "CLAUDE_CONFIG_DIR".to_owned(),
            format!("{directory}/config"),
        ),
    ]);
    if let Some(program_files) = program_files {
        environment.insert("PROGRAMFILES".to_owned(), program_files.to_owned());
    }
    let host = Host {
        platform,
        environment,
        npm_path: (install == "npm").then(|| format!("{directory}/bin/npm")),
        files: Mutex::default(),
        npm_probes: Mutex::default(),
        installation_reads: AtomicUsize::new(0),
        binary_path,
        real_binary_path,
    };
    host.write(&host.real_binary_path, "#!/bin/sh\n");
    Fixture {
        host: Arc::new(host),
        settings_path: format!("{directory}/config/settings.json"),
        managed_directory,
    }
}

impl Fixture {
    fn resolution(&self, client: &Arc<Client>) -> ClaudeMaintenanceResolution {
        make_claude_maintenance_resolution(
            self.host.clone(),
            client.clone(),
            Some(self.host.binary_path.clone()),
            Some(HashMap::from([("PATH".to_owned(), String::new())])),
        )
    }

    fn installation_reads(&self) -> usize {
        self.host.installation_reads.load(Ordering::SeqCst)
    }
}

async fn enrich(
    versions: &ProviderLatestVersions,
    client: &Arc<Client>,
    maintenance: &ResolvedMaintenance,
    snapshot: ServerProvider,
    enabled: bool,
) -> ServerProvider {
    let client: Arc<dyn RegistryClient> = client.clone();
    enrich_provider_snapshot_with_version_advisory(
        versions,
        &client,
        || NOW.to_owned(),
        snapshot,
        Some(maintenance),
        Some(enabled),
    )
    .await
}

/// The advisory's status and latest version.
fn advisory(snapshot: &ServerProvider) -> (Value, Value) {
    let advisory = serde_json::to_value(&snapshot.version_advisory).unwrap();
    (
        advisory["status"].clone(),
        advisory["latestVersion"].clone(),
    )
}

#[tokio::test]
async fn advertises_the_installable_version() {
    let stable = Some(r#"{"autoUpdatesChannel":"stable"}"#);
    let latest = Some(r#"{"autoUpdatesChannel":"latest"}"#);
    let native = [
        (
            "default native channel",
            None,
            "latest",
            "2.1.314\n",
            200,
            Some("2.1.314"),
            "current",
        ),
        (
            "explicit latest channel",
            latest,
            "latest",
            "2.1.314",
            200,
            Some("2.1.314"),
            "current",
        ),
        (
            "stable channel",
            stable,
            "stable",
            "2.1.308",
            200,
            Some("2.1.308"),
            "current",
        ),
        (
            "new native release",
            None,
            "latest",
            "2.1.315",
            200,
            Some("2.1.315"),
            "behind_latest",
        ),
        (
            "unavailable feed",
            None,
            "latest",
            "Unavailable",
            503,
            None,
            "unknown",
        ),
        (
            "malformed feed",
            None,
            "latest",
            "<html>error</html>",
            200,
            None,
            "unknown",
        ),
        ("empty feed", None, "latest", "  ", 200, None, "unknown"),
    ];
    for (name, settings, channel, body, status, expected, expected_status) in native {
        let fixture = fixture("native", "linux", None);
        if let Some(settings) = settings {
            fixture.host.write(&fixture.settings_path, settings);
        }
        let client = client(move |url| {
            Some(if url.contains("claude-code-releases/") {
                (status, body.to_owned())
            } else {
                (200, json!({ "version": "2.1.316" }).to_string())
            })
        });
        let maintenance = fixture.resolution(&client).resolve(false).await;
        let versions = ProviderLatestVersions::new();
        for _ in 0..2 {
            let enriched = enrich(&versions, &client, &maintenance, snapshot(), true).await;
            assert_eq!(
                advisory(&enriched),
                (json!(expected_status), json!(expected)),
                "{name}"
            );
            let requests = client.requests.lock().unwrap();
            assert_eq!(requests.len(), 1, "{name}");
            assert!(requests[0].ends_with(&format!("claude-code-releases/{channel}")));
        }
    }
}

#[tokio::test]
async fn advertises_the_installable_version_for_npm_install() {
    let fixture = fixture("npm", "linux", None);
    let stable = r#"{"autoUpdatesChannel":"stable"}"#;
    fixture.host.write(&fixture.settings_path, stable);
    let client = client(|_| Some((200, json!({ "version": "2.1.316" }).to_string())));
    let maintenance = fixture.resolution(&client).resolve(false).await;
    let versions = ProviderLatestVersions::new();
    for _ in 0..2 {
        let enriched = enrich(&versions, &client, &maintenance, snapshot(), true).await;
        assert_eq!(
            advisory(&enriched),
            (json!("behind_latest"), json!("2.1.316"))
        );
        // npm installs ask `npm outdated`, which applies npm's release-age settings.
        let probes = fixture.host.npm_probes.lock().unwrap();
        assert_eq!(probes.len(), 1);
        assert_eq!(probes[0][0], "outdated");
        assert!(client.requests.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn separates_channel_caches_and_honors_managed_overrides_and_feed_invalidation() {
    for (platform, program_files) in [
        ("linux", None),
        ("darwin", None),
        ("win32", None),
        ("win32", Some("D:/Programs")),
    ] {
        let fixture = fixture("native", platform, program_files);
        let client = channels("2.1.308", "2.1.314");
        let versions = ProviderLatestVersions::new();
        let resolution = fixture.resolution(&client);
        let check = || async {
            let maintenance = resolution.resolve(false).await;
            let enriched = enrich(&versions, &client, &maintenance, snapshot(), true).await;
            advisory(&enriched).1
        };
        let requests = || client.requests.lock().unwrap().len();
        let stable = r#"{"autoUpdatesChannel":"stable"}"#;
        let latest = r#"{"autoUpdatesChannel":"latest"}"#;
        assert_eq!(check().await, "2.1.314", "{platform} {program_files:?}");
        fixture.host.write(&fixture.settings_path, stable);
        assert_eq!(check().await, "2.1.308");
        let managed = |name: &str, contents: &str| {
            let path = format!("{}/{name}", fixture.managed_directory);
            fixture.host.write(&path, contents);
        };
        managed("managed-settings.json", latest);
        assert_eq!(check().await, "2.1.314");
        managed("managed-settings.d/20-channel.json", stable);
        managed("managed-settings.d/10-channel.json", latest);
        assert_eq!(check().await, "2.1.308");
        assert_eq!(requests(), 2);
        let maintenance = resolution.resolve(false).await;
        invalidate_latest_provider_version(&versions, &maintenance).await;
        check().await;
        assert_eq!(requests(), 3);
    }
}

#[tokio::test]
async fn resolves_the_native_launcher_path() {
    for (install, lock_key) in [("wrapper", None), ("xdgNative", Some("claudeAgent-native"))] {
        let fixture = fixture(install, "linux", None);
        let client = client(|_| panic!("resolution must not look up a version"));
        let maintenance = fixture.resolution(&client).resolve(false).await;
        let update = maintenance.capabilities.update.as_ref();
        assert_eq!(update.map(|update| update.lock_key.as_str()), lock_key);
    }
}

#[tokio::test]
async fn automatic_refresh_rereads_the_native_channel_while_preserving_both_caches() {
    let fixture = fixture("native", "linux", None);
    let client = channels("2.1.308", "2.1.315");
    let resolution = Arc::new(fixture.resolution(&client));
    let versions = Arc::new(ProviderLatestVersions::new());
    let (publications, mut published) = tokio::sync::mpsc::unbounded_channel();
    let input = ManagedServerProviderInput::<bool> {
        resolve_maintenance: {
            let resolution = resolution.clone();
            Arc::new(move |fresh| {
                let resolution = resolution.clone();
                async move {
                    let resolved = resolution.resolve(fresh).await;
                    ResolvedMaintenance::from_basic(resolved.to_basic()).capabilities
                }
                .boxed()
            })
        },
        get_settings: Arc::new(|| async { Ok(true) }.boxed()),
        stream_settings: futures::stream::empty().boxed(),
        have_settings_changed: Arc::new(|_, _| false),
        initial_snapshot: Box::new(|_| async { snapshot() }.boxed()),
        check_provider: Arc::new(|_| async { Ok(snapshot()) }.boxed()),
        check_usage_limits: None,
        invalidate_usage_cache: None,
        enrich_snapshot: Some({
            let client = client.clone();
            Arc::new(move |input: EnrichSnapshotInput<bool>| {
                let (resolution, versions) = (resolution.clone(), versions.clone());
                let (client, publications) = (client.clone(), publications.clone());
                async move {
                    let maintenance = resolution.resolve(false).await;
                    let enriched =
                        enrich(&versions, &client, &maintenance, input.snapshot, true).await;
                    (input.publish_snapshot)(enriched.clone());
                    // The test may have ended.
                    let _ = publications.send(enriched);
                }
                .boxed()
            })
        }),
        refresh_interval: Some(Duration::from_millis(5)),
        refresh_on_interval: RefreshOnInterval::Always,
        check_provider_on_settings_change: None,
    };
    let host = ManagedProviderHost {
        get_settings: Arc::new(|| Ok(json!({}))),
        subscribe_settings: Arc::new(|| Ok(futures::stream::empty().boxed())),
        should_run_background_work: Arc::new(|_| true),
        await_server_ready: None,
        log_error: Arc::new(|_| {}),
    };
    let _provider = make_managed_server_provider(input, host).await.unwrap();

    let first = published.recv().await.unwrap();
    assert_eq!(advisory(&first), (json!("behind_latest"), json!("2.1.315")));
    assert_eq!(client.requests.lock().unwrap().len(), 1);

    for channel in ["stable", "stable", "latest"] {
        let settings = json!({ "autoUpdatesChannel": channel }).to_string();
        fixture.host.write(&fixture.settings_path, &settings);
        let expected = if channel == "stable" {
            (json!("current"), json!("2.1.308"))
        } else {
            (json!("behind_latest"), json!("2.1.315"))
        };
        // Refreshes that began before the change still publish the previous channel.
        let refreshed = async { while advisory(&published.recv().await.unwrap()) != expected {} };
        tokio::time::timeout(Duration::from_secs(30), refreshed)
            .await
            .unwrap();
        assert_eq!(
            *client.requests.lock().unwrap(),
            [
                "https://downloads.claude.ai/claude-code-releases/latest",
                "https://downloads.claude.ai/claude-code-releases/stable",
            ]
        );
        assert_eq!(fixture.installation_reads(), 1);
    }
}

#[tokio::test]
async fn bounds_stalled_feed_bodies_and_skips_disabled_update_checks() {
    let fixture = fixture("native", "linux", None);
    let mut stalled = client(|_| None);
    Arc::get_mut(&mut stalled).unwrap().deadline = Duration::from_millis(10);
    let maintenance = fixture.resolution(&stalled).resolve(false).await;
    for (enabled, requests) in [(false, 0), (true, 1)] {
        let versions = ProviderLatestVersions::new();
        let enriched = enrich(&versions, &stalled, &maintenance, snapshot(), enabled).await;
        assert_eq!(advisory(&enriched).0, "unknown");
        assert_eq!(stalled.requests.lock().unwrap().len(), requests);
    }
}

/// Not in TypeScript's file: the default deadline is its "4 seconds".
#[test]
fn waits_four_seconds_for_the_feed_by_default() {
    let deadline = RegistryClient::deadline(&reqwest::Client::new());
    assert_eq!(deadline, Duration::from_secs(4));
}
