//! Port of `m3/plugin-host/PluginHostManager.test.ts`, with this test program as the program of a
//! plugin.

use std::fs;
use std::io::{BufRead as _, BufReader, Write as _};
use std::net::{TcpListener, TcpStream};
use std::time::Duration;

use pretty_assertions::assert_eq;
use tempfile::TempDir;

use super::manifest::validate_plugin_manifest;
use super::*;

const PROGRAM: &str = "ORTRESD_TEST_PLUGIN_PROGRAM";
const PROGRAM_TEST: &str = "plugins::tests::stands_in_for_the_program_of_a_plugin";
const SECRET: &str = "outside plugin root";

/// Does nothing unless a plugin of these tests starts it.
#[test]
fn stands_in_for_the_program_of_a_plugin() {
    let Ok(kind) = std::env::var(PROGRAM) else {
        return;
    };
    if kind == "fails" {
        eprintln!("no database");
        std::process::exit(3);
    }
    let port: u16 = std::env::var("M3_PLUGIN_PORT").unwrap().parse().unwrap();
    assert_eq!(std::env::var("PORT").unwrap(), port.to_string());
    let listener = TcpListener::bind(("127.0.0.1", port)).unwrap();
    for stream in listener.incoming() {
        // A client that left is no reason to end.
        let _ = answer(stream.unwrap());
    }
}

fn answer(mut stream: TcpStream) -> std::io::Result<()> {
    let mut lines = BufReader::new(stream.try_clone()?).lines();
    let first = lines.next().transpose()?.unwrap_or_default();
    while lines.next().transpose()?.is_some_and(|it| !it.is_empty()) {}
    let url = first.split(' ').nth(1).unwrap_or_default();
    if url == "/broken" {
        return Ok(());
    }
    let id = std::env::var("M3_PLUGIN_ID").unwrap();
    let body = json!({ "ok": true, "pluginId": id, "url": url }).to_string();
    let length = body.len();
    write!(
        stream,
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {length}\r\n\
         connection: close\r\n\r\n{body}"
    )
}

pub(crate) fn plugin_json(id: &str, runtime: &Value) -> Value {
    json!({
        "id": id, "name": id, "version": "1.0.0", "runtime": runtime,
        "slots": ["sidebar-tab"], "subscriptions": ["thread:updated"],
    })
}

/// The runtime of a plugin whose program is this one. `kind` is `serves` or `fails`.
pub(crate) fn program(kind: &str) -> Value {
    json!({
        "type": "sidecar",
        "command": std::env::current_exe().unwrap(),
        "args": [PROGRAM_TEST, "--exact", "--nocapture"],
        "env": { PROGRAM: kind },
        "healthPath": "/health",
    })
}

/// A folder of a plugin in `parent`, with a page.
pub(crate) fn make_plugin(parent: &Path, id: &str, runtime: &Value) -> PathBuf {
    let folder = parent.join(id);
    fs::create_dir_all(&folder).unwrap();
    let manifest = plugin_json(id, runtime).to_string();
    fs::write(folder.join("plugin.json"), manifest).unwrap();
    fs::write(folder.join("index.html"), "<h1>demo</h1>").unwrap();
    folder
}

pub(crate) fn page() -> Value {
    json!({ "type": "static", "entry": "index.html" })
}

/// A link to a folder, which on Windows needs a right that not everybody has.
pub(crate) fn link(target: &Path, link: &Path) -> bool {
    match files::link_folder(target, link) {
        Ok(()) => true,
        Err(error) if cfg!(windows) => {
            eprintln!("no link can be made here: {error}");
            false
        }
        Err(error) => panic!("{error}"),
    }
}

fn home() -> (TempDir, PluginHost) {
    let home = tempfile::tempdir().unwrap();
    let host = PluginHost::new(home.path()).unwrap();
    (home, host)
}

async fn is_reached(port: u16) -> bool {
    tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .is_ok()
}

#[test]
fn takes_only_git_urls_for_clones() {
    for source in [
        "github:owner/repo",
        "https://github.com/owner/repo.git",
        "http://example.com/repo",
        "git@github.com:owner/repo.git",
        "ssh://git@example.com/repo.git",
    ] {
        assert!(is_git_source(source), "{source}");
    }
    for source in [
        "--upload-pack=touch.git",
        "--config=core.sshCommand=id.git",
        "./local.git",
        "/tmp/plugin.git",
        "C:\\plugins\\local.git",
    ] {
        assert!(!is_git_source(source), "{source}");
    }
    assert_eq!(
        git_url("github:/owner/repo/"),
        "https://github.com/owner/repo.git"
    );
    for (source, id) in [
        ("git@github.com:owner/My Repo.GIT", "my-repo"),
        ("C:\\plugins\\Local\\", "local"),
        ("/tmp/plugin.git//", "plugin"),
        ("é", "plugin"),
        ("/", "plugin"),
    ] {
        assert_eq!(id_of_source(source), id, "{source}");
    }
}

