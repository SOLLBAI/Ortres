//! The installs ortresd owns, against a fake Node and a fake download server.

use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};

use ortres_protocol::Exit;
use pretty_assertions::assert_eq;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use super::*;
use crate::provider::codex_installation::{CodexInstallation, CodexReleaseAsset};
use crate::provider::runtime_hold::{HOLD, HOLD_RELEASE, HOLD_RENEW, HeldRuntime};

/// How long a test waits for what must happen.
const DEADLINE: Duration = Duration::from_secs(30);

#[derive(Default)]
struct Behaviour {
    leased: Vec<String>,
    /// Node does not grant holds, as before its providers are built.
    no_hold: bool,
    /// Node no longer has the hold it granted.
    lapsed: bool,
    protected: Vec<String>,
    /// How many `providerInstallChanged` Node fails before it takes one.
    refused_changes: usize,
    managed_directory: Option<PathBuf>,
}

/// Node's side of the internal requests, and what it was asked.
struct FakeNode {
    calls: Arc<NodeCalls>,
    behaviour: Arc<Mutex<Behaviour>>,
    asked: Arc<Mutex<Vec<(String, Value)>>>,
    serving: tokio::task::JoinHandle<()>,
}

fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

impl FakeNode {
    fn new() -> Self {
        let calls = Arc::new(NodeCalls::default());
        let mut requests = calls.subscribe();
        let behaviour = Arc::new(Mutex::new(Behaviour::default()));
        let asked = Arc::new(Mutex::new(Vec::new()));
        let serving = tokio::spawn({
            let (calls, behaviour, asked) = (calls.clone(), behaviour.clone(), asked.clone());
            async move {
                while let Some(Ok(chunk)) = requests.next().await {
                    for request in chunk {
                        let tag = request["tag"].as_str().unwrap_or_default().to_owned();
                        let payload = request["payload"].clone();
                        let exit = answer(&mut lock(&behaviour), &tag, &payload);
                        lock(&asked).push((tag, payload));
                        calls.answer(request["id"].as_u64().unwrap_or_default(), exit);
                    }
                }
            }
        });
        Self {
            calls,
            behaviour,
            asked,
            serving,
        }
    }

    fn count(&self, tag: &str) -> usize {
        lock(&self.asked)
            .iter()
            .filter(|(asked, _)| asked == tag)
            .count()
    }

