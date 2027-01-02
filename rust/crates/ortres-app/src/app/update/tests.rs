#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};

use sha2::{Digest as _, Sha256, Sha512};

use super::client::{Host, Outcome, base64, update};
use super::feed::{self, Release};
use super::package::{Package, UpdateSource, hex, verify};
use super::root::is_version;
use super::state::{State, Trial};
use super::system::System;
use super::{Phase, Root, Started, UpdateError, Updates, install, launch, signature};

const FEED: &str = "https://updates.example/native";
const PUBLISHER: &str = "Example, Inc.";

/// An installed copy in a folder of its own, removed at the end.
struct Installation(PathBuf);

impl Drop for Installation {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Installation {
    fn new(version: &str) -> Self {
        let folder = std::env::temp_dir().join(format!(
            "ortres-native-{}",
            ortres_client::thread_commands::uuid_v4().unwrap()
        ));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("ortres-native.marker"), "").unwrap();
        let copy = Self(folder);
        copy.add_version(version, version);
        copy.root().write_state(&State::new(version)).unwrap();
        copy
    }

    fn root(&self) -> Root {
        Root::open(&self.0).unwrap()
    }

    fn state(&self) -> State {
        self.root().read_state().unwrap()
    }

    /// Fills the folder of `folder` as an installer of `version` does.
    fn add_version(&self, folder: &str, version: &str) {
        let program = self.root().program(folder);
        let folder = program.parent().unwrap();
        std::fs::create_dir_all(folder).unwrap();
        std::fs::write(&program, version).unwrap();
        let name = program.file_name().unwrap().to_str().unwrap();
        write_package(folder, version, name, version.as_bytes());
    }
}

fn write_package(folder: &Path, version: &str, name: &str, bytes: &[u8]) {
    let files = serde_json::json!([{
        "path": name,
        "size": bytes.len(),
        "sha256": hex(&Sha256::digest(bytes)),
    }]);
    let package = serde_json::json!({ "version": version, "arch": "x64", "updates": null });
    std::fs::write(folder.join("ortres-files.json"), files.to_string()).unwrap();
    std::fs::write(folder.join("ortres-package.json"), package.to_string()).unwrap();
}

fn running(version: &str) -> Package {
    Package {
        version: version.to_owned(),
        arch: "x64".to_owned(),
        updates: Some(UpdateSource {
            feed: FEED.to_owned(),
            publisher: PUBLISHER.to_owned(),
        }),
    }
}

fn feed_of(version: &str, installer: &[u8]) -> String {
    format!(
        "version: '{version}'\nfiles:\n  - url: Ortres-Native-{version}-x64.exe\n    sha512: {}\n    size: {}\nreleaseDate: '2026-12-29T00:00:00.000Z'\n",
        base64(&Sha512::digest(installer)),
        installer.len()
    )
}

/// The world with one release in it, which each test breaks in one place.
struct FakeHost<'a> {
    copy: &'a Installation,
    feed: String,
    sent: Vec<u8>,
    publisher: Result<String, String>,
    /// The version in the installer, whatever the feed says.
    holds: String,
    agreed: Option<String>,
    damage: bool,
    unpacked: bool,
}

impl<'a> FakeHost<'a> {
    fn new(copy: &'a Installation, version: &str) -> Self {
        Self {
            copy,
            feed: feed_of(version, b"installer"),
            sent: b"installer".to_vec(),
            publisher: Ok(PUBLISHER.to_owned()),
            holds: version.to_owned(),
            agreed: Some(version.to_owned()),
            damage: false,
            unpacked: false,
        }
    }

    fn update(&mut self, from: &str) -> Result<Outcome, UpdateError> {
        let agreed = self.agreed.clone();
        update(&self.copy.root(), &running(from), self, agreed.as_deref())
    }
}

