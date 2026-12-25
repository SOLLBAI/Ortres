#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use super::super::OpenArchive;
use super::super::tests::{FakeNode, fake_node, files_in, golden, recorded};
use super::super::{Index, SEARCH_HOST};
use super::*;
use futures::StreamExt;
use pretty_assertions::assert_eq;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

const METHOD: &str = "server.prepareAcpRegistryAgent";
const PLATFORM: &str = if cfg!(windows) { "win32" } else { "linux" };
const TARGET: &str = if cfg!(windows) {
    "windows-x86_64"
} else {
    "linux-x86_64"
};

struct Fixture {
    base: tempfile::TempDir,
    catalog: Arc<AcpRegistryCatalog>,
    downloads: Arc<AtomicUsize>,
}

impl Fixture {
    fn tools(&self) -> PathBuf {
        self.base.path().join("tools")
    }

    fn version_root(&self) -> PathBuf {
        self.tools().join("example-agent/1.2.3")
    }

    fn installed(&self) -> PathBuf {
        self.version_root().join(TARGET)
    }

    async fn prepare(&self, node: &FakeNode) -> Result<Value, Failure> {
        self.prepare_in(node, environment(&[])).await
    }

    async fn prepare_in(
        &self,
        node: &FakeNode,
        environment: HashMap<String, String>,
    ) -> Result<Value, Failure> {
        let payload = json!({ "agentId": "example-agent" });
        self.catalog
            .prepare_in(&node.calls, &payload, environment)
            .await
    }
}

fn index(distribution: Value) -> Vec<u8> {
    let agent = json!({
        "id": "example-agent", "name": "Example Agent", "version": "1.2.3",
        "description": "ACP Registry test agent", "distribution": distribution
    });
    json!({ "version": "1.0.0", "agents": [agent] })
        .to_string()
        .into_bytes()
}

fn binary(archive: &str, command: &str) -> Value {
    let archive = format!("https://registry.test/{archive}");
    json!({ "binary": { TARGET: { "archive": archive, "cmd": command } } })
}

fn fixture_opening(index: Option<Vec<u8>>, open: OpenArchive) -> Fixture {
    let base = tempfile::tempdir().unwrap();
    let downloads = Arc::new(AtomicUsize::new(0));
    let counted = downloads.clone();
    let catalog = AcpRegistryCatalog::with_downloads(
        &base.path().join("userdata"),
        Box::new(move || Box::pin(std::future::ready(index.clone()))),
        Arc::new(move |url| {
            counted.fetch_add(1, Ordering::SeqCst);
            open(url)
        }),
    );
    Fixture {
        base,
        catalog: Arc::new(catalog),
        downloads,
    }
}

/// Serves `archive` for every archive but one named `missing`.
fn fixture(distribution: Value, archive: &[u8]) -> Fixture {
    fixture_opening(Some(index(distribution)), serving(archive))
}

fn serving(archive: &[u8]) -> OpenArchive {
    let archive = archive.to_vec();
    Arc::new(move |url| {
        let chunks: Vec<Result<Vec<u8>, ()>> =
            archive.chunks(3).map(|chunk| Ok(chunk.to_vec())).collect();
        let found = !url.contains("missing");
        let opened = found
            .then(|| futures::stream::iter(chunks).boxed())
            .ok_or(());
        Box::pin(std::future::ready(opened))
    })
}

fn node_on(
    platform: &'static str,
    renews: impl Fn() -> Option<Value> + Send + 'static,
) -> FakeNode {
    fake_node(move |tag, _| match tag {
        SEARCH_HOST => Some(json!({
            "platform": platform, "architecture": "x64", "packageManagers": []
        })),
        PREPARE_LEASE_RENEW => renews(),
        _ => Some(Value::Null),
    })
}

fn node() -> FakeNode {
    node_on(PLATFORM, || Some(json!(true)))
}

/// This process's environment with only the system's tools, and `folders`, on the PATH.
fn environment(folders: &[&Path]) -> HashMap<String, String> {
    let mut environment: HashMap<String, String> = std::env::vars()
        .filter(|(name, _)| !name.eq_ignore_ascii_case("path"))
        .collect();
    let mut path: Vec<PathBuf> = folders.iter().map(|folder| folder.to_path_buf()).collect();
    if cfg!(windows) {
        let system = std::env::var("SystemRoot").unwrap();
        path.push(Path::new(&system).join("System32"));
    } else {
        path.extend(["/usr/bin".into(), "/bin".into()]);
    }
    let path = std::env::join_paths(path).unwrap();
    environment.insert("PATH".to_owned(), path.into_string().unwrap());
    environment
}

