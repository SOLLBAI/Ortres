//! Every case of `AntigravityInstallation.test.ts` drives `resolve`, `start` or `remove`, which
//! other parts port. These cover the branches of lines 1–454.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::HashMap;
use std::sync::Arc;

use futures::future::BoxFuture;

use pretty_assertions::assert_eq;
use serde_json::json;

use super::*;
use crate::process_runner::{ChildProcessHandle, ChildProcessSpawner};
use crate::provider::model_manifest::ModelManifestData;

const ID: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

struct NoProcess;

impl ChildProcessSpawner for NoProcess {
    fn spawn(
        &self,
        _: String,
        _: Vec<String>,
        _: Option<String>,
        _: Option<HashMap<String, String>>,
        _: bool,
        _: bool,
        _: u64,
    ) -> BoxFuture<'static, Result<Arc<dyn ChildProcessHandle>, serde_json::Value>> {
        panic!("no process is started")
    }
}

fn services(platform: &str, manifest: serde_json::Value) -> AntigravityInstallationServices {
    let manifest: Arc<ModelManifestData> = Arc::new(serde_json::from_value(manifest).unwrap());
    AntigravityInstallationServices {
        manifest_current: Arc::new(move || Arc::clone(&manifest)),
        http: Arc::new(|_| panic!("no request is made")),
        spawner: Arc::new(NoProcess),
        platform: platform.to_owned(),
        arch: "x64".to_owned(),
        environment: HashMap::new(),
        now: Arc::new(|| 0),
    }
}

fn host_platform() -> &'static str {
    ortres_shared::host_process::platform()
}

fn installation(base_dir: &Path, platform: &str) -> AntigravityInstallation {
    AntigravityInstallation::new(
        AntigravityInstallationOptions {
            base_dir: base_dir.to_owned(),
            ..AntigravityInstallationOptions::default()
        },
        services(platform, json!({ "version": 1, "currentModels": {} })),
    )
}

#[test]
fn starts_idle_in_the_platform_directory() {
    let base = tempfile::tempdir().unwrap();
    let installation = installation(base.path(), "linux");
    assert_eq!(
        installation.managed_directory,
        base.path().join("tools/antigravity-acp").join("linux-x64")
    );
    assert_eq!(installation.executable_name, "antigravity");
    assert!(installation.supported);
    let state = installation.state.borrow().clone();
    assert_eq!(state.driver, "antigravity");
    // TypeScript never sets these keys for Antigravity, so they are left off the wire.
    let wire = serde_json::to_value(&state).unwrap();
    assert_eq!(wire.get("executablePath"), None);
    assert_eq!(wire.get("source"), None);
    assert_eq!(state.phase, ProviderInstallPhase::Idle);
    assert_eq!(state.version, None);
    assert!(!is_running(&state));
}

#[test]
fn release_records_keep_their_field_names_and_check_the_id() {
    let record = InstalledRelease {
        release_id: ID.to_owned(),
        version: "1.2.3".to_owned(),
        executable: InstalledExecutable {
            name: "antigravity".to_owned(),
            bytes: 7,
        },
    };
    let encoded = encode_installed_release(&record).unwrap();
    assert_eq!(
        encoded,
        format!(
            r#"{{"releaseId":"{ID}","version":"1.2.3","executable":{{"name":"antigravity","bytes":7}}}}"#
        )
    );
    assert_eq!(decode_installed_release(&encoded).unwrap(), record);
    assert!(decode_installed_release(&encoded.replace('a', "A")).is_err());
    assert_eq!(
        encode_active_release(&ActiveRelease {
            release_id: ID.to_owned()
        })
        .unwrap(),
        format!(r#"{{"releaseId":"{ID}"}}"#)
    );
}

#[test]
fn recognizes_the_cli_by_its_file_name() {
    assert!(is_antigravity_cli(&["C:\\tools\\AGY.exe"]));
    assert!(is_antigravity_cli(&["/usr/bin/other", "antigravity"]));
    assert!(!is_antigravity_cli(&["/usr/bin/agy-helper", "agy.sh", ""]));
}

#[test]
fn failures_keep_an_installation_error_and_wrap_anything_else() {
    let wrap = wrap_failure("resolve", "Could not resolve.");
    let own = installation_error("verify", "Own.", None);
    assert_eq!(wrap(own.clone().into()), own);
    let wrapped = wrap(anyhow::anyhow!("boom"));
    assert_eq!(wrapped.to_string(), "Could not resolve.");
    assert_eq!(wrapped.cause.as_deref(), Some("boom"));
    assert!(is_acp_process_exited_error(
        &AntigravityAuthFailure::AcpProcessExited {
            code: Some(1),
            signal: None
        }
    ));
    assert!(!is_acp_process_exited_error(&AntigravityAuthFailure::Other));
}

#[test]
fn records_are_bounded_and_executables_checked_by_size() {
    let base = tempfile::tempdir().unwrap();
    let installation = installation(base.path(), "win32");
    let record = base.path().join("active.json");
    std::fs::write(&record, format!(r#"{{"releaseId":"{ID}"}}"#)).unwrap();
    assert_eq!(
        installation
            .read_record::<ActiveRelease>(&record)
            .unwrap()
            .release_id,
        ID
    );
    std::fs::write(&record, vec![b' '; 8 * 1024 + 1]).unwrap();
    let error = installation
        .read_record::<ActiveRelease>(&record)
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "The managed runtime record is invalid. Reinstall Antigravity."
    );
    assert!(installation.executable_file(&record, Some(8 * 1024 + 1)));
    assert!(!installation.executable_file(&record, Some(1)));
    assert!(!installation.executable_file(base.path(), None));
    assert_eq!(
        installation
            .inspect_managed_file(&record, 8 * 1024 + 1)
            .unwrap(),
        ManagedFileState::Ok
    );
    assert_eq!(
        installation.inspect_managed_file(&record, 1).unwrap(),
        ManagedFileState::Changed
    );
    assert_eq!(
        installation
            .inspect_managed_file(&base.path().join("missing"), 1)
            .unwrap(),
        ManagedFileState::Incomplete
    );
}

#[tokio::test]
async fn a_release_is_locked_and_then_removed() {
    let base = tempfile::tempdir().unwrap();
    let installation = installation(base.path(), host_platform());
    let release = installation.versions_directory.join(ID);
    std::fs::create_dir_all(&release).unwrap();
    let executable = release.join("agy");
    std::fs::write(&executable, "x").unwrap();
    std::fs::write(release.join(RELEASE_RECORD), "{}").unwrap();
    installation
        .lock_release_directory(&release, &executable, true)
        .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&release).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o500);
    }
    installation
        .remove_release_directory(&release)
        .await
        .unwrap();
    assert!(!release.exists());
    installation
        .remove_release_directory(&release)
        .await
        .unwrap();
}

