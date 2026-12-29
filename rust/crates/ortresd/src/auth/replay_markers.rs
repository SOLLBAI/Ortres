#![allow(dead_code)]

//! Replay-marker pruning, ported from `apps/server/src/auth/replayMarkers.ts` (#1137).
//!
//! DPoP and cloud proofs are consumed by creating a `<prefix><key>.bin` file in the secrets
//! directory. A marker only matters while its proof can pass the time check (about 10 minutes
//! for DPoP, 7 for cloud proofs), so markers older than a day are removed. Only
//! `<marker prefix>*.bin` names are touched: other secrets and temporary `*.tmp` files stay.
//!
//! Node runs this hourly while it owns sign-in, and ortresd while that does (`owner.rs`).

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::time::MissedTickBehavior;

use crate::auth_dpop::DPOP_REPLAY_MARKER_PREFIX;

/// `CLOUD_REPLAY_MARKER_PREFIXES` from `apps/server/src/cloud/CloudLink.ts`.
pub const CLOUD_REPLAY_MARKER_PREFIXES: [&str; 4] = [
    "cloud-mint-nonce-",
    "cloud-mint-jti-",
    "cloud-health-nonce-",
    "cloud-health-jti-",
];

/// `REPLAY_MARKER_MAX_AGE`: one day.
pub const REPLAY_MARKER_MAX_AGE_MS: i64 = 24 * 60 * 60 * 1000;

/// Whether `name` is a replay marker file.
pub fn is_replay_marker_file_name(name: &str) -> bool {
    name.ends_with(".bin")
        && (name.starts_with(DPOP_REPLAY_MARKER_PREFIX)
            || CLOUD_REPLAY_MARKER_PREFIXES
                .iter()
                .any(|prefix| name.starts_with(prefix)))
}

/// The span annotations Node records.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct PruneSummary {
    pub matched: usize,
    pub removed: usize,
    pub failed: usize,
    /// The first failure, which Node logs.
    pub first_failure: Option<String>,
}

/// Milliseconds since the epoch, floored as a JS `Date` holds them.
fn epoch_millis(time: SystemTime) -> i64 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(after) => i64::try_from(after.as_millis()).unwrap_or(i64::MAX),
        Err(before) => {
            let before = before.duration();
            let millis = i64::try_from(before.as_millis()).unwrap_or(i64::MAX);
            // Round toward negative infinity, as the float Node gets does when truncated.
            if before.subsec_nanos() % 1_000_000 != 0 {
                -millis - 1
            } else {
                -millis
            }
        }
    }
}

/// `pruneExpiredReplayMarkers`: removes replay markers in `secrets_dir` whose mtime is earlier
/// than `now_ms - REPLAY_MARKER_MAX_AGE`. A marker exactly at the cutoff stays. A marker that
/// is gone by the time it is read counts as not removed, not as a failure. Reading the
/// directory itself failing is an error, as in Node.
pub fn prune_expired_replay_markers(
    secrets_dir: &Path,
    now_ms: i64,
) -> std::io::Result<PruneSummary> {
    let cutoff = now_ms.saturating_sub(REPLAY_MARKER_MAX_AGE_MS);
    let mut summary = PruneSummary::default();
    for entry in std::fs::read_dir(secrets_dir)? {
        let entry = entry?;
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if !is_replay_marker_file_name(&name) {
            continue;
        }
        summary.matched += 1;
        let marker_path = secrets_dir.join(&name);
        // `stat` follows links, as Node's does; removal then takes the link itself.
        let outcome = std::fs::metadata(&marker_path)
            .and_then(|info| info.modified())
            .and_then(|mtime| {
                if epoch_millis(mtime) < cutoff {
                    std::fs::remove_file(&marker_path).map(|()| true)
                } else {
                    Ok(false)
                }
            });
        match outcome {
            Ok(true) => summary.removed += 1,
            Ok(false) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => {
                summary.failed += 1;
                if summary.first_failure.is_none() {
                    summary.first_failure = Some(format!("{name}: {error}"));
                }
            }
        }
    }
    Ok(summary)
}

/// Prunes now and each hour, for as long as this process runs.
pub fn prune_hourly(secrets_dir: PathBuf) {
    tokio::spawn(async move {
        let mut hourly = tokio::time::interval(Duration::from_secs(60 * 60));
        hourly.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            hourly.tick().await;
            let dir = secrets_dir.clone();
            let pruned = tokio::task::spawn_blocking(move || {
                prune_expired_replay_markers(&dir, epoch_millis(SystemTime::now()))
            });
            match pruned.await {
                Ok(Ok(summary)) if summary.failed == 0 => {}
                Ok(Ok(summary)) => tracing::warn!(
                    failed = summary.failed,
                    cause = summary.first_failure,
                    "Failed to prune some replay markers"
                ),
                Ok(Err(cause)) => {
                    tracing::warn!(%cause, "Failed to prune expired replay markers");
                }
                Err(cause) => tracing::warn!(%cause, "Failed to prune expired replay markers"),
            }
        }
    });
}

#[cfg(test)]
#[allow(clippy::panic)]
mod tests {
    use std::fs::{File, FileTimes};

    use super::*;