#[test]
fn reads_a_manifest() {
    let read = |raw: Value| validate_plugin_manifest(&raw, "folder");
    let manifest = read(json!({
        "id": " Prompt Dashboard! ",
        "runtime": { "type": "static" },
        "slots": ["modal", "sidebar-tab", "modal", "other", 1],
        "subscriptions": ["thread:updated", " ", "thread:updated", null, "agent:spawned"],
    }));
    assert_eq!(
        serde_json::to_value(manifest.unwrap()).unwrap(),
        json!({
            "id": "prompt-dashboard", "name": "prompt-dashboard", "version": "0.1.0",
            "runtime": { "type": "static", "entry": "index.html" },
            "slots": ["modal", "sidebar-tab"],
            "subscriptions": ["thread:updated", "agent:spawned"],
        })
    );
    let manifest = read(json!({
        "name": "Vikunja", "description": "Tasks",
        "runtime": {
            "type": "sidecar", "command": "node", "args": ["server.mjs", 1],
            "env": { "B": "1", "A": 2 }, "healthPath": "/health",
        },
    }));
    assert_eq!(
        serde_json::to_value(manifest.unwrap()).unwrap(),
        json!({
            "id": "vikunja", "name": "Vikunja", "version": "0.1.0", "description": "Tasks",
            "runtime": {
                "type": "sidecar", "command": "node", "args": ["server.mjs"],
                "env": { "B": "1" }, "healthPath": "/health",
            },
            "slots": ["right-panel"], "subscriptions": [],
        })
    );
    assert_eq!(read(json!({})).unwrap().id, "folder");
    for (raw, refusal) in [
        (json!([]), "plugin.json must be a JSON object."),
        (
            json!({ "runtime": { "type": "sidecar", "command": " " } }),
            "Sidecar runtime requires a non-empty \"command\".",
        ),
        (
            json!({ "runtime": { "entry": "../../etc/passwd" } }),
            "Static runtime \"entry\" must be a relative path inside the plugin directory.",
        ),
        (
            json!({ "runtime": { "entry": "/etc/passwd" } }),
            "Static runtime \"entry\" must be a relative path inside the plugin directory.",
        ),
    ] {
        assert_eq!(read(raw).unwrap_err(), refusal);
    }
}

#[test]
fn an_event_has_the_shape_of_the_bridge() {
    let payload = json!({ "agentId": "a1" }).as_object().cloned().unwrap();
    let event = bridge_event("agent:spawned", payload);
    assert_eq!(event["version"], 1);
    assert_eq!(event["type"], "m3:event");
    assert_eq!(event["event"], "agent:spawned");
    assert_eq!(event["payload"], json!({ "agentId": "a1" }));
    assert!(event["timestamp"].as_str().unwrap().ends_with('Z'));
}

#[test]
fn serves_the_sdk_of_node() {
    let source =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../m3/plugin-host/sdk/m3-plugin-sdk.ts");
    let source = fs::read_to_string(source).unwrap().replace("\r\n", "\n");
    assert!(source.contains(&format!("`{SDK}`")));
}