#[cfg(unix)]
#[test]
fn a_linked_managed_root_is_refused() {
    let base = tempfile::tempdir().unwrap();
    let installation = installation(base.path(), "linux");
    std::fs::create_dir_all(installation.managed_directory.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(base.path(), &installation.managed_directory).unwrap();
    let error = installation
        .ensure_real_managed_root("install")
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "The managed Antigravity directory is a symbolic link. Remove it and reinstall."
    );
    let error = installation
        .lock_release_directory(base.path(), &base.path().join("agy"), true)
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "The managed Antigravity runtime contains an unexpected symbolic link. Reinstall it."
    );
    installation
        .lock_release_directory(base.path(), &base.path().join("agy"), false)
        .unwrap();
}

#[tokio::test]
async fn a_second_holder_of_the_managed_lock_is_told_so() {
    let base = tempfile::tempdir().unwrap();
    let installation = installation(base.path(), host_platform());
    std::fs::create_dir_all(installation.managed_directory.parent().unwrap()).unwrap();
    let contended = installation
        .with_managed_lock("remove", async {
            installation
                .with_managed_lock_after("activate", &[], async {})
                .await
        })
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(
        contended.to_string(),
        "Another Antigravity installation is already in progress. Try again."
    );
    assert!(AntigravityInstallation::is_lock_contention_error(
        &contended
    ));
    installation
        .with_managed_lock_after("activate", &[], async {})
        .await
        .unwrap();
    assert_eq!(lock_delays().len(), 60);
    assert_eq!(
        lock_delays()[..4],
        [25, 50, 100, 150].map(Duration::from_millis)
    );
}

#[test]
fn a_withdrawn_release_is_not_eligible() {
    let base = tempfile::tempdir().unwrap();
    let manifest = json!({
        "version": 1,
        "currentModels": {},
        "compatibility": [{
            "driver": "antigravity",
            "t3CodeRange": ">=0.0.0",
            "ranges": [
                { "range": "<2.0.0", "status": "broken" },
                { "range": ">=2.0.0", "status": "supported" },
            ],
        }],
    });
    let installation = AntigravityInstallation::new(
        AntigravityInstallationOptions {
            base_dir: base.path().to_owned(),
            ..AntigravityInstallationOptions::default()
        },
        services("linux", manifest),
    );
    installation.ensure_eligible("2.0.0").unwrap();
    let error = installation.ensure_eligible("1.0.0").unwrap_err();
    assert_eq!(error.operation, "verify");
    assert_eq!(
        error.to_string(),
        "This Antigravity release was withdrawn. Check for updates and try again."
    );
}

#[tokio::test]
async fn update_checks_follow_the_settings() {
    for (settings, enabled) in [
        (Ok(json!({ "enableProviderUpdateChecks": true })), true),
        (Ok(json!({})), false),
        (Err("unreadable".to_owned()), false),
    ] {
        let options = layer_options(
            PathBuf::new(),
            Arc::new(move || {
                let settings = settings.clone();
                Box::pin(async move { settings })
            }),
        );
        assert_eq!((options.update_checks_enabled.unwrap())().await, enabled);
    }
}