fn error_of(result: Result<Value, Failure>) -> (String, String) {
    let Err(Failure::Fail(error)) = result else {
        panic!("{result:?}");
    };
    assert_eq!(error["_tag"], "AcpRegistryOperationError", "{error}");
    let text = |name: &str| error[name].as_str().unwrap().to_owned();
    (text("reason"), text("message"))
}

fn failed(reason: &str, message: &str) -> (String, String) {
    (reason.to_owned(), message.to_owned())
}

fn released(node: &FakeNode) -> Option<Value> {
    let seen = node.seen.lock().unwrap();
    seen.iter()
        .find(|(tag, _)| tag == PREPARE_LEASE_RELEASE)
        .map(|(_, payload)| payload.clone())
}

async fn until(what: &str, done: impl Fn() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < Duration::from_secs(20), "{what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Names left beside the installed platform folder: locks and temporary folders.
fn leftovers(fixture: &Fixture) -> Vec<String> {
    std::fs::read_dir(fixture.version_root())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name != TARGET)
        .collect()
}

fn tar_gz(files: &[(&str, &str)]) -> Vec<u8> {
    let folder = tempfile::tempdir().unwrap();
    for (name, contents) in files {
        let path = folder.path().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }
    let out = tempfile::tempdir().unwrap();
    let archive = out.path().join("agent.tar.gz");
    let status = std::process::Command::new(if cfg!(windows) {
        ortres_shared::cli_release::cli_archive_tar_command("win32", &environment(&[]))
    } else {
        "tar".to_owned()
    })
    .arg("-czf")
    .arg(&archive)
    .arg("-C")
    .arg(folder.path())
    .arg(".")
    .status()
    .unwrap();
    assert!(status.success());
    std::fs::read(archive).unwrap()
}

fn zip(files: &[(&str, &str)]) -> Vec<u8> {
    let mut archive = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, contents) in files {
        let options = zip::write::SimpleFileOptions::default();
        archive.start_file(*name, options).unwrap();
        archive.write_all(contents.as_bytes()).unwrap();
    }
    archive.finish().unwrap().into_inner()
}

#[tokio::test]
async fn prepares_like_node_in_the_recorded_cases() {
    let index = golden(METHOD, "registry.json").into_bytes();
    let open: OpenArchive = serving(b"agent");
    let f = fixture_opening(Some(index), open);
    for (case, answer) in recorded(METHOD) {
        let node = node_on("win32", || Some(json!(true)));
        let empty = HashMap::from([("PATH".to_owned(), String::new())]);
        let prepared = f
            .catalog
            .prepare_in(&node.calls, &case["payload"], empty)
            .await;
        if case.get("handedBack").is_some() {
            assert_eq!(
                prepared,
                Err(hand_back_because(HandBack::Unsupported)),
                "{}",
                case["name"]
            );
            assert_eq!(node.tags(), [SEARCH_HOST], "{}", case["name"]);
            continue;
        }
        let mut expected = answer["exit"].clone();
        // The library error behind a registry error is Node's own.
        if let Some(cause) = expected.pointer_mut("/err/cause") {
            cause.as_object_mut().unwrap().remove("cause");
        }
        let exit = match prepared {
            Ok(value) => json!({ "ok": value }),
            Err(Failure::Fail(error)) => json!({ "err": error }),
            Err(Failure::Die(defect)) => json!({ "die": defect }),
        };
        assert_eq!(exit, expected, "{}", case["name"]);
        let reserved = released(&node).unwrap();
        assert_eq!(
            reserved.get("preparedAgentId"),
            expected.pointer("/ok/agentId"),
            "{}",
            case["name"]
        );
    }
    let after: std::collections::BTreeMap<String, String> =
        serde_json::from_str(&golden(METHOD, "tree-after.json")).unwrap();
    assert_eq!(files_in(&f.tools()), after);
}