#[tokio::test]
async fn lists_plugins_and_runs_their_programs() {
    let (home, host) = home();
    assert!(host.list().await.plugins.is_empty());
    let plugins = home.path().join("plugins");
    make_plugin(&plugins, "dashboard", &page());
    make_plugin(&plugins, "sidecar-demo", &program("serves"));
    make_plugin(&plugins, "refused", &json!({ "entry": "../x" }));
    make_plugin(&plugins, ".hidden", &page());
    fs::create_dir(plugins.join("empty")).unwrap();

    let listed = host.list().await;
    assert_eq!(listed.plugins_dir, plugins.to_string_lossy());
    let [dashboard, refused, sidecar] = &listed.plugins[..] else {
        panic!("{listed:?}");
    };
    assert_eq!(dashboard.status, "active");
    assert_eq!(
        dashboard.entry_url.as_deref(),
        Some("/api/m3-plugins/static/dashboard/index.html?m3_plugin_id=dashboard")
    );
    assert_eq!((refused.status, refused.enabled), ("error", false));
    assert!(refused.error_message.is_some());

    assert_eq!(sidecar.error_message, None);
    assert_eq!(sidecar.status, "active");
    assert_eq!(
        sidecar.entry_url.as_deref(),
        Some("/api/m3-plugins/sidecar/sidecar-demo/?m3_plugin_id=sidecar-demo")
    );
    let port = sidecar.sidecar_port.unwrap();
    let health = format!("http://127.0.0.1:{port}/health");
    let health = host.programs.client.get(health).send().await.unwrap();
    let health: Value = serde_json::from_slice(&health.bytes().await.unwrap()).unwrap();
    assert_eq!(
        health,
        json!({ "ok": true, "pluginId": "sidecar-demo", "url": "/health" })
    );
    // The same program goes on.
    assert_eq!(host.list().await.plugins[2].sidecar_port, Some(port));

    let running = host.programs.stop("sidecar-demo").unwrap();
    running.gone().await;
    assert!(!is_reached(port).await);
    let enabled = host.set_enabled("sidecar-demo", true).await.unwrap();
    let port = enabled.sidecar_port.unwrap();
    let disabled = host.set_enabled("sidecar-demo", false).await.unwrap();
    assert_eq!((disabled.enabled, disabled.status), (false, "disabled"));
    assert_eq!((disabled.entry_url, disabled.sidecar_port), (None, None));
    assert_eq!(host.programs.port("sidecar-demo"), None);
    host.programs.close().await;
    assert!(!is_reached(port).await);
    let missing = host.set_enabled("missing", true).await;
    assert_eq!(missing.unwrap_err(), "Plugin \"missing\" not found.");
}

#[tokio::test]
async fn ends_every_program_with_the_server_and_starts_no_other() {
    let (home, host) = home();
    let plugins = home.path().join("plugins");
    make_plugin(&plugins, "one", &program("serves"));
    make_plugin(&plugins, "two", &program("serves"));
    let ports = async || {
        let listed = host.list().await.plugins;
        let ports = listed.iter().map(|plugin| plugin.sidecar_port);
        ports.collect::<Vec<Option<u16>>>()
    };
    let started = ports().await;
    assert_eq!(started.len(), 2);
    host.programs.close().await;
    for port in started {
        assert!(!is_reached(port.unwrap()).await);
    }
    let after = ports().await;
    assert!(after.len() == 2 && after.iter().all(Option::is_none));
}

#[tokio::test]
async fn says_why_a_program_does_not_run() {
    let (home, host) = home();
    let plugins = home.path().join("plugins");
    make_plugin(&plugins, "a-fails", &program("fails"));
    let missing = json!({ "type": "sidecar", "command": "ortres-no-such-program" });
    make_plugin(&plugins, "b-missing", &missing);
    let listed = host.reload().await.plugins;
    assert_eq!((listed[0].status, listed[1].status), ("error", "error"));
    let error = listed[0].error_message.as_deref().unwrap();
    assert!(error.contains("no database"), "{error}");
    assert_eq!(
        listed[1].error_message.as_deref(),
        Some("spawn ortres-no-such-program ENOENT")
    );
    assert_eq!(listed[1].entry_url, None);
}

#[tokio::test]
async fn reads_no_file_outside_the_folder_of_a_plugin() {
    let (home, host) = home();
    let plugins = home.path().join("plugins");
    let folder = make_plugin(&plugins, "dashboard", &page());
    make_plugin(&plugins, "neighbour", &page());
    let outside = home.path().join("outside.txt");
    fs::write(&outside, SECRET).unwrap();
    fs::create_dir(folder.join("sub")).unwrap();
    fs::write(folder.join("sub").join("a.JS"), "1").unwrap();

    for path in ["index.html", "", "/", "//index.html", "sub/../index.html"] {
        let asset = host.asset("dashboard", path).await.expect(path);
        assert_eq!(asset.bytes, b"<h1>demo</h1>", "{path}");
        assert_eq!(asset.content_type, "text/html; charset=utf-8");
    }
    let script = host.asset("dashboard", "sub/a.JS").await.unwrap();
    let kind = "application/javascript; charset=utf-8";
    assert_eq!(script.content_type, kind);

    let absolute = outside.to_string_lossy().into_owned();
    let drive = absolute.replace('\\', "/");
    let shared = drive.replacen(':', "$", 1);
    for path in [
        "../../outside.txt",
        "../neighbour/index.html",
        "sub/../../../outside.txt",
        "..%2F..%2Foutside.txt",
        "%2e%2e/%2e%2e/outside.txt",
        "..\\..\\outside.txt",
        "sub\\..\\..\\..\\outside.txt",
        &absolute,
        &drive,
        &format!("/{absolute}"),
        &format!("\\\\?\\{absolute}"),
        &format!("\\\\localhost\\{shared}"),
        &format!("//localhost/{shared}"),
        &format!("//?/{drive}"),
        "C:outside.txt",
        "%2Fetc%2Fpasswd",
        "/etc/passwd",
        "..",
        "sub",
        "missing.txt",
    ] {
        assert_eq!(host.asset("dashboard", path).await, None, "{path}");
    }
    for id in ["..", ".", "", "missing", "../plugins/dashboard"] {
        assert_eq!(host.asset(id, "index.html").await, None, "{id}");
    }
    host.set_enabled("dashboard", false).await.unwrap();
    assert_eq!(host.asset("dashboard", "index.html").await, None);
}

