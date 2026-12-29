use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering as Counted};

use pretty_assertions::assert_eq;

use super::super::scan_desktop_apps::{HarnessDiscoveryInput, HarnessDiscoveryService};
use super::*;

fn manifest(value: serde_json::Value) -> ExtensionManifest {
    parse_extension_manifest(&value.to_string()).unwrap()
}

#[test]
fn keeps_the_highest_installed_version_of_one_extension() {
    let version = |version: &str| {
        manifest(serde_json::json!({
            "publisher": "saoudrizwan", "name": "claude-dev", "version": version
        }))
    };
    let manifests = [version("4.1.27"), version("4.1.28"), version("4.1.27")];
    assert_eq!(newest_extensions(&manifests), [1]);
}

#[test]
fn treats_a_versioned_manifest_as_newer_than_one_without_a_version() {
    let unknown = manifest(serde_json::json!({
        "publisher": "commandcode", "name": "commandcode-vscode"
    }));
    let versioned = manifest(serde_json::json!({
        "publisher": "commandcode", "name": "commandcode-vscode", "version": "0.2.6"
    }));
    assert_eq!(newest_extensions(&[unknown, versioned]), [1]);
}

#[test]
fn compares_dotted_versions_numerically() {
    let compare = |left, right| compare_versions(Some(left), Some(right));
    assert_eq!(compare("4.1.28", "4.1.27"), Ordering::Greater);
    assert_eq!(compare("7.8.32", "7.10.1"), Ordering::Less);
    assert_eq!(compare("1.0.0", "1.0.0"), Ordering::Equal);
    // A part that is not a number compares the whole texts, as `localeCompare` does.
    assert_eq!(compare("1.0.beta", "1.0.alpha"), Ordering::Greater);
    assert_eq!(compare_versions(None, Some("0")), Ordering::Less);
}

fn host(platform: &str, home: &str, environment: &[(&str, &str)]) -> ScanHost {
    ScanHost {
        home: home.to_owned(),
        platform: platform.to_owned(),
        environment: environment
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect(),
    }
}

#[test]
fn looks_in_npm_bun_scoop_and_the_tools_own_bin_folder_on_windows() {
    let host = host(
        "win32",
        r"C:\Users\me",
        &[("APPDATA", r"C:\Users\me\AppData\Roaming")],
    );
    let candidates =
        user_bin_candidates(&host, &|parts| parts.join("\\"), "opencode", &["opencode"]);
    for expected in [
        r"C:\Users\me\AppData\Roaming\npm\opencode.cmd",
        r"C:\Users\me\.bun\bin\opencode.exe",
        r"C:\Users\me\scoop\shims\opencode.exe",
        r"C:\Users\me\.opencode\bin\opencode.exe",
    ] {
        assert!(
            candidates.iter().any(|found| found == expected),
            "{expected}"
        );
    }
}

#[test]
fn uses_the_tools_short_name_for_its_home_folder() {
    let candidates = user_bin_candidates(
        &host("linux", "/home/me", &[]),
        &|parts| parts.join("/"),
        "kilo-code",
        &["kilo"],
    );
    for expected in ["/home/me/.kilo/bin/kilo", "/home/me/.bun/bin/kilo"] {
        assert!(
            candidates.iter().any(|found| found == expected),
            "{expected}"
        );
    }
}

#[test]
fn offers_opencode_desktop_only_on_windows() {
    let environment = host(
        "win32",
        "",
        &[
            ("LOCALAPPDATA", r"C:\Local"),
            ("ProgramFiles", r"C:\Programs"),
        ],
    )
    .environment;
    let join = |parts: &[&str]| parts.join("\\");
    let candidates = desktop_binary_candidates("win32", &environment, &join);
    assert_eq!(candidates.len(), 2);
    assert_eq!(
        candidates[0].2,
        r"C:\Local\Programs\@opencodedesktop\resources\opencode-cli.exe"
    );
    assert!(desktop_binary_candidates("linux", &environment, &join).is_empty());
}