#[tokio::test]
async fn installs_an_archive_under_the_lease_and_only_once() {
    for (name, archive) in [
        ("agent.tar.gz", tar_gz(&[("bin/agent", "agent")])),
        ("agent.zip", zip(&[("bin/agent", "agent")])),
    ] {
        let f = fixture(binary(name, "./bin/agent"), &archive);
        for _ in 0..2 {
            let node = node();
            assert_eq!(
                f.prepare(&node).await,
                Ok(json!({
                    "agentId": "example-agent", "version": "1.2.3",
                    "distribution": "binary", "prepared": true
                })),
                "{name}"
            );
            assert_eq!(
                node.tags(),
                [
                    SEARCH_HOST,
                    PREPARE_LEASE,
                    PREPARE_LEASE_RENEW,
                    PREPARE_LEASE_RELEASE
                ]
            );
            assert_eq!(released(&node).unwrap()["preparedAgentId"], "example-agent");
        }
        let agent = f.installed().join("bin/agent");
        assert_eq!(std::fs::read_to_string(&agent).unwrap(), "agent");
        assert_eq!(f.downloads.load(Ordering::SeqCst), 1);
        assert_eq!(leftovers(&f), Vec::<String>::new());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&agent).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o755);
        }
    }
}

#[tokio::test]
async fn refuses_an_archive_that_is_unsafe_or_lacks_the_command() {
    let cases = [
        (
            zip(&[("agent", "agent"), ("../evil", "evil")]),
            "archive_invalid",
            "ACP Registry agent example-agent archive contains an unsafe path.",
        ),
        (
            zip(&[("other", "agent")]),
            "archive_invalid",
            "ACP Registry archive for example-agent did not contain 'agent'.",
        ),
    ];
    for (archive, reason, message) in cases {
        let f = fixture(binary("agent.zip", "agent"), &archive);
        let node = node();
        assert_eq!(error_of(f.prepare(&node).await), failed(reason, message));
        assert!(!f.installed().exists());
        assert_eq!(leftovers(&f), Vec::<String>::new());
        assert_eq!(released(&node).unwrap().get("preparedAgentId"), None);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn refuses_a_command_that_links_outside_the_install() {
    let f = fixture(binary("agent.bin", "agent"), b"agent");
    let outside = f.base.path().join("outside");
    std::fs::write(&outside, "x").unwrap();
    std::fs::create_dir_all(f.installed()).unwrap();
    std::os::unix::fs::symlink(&outside, f.installed().join("agent")).unwrap();
    assert_eq!(
        error_of(f.prepare(&node()).await),
        failed(
            "archive_invalid",
            "ACP Registry archive command resolves outside its installation directory."
        )
    );
}

#[tokio::test]
async fn waits_for_another_server_and_takes_over_its_stale_lock() {
    let f = fixture(binary("agent.bin", "agent"), b"agent");
    std::fs::create_dir_all(f.version_root()).unwrap();
    let lock = f.version_root().join(format!("{TARGET}.lock"));
    let file = std::fs::File::create(&lock).unwrap();
    let waiting = tokio::spawn({
        let (catalog, node) = (f.catalog.clone(), node());
        async move {
            let payload = json!({ "agentId": "example-agent" });
            let prepared = catalog
                .prepare_in(&node.calls, &payload, environment(&[]))
                .await;
            prepared.map(|_| ())
        }
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!waiting.is_finished());
    assert_eq!(f.downloads.load(Ordering::SeqCst), 0);
    file.set_modified(SystemTime::now() - Duration::from_secs(301))
        .unwrap();
    assert_eq!(waiting.await.unwrap(), Ok(()));
    assert!(f.installed().join("agent").exists());
    assert!(!lock.exists());
}

#[tokio::test]
async fn hands_back_before_anything_is_written() {
    let raw = || binary("agent.bin", "agent");
    let down = fixture_opening(None, serving(b"agent"));
    assert_eq!(
        down.prepare(&node()).await,
        Err(hand_back_because(HandBack::Io))
    );
    let f = fixture(raw(), b"agent");
    let silent = fake_node(|_, _| None);
    assert_eq!(
        f.prepare(&silent).await,
        Err(hand_back_because(HandBack::NodeCall))
    );
    let refusing = fake_node(|tag, _| {
        (tag == SEARCH_HOST)
            .then(|| json!({ "platform": PLATFORM, "architecture": "x64", "packageManagers": [] }))
    });
    assert_eq!(
        f.prepare(&refusing).await,
        Err(hand_back_because(HandBack::Lease))
    );
    // Node may have given it late, so it goes back all the same.
    assert_eq!(released(&refusing).unwrap().get("preparedAgentId"), None);
    let expired = node_on(PLATFORM, || Some(json!(false)));
    assert_eq!(
        f.prepare(&expired).await,
        Err(hand_back_because(HandBack::Lease))
    );
    let escaping = f
        .catalog
        .prepare_in(&node().calls, &json!({ "agentId": "../x" }), HashMap::new())
        .await;
    assert_eq!(escaping, Err(hand_back_because(HandBack::Gate)));
    assert_eq!(f.downloads.load(Ordering::SeqCst), 0);
    assert!(!f.tools().exists());
}

/// An archive that sends one chunk and then nothing.
fn stalled() -> OpenArchive {
    Arc::new(|_| {
        let chunks = futures::stream::iter([Ok(b"agent".to_vec())])
            .chain(futures::stream::pending())
            .boxed();
        Box::pin(std::future::ready(Ok(chunks)))
    })
}

#[tokio::test]
async fn stops_and_cleans_up_when_the_client_goes_away() {
    let f = fixture_opening(Some(index(binary("agent.bin", "agent"))), stalled());
    let node = node();
    {
        let prepare = f.prepare(&node);
        tokio::pin!(prepare);
        let started = until("the download starts", || {
            f.version_root().exists() && !leftovers(&f).is_empty()
        });
        tokio::select! {
            result = &mut prepare => panic!("{result:?}"),
            () = started => {}
        }
    }
    until("the lease goes back", || released(&node).is_some()).await;
    assert_eq!(released(&node).unwrap().get("preparedAgentId"), None);
    assert_eq!(leftovers(&f), Vec::<String>::new());
    assert!(!f.installed().exists());
}

#[tokio::test]
async fn stops_with_nodes_words_when_node_no_longer_has_the_lease() {
    let f = fixture_opening(Some(index(binary("agent.bin", "agent"))), stalled());
    let first = AtomicBool::new(true);
    let node = node_on(PLATFORM, move || {
        Some(json!(first.swap(false, Ordering::SeqCst)))
    });
    // Not handed back: files had been written.
    assert_eq!(
        error_of(f.prepare(&node).await),
        failed(
            "install_failed",
            "Could not install ACP Registry agent example-agent."
        )
    );
    assert_eq!(leftovers(&f), Vec::<String>::new());
}

#[tokio::test]
async fn stops_when_node_is_gone() {
    let f = fixture_opening(Some(index(binary("agent.bin", "agent"))), stalled());
    let node = node();
    let prepare = f.prepare(&node);
    tokio::pin!(prepare);
    let started = until("the download starts", || {
        f.version_root().exists() && !leftovers(&f).is_empty()
    });
    tokio::select! {
        result = &mut prepare => panic!("{result:?}"),
        () = started => {}
    }
    // Replaces Node's subscription, and answers nothing.
    let silent = node.calls.subscribe();
    drop(silent);
    assert_eq!(
        error_of(prepare.await),
        failed(
            "install_failed",
            "Could not install ACP Registry agent example-agent."
        )
    );
    assert_eq!(leftovers(&f), Vec::<String>::new());
}

#[tokio::test]
async fn shares_a_refresh_that_ended_while_it_waited() {
    let requests = Arc::new(AtomicUsize::new(0));
    let counted = requests.clone();
    let base = tempfile::tempdir().unwrap();
    let catalog = AcpRegistryCatalog::with_fetch(
        &base.path().join("userdata"),
        Box::new(move || {
            counted.fetch_add(1, Ordering::SeqCst);
            Box::pin(async {
                tokio::task::yield_now().await;
                Some(index(binary("agent.bin", "agent")))
            })
        }),
    );
    let version = |index: Option<Index>| index.unwrap().agents[0].version.clone();
    let (first, second) = tokio::join!(catalog.refreshed_index(1), catalog.refreshed_index(2));
    assert_eq!(
        (version(first), version(second)),
        ("1.2.3".into(), "1.2.3".into())
    );
    assert_eq!(requests.load(Ordering::SeqCst), 1);
    // A search would still use this one; a prepare asks again.
    catalog.refreshed_index(3).await.unwrap();
    assert_eq!(requests.load(Ordering::SeqCst), 2);
}

/// A fake npm or uv on the PATH.
struct Toolchain {
    folder: tempfile::TempDir,
    environment: HashMap<String, String>,
}

impl Toolchain {
    fn new(name: &str, windows: &str, unix: &str) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let bin = folder.path().join("fake-node");
        std::fs::create_dir(&bin).unwrap();
        if cfg!(windows) {
            std::fs::write(bin.join(format!("{name}.cmd")), windows).unwrap();
        } else {
            std::fs::write(bin.join(name), unix).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                let mode = std::fs::Permissions::from_mode(0o755);
                std::fs::set_permissions(bin.join(name), mode).unwrap();
            }
        }
        let mut environment = environment(&[&bin]);
        let manifest = folder.path().join("manifest.json");
        std::fs::write(
            &manifest,
            r#"{"name":"@example/acp","version":"1.2.3","bin":{"example-agent":"cli.js"}}"#,
        )
        .unwrap();
        let path = |name: &str| folder.path().join(name).to_str().unwrap().to_owned();
        environment.insert("FAKE_LOG".to_owned(), path("log"));
        environment.insert("FAKE_MANIFEST".to_owned(), path("manifest.json"));
        environment.insert("NPM_CONFIG_PREFIX".to_owned(), path("elsewhere"));
        Self {
            folder,
            environment,
        }
    }

    fn npm() -> Self {
        let windows = golden(METHOD, "npm.cmd").replace('\n', "\r\n");
        Self::new("npm", &windows, NPM)
    }

    fn with(&self, name: &str, value: &str) -> HashMap<String, String> {
        let mut environment = self.environment.clone();
        environment.insert(name.to_owned(), value.to_owned());
        environment
    }

    fn log(&self) -> Vec<String> {
        let log = std::fs::read_to_string(self.folder.path().join("log")).unwrap_or_default();
        log.lines().map(|line| line.trim().to_owned()).collect()
    }
}

const NPM: &str = r#"#!/bin/sh
printf '%s\n' "$*" >> "$FAKE_LOG"
case "$1 $2" in
  "root --global") printf '%s\n' "$npm_config_prefix/lib/node_modules"; exit 0 ;;
  "prefix --global") printf '%s\n' "$npm_config_prefix"; exit 0 ;;
  "install --global") ;;
  *) exit 64 ;;