impl Host for FakeHost<'_> {
    fn read_feed(&mut self, url: &str) -> Result<String, UpdateError> {
        assert_eq!(url, format!("{FEED}/native-latest.yml"));
        Ok(self.feed.clone())
    }

    fn download(&mut self, url: &str, to: &Path, _limit: u64) -> Result<(), UpdateError> {
        assert!(url.starts_with(&format!("{FEED}/Ortres-Native-")), "{url}");
        std::fs::write(to, &self.sent).unwrap();
        Ok(())
    }

    fn publisher(&mut self, file: &Path) -> Result<String, UpdateError> {
        assert!(file.is_file());
        self.publisher.clone().map_err(UpdateError::Signature)
    }

    fn unpack(&mut self, installer: &Path, root: &Path) -> Result<(), UpdateError> {
        assert!(installer.is_file());
        assert_eq!(root, self.copy.0);
        self.unpacked = true;
        self.copy.add_version(&self.holds, &self.holds);
        if self.damage {
            std::fs::write(self.copy.root().program(&self.holds), "2.0.x").unwrap();
        }
        Ok(())
    }
}

fn trial(current: &str, previous: &str, starts: u32) -> State {
    State {
        current: current.to_owned(),
        trial: Some(Trial {
            previous: previous.to_owned(),
            starts,
        }),
        failed: None,
    }
}

#[test]
fn an_update_runs_from_the_next_start_on() {
    let copy = Installation::new("1.0.0");
    let mut host = FakeHost::new(&copy, "2.0.0");
    let outcome = host.update("1.0.0").unwrap();
    assert_eq!(outcome, Outcome::Installed("2.0.0".to_owned()));
    assert_eq!(copy.state(), trial("2.0.0", "1.0.0", 0));
    assert!(copy.root().program("1.0.0").is_file());
    assert!(!copy.root().downloads().exists());

    let mut started = Vec::new();
    launch(&copy.root(), |program, confirmation| {
        started.push(program.to_owned());
        std::fs::write(confirmation.unwrap(), "").unwrap();
        Ok(Started::Yes)
    })
    .unwrap();
    assert_eq!(started, [copy.root().program("2.0.0")]);
    assert_eq!(copy.state(), State::new("2.0.0"));

    let outcome = FakeHost::new(&copy, "2.0.0").update("2.0.0").unwrap();
    assert_eq!(outcome, Outcome::Current);
    assert!(!copy.root().version_folder("1.0.0").exists());
}

#[test]
fn a_build_without_a_feed_asks_nobody() {
    let copy = Installation::new("1.0.0");
    let mut host = FakeHost::new(&copy, "2.0.0");
    let mut package = running("1.0.0");
    package.updates = None;
    let outcome = update(&copy.root(), &package, &mut host, Some("2.0.0")).unwrap();
    assert_eq!(outcome, Outcome::Off);
    assert!(!host.unpacked);
}

#[test]
fn nothing_is_downloaded_before_the_user_agrees_to_that_version() {
    let copy = Installation::new("1.0.0");
    for agreed in [None, Some("1.5.0".to_owned())] {
        let mut host = FakeHost::new(&copy, "2.0.0");
        host.agreed = agreed;
        let outcome = host.update("1.0.0").unwrap();
        assert_eq!(outcome, Outcome::Available("2.0.0".to_owned()));
        assert!(!host.unpacked);
        assert_eq!(copy.state(), State::new("1.0.0"));
    }
}

#[test]
fn an_offer_follows_the_users_clicks() {
    let copy = Installation::new("1.0.0");
    let (sender, clicks) = std::sync::mpsc::channel();
    let updates = Updates::new(copy.root(), sender);
    let version = || "2.0.0".to_owned();
    assert!(!updates.click());
    assert!(clicks.try_recv().is_err());

    updates.settle(None, Ok(Outcome::Available(version())));
    assert_eq!(updates.phase(), Phase::Available(version()));
    assert!(!updates.click());
    assert_eq!(updates.phase(), Phase::Installing(version()));
    assert_eq!(clicks.recv().unwrap(), "2.0.0");
    assert!(!updates.click());
    assert!(clicks.try_recv().is_err());

    updates.settle(Some(version()), Err(UpdateError::Installer));
    assert_eq!(updates.phase(), Phase::Failed(version()));
    assert!(!updates.click());
    assert_eq!(clicks.recv().unwrap(), "2.0.0");
    updates.settle(Some(version()), Ok(Outcome::Installed(version())));
    // A later check finds that the installed copy is up to date.
    updates.settle(None, Ok(Outcome::Current));
    updates.settle(None, Err(UpdateError::Installer));
    assert_eq!(updates.phase(), Phase::Installed(version()));
    assert!(updates.click());
}