#[tokio::test]
async fn follows_no_link_out_of_the_folder_of_a_plugin() {
    let (home, host) = home();
    let plugins = home.path().join("plugins");
    let folder = make_plugin(&plugins, "dashboard", &page());
    let outside = home.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("secret.txt"), SECRET).unwrap();
    let manifest = plugin_json("linked-manifest", &page()).to_string();
    fs::write(outside.join("plugin.json"), manifest).unwrap();
    fs::create_dir(plugins.join("linked-manifest")).unwrap();
    if !link(&outside, &folder.join("linked")) {
        return;
    }
    let asset = host.asset("dashboard", "linked/secret.txt").await;
    assert_eq!(asset, None);
    files::link_file(outside.join("secret.txt"), folder.join("leak.txt")).unwrap();
    assert_eq!(host.asset("dashboard", "leak.txt").await, None);
    // One that stays inside is followed.
    files::link_file(folder.join("index.html"), folder.join("again.html")).unwrap();
    assert!(host.asset("dashboard", "again.html").await.is_some());
    let made = plugins.join("linked-manifest").join("plugin.json");
    files::link_file(outside.join("plugin.json"), &made).unwrap();
    assert_eq!(host.list().await.plugins.len(), 1);
}

#[tokio::test]
async fn installs_and_removes_a_plugin() {
    let (home, host) = home();
    let source = make_plugin(home.path(), "Demo Source", &page());
    let source = source.to_string_lossy().into_owned();
    let installed = host.install(source.clone(), None, false).await.unwrap();
    // The folder has the name of the source and the plugin its own.
    let folder = home.path().join("plugins").join("demo-source");
    assert_eq!(installed.root_dir, folder.to_string_lossy());
    assert_eq!(installed.source_url.as_deref(), Some(&*source));
    assert!(installed.installed_at.is_some());
    let id = installed.manifest.id;

    let again = host.install(source.clone(), None, false).await;
    assert_eq!(
        again.unwrap_err(),
        format!(
            "Plugin \"demo-source\" already exists at {}.",
            folder.display()
        )
    );
    assert!(folder.join("index.html").is_file());

    let state = home.path().join("userdata").join("plugins-state.json");
    let read = || serde_json::from_slice::<Value>(&fs::read(&state).unwrap()).unwrap();
    assert_eq!(read()["plugins"][&id]["enabled"], true);
    assert!(host.uninstall(&id).await.unwrap());
    assert!(!host.uninstall(&id).await.unwrap());
    assert!(!folder.exists());
    assert_eq!(read(), json!({ "plugins": {} }));
    assert!(Path::new(&source).is_dir());
}

#[tokio::test]
async fn a_failed_install_leaves_nothing() {
    let (home, host) = home();
    let empty = home.path().join("empty");
    fs::create_dir(&empty).unwrap();
    let missing = home.path().join("missing");
    let own_home = home.path().to_path_buf();
    for (source, said) in [
        (&empty, "ENOENT: no such file or directory, open"),
        (&missing, "ENOENT: no such file or directory, lstat"),
        (&own_home, "to a subdirectory of self"),
    ] {
        let source = source.to_string_lossy().into_owned();
        let failed = host.install(source, Some("new"), false).await;
        let error = failed.unwrap_err();
        assert!(error.contains(said), "{error}");
        assert!(!error.contains(".installing"), "{error}");
        let plugins = home.path().join("plugins");
        assert_eq!(fs::read_dir(plugins).unwrap().count(), 0, "{error}");
    }
}