esac
if [ -n "$FAKE_HANG" ]; then sleep 60; fi
if [ -n "$FAKE_FAILURE" ]; then printf '%s\n' "$FAKE_FAILURE" >&2; exit 1; fi
mkdir -p "$npm_config_prefix/lib/node_modules/@example/acp" "$npm_config_prefix/bin"
cp "$FAKE_MANIFEST" "$npm_config_prefix/lib/node_modules/@example/acp/package.json"
printf '#!/bin/sh\n' > "$npm_config_prefix/bin/example-agent"
chmod 755 "$npm_config_prefix/bin/example-agent"
"#;

const UV_WINDOWS: &str = r#"@echo off
echo %~1 %~2 %~3>>"%FAKE_LOG%"
if "%~1 %~2"=="tool dir" echo %UV_TOOL_BIN_DIR%& exit /b 0
if "%~1 %~2"=="tool list" goto list
if not "%~1 %~2"=="tool install" exit /b 64
mkdir "%UV_TOOL_BIN_DIR%"
echo @echo off>"%UV_TOOL_BIN_DIR%\fast-agent.cmd"
exit /b 0
:list
if exist "%UV_TOOL_BIN_DIR%\fast-agent.cmd" echo Fast_Agent.acp v0.10.1
exit /b 0
"#;

