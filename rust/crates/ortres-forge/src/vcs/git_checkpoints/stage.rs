//! `captureCheckpoint` up to `git write-tree`: fills the scratch index with the folder's files.

use serde_json::Value;

use super::Capture;
use crate::checkpoint_untracked_blobs::Nothing;

/// What a filled index tells the rest of a capture.
pub(super) struct Staged {
    /// `untracked !== undefined`: the capture may remember the blobs of its untracked files.
    pub remembers_untracked: bool,
    pub untracked: Nothing,
    pub staging_ms: i64,
}

impl Capture<'_> {
    pub(super) async fn stage(&self) -> Result<Staged, Value> {
        todo!("STAGE")
    }
}