    const REAL_SECRET_NAMES: [&str; 18] = [
        "server-signing-key",
        "asset-access-signing-key",
        "cloud-cli-oauth-token",
        "cloud-cli-desired-link",
        "cloud-link-ed25519-key-pair",
        "cloud-link-ed25519-private-key",
        "cloud-link-ed25519-public-key",
        "cloud-mint-ed25519-public-key",
        "cloud-endpoint-runtime-config",
        "cloud-endpoint-confirmed-origin",
        "cloud-linked-user-id",
        "cloud-relay-url",
        "cloud-relay-issuer",
        "cloud-relay-environment-credential",
        "cloud-publish-agent-activity",
        "provider-env-Y29kZXg-T1BFTkFJX0FQSV9LRVk",
        "provider-auth-0f1e2d3c4b5a69788796a5b4c3d2e1f00f1e2d3c4b5a69788796a5b4c3d2e1f0",
        "usage-limit-source-aHVi",
    ];

    /// 2026-01-01T00:00:00Z.
    const NOW_MS: i64 = 1_767_225_600_000;

    fn write_aged(dir: &Path, file_name: &str, age_ms: i64) {
        let path = dir.join(file_name);
        if let Err(error) = std::fs::write(&path, [1u8]) {
            panic!("write {file_name}: {error}");
        }
        let Ok(millis) = u64::try_from(NOW_MS - age_ms) else {
            panic!("negative mtime");
        };
        let mtime = UNIX_EPOCH + Duration::from_millis(millis);
        let file = File::options().write(true).open(&path);
        let Ok(file) = file else {
            panic!("open {file_name}");
        };
        if let Err(error) = file.set_times(FileTimes::new().set_modified(mtime).set_accessed(mtime))
        {
            panic!("set times {file_name}: {error}");
        }
    }

    fn remaining(dir: &Path) -> Vec<String> {
        let Ok(entries) = std::fs::read_dir(dir) else {
            panic!("read dir");
        };
        let mut names: Vec<String> = entries
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// The case from `replayMarkers.test.ts`.
    #[test]
    fn prunes_only_replay_markers_older_than_the_max_age() {
        let Ok(dir) = tempfile::tempdir() else {
            panic!("temp dir");
        };
        let dir = dir.path();
        let just_expired = REPLAY_MARKER_MAX_AGE_MS + 1000;
        let expired = [
            "dpop-proof-old",
            "cloud-mint-jti-old",
            "cloud-mint-nonce-old",
            "cloud-health-jti-old",
            "cloud-health-nonce-old",
        ];
        for name in expired {
            write_aged(dir, &format!("{name}.bin"), just_expired);
        }
        write_aged(dir, "dpop-proof-at-max-age.bin", REPLAY_MARKER_MAX_AGE_MS);
        write_aged(
            dir,
            "dpop-proof-just-inside.bin",
            REPLAY_MARKER_MAX_AGE_MS - 1,
        );
        write_aged(
            dir,
            "dpop-proof-just-outside.bin",
            REPLAY_MARKER_MAX_AGE_MS + 1,
        );
        let thirty_days = 30 * REPLAY_MARKER_MAX_AGE_MS;
        for name in REAL_SECRET_NAMES {
            write_aged(dir, &format!("{name}.bin"), thirty_days);
        }
        write_aged(dir, "dpop-proof-no-extension", thirty_days);
        write_aged(dir, "dpop-proof-pending.bin.0000.tmp", thirty_days);
        write_aged(dir, "DPOP-PROOF-upper.bin", thirty_days);
        write_aged(dir, "x-dpop-proof-old.bin", thirty_days);
        write_aged(dir, "dpop-proof-other.BIN", thirty_days);
        if let Err(error) = std::fs::create_dir(dir.join("dpop-proof-dir.bin")) {
            panic!("mkdir: {error}");
        }

        let summary = prune_expired_replay_markers(dir, NOW_MS);
        let Ok(summary) = summary else {
            panic!("prune failed");
        };

        let mut expected: Vec<String> = REAL_SECRET_NAMES
            .iter()
            .map(|name| format!("{name}.bin"))
            .chain(
                [
                    "dpop-proof-at-max-age.bin",
                    "dpop-proof-just-inside.bin",
                    "dpop-proof-no-extension",
                    "dpop-proof-pending.bin.0000.tmp",
                    "DPOP-PROOF-upper.bin",
                    "x-dpop-proof-old.bin",
                    "dpop-proof-other.BIN",
                    "dpop-proof-dir.bin",
                ]
                .map(str::to_string),
            )
            .collect();
        expected.sort();
        assert_eq!(remaining(dir), expected);
        // The directory matches by name but is new, so it is left alone; an old one would fail
        // to be removed as a file, as Node's non-recursive `remove` does.
        assert_eq!(summary.removed, 6);
        assert_eq!(summary.failed, 0);
        assert_eq!(summary.matched, 9);
    }

    #[test]
    fn a_missing_directory_is_an_error() {
        let Ok(dir) = tempfile::tempdir() else {
            panic!("temp dir");
        };
        assert!(prune_expired_replay_markers(&dir.path().join("missing"), NOW_MS).is_err());
    }

    #[test]
    fn floors_times_before_the_epoch() {
        assert_eq!(epoch_millis(UNIX_EPOCH), 0);
        assert_eq!(epoch_millis(UNIX_EPOCH + Duration::from_micros(1500)), 1);
        assert_eq!(epoch_millis(UNIX_EPOCH - Duration::from_micros(1500)), -2);
        assert_eq!(epoch_millis(UNIX_EPOCH - Duration::from_millis(3)), -3);
    }
}