const UV: &str = r#"#!/bin/sh
printf '%s\n' "$*" >> "$FAKE_LOG"
case "$1 $2" in
  "tool dir") printf '%s\n' "$UV_TOOL_BIN_DIR"; exit 0 ;;
  "tool list")
    if [ -x "$UV_TOOL_BIN_DIR/fast-agent" ]; then echo 'Fast_Agent.acp v0.10.1'; fi
    exit 0 ;;
  "tool install") ;;
  *) exit 64 ;;
esac
mkdir -p "$UV_TOOL_BIN_DIR"
printf '#!/bin/sh\n' > "$UV_TOOL_BIN_DIR/fast-agent"
chmod 755 "$UV_TOOL_BIN_DIR/fast-agent"
"#;

fn npx() -> Value {
    json!({ "npx": { "package": "@example/acp@1.2.3" } })
}

fn receipts(fixture: &Fixture) -> Vec<String> {
    let folder = fixture
        .base
        .path()
        .join("caches/acp-registry/package-installs");
    std::fs::read_dir(folder).map_or_else(
        |_| Vec::new(),
        |entries| {
            entries
                .map(|entry| std::fs::read_to_string(entry.unwrap().path()).unwrap())
                .collect()
        },
    )
}

#[tokio::test]
async fn installs_an_npm_package_once_in_its_own_prefix() {
    let f = fixture(npx(), b"");
    let npm = Toolchain::npm();
    for _ in 0..2 {
        let node = node();
        assert_eq!(
            f.prepare_in(&node, npm.environment.clone()).await,
            Ok(json!({
                "agentId": "example-agent", "version": "1.2.3",
                "distribution": "npx", "prepared": true
            }))
        );
        // Only a binary is reserved.
        assert_eq!(released(&node).unwrap().get("preparedAgentId"), None);
    }
    assert_eq!(
        npm.log(),
        [
            "root --global",
            "prefix --global",
            "install --global @example/acp@1.2.3",
            "root --global",
            "prefix --global"
        ]
    );
    let [receipt] = &receipts(&f)[..] else {
        panic!("one receipt expected");
    };
    if cfg!(windows) {
        let escaped = |path: &Path| {
            let quoted = serde_json::to_string(path.to_str().unwrap()).unwrap();
            quoted[1..quoted.len() - 1].to_owned()
        };
        let receipt = receipt
            .replace(&escaped(f.base.path()), "<root>")
            .replace(&escaped(npm.folder.path()), "<root>")
            .replace(".cmd", ".CMD");
        assert_eq!(receipt, golden(METHOD, "npm-receipt.json"));
    }
}