#[test]
fn a_start_that_another_app_took_over_judges_nothing() {
    let copy = Installation::new("1.0.0");
    FakeHost::new(&copy, "2.0.0").update("1.0.0").unwrap();
    for _ in 0..3 {
        launch(&copy.root(), |program, confirmation| {
            assert_eq!(program, copy.root().program("2.0.0"));
            assert!(confirmation.is_some());
            Ok(Started::HandedOver)
        })
        .unwrap();
        assert_eq!(copy.state(), trial("2.0.0", "1.0.0", 0));
    }
}

/// Runs the broken update and checks that the installed copy is as before.
fn refused(copy: &Installation, mut host: FakeHost<'_>) -> (UpdateError, bool) {
    let error = host.update("1.0.0").unwrap_err();
    assert_eq!(copy.state(), State::new("1.0.0"));
    assert!(copy.root().program("1.0.0").is_file());
    assert!(!copy.root().version_folder("2.0.0").exists());
    assert!(!copy.root().downloads().exists());
    (error, host.unpacked)
}

#[test]
fn a_corrupt_or_short_download_is_never_run() {
    let copy = Installation::new("1.0.0");
    for sent in [&b"installes"[..], b"install", b""] {
        let mut host = FakeHost::new(&copy, "2.0.0");
        host.sent = sent.to_vec();
        let (error, unpacked) = refused(&copy, host);
        assert!(matches!(error, UpdateError::Download(_)), "{error}");
        assert!(!unpacked);
    }
}

#[test]
fn a_wrong_or_missing_signature_is_never_run() {
    let copy = Installation::new("1.0.0");
    for publisher in [Ok("Somebody Else".to_owned()), Err("none".to_owned())] {
        let mut host = FakeHost::new(&copy, "2.0.0");
        host.publisher = publisher;
        let (error, unpacked) = refused(&copy, host);
        assert!(matches!(error, UpdateError::Signature(_)), "{error}");
        assert!(!unpacked);
    }
}

#[test]
fn a_version_that_was_not_unpacked_whole_is_not_taken() {
    let copy = Installation::new("1.0.0");
    let mut host = FakeHost::new(&copy, "2.0.0");
    host.damage = true;
    let (error, _) = refused(&copy, host);
    assert!(matches!(error, UpdateError::Package(_)), "{error}");
}

#[test]
fn an_old_installer_under_a_new_name_is_not_taken() {
    let copy = Installation::new("1.0.0");
    let mut host = FakeHost::new(&copy, "2.0.0");
    host.holds = "0.9.0".to_owned();
    refused(&copy, host);
}

#[test]
fn a_new_version_that_does_not_start_is_taken_back_at_once() {
    let copy = Installation::new("1.0.0");
    FakeHost::new(&copy, "2.0.0").update("1.0.0").unwrap();
    let mut started = Vec::new();
    launch(&copy.root(), |program, confirmation| {
        started.push(program.to_owned());
        Ok(if confirmation.is_none() {
            Started::Yes
        } else {
            Started::No
        })
    })
    .unwrap();
    let root = copy.root();
    assert_eq!(started, [root.program("2.0.0"), root.program("1.0.0")]);
    let mut expected = State::new("1.0.0");
    expected.failed = Some("2.0.0".to_owned());
    assert_eq!(copy.state(), expected);

    let outcome = FakeHost::new(&copy, "2.0.0").update("1.0.0").unwrap();
    assert_eq!(outcome, Outcome::Current);
    let outcome = FakeHost::new(&copy, "2.0.1").update("1.0.0").unwrap();
    assert_eq!(outcome, Outcome::Installed("2.0.1".to_owned()));
}

#[test]
fn a_crash_before_the_swap_leaves_the_old_version() {
    let copy = Installation::new("1.0.0");
    let root = copy.root();
    // The installer had filled one folder and half of another, and the state still names 1.0.0.
    copy.add_version("2.0.0", "2.0.0");
    let half = root.version_folder("2.1.0.partial");
    std::fs::create_dir_all(&half).unwrap();
    std::fs::write(half.join("ortres-package.json"), "{").unwrap();
    std::fs::create_dir_all(root.downloads()).unwrap();
    std::fs::write(root.downloads().join("Ortres-Native-2.1.0-x64.exe"), "x").unwrap();

    let mut started = Vec::new();
    launch(&root, |program, confirmation| {
        assert!(confirmation.is_none());
        started.push(program.to_owned());
        Ok(Started::Yes)
    })
    .unwrap();
    assert_eq!(started, [root.program("1.0.0")]);

    let outcome = FakeHost::new(&copy, "2.1.0").update("1.0.0").unwrap();
    assert_eq!(outcome, Outcome::Installed("2.1.0".to_owned()));
    assert!(!half.exists());
    assert!(!root.version_folder("2.0.0").exists());
}