    async fn asked_for(&self, tag: &str, count: usize) {
        tokio::time::timeout(DEADLINE, async {
            while self.count(tag) < count {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("Node was not asked in time");
    }
}

fn answer(behaviour: &mut Behaviour, tag: &str, payload: &Value) -> Exit {
    match tag {
        HOLD if behaviour.no_hold => Exit::Failure(Vec::new()),
        HOLD => {
            // Node's hold comes before Antigravity's file lock.
            if payload["driver"] == ANTIGRAVITY
                && let Some(directory) = &behaviour.managed_directory
            {
                let mut lock_folder = directory.clone().into_os_string();
                lock_folder.push(".lock");
                if Path::new(&lock_folder).exists() {
                    return Exit::Failure(Vec::new());
                }
            }
            Exit::Success(json!({ "leased": behaviour.leased }))
        }
        HOLD_RENEW => Exit::Success(json!(!behaviour.lapsed)),
        CHANGED if behaviour.refused_changes > 0 => {
            behaviour.refused_changes -= 1;
            Exit::Failure(Vec::new())
        }
        HOLD_RELEASE | CHANGED => Exit::Success(Value::Null),
        PLAN if payload["instanceId"] == "refused" => Exit::Success(json!({ "refused": {
            "_tag": "ProviderSetupError",
            "instanceId": "refused",
            "operation": payload["operation"],
            "detail": "Choose managed setup to install Codex in Ortres.",
        } })),
        PLAN => Exit::Success(json!({ "plan": {
            "driver": payload["instanceId"],
            "protectedPaths": behaviour.protected,
            "updateChecks": false,
        } })),
        _ => Exit::Failure(Vec::new()),
    }
}

fn test_services() -> CodexInstallationServices {
    let mut services = services().expect("services");
    // No Codex of this computer is found.
    services
        .environment
        .insert("PATH".to_owned(), "/usr/bin:/bin".to_owned());
    services.platform = "darwin".to_owned();
    services.arch = "arm64".to_owned();
    services
}

fn write(path: &Path, content: &str) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("folder");
    std::fs::write(path, content).expect("file");
}

fn write_package(directory: &Path, version: &str) {
    use std::os::unix::fs::PermissionsExt as _;
    for name in ["bin/codex", "bin/codex-code-mode-host", "codex-path/rg"] {
        let file = directory.join(name);
        write(&file, name);
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).expect("mode");
    }
    let manifest = json!({
        "layoutVersion": 1,
        "version": version,
        "target": "aarch64-apple-darwin",
        "entrypoint": "bin/codex",
    });
    write(&directory.join("codex-package.json"), &manifest.to_string());
}

const OLD: &str = "0.165.0";
const PINNED: &str = "0.166.0";

/// An installed, older Codex under `base`, and a release left over from before it.
fn install_old(base: &Path) -> PathBuf {
    let managed = base.join("tools/codex");
    for version in [OLD, "0.164.0"] {
        write_package(&managed.join(version), version);
        let record = json!({ "version": version, "target": "aarch64-apple-darwin", "sha256": "0" });
        write(
            &managed.join(version).join(".install-complete.json"),
            &record.to_string(),
        );
    }
    write(
        &managed.join("active.json"),
        &json!({ "version": OLD }).to_string(),
    );
    managed
}

/// A download server with the pinned package, and the asset that names it.
async fn download_server() -> CodexReleaseAsset {
    let temp = tempfile::tempdir().expect("temp");
    let package = temp.path().join("package");
    write_package(&package, PINNED);
    let archive = temp.path().join("package.tar.gz");
    let status = std::process::Command::new("tar")
        .env("COPYFILE_DISABLE", "1")
        .arg("-czf")
        .arg(&archive)
        .arg("-C")
        .arg(&package)
        .args(["bin", "codex-path", "codex-package.json"])
        .status()
        .expect("tar");
    assert!(status.success());
    let bytes = std::fs::read(archive).expect("archive");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("listener");
    let url = format!(
        "http://{}/package.tar.gz",
        listener.local_addr().expect("address")
    );
    let asset = CodexReleaseAsset {
        version: PINNED.to_owned(),
        target: "aarch64-apple-darwin".to_owned(),
        url,
        sha256: hex::encode(Sha256::digest(&bytes)),
        archive_bytes: Some(bytes.len() as u64),
    };
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut request = [0; 4096];
            let _ = socket.read(&mut request).await;
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                bytes.len()
            );
            let _ = socket.write_all(head.as_bytes()).await;
            let _ = socket.write_all(&bytes).await;
            let _ = socket.shutdown().await;
        }
    });
    asset
}

async fn built(node: &FakeNode, base: &Path, asset: CodexReleaseAsset) -> Arc<ProviderInstalls> {
    let host = ProviderInstalls::new(node.calls.clone());
    let codex = CodexInstallationOptions {
        base_dir: base.to_owned(),
        release_asset: Some(Some(asset)),
        validate: Some(Arc::new(|_, _| async { Ok(()) }.boxed())),
        ..CodexInstallationOptions::default()
    };
    let antigravity = AntigravityInstallationOptions {
        base_dir: base.to_owned(),
        release_asset: Some(None),
        ..AntigravityInstallationOptions::default()
    };
    tokio::time::timeout(DEADLINE, host.build(codex, antigravity, test_services()))
        .await
        .expect("the installations were not built");
    host
}

