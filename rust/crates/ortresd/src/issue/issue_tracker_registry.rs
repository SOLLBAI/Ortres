#![allow(dead_code)]

//! Port of `apps/server/src/issue/IssueTrackerRegistry.ts`.

use std::sync::Arc;

use crate::server_issue_tracker::{IssueTrackerApi, IssueTrackerKind, StandaloneIssueTrackerApi};

pub struct IssueTrackerRegistry {
    entries: Vec<Arc<dyn IssueTrackerApi>>,
    standalone: Vec<Arc<dyn StandaloneIssueTrackerApi>>,
}

impl IssueTrackerRegistry {
    pub fn from_trackers(
        trackers: Vec<Arc<dyn IssueTrackerApi>>,
        standalone: Vec<Arc<dyn StandaloneIssueTrackerApi>>,
    ) -> Self {
        let mut entries = trackers;
        entries.extend(
            standalone
                .iter()
                .cloned()
                .map(|api| api as Arc<dyn IssueTrackerApi>),
        );
        Self {
            entries,
            standalone,
        }
    }

    pub fn from_standalone(standalone: Vec<Arc<dyn StandaloneIssueTrackerApi>>) -> Self {
        Self::from_trackers(Vec::new(), standalone)
    }

    pub fn get(&self, kind: &IssueTrackerKind) -> Option<Arc<dyn IssueTrackerApi>> {
        self.entries
            .iter()
            .rev()
            .find(|tracker| tracker.kind() == kind)
            .cloned()
    }

    pub fn kinds(&self) -> Vec<IssueTrackerKind> {
        self.entries
            .iter()
            .map(|tracker| tracker.kind().clone())
            .collect()
    }

    pub fn standalone(&self) -> &[Arc<dyn StandaloneIssueTrackerApi>] {
        &self.standalone
    }

    pub fn standalone_for(
        &self,
        kind: &IssueTrackerKind,
    ) -> Option<&Arc<dyn StandaloneIssueTrackerApi>> {
        self.standalone
            .iter()
            .find(|tracker| tracker.kind() == kind)
    }
}
