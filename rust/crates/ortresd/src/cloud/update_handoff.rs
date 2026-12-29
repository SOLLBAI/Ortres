//! `apps/server/src/cloud/updateHandoff.ts`: whether an update is about to start this server
//! again, which then goes on with the same tunnel.

use std::path::Path;
use std::time::{Duration, SystemTime};

use super::service_protocol::{
    SERVICE_STATE_FILE, SERVICE_STOP_MARKER_FILE, service_state_has_pending_update,
};

/// `DESKTOP_UPDATE_RESTART_MARKER_FILE` in packages/contracts.
const DESKTOP_MARKER_FILE: &str = "desktop-update-restart";
const DESKTOP_MARKER_TTL: Duration = Duration::from_secs(60);

/// Asked once, as the desktop app's marker is gone afterwards.
pub fn restarts_for_update(base_dir: &Path) -> bool {
    let runtime_dir = base_dir.join("runtime");
    desktop_restarts(&runtime_dir) || service_hands_over(&runtime_dir)
}

/// `desktopUpdateRestartPending`.
fn desktop_restarts(runtime_dir: &Path) -> bool {
    let marker = runtime_dir.join(DESKTOP_MARKER_FILE);
    let Ok(metadata) = std::fs::metadata(&marker) else {
        return false;
    };
    // One that stays is too old for the next shutdown that asks.
    let _ = std::fs::remove_file(&marker);
    metadata.modified().is_ok_and(|written_at| {
        let age = SystemTime::now().duration_since(written_at);
        // A marker from the future is as new as Node takes it for.
        age.map_or(true, |age| age < DESKTOP_MARKER_TTL)
    })
}

/// `pendingUpdateHandoffExists`.
fn service_hands_over(runtime_dir: &Path) -> bool {
    std::fs::read(runtime_dir.join(SERVICE_STATE_FILE))
        .is_ok_and(|state| service_state_has_pending_update(&String::from_utf8_lossy(&state)))
        && !runtime_dir.join(SERVICE_STOP_MARKER_FILE).exists()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::fs::{File, FileTimes, create_dir, write};

    use super::*;

    fn home() -> tempfile::TempDir {
        let home = tempfile::tempdir().unwrap();
        create_dir(home.path().join("runtime")).unwrap();
        home
    }

    #[test]
    fn a_marker_of_the_desktop_app_counts_once_and_for_a_minute() {
        let home = home();
        assert!(!restarts_for_update(home.path()));
        let marker = home.path().join("runtime").join(DESKTOP_MARKER_FILE);
        write(&marker, "").unwrap();
        assert!(restarts_for_update(home.path()));
        assert!(!marker.exists());
        assert!(!restarts_for_update(home.path()));

        let file = File::create(&marker).unwrap();
        let old = SystemTime::now() - Duration::from_secs(61);
        file.set_times(FileTimes::new().set_modified(old)).unwrap();
        drop(file);
        assert!(!restarts_for_update(home.path()));
        assert!(!marker.exists());
    }

    #[test]
    fn a_service_that_was_told_to_stop_does_not_hand_over() {
        let home = home();
        let runtime_dir = home.path().join("runtime");
        write(runtime_dir.join(SERVICE_STATE_FILE), "not a state").unwrap();
        assert!(!restarts_for_update(home.path()));
        write(
            runtime_dir.join(SERVICE_STATE_FILE),
            r#"{"update":{"status":"pending"}}"#,
        )
        .unwrap();
        assert!(restarts_for_update(home.path()));
        write(runtime_dir.join(SERVICE_STOP_MARKER_FILE), "").unwrap();
        assert!(!restarts_for_update(home.path()));
    }
}