#[test]
fn a_new_version_that_takes_the_machine_down_gets_one_more_start() {
    let copy = Installation::new("1.0.0");
    let root = copy.root();
    copy.add_version("2.0.0", "2.0.0");
    install(&root, "2.0.0").unwrap();
    for starts in 1..=2 {
        let mut state = root.read_state().unwrap();
        assert!(state.begin_start());
        root.write_state(&state).unwrap();
        assert_eq!(copy.state(), trial("2.0.0", "1.0.0", starts));
    }
    let mut started = Vec::new();
    launch(&root, |program, _| {
        started.push(program.to_owned());
        Ok(Started::Yes)
    })
    .unwrap();
    assert_eq!(started, [root.program("1.0.0")]);
    assert_eq!(copy.state().failed.as_deref(), Some("2.0.0"));
}

#[test]
fn a_launcher_that_ended_too_early_finds_the_confirmation() {
    let copy = Installation::new("1.0.0");
    let root = copy.root();
    copy.add_version("2.0.0", "2.0.0");
    root.write_state(&trial("2.0.0", "1.0.0", 2)).unwrap();
    std::fs::write(root.started_file("2.0.0"), "").unwrap();
    launch(&root, |program, confirmation| {
        assert_eq!(program, root.program("2.0.0"));
        assert!(confirmation.is_none());
        Ok(Started::Yes)
    })
    .unwrap();
    assert_eq!(copy.state(), State::new("2.0.0"));
}

#[test]
fn a_lost_version_or_state_file_does_not_keep_the_app_from_starting() {
    let copy = Installation::new("1.0.0");
    let root = copy.root();
    let started = |expected: &str| {
        launch(&root, |program, _| {
            assert_eq!(program, root.program(expected));
            Ok(Started::Yes)
        })
        .unwrap();
    };
    root.write_state(&trial("2.0.0", "1.0.0", 0)).unwrap();
    started("1.0.0");
    copy.add_version("1.10.0", "1.10.0");
    copy.add_version("1.9.0", "1.9.0");
    for text in ["{", r#"{"current":"../../elsewhere"}"#] {
        std::fs::write(root.folder().join("state.json"), text).unwrap();
        started("1.10.0");
    }
}

#[test]
fn an_update_over_an_unproven_one_still_goes_back_to_the_last_that_started() {
    let mut state = State::new("1.0.0");
    state.install("2.0.0");
    state.install("3.0.0");
    assert_eq!(state, trial("3.0.0", "1.0.0", 0));
    state.roll_back();
    assert_eq!(state.current, "1.0.0");
    assert_eq!(state.failed.as_deref(), Some("3.0.0"));
    state.install("3.0.0");
    assert_eq!(state, trial("3.0.0", "1.0.0", 0));
    state.install("1.0.0");
    assert_eq!(state, State::new("1.0.0"));
}

#[test]
fn only_an_installed_program_finds_its_copy() {
    let copy = Installation::new("1.0.0");
    let root = copy.root();
    let (found, version) = Root::of_program(&root.program("1.0.0")).unwrap();
    assert_eq!(found.folder(), root.folder());
    assert_eq!(version, "1.0.0");
    let elsewhere = copy.0.join("target/1.0.0/ortres-desktop.exe");
    assert!(Root::of_program(&elsewhere).is_none());
    std::fs::remove_file(copy.0.join("ortres-native.marker")).unwrap();
    assert!(Root::of_program(&root.program("1.0.0")).is_none());
}