/// The server that git clones from answers only when the test lets go.
#[tokio::test]
async fn keeps_a_plugin_out_of_the_list_until_it_is_whole() {
    let (home, host) = home();
    let host = Arc::new(host);
    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = server.local_addr().unwrap().port();
    let installing = Arc::clone(&host);
    let installed = tokio::spawn(async move {
        let source = format!("http://127.0.0.1:{port}/demo.git");
        installing.install(source, None, false).await
    });
    let limit = Duration::from_secs(60);
    let asked = tokio::time::timeout(limit, server.accept()).await;
    let asked = asked.unwrap().unwrap();
    let plugins = home.path().join("plugins");
    let names: Vec<String> = fs::read_dir(&plugins)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        matches!(&names[..], [name] if name.starts_with(".installing-")),
        "{names:?}"
    );
    drop((asked, server));
    let error = tokio::time::timeout(limit, installed).await;
    let error = error.unwrap().unwrap().unwrap_err();
    let folder = plugins.join("demo");
    assert!(error.contains(&*folder.to_string_lossy()), "{error}");
    assert!(!error.contains(".installing"), "{error}");
    assert_eq!(fs::read_dir(&plugins).unwrap().count(), 0);
}

#[tokio::test]
async fn stops_the_program_before_it_removes_a_plugin_that_could_not_be_recorded() {
    let (home, host) = home();
    let host = Arc::new(host);
    let source = make_plugin(home.path(), "demo", &program("serves"));
    let source = source.to_string_lossy().into_owned();
    // Holds the install between the folder taking its name and the record of it.
    let saving = host.saving.lock().await;
    let installing = Arc::clone(&host);
    let installed = tokio::spawn(async move { installing.install(source, None, false).await });
    let folder = home.path().join("plugins").join("demo");
    let appeared = async {
        while !folder.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    let limit = Duration::from_secs(60);
    tokio::time::timeout(limit, appeared).await.unwrap();
    let port = host.list().await.plugins[0].sidecar_port.unwrap();
    // A folder where the file belongs cannot be written.
    fs::create_dir_all(home.path().join("userdata").join("plugins-state.json")).unwrap();
    drop(saving);
    let failed = tokio::time::timeout(limit, installed).await;
    assert!(failed.unwrap().unwrap().is_err());
    assert!(!folder.exists());
    assert!(!is_reached(port).await);
}

#[test]
fn renames_onto_nothing_that_is_there() {
    let home = tempfile::tempdir().unwrap();
    let from = home.path().join("from");
    fs::create_dir(&from).unwrap();
    // `rename` alone replaces an empty folder on Unix.
    let taken = home.path().join("taken");
    fs::create_dir(&taken).unwrap();
    let refused = files::rename_new(&from, &taken).unwrap_err();
    assert_eq!(refused.kind(), std::io::ErrorKind::AlreadyExists);
    assert!(from.is_dir());
    files::rename_new(&from, &home.path().join("free")).unwrap();
    assert!(!from.exists());
}

#[test]
fn git_never_asks_for_a_password() {
    let command = clone_command("https://example.com/demo.git", Path::new("demo"));
    for (name, value) in [("GIT_TERMINAL_PROMPT", "0"), ("GCM_INTERACTIVE", "never")] {
        let mut set = command.as_std().get_envs();
        assert!(set.any(|set| set == (name.as_ref(), Some(value.as_ref()))));
    }
}

#[tokio::test]
async fn removes_only_the_link_to_a_linked_plugin() {
    let (home, host) = home();
    let source = make_plugin(home.path(), "linked", &page());
    if !link(&source, &home.path().join("a-link")) {
        return;
    }
    let named = source.to_string_lossy().into_owned();
    let installed = host.install(named, None, true).await.unwrap();
    assert!(installed.is_symlink);
    assert!(host.asset("linked", "index.html").await.is_some());
    assert!(host.uninstall("linked").await.unwrap());
    assert!(source.join("index.html").is_file());
    assert!(!home.path().join("plugins").join("linked").exists());
}

#[tokio::test]
async fn ends_a_program_at_once_when_the_server_must_go() {
    let (home, host) = home();
    let plugins = home.path().join("plugins");
    make_plugin(&plugins, "one", &program("serves"));
    let port = host.list().await.plugins[0].sidecar_port.unwrap();
    tokio::time::timeout(Duration::from_secs(10), host.programs.stop_now())
        .await
        .unwrap();
    assert!(!is_reached(port).await);
}
