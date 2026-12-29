//! The home of a server that was not told one: `~/.ortres`, where an old `~/.t3` is moved to first.
//! Port of `packages/shared/src/legacyHomeMigration.ts` and of `migrateHomeBeforeCli`
//! (apps/server/src/bin.ts).
//!
//! Node copies the folder where it cannot be renamed because another drive is mounted on it. It then
//! has to rename the old folder too, which fails for the same reason, so nothing is copied here.

use std::path::{Path, PathBuf};

use anyhow::bail;

use super::is_home_owned;
use crate::antigravity_auth_support::rule_copies_json::{LinkType, create_link};
use crate::os_jank::resolve_base_dir;

pub const LEGACY_HOME: &str = ".t3";
const HOME: &str = ".ortres";
/// `MOVED_MARKER_FILENAME`.
const MOVED_NOTE: &str = "MOVED_TO_ORTRES";
/// `OWNERSHIP_STATE_DIRS`.
const STATE_DIRS: [&str; 2] = ["userdata", "dev"];

#[derive(Debug, PartialEq, Eq)]
enum Move {
    Moved,
    NothingToMove,
    /// Node takes the new folder then, so that one starts empty and hides what the link leads to.
    IsLink,
    InUse,
    Failed(String),
}

/// Keeps every path recorded under the old home working.
fn leave_pointer(legacy: &Path, new: &Path) {
    let (link, target) = (legacy.to_string_lossy(), new.to_string_lossy());
    if create_link(&link, &target, LinkType::Junction).is_ok() {
        return;
    }
    let note = format!(
        "Ortres now keeps its data in {}.\nThis note is left so older tools can find it.\n",
        new.display()
    );
    let left = std::fs::create_dir_all(legacy)
        .and_then(|()| std::fs::write(legacy.join(MOVED_NOTE), note));
    if let Err(error) = left {
        eprintln!(
            "[server] Could not leave a pointer at {}: {error}",
            legacy.display()
        );
    }
}

async fn move_home(legacy: &Path, new: &Path) -> Move {
    if new.exists() || !legacy.is_dir() {
        return Move::NothingToMove;
    }
    match std::fs::symlink_metadata(legacy) {
        Ok(found) if found.file_type().is_symlink() => return Move::IsLink,
        Ok(_) => {}
        Err(error) => return Move::Failed(error.to_string()),
    }
    for state_dir in STATE_DIRS {
        // Also by a server from before the lock, which Node does not notice.
        if is_home_owned(&legacy.join(state_dir)).await {
            return Move::InUse;
        }
    }
    if let Err(error) = std::fs::rename(legacy, new) {
        return Move::Failed(error.to_string());
    }
    leave_pointer(legacy, new);
    Move::Moved
}

/// Moves the old home if there is one that nothing uses, and says so. `kept` is
/// `ORTRES_LEGACY_HOME`. Never for a server that was told its home.
pub async fn usual_home(home_directory: &str, kept: Option<&str>) -> anyhow::Result<PathBuf> {
    let user = Path::new(home_directory);
    if !user.is_absolute() {
        bail!(
            "The home folder of this user is not known. Pass --base-dir to say which folder to use."
        );
    }
    let (legacy, new) = (user.join(LEGACY_HOME), user.join(HOME));
    let (from, to) = (legacy.display(), new.display());
    match move_home(&legacy, &new).await {
        Move::NothingToMove => Ok(PathBuf::from(resolve_base_dir(None, kept, home_directory))),
        Move::Moved => {
            eprintln!("[server] Moved {from} to {to}.");
            Ok(new)
        }
        Move::IsLink => bail!(
            "{from} is a link, so it was not moved to {to}. Pass --base-dir to say which folder to use."
        ),
        Move::InUse => {
            eprintln!(
                "[server] {from} is in use by a running server; keeping it as the data folder."
            );
            Ok(legacy)
        }
        Move::Failed(reason) => {
            eprintln!("[server] Could not move {from} to {to} ({reason}); keeping {from}.");
            Ok(legacy)
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
#[path = "legacy_home_tests.rs"]
mod tests;