async fn until_succeeded(host: &Arc<ProviderInstalls>) -> ProviderInstallState {
    let mut states = host.subscribe(CODEX);
    tokio::time::timeout(DEADLINE, async {
        while let Some(state) = states.next().await {
            let state = state.expect("state");
            match state.phase {
                ProviderInstallPhase::Succeeded => return state,
                ProviderInstallPhase::Failed => panic!("failed: {:?}", state.message),
                _ => {}
            }
        }
        panic!("the states ended")
    })
    .await
    .expect("the installation did not end")
}

#[tokio::test]
async fn start_up_installs_the_pinned_codex_and_keeps_what_is_leased() {
    let node = FakeNode::new();
    let temp = tempfile::tempdir().expect("temp");
    let managed = install_old(temp.path());
    // Node runs an agent from the old release.
    lock(&node.behaviour).leased = vec![format!("/elsewhere/tools/codex/{OLD}")];
    lock(&node.behaviour).refused_changes = 1;

    let host = built(&node, temp.path(), download_server().await).await;
    let state = until_succeeded(&host).await;

    assert_eq!(state.installed_version.as_deref(), Some(PINNED));
    assert!(managed.join(PINNED).join("bin/codex").is_file());
    assert!(managed.join(OLD).is_dir(), "a leased release was removed");
    assert!(
        !managed.join("0.164.0").exists(),
        "the unused release stayed"
    );
    // Sent again after the one Node failed.
    node.asked_for(CHANGED, 2).await;
    let changed = lock(&node.asked)
        .iter()
        .find(|(tag, _)| tag == CHANGED)
        .map(|(_, payload)| payload.clone());
    assert_eq!(
        changed,
        Some(json!({ "driver": "codex", "installed": true }))
    );
}

#[tokio::test]
async fn nothing_is_replaced_or_removed_once_the_hold_has_lapsed() {
    let node = FakeNode::new();
    let temp = tempfile::tempdir().expect("temp");
    let managed = install_old(temp.path());
    lock(&node.behaviour).lapsed = true;
    let asset = download_server().await;

    let hold = node_hold(node.calls.clone(), CODEX);
    assert!(hold().await.is_none(), "a lapsed hold was taken as held");
    lock(&node.behaviour).lapsed = false;
    let host = built(&node, temp.path(), asset).await;
    until_succeeded(&host).await;

    lock(&node.behaviour).lapsed = true;
    let refused = host.remove(CODEX).await.expect_err("removed");
    assert_eq!(refused.operation, "remove");
    assert!(managed.join(PINNED).join("bin/codex").is_file());
}

#[tokio::test]
async fn a_removal_needs_node_s_hold_and_no_lease() {
    let node = FakeNode::new();
    let temp = tempfile::tempdir().expect("temp");
    let managed = temp.path().join("tools/codex");
    let host = built(&node, temp.path(), download_server().await).await;
    write_package(&managed.join(PINNED), PINNED);

    lock(&node.behaviour).leased = vec!["/somewhere/codex".to_owned()];
    let refused = host.remove(CODEX).await.expect_err("removed while leased");
    assert_eq!(
        refused.detail,
        "Stop Codex sessions and sign-in flows before removing its managed runtime."
    );

    lock(&node.behaviour).leased = Vec::new();
    lock(&node.behaviour).no_hold = true;
    assert!(host.remove(CODEX).await.is_err());

    // A lost connection.
    node.serving.abort();
    while !node.serving.is_finished() {
        tokio::task::yield_now().await;
    }
    assert!(host.remove(CODEX).await.is_err());
    assert!(managed.join(PINNED).join("bin/codex").is_file());
}