#[tokio::test]
async fn finds_a_uv_tool_by_its_normalized_name_and_checks_it_each_time() {
    let f = fixture(
        json!({ "uvx": { "package": "fast-agent-acp==0.10.1" } }),
        b"",
    );
    let uv = Toolchain::new("uv", &UV_WINDOWS.replace('\n', "\r\n"), UV);
    for _ in 0..2 {
        let prepared = f.prepare_in(&node(), uv.environment.clone()).await;
        assert_eq!(prepared.unwrap()["distribution"], "uvx");
    }
    assert_eq!(
        uv.log(),
        [
            "tool list",
            "tool install --force",
            "tool list",
            "tool dir --bin",
            "tool list",
            "tool dir --bin"
        ]
        .map(|line| if cfg!(windows) || line != "tool install --force" {
            line.to_owned()
        } else {
            "tool install --force fast-agent-acp==0.10.1".to_owned()
        })
    );
    assert_eq!(receipts(&f).len(), 1);
}

#[tokio::test]
async fn reports_the_end_of_a_failed_install() {
    let f = fixture(npx(), b"");
    let npm = Toolchain::npm();
    let failure = npm.with("FAKE_FAILURE", &format!("{} last", "x".repeat(2_000)));
    let (reason, message) = error_of(f.prepare_in(&node(), failure).await);
    assert_eq!(reason, "install_failed");
    assert!(message.contains("exited with code 1: xxx"), "{message}");
    assert!(message.ends_with("x last"), "{message}");
    let (_, tail) = message.split_once("code 1: ").unwrap();
    assert!((900..=1_000).contains(&tail.len()), "{}", tail.len());
    assert_eq!(receipts(&f), Vec::<String>::new());
}

#[tokio::test]
async fn ends_a_running_npm_when_the_client_goes_away() {
    let f = fixture(npx(), b"");
    let npm = Toolchain::npm();
    let node = node();
    {
        let prepare = f.prepare_in(&node, npm.with("FAKE_HANG", "1"));
        tokio::pin!(prepare);
        let installing = until("npm installs", || {
            npm.log().iter().any(|line| line.starts_with("install"))
        });
        tokio::select! {
            result = &mut prepare => panic!("{result:?}"),
            () = installing => {}
        }
    }
    let left = Instant::now();
    until("the lease goes back", || released(&node).is_some()).await;
    // npm would have run for a minute.
    assert!(left.elapsed() < Duration::from_secs(15));
    let package = f.version_root().join("npm");
    assert_eq!(std::fs::read_dir(package).unwrap().count(), 0);
}

#[test]
fn gives_a_windows_child_the_first_name_of_each_case() {
    let environment = HashMap::from([
        ("Path".to_owned(), "old".to_owned()),
        ("PATH".to_owned(), "new".to_owned()),
        ("Other".to_owned(), "x".to_owned()),
    ]);
    assert_eq!(
        super::super::install::without_case_variants(&environment),
        HashMap::from([
            ("PATH".to_owned(), "new".to_owned()),
            ("Other".to_owned(), "x".to_owned()),
        ])
    );
}