#[test]
fn finds_the_script_of_an_npm_shim_after_its_node_check() {
    let shim = "IF EXIST \"%dp0%\\node.exe\" (\r\n)\r\n\"%_prog%\"  \"%dp0%\\node_modules\\cli.js\" %*\r\n";
    assert_eq!(shim_relative_target(shim), Some(r"node_modules\cli.js"));
    assert_eq!(shim_relative_target("no shim here"), None);
}

#[test]
fn add_install_caps_and_dedupes() {
    let mut found = Found::new();
    for index in 0..8 {
        let path = format!("/bin/{index}");
        add_install(&mut found, "codex", install("cli", None, path));
    }
    add_install(
        &mut found,
        "codex",
        install("cli", None, "/bin/0".to_owned()),
    );
    assert_eq!(found["codex"].len(), MAX_INSTALLS);
}

/// A home of fake programs: nothing here is ever run.
#[cfg(unix)]
#[test]
fn scans_config_folders_path_programs_and_extensions() {
    use std::os::unix::fs::PermissionsExt as _;

    let folder = tempfile::tempdir().unwrap();
    let home = folder.path().join("home");
    let bin = folder.path().join("bin");
    let extensions = home.join(".vscode/extensions");
    let write = |path: &Path, content: &str| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    write(&bin.join("cline"), "#!/bin/sh\n");
    std::fs::create_dir_all(home.join(".cline")).unwrap();
    for version in ["1.0.0", "2.0.0"] {
        let extension = extensions.join(format!("saoudrizwan.claude-dev-{version}"));
        let manifest = serde_json::json!({
            "publisher": "saoudrizwan", "name": "claude-dev", "version": version
        });
        write(&extension.join("package.json"), &manifest.to_string());
    }
    let text = |path: &Path| path.to_str().unwrap().to_owned();
    let scanned = scan_harnesses(
        &host("linux", &text(&home), &[("PATH", &text(&bin))]),
        "2026-01-01T00:00:00.000Z".to_owned(),
    );

    let cline = scanned
        .harnesses
        .iter()
        .find(|harness| harness.id == "cline")
        .unwrap();
    assert_eq!(cline.version.as_deref(), Some("2.0.0"));
    let installs: Vec<_> = cline
        .installs
        .iter()
        .map(|install| (install.kind.as_str(), install.path.clone()))
        .collect();
    assert_eq!(
        installs,
        [
            ("config-folder", text(&home.join(".cline"))),
            ("cli", text(&bin.join("cline"))),
            (
                "vscode-extension",
                text(&extensions.join("saoudrizwan.claude-dev-2.0.0"))
            ),
        ]
    );
    assert_eq!(scanned.scanned_roots[0], text(&extensions));
    assert_eq!(scanned.scanned_at, "2026-01-01T00:00:00.000Z");
}

fn result(root: &str) -> HarnessDiscoveryResult {
    HarnessDiscoveryResult {
        harnesses: Vec::new(),
        scanned_at: "1970-01-01T00:00:00.000Z".to_owned(),
        scanned_roots: vec![root.to_owned()],
    }
}

#[tokio::test]
async fn shares_one_in_flight_scan_between_concurrent_fresh_calls() {
    let scans = Arc::new(AtomicUsize::new(0));
    let gate = Arc::new(tokio::sync::Notify::new());
    let (counted, waited) = (scans.clone(), gate.clone());
    let discovery = Arc::new(HarnessDiscoveryService::make(
        Arc::new(move || {
            let (counted, waited) = (counted.clone(), waited.clone());
            Box::pin(async move {
                counted.fetch_add(1, Counted::SeqCst);
                waited.notified().await;
                Ok(result("scan"))
            })
        }),
        Arc::new(|| 0),
        Arc::new(String::new),
    ));
    let fresh = HarnessDiscoveryInput { fresh: true };
    let calls = futures::future::join(discovery.discover(fresh), discovery.discover(fresh));
    // Polled after both calls wait, the second on the first's scan.
    let ((first, second), ()) = futures::future::join(calls, async {
        tokio::task::yield_now().await;
        gate.notify_one();
    })
    .await;
    assert_eq!(scans.load(Counted::SeqCst), 1);
    assert_eq!(first, second);
}

