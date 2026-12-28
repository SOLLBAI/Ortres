//! Turns at the files Node also writes: this process's own turn, and Node's lock for as long as it
//! lasts (`WriteLock::Library` and the others after it). Without Node there is only the first.

use std::sync::Arc;

use tokio::sync::{Mutex, MutexGuard};

use crate::node_calls::NodeCalls;
use crate::vcs_write::{WriteLease, WriteLock};

static LIBRARY: Mutex<()> = Mutex::const_new(());
static AGENT_PROFILES: Mutex<()> = Mutex::const_new(());
static KEYBINDINGS: Mutex<()> = Mutex::const_new(());
static SETTINGS: Mutex<()> = Mutex::const_new(());

/// Asked before each write under a turn.
pub type StillHeld = Arc<dyn Fn() -> bool + Send + Sync>;

/// Whoever wants more than one takes the library first.
#[derive(Clone, Copy)]
pub enum SharedFiles {
    /// `<data directory>/library`: the marketplace state, `mcp.json`, skills and templates.
    Library,
    AgentProfiles,
    /// `keybindings.json`. Node reads it again, and tells its subscribers, when the turn ends.
    Keybindings,
    /// `settings.json` and the secrets it names. Node reads them again, and tells its
    /// subscribers, when the turn ends.
    Settings,
}

pub struct SharedFileTurn {
    // Dropped before `_turn`: the next turn here then finds this lease on its way back.
    lease: Option<WriteLease>,
    _turn: MutexGuard<'static, ()>,
}

/// `None` when Node did not give its lock; nothing is held then.
pub async fn take_turn(
    node: Option<&Arc<NodeCalls>>,
    files: SharedFiles,
) -> Option<SharedFileTurn> {
    let (turns, lock) = match files {
        SharedFiles::Library => (&LIBRARY, WriteLock::Library),
        SharedFiles::AgentProfiles => (&AGENT_PROFILES, WriteLock::AgentProfiles),
        SharedFiles::Keybindings => (&KEYBINDINGS, WriteLock::Keybindings),
        SharedFiles::Settings => (&SETTINGS, WriteLock::Settings),
    };
    let turn = turns.lock().await;
    let lease = match node {
        Some(node) => Some(WriteLease::acquire(node, "", lock).await?),
        None => None,
    };
    Some(SharedFileTurn { lease, _turn: turn })
}

impl SharedFileTurn {
    /// Asked before each write, as Node takes its lock back from an ortresd it cannot hear.
    pub fn is_held(&self) -> bool {
        self.lease.as_ref().is_none_or(WriteLease::is_held)
    }

    /// `is_held`, for work that outlives a borrow.
    pub fn still_held(&self) -> StillHeld {
        match &self.lease {
            Some(lease) => lease.still_held(),
            None => Arc::new(|| true),
        }
    }

    /// Returns once Node has its lock back.
    pub async fn release(self) {
        if let Some(lease) = self.lease {
            lease.release().await;
        }
    }
}

#[cfg(test)]
#[path = "shared_file_turn_tests.rs"]
pub mod tests;