#[tokio::test]
async fn a_removal_keeps_a_runtime_that_holds_another_instance_s_binary() {
    let node = FakeNode::new();
    let temp = tempfile::tempdir().expect("temp");
    let managed = temp.path().join("tools/codex");
    let host = built(&node, temp.path(), download_server().await).await;
    write_package(&managed.join(PINNED), PINNED);
    let binary = managed.join(PINNED).join("bin/codex");
    lock(&node.behaviour).protected = vec![binary.to_string_lossy().into_owned()];

    let refused = host.remove(CODEX).await.expect_err("removed");

    assert!(refused.detail.contains("custom path inside managed Codex"));
    assert!(binary.is_file());
}

#[tokio::test]
async fn start_up_sweeps_only_old_antigravity_downloads() {
    let node = FakeNode::new();
    let temp = tempfile::tempdir().expect("temp");
    let versions = temp
        .path()
        .join("tools/antigravity-acp/darwin-arm64/versions");
    let [old, new, other] =
        [".install-Ab12cd", ".install-Zz99zz", ".install-by-hand"].map(|name| versions.join(name));
    for directory in [&old, &new, &other] {
        write(&directory.join("download"), "half");
    }
    let long_ago = std::time::SystemTime::now() - Duration::from_secs(48 * 60 * 60);
    for directory in [&old, &other] {
        std::fs::File::open(directory)
            .and_then(|folder| folder.set_modified(long_ago))
            .expect("age");
    }

    built(&node, temp.path(), download_server().await).await;

    assert!(!old.exists(), "the old download stayed");
    assert!(new.is_dir(), "a download that may still run was removed");
    assert!(other.is_dir(), "another folder was removed");
}

#[tokio::test]
async fn a_hold_is_given_back_when_its_holder_goes() {
    let node = FakeNode::new();
    let hold = node_hold(node.calls.clone(), CODEX);
    let held = hold().await.expect("held");
    assert_eq!(node.count(HOLD_RELEASE), 0);
    drop(held);
    node.asked_for(HOLD_RELEASE, 1).await;

    // Also while Node has not answered yet.
    let calls = Arc::new(NodeCalls::default());
    let mut requests = calls.subscribe();
    let hold = node_hold(calls.clone(), CODEX);
    let asking = tokio::spawn(async move { hold().await.is_some() });
    let asked = requests.next().await.expect("request").expect("chunk");
    assert_eq!(asked[0]["tag"], HOLD);
    asking.abort();
    let given_back = tokio::time::timeout(DEADLINE, requests.next())
        .await
        .expect("nothing was given back")
        .expect("request")
        .expect("chunk");
    assert_eq!(given_back[0]["tag"], HOLD_RELEASE);
    assert_eq!(
        given_back[0]["payload"]["leaseId"],
        asked[0]["payload"]["leaseId"]
    );
}

#[tokio::test]
async fn antigravity_is_held_by_node_before_its_folder_is_locked() {
    let node = FakeNode::new();
    let temp = tempfile::tempdir().expect("temp");
    let host = built(&node, temp.path(), download_server().await).await;
    let managed = temp.path().join("tools/antigravity-acp/darwin-arm64");
    write(&managed.join("versions/kept"), "runtime");
    lock(&node.behaviour).managed_directory = Some(managed.clone());

    host.remove(ANTIGRAVITY).await.expect("removed");

    assert!(!managed.exists());
}

#[tokio::test]
async fn pruning_antigravity_keeps_the_active_and_the_leased_release() {
    let node = FakeNode::new();
    let temp = tempfile::tempdir().expect("temp");
    let managed = temp.path().join("tools/antigravity-acp/darwin-arm64");
    let [active, leased, unused] = ["a", "b", "c"].map(|digit| digit.repeat(64));
    for release in [&active, &leased, &unused] {
        write(
            &managed.join("versions").join(release).join("antigravity"),
            "runtime",
        );
    }
    write(
        &managed.join("active.json"),
        &json!({ "releaseId": active }).to_string(),
    );
    lock(&node.behaviour).leased = vec![format!("/elsewhere/versions/{leased}")];

    built(&node, temp.path(), download_server().await).await;

    assert!(managed.join("versions").join(&active).is_dir());
    assert!(managed.join("versions").join(&leased).is_dir());
    assert!(!managed.join("versions").join(&unused).exists());
}

