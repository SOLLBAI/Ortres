#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::Mutex;

use pretty_assertions::assert_eq;

use super::*;
use crate::relay_client::CloudflaredRelayClientOptions;

struct Folder(PathBuf);

impl Folder {
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!("ortres-relay-{label}-{}", unique_id()));
        std::fs::create_dir_all(&path).expect("folder");
        Self(path)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// What the fake release download answers with; no test reaches the network.
const SCRIPT: &[u8] = b"#!/bin/sh\necho 'cloudflared version 2026.10.4 (built 2026-10-01)'\n";

fn asset(body: &[u8]) -> CloudflaredReleaseAsset {
    let sha256: String = Sha256::digest(body)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    CloudflaredReleaseAsset {
        url: "https://example.test/cloudflared",
        sha256: Box::leak(sha256.into_boxed_str()),
        archive: CloudflaredReleaseArchive::Binary,
    }
}

fn client(folder: &Folder, body: &[u8]) -> RelayClient {
    RelayClient::new(CloudflaredRelayClientOptions {
        base_dir: folder.0.to_string_lossy().into_owned(),
        release_asset: Some(asset(body)),
    })
}

fn services(answer: Result<&'static [u8], DownloadError>) -> InstallServices {
    InstallServices {
        download: Arc::new(move |_| Box::pin(async move { answer.map(<[u8]>::to_vec) })),
        process_is_alive: |pid| pid == i64::from(std::process::id()),
    }
}

async fn install(
    client: &RelayClient,
    services: &InstallServices,
) -> (
    Result<AvailableRelayClient, RelayClientInstallError>,
    Vec<&'static str>,
) {
    let stages = Mutex::new(Vec::new());
    let environment = RelayClientEnvironment::default();
    let installed = client
        .install(&environment, services, &|stage| {
            stages.lock().expect("stages").push(stage);
        })
        .await;
    (installed, stages.into_inner().expect("stages"))
}

fn leftovers(client: &RelayClient) -> Vec<String> {
    let managed = PathBuf::from(client.managed_path());
    let folder = managed.parent().expect("parent");
    std::fs::read_dir(folder)
        .expect("managed folder")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect()
}

#[cfg(unix)]
#[tokio::test]
async fn installs_the_pinned_client_once_and_leaves_no_scratch_files() {
    let folder = Folder::new("install");
    let client = client(&folder, SCRIPT);
    let (installed, stages) = install(&client, &services(Ok(SCRIPT))).await;
    let installed = installed.expect("installed");
    assert_eq!(installed.source, RelayClientExecutableSource::Managed);
    assert_eq!(installed.executable_path, client.managed_path());
    assert_eq!(
        stages,
        [
            "checking",
            "waiting_for_lock",
            "downloading",
            "verifying",
            "installing",
            "validating",
            "activating"
        ]
    );
    assert_eq!(leftovers(&client), ["cloudflared"]);

    let (again, stages) = install(&client, &services(Err(DownloadError::Request))).await;
    assert_eq!(again.expect("already there"), installed);
    assert_eq!(stages, ["checking"]);
}

#[tokio::test]
async fn reports_a_failed_download_and_a_wrong_checksum_and_releases_the_lock() {
    let folder = Folder::new("failed");
    let client = client(&folder, SCRIPT);
    for (answer, reason, message) in [
        (
            Err(DownloadError::Request),
            RelayClientInstallErrorReason::DownloadFailed,
            "Could not download the relay client.",
        ),
        (
            Err(DownloadError::Body),
            RelayClientInstallErrorReason::DownloadFailed,
            "Could not read the downloaded relay client binary.",
        ),
        (
            Ok(b"something else".as_slice()),
            RelayClientInstallErrorReason::InvalidChecksum,
            "Downloaded relay client checksum did not match the pinned release.",
        ),
    ] {
        let (installed, _) = install(&client, &services(answer)).await;
        let error = installed.expect_err("fails");
        assert_eq!((error.reason, error.message.as_str()), (reason, message));
        assert_eq!(leftovers(&client), Vec::<String>::new());
    }
}

#[tokio::test]
async fn waits_on_a_live_owners_lock_and_recovers_a_dead_owners() {
    let folder = Folder::new("locked");
    let client = client(&folder, SCRIPT);
    let lock = PathBuf::from(format!("{}.lock", client.managed_path()));
    std::fs::create_dir_all(&lock).expect("lock");
    // The Node server's lock: `<pid>-<uuid>`.
    let live = lock.join(format!("{}-node", std::process::id()));
    std::fs::write(&live, "").expect("owner");
    let (installed, _) = install(&client, &services(Err(DownloadError::Request))).await;
    assert_eq!(
        installed.expect_err("locked").reason,
        RelayClientInstallErrorReason::InstallLocked
    );
    assert!(live.exists());

    std::fs::rename(&live, lock.join("999999-node")).expect("dead owner");
    let (installed, stages) = install(&client, &services(Err(DownloadError::Request))).await;
    assert_eq!(
        installed.expect_err("download").reason,
        RelayClientInstallErrorReason::DownloadFailed
    );
    assert_eq!(stages, ["checking", "waiting_for_lock", "downloading"]);
    assert!(!lock.exists());
}

#[tokio::test]
async fn an_override_that_does_not_run_is_reported_and_an_unpinned_platform_has_no_download() {
    let folder = Folder::new("override");
    let client = client(&folder, SCRIPT);
    let environment = RelayClientEnvironment {
        executable_override: Some(folder.0.join("nothing").to_string_lossy().into_owned()),
        path: None,
    };
    let error = client
        .install(
            &environment,
            &services(Err(DownloadError::Request)),
            &|_| {},
        )
        .await
        .expect_err("override");
    assert_eq!(error.reason, RelayClientInstallErrorReason::OverrideMissing);

    let mut unsupported = client;
    unsupported.release_asset = None;
    let (installed, _) = install(&unsupported, &services(Err(DownloadError::Request))).await;
    assert_eq!(
        installed.expect_err("unsupported").reason,
        RelayClientInstallErrorReason::UnsupportedPlatform
    );
}