#[test]
fn versions_are_safe_folder_names() {
    for version in ["1.2.3", "1.2.3-beta.1", "0.4.0-nightly.20261229.12"] {
        assert!(is_version(version), "{version}");
    }
    for version in [
        "",
        "..",
        "1.2",
        "1.2-3.4",
        "v1.2.3",
        "1.2.3-..",
        "1.2.3/..",
        "1.2.3-a\\b",
        " 1.2.3",
        "1.2.3+a",
    ] {
        assert!(!is_version(version), "{version}");
    }
}

#[test]
fn a_package_may_not_name_files_outside_its_folder() {
    let copy = Installation::new("1.0.0");
    let folder = copy.root().version_folder("1.0.0");
    verify(&folder, "1.0.0").unwrap();
    std::fs::write(copy.0.join("outside"), "x").unwrap();
    for name in ["../../outside", "missing"] {
        write_package(&folder, "1.0.0", name, b"x");
        assert!(matches!(
            verify(&folder, "1.0.0"),
            Err(UpdateError::Package(_))
        ));
    }
}

#[test]
fn reads_the_feed_for_this_machine() {
    let text = "version: '1.2.0'\nfiles:\n  - url: Ortres-Native-1.2.0-arm64.exe\n    sha512: YQ==\n    size: 5\n  - url: Ortres-Native-1.2.0-x64.exe\n    sha512: Yg==\n    size: 7\nreleaseDate: '2026-12-29T00:00:00.000Z'\n";
    let release = feed::parse(text, "x64").unwrap();
    assert_eq!(
        release,
        Release {
            version: "1.2.0".to_owned(),
            file: "Ortres-Native-1.2.0-x64.exe".to_owned(),
            sha512: "Yg==".to_owned(),
            size: 7,
        }
    );
    assert!(release.is_offered("1.1.0", None));
    assert!(!release.is_offered("1.1.0", Some("1.2.0")));
    assert!(!release.is_offered("1.2.0", None));
    assert!(!release.is_offered("1.3.0", None));
    assert!(!release.is_offered("1.1.0-nightly.20261229.1", None));

    for (from, to) in [
        ("version: '1.2.0'", "version: '../1'"),
        (
            "url: Ortres-Native-1.2.0-x64",
            "url: https://elsewhere.example/a-x64",
        ),
        ("    size: 7\n", ""),
        ("size: 7", "size: 99999999999999"),
        ("-x64.exe", "-ia32.exe"),
    ] {
        let broken = text.replace(from, to);
        assert!(feed::parse(&broken, "x64").is_err(), "{to}");
    }
}

#[test]
fn reads_who_signed_a_file() {
    let publisher = |answer: &str| signature::publisher(answer).ok();
    let valid = r#"{"status":0,"subject":"CN=\"Example, Inc.\", O=\"Example, Inc.\", C=US"}"#;
    assert_eq!(publisher(valid).as_deref(), Some("Example, Inc."));
    let last = r#"{"status":0,"subject":"O=\"A \"\"CN=x\"\" B\", CN=Example"}"#;
    assert_eq!(publisher(last).as_deref(), Some("Example"));
    for refused in [
        r#"{"status":2,"subject":""}"#,
        r#"{"status":3,"subject":"CN=Example"}"#,
        r#"{"status":0,"subject":"O=Example"}"#,
        "",
    ] {
        assert_eq!(publisher(refused), None, "{refused}");
    }
}

#[test]
fn encodes_checksums_as_the_feed_does() {
    for (bytes, text) in [
        ("", ""),
        ("a", "YQ=="),
        ("ab", "YWI="),
        ("abc?", "YWJjPw=="),
    ] {
        assert_eq!(base64(bytes.as_bytes()), text);
    }
}

#[test]
fn a_download_stops_at_the_size_the_feed_names() {
    let copy = Installation::new("1.0.0");
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/installer", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        for _ in 0..2 {
            let (mut socket, _) = listener.accept().unwrap();
            assert!(socket.read(&mut [0; 4096]).unwrap() > 0);
            socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\nConnection: close\r\n\r\ninstaller",
                )
                .unwrap();
        }
    });
    let mut system = System::for_feed(&url.parse().unwrap()).unwrap();
    let to = copy.0.join("download");
    system.download(&url, &to, 9).unwrap();
    assert_eq!(std::fs::read(&to).unwrap(), b"installer");
    assert!(matches!(
        system.download(&url, &to, 8),
        Err(UpdateError::Download(_))
    ));
    server.join().unwrap();
}