#[tokio::test]
async fn rate_limits_fresh_scans_while_keeping_the_ordinary_cache() {
    let now = Arc::new(AtomicI64::new(0));
    let scans = Arc::new(AtomicUsize::new(0));
    let (clock, counted) = (now.clone(), scans.clone());
    let discovery = HarnessDiscoveryService::make(
        Arc::new(move || {
            let scan = counted.fetch_add(1, Counted::SeqCst);
            Box::pin(async move { Ok(result(&format!("scan-{scan}"))) })
        }),
        Arc::new(move || clock.load(Counted::SeqCst)),
        Arc::new(String::new),
    );
    let fresh = HarnessDiscoveryInput { fresh: true };
    let ordinary = HarnessDiscoveryInput::default();
    let first = discovery.discover(fresh).await;
    assert_eq!(discovery.discover(fresh).await, first);
    now.fetch_add(4_000, Counted::SeqCst);
    assert_eq!(discovery.discover(fresh).await, first);
    assert_eq!(scans.load(Counted::SeqCst), 1);
    now.fetch_add(1_000, Counted::SeqCst);
    let rescanned = discovery.discover(fresh).await;
    assert!(rescanned != first);
    assert_eq!(discovery.discover(ordinary).await, rescanned);
    assert_eq!(scans.load(Counted::SeqCst), 2);
    now.fetch_add(30_000, Counted::SeqCst);
    discovery.discover(ordinary).await;
    assert_eq!(scans.load(Counted::SeqCst), 3);
}

#[cfg(unix)]
const TREE: &str =
    include_str!("../../../../../fixtures/golden/server.discoverHarnesses/tree.json");
const NODE_ANSWERS: &str =
    include_str!("../../../../../fixtures/golden/server.discoverHarnesses/node.ndjson");

/// The recorded answers with `root` for `<root>`. The clock's answer is left out.
#[cfg(unix)]
fn recorded(root: &str, name: &str) -> serde_json::Value {
    let answers = NODE_ANSWERS.replace("<root>", root);
    let answer = answers
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .find(|line| line["name"] == name)
        .unwrap();
    let mut answer = answer["exit"]["ok"].clone();
    answer.as_object_mut().unwrap().remove("scannedAt");
    answer
}

/// The scan's answer for the recorded machine. Programs this one has in the two fixed system
/// folders are left out: Node recorded without them.
#[cfg(unix)]
fn answer_at(root: &str) -> serde_json::Value {
    let host = host(
        "darwin",
        &format!("{root}/home"),
        &[("PATH", &format!("{root}/bin"))],
    );
    let mut answer = serde_json::to_value(scan_harnesses(&host, "time".to_owned())).unwrap();
    answer.as_object_mut().unwrap().remove("scannedAt");
    let harnesses = answer["harnesses"].as_array_mut().unwrap();
    for harness in harnesses.iter_mut() {
        let installs = harness["installs"].as_array_mut().unwrap();
        installs.retain(|install| install["path"].as_str().unwrap().starts_with(root));
    }
    harnesses.retain(|harness| !harness["installs"].as_array().unwrap().is_empty());
    answer
}

#[cfg(unix)]
#[test]
fn answers_as_node_did_in_the_recorded_cases() {
    use std::os::unix::fs::PermissionsExt as _;

    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let text = root.to_str().unwrap();
    assert_eq!(
        answer_at(text),
        recorded(text, "finds nothing on an empty machine")
    );

    let tree: serde_json::Map<String, serde_json::Value> = serde_json::from_str(TREE).unwrap();
    for (file, contents) in &tree {
        let (path, contents) = (root.join(file), contents.as_str().unwrap());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, contents).unwrap();
        if contents.starts_with("#!") {
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    assert_eq!(
        answer_at(text),
        recorded(text, "finds what is installed on a fresh scan")
    );
}