#[tokio::test]
async fn a_removal_follows_no_link_out_of_the_runtime_folders() {
    let node = FakeNode::new();
    let temp = tempfile::tempdir().expect("temp");
    let outside = temp.path().join("outside");
    write(&outside.join("precious"), "keep");
    let base = temp.path().join("base");
    std::fs::create_dir_all(base.join("tools/antigravity-acp")).expect("folder");
    let host = built(&node, &base, download_server().await).await;
    let managed = [
        base.join("tools/codex"),
        base.join("tools/antigravity-acp/darwin-arm64"),
    ];
    for directory in &managed {
        std::os::unix::fs::symlink(&outside, directory).expect("link");
    }

    host.remove(CODEX).await.expect("removed");
    host.remove(ANTIGRAVITY).await.expect("removed");

    for directory in &managed {
        assert!(
            std::fs::symlink_metadata(directory).is_err(),
            "the link stayed"
        );
    }
    assert!(outside.join("precious").is_file());
}

#[tokio::test]
async fn a_request_node_refuses_keeps_node_s_words() {
    let node = FakeNode::new();
    let temp = tempfile::tempdir().expect("temp");
    let host = built(&node, temp.path(), download_server().await).await;

    let refused = host.start("refused").await.expect_err("started");

    assert_eq!(refused.instance_id, "refused");
    assert_eq!(refused.operation, "install");
    assert_eq!(
        refused.detail,
        "Choose managed setup to install Codex in Ortres."
    );
}

/// Node gave the hold, and it ended before anything was done under it.
#[tokio::test]
async fn an_expired_hold_replaces_and_removes_nothing() {
    let temp = tempfile::tempdir().expect("temp");
    let managed = install_old(temp.path());
    let options = CodexInstallationOptions {
        base_dir: temp.path().to_owned(),
        release_asset: Some(Some(download_server().await)),
        validate: Some(Arc::new(|_, _| async { Ok(()) }.boxed())),
        hold: Some(Arc::new(|| {
            async { Some(HeldRuntime::new(Vec::new(), || false, ())) }.boxed()
        })),
        ..CodexInstallationOptions::default()
    };
    let codex = make_codex_installation(options, test_services()).await;
    let mut states = CodexInstallation::changes(&codex);
    tokio::time::timeout(
        DEADLINE,
        states.wait_for(|state| state.phase == ProviderInstallPhase::Failed),
    )
    .await
    .expect("the update did not end")
    .expect("state");

    assert!(CodexInstallation::remove(&codex, &[]).await.is_err());

    let active = std::fs::read_to_string(managed.join("active.json")).expect("pointer");
    assert_eq!(active, json!({ "version": OLD }).to_string());
    assert!(managed.join(OLD).is_dir());
    assert!(managed.join("0.164.0").is_dir());
}

#[test]
fn the_installs_are_answered_here_only_for_input_node_would_accept() {
    let session =
        ortres_protocol::Session::new(Arc::new(ortres_protocol::Router::new()), Vec::new());
    let is_local = |tag: &str, payload: Value| {
        let request =
            json!({ "_tag": "Request", "id": "1", "tag": tag, "payload": payload, "headers": [] });
        crate::methods::is_local(&request, &session)
    };
    let instance = json!({ "instanceId": "codex" });
    for tag in [START, SUBSCRIBE, REMOVE] {
        assert!(is_local(tag, instance.clone()), "{tag}");
        assert!(!is_local(tag, json!({})), "{tag}");
        assert!(crate::methods::may_hand_back(tag), "{tag}");
    }
    let cancel = json!({ "instanceId": "codex", "operationId": "operation" });
    assert!(is_local(CANCEL, cancel));
    assert!(!is_local(CANCEL, instance));
}
