//! Recently visited threads and new-thread pages, in most-recent-first visit order.

use super::route::{Route, ThreadRouteTarget};

const MAX_VISITS: usize = 20;

/// A thread or a new-thread page the window visited.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum RecentTarget {
    Thread {
        environment_id: String,
        thread_id: String,
    },
    New {
        href: String,
    },
}

/// What the visit list opens for `route`, when it is a chat destination.
pub fn target_of(route: &Route) -> Option<RecentTarget> {
    match route.thread_target() {
        Some(ThreadRouteTarget::Server {
            environment_id,
            thread_id,
        }) => Some(RecentTarget::Thread {
            environment_id,
            thread_id,
        }),
        Some(ThreadRouteTarget::Draft { .. }) => Some(RecentTarget::New { href: route.href() }),
        None if route.pathname() == "/new" || route.pathname().starts_with("/draft/") => {
            Some(RecentTarget::New { href: route.href() })
        }
        None => None,
    }
}

/// A row of the switcher, with the label it shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SwitchEntry {
    pub target: RecentTarget,
    pub label: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Switcher {
    pub entries: Vec<SwitchEntry>,
    pub selected: usize,
}

impl Switcher {
    pub fn selected(&self) -> Option<&SwitchEntry> {
        self.entries.get(self.selected)
    }

    pub fn step(&mut self, reverse: bool) {
        if self.entries.is_empty() {
            return;
        }
        let len = self.entries.len();
        self.selected = if reverse {
            (self.selected + len - 1) % len
        } else {
            (self.selected + 1) % len
        };
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RecentThreads {
    visits: Vec<RecentTarget>,
}

impl RecentThreads {
    pub fn visit(&mut self, target: RecentTarget) {
        self.visits.retain(|held| held != &target);
        self.visits.insert(0, target);
        self.visits.truncate(MAX_VISITS);
    }

    pub fn visits(&self) -> &[RecentTarget] {
        &self.visits
    }

    /// The visits after the current one that `available` accepts, most recent first.
    pub fn switch_entries(
        &self,
        current: Option<&RecentTarget>,
        available: impl Fn(&RecentTarget) -> bool,
        label: impl Fn(&RecentTarget) -> String,
    ) -> Vec<SwitchEntry> {
        self.visits
            .iter()
            .filter(|target| current.is_none_or(|current| *target != current))
            .filter(|target| available(target))
            .map(|target| SwitchEntry {
                target: target.clone(),
                label: label(target),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn thread(id: &str) -> RecentTarget {
        RecentTarget::Thread {
            environment_id: "local".to_owned(),
            thread_id: id.to_owned(),
        }
    }

    fn draft(project: &str) -> RecentTarget {
        RecentTarget::New {
            href: format!("/new?project={project}"),
        }
    }

    #[test]
    fn switch_order_keeps_visits_and_skips_deleted_or_archived_threads() {
        let mut recent = RecentThreads::default();
        recent.visit(thread("a"));
        recent.visit(thread("b"));
        recent.visit(thread("deleted"));
        recent.visit(thread("archived"));
        let new = draft("site");
        recent.visit(new.clone());
        assert_eq!(
            recent.visits().to_vec(),
            vec![
                new.clone(),
                thread("archived"),
                thread("deleted"),
                thread("b"),
                thread("a")
            ]
        );

        let entries = recent.switch_entries(
            Some(&new),
            |target| matches!(target, RecentTarget::New { .. })
                || !matches!(target, RecentTarget::Thread { thread_id, .. } if thread_id == "deleted" || thread_id == "archived"),
            |target| match target {
                RecentTarget::Thread { thread_id, .. } => thread_id.clone(),
                RecentTarget::New { href } => href.clone(),
            },
        );
        assert_eq!(
            entries
                .iter()
                .map(|entry| entry.label.as_str())
                .collect::<Vec<_>>(),
            ["b", "a"]
        );

        recent.visit(thread("a"));
        let entries = recent.switch_entries(
            Some(&thread("a")),
            |_| true,
            |target| match target {
                RecentTarget::Thread { thread_id, .. } => thread_id.clone(),
                RecentTarget::New { href } => href.clone(),
            },
        );
        assert_eq!(
            entries
                .iter()
                .map(|entry| entry.label.as_str())
                .collect::<Vec<_>>(),
            ["/new?project=site", "archived", "deleted", "b"]
        );
    }

    #[test]
    fn a_new_thread_page_is_a_visit_that_can_be_returned_to() {
        let new = draft("site");
        assert_eq!(target_of(&Route::parse("/new?project=site")), Some(new));
        assert_eq!(
            target_of(&Route::parse("/draft/d-1")),
            Some(RecentTarget::New {
                href: "/draft/d-1".to_owned()
            })
        );
        assert_eq!(target_of(&Route::parse("/local/t-1")), Some(thread("t-1")));
        assert_eq!(target_of(&Route::parse("/settings/general")), None);
    }
}
