//! Whose the project clones of this run are, and what Node's `ProjectCloneTracker` asks of them
//! (`layerTracker` in apps/server/src/ortresd/OrtresdProjectClones.ts).

use std::sync::{Arc, OnceLock};

use crate::source_control::source_control_rpc::SourceControlState;

pub struct ProjectClones {
    /// `None` inside: ortresd has no clones in this run, and Node's own tracker has them all.
    settled: OnceLock<Option<Arc<SourceControlState>>>,
}

pub static PROJECT_CLONES: ProjectClones = ProjectClones::new();

impl ProjectClones {
    pub const fn new() -> Self {
        Self {
            settled: OnceLock::new(),
        }
    }

    /// Once a run and before the first client, so that no clone starts while it is open whose it
    /// would be.
    pub fn settle(&self, clones: Option<Arc<SourceControlState>>) {
        let _ = self.settled.set(clones);
    }

    /// The clone of a project held here; `None` when Node's tracker has them.
    pub fn snapshot(
        &self,
        project_id: &str,
    ) -> Option<Option<super::project_clone_tracker::ProjectCloneSnapshot>> {
        match self.settled.get() {
            None => Some(None),
            Some(None) => ortres_fs::collation::alone().then_some(None),
            Some(Some(clones)) => Some(clones.clones.get(project_id)),
        }
    }

    /// The source control of this process, `None` when Node has it.
    pub fn source_control(&self) -> Option<Arc<SourceControlState>> {
        self.settled.get()?.clone()
    }

    /// Whether a deleted project's clone can be stopped here.
    pub fn are_here(&self) -> bool {
        !matches!(self.settled.get(), Some(None))
    }

    /// Without Node nobody else has clones, so there is none to stop when there are none here.
    pub fn may_delete(&self, is_alone: bool) -> bool {
        is_alone || self.are_here()
    }

    /// Ends the clone of a deleted project and removes what it wrote. Ask [`Self::are_here`] first.
    pub async fn discard(&self, project_id: &str) {
        if let Some(Some(clones)) = self.settled.get() {
            clones.clones.discard(project_id).await;
        }
    }

    /// Stops every running clone and waits for its git, which removes what it wrote. It must run
    /// on every way out of ortresd: the next run knows nothing of these clones.
    pub async fn close(&self) {
        if let Some(Some(clones)) = self.settled.get() {
            clones.clones.close().await;
        }
    }
}

#[cfg(test)]
#[path = "project_clone_host_tests.rs"]
pub(crate) mod tests;
