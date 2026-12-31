//! Reads older settled threads, which the shell leaves out: pages for a project folder, and the
//! counts again when they may have changed (`state/olderSettledThreads.ts`).

use std::collections::{HashMap, HashSet};

use gpui_kit::Context;
use ortres_client::store::{OlderSettled, ShellSnapshot};
use serde_json::{Value, json};

use super::SidebarView;
use crate::live::{Live, call_in};

pub const METHOD: &str = "orchestration.getOlderSettledThreads";
/// `OLDER_SETTLED_PAGE_SIZE`.
pub const PAGE_SIZE: usize = 25;

/// The cut and list key the counts were read for.
type Counted = (String, i64, u64);

#[derive(Default)]
pub struct Older {
    pub loading: HashSet<String>,
    pub failed: HashSet<String>,
    /// What the counts of each environment were read for.
    counted: HashMap<String, Counted>,
    counting: HashSet<String>,
}

/// The next page of a folder; a short page before means it starts again from the cut.
pub fn page_request(older: &OlderSettled, scope: &str, project_ids: &[String]) -> Value {
    let before = older
        .cursors
        .get(scope)
        .and_then(Clone::clone)
        .unwrap_or_else(|| json!({ "settledAt": older.before }));
    json!({ "before": before, "projectIds": project_ids, "limit": PAGE_SIZE })
}

impl Older {
    /// What to ask for the counts once `key` no longer matches what they were read for.
    pub fn recount(
        &mut self,
        environment: &str,
        snapshot: &ShellSnapshot,
        key: u64,
    ) -> Option<Value> {
        let older = snapshot.older_settled.as_ref()?;
        let current = (older.before.clone(), older.as_of_sequence, key);
        let exact = match self.counted.get(environment) {
            Some((before, at, held)) if *before == current.0 && *at == current.1 => *held == key,
            _ => snapshot.sequence == older.as_of_sequence,
        };
        if exact {
            self.counted.insert(environment.to_owned(), current);
            return None;
        }
        if !self.counting.insert(environment.to_owned()) {
            return None;
        }
        self.counted.insert(environment.to_owned(), current);
        Some(json!({ "before": { "settledAt": older.before }, "limit": 0 }))
    }
}

/// Gives what the server answered to the store, which then tells every screen.
fn keep(
    cx: &Context<SidebarView>,
    environment_id: &str,
    before: &str,
    scope: Option<(&str, usize)>,
    page: Value,
) {
    let environment = Live::get(cx)
        .and_then(Live::data)
        .and_then(|data| data.environment(Some(environment_id)).ok());
    if let Some(environment) = environment {
        environment.add_older_settled(before, scope, page);
    }
}

impl SidebarView {
    /// What each environment's shell left out; the recorded one stands for the own.
    fn left_out(&self) -> Vec<(String, ShellSnapshot)> {
        let snapshots: Vec<(String, ShellSnapshot)> = self
            .sources
            .snapshots()
            .map(|(id, snapshot)| (id.to_owned(), snapshot.clone()))
            .collect();
        if !snapshots.is_empty() {
            return snapshots;
        }
        let own = self.snapshot().cloned();
        own.map(|own| (self.environment_id.clone(), own))
            .into_iter()
            .collect()
    }

    pub(super) fn load_older(
        &mut self,
        scope: String,
        project_ids: &[String],
        cx: &mut Context<Self>,
    ) {
        if self.older.loading.contains(&scope) {
            return;
        }
        for (environment, snapshot) in self.left_out() {
            let theirs: Vec<String> = project_ids
                .iter()
                .filter(|id| self.environment_of(id) == environment)
                .cloned()
                .collect();
            let Some(older) = snapshot.older_settled.filter(|_| !theirs.is_empty()) else {
                continue;
            };
            // Each store pages its own projects of the folder.
            let held = theirs.join("\n");
            let request = page_request(&older, &held, &theirs);
            let before = older.before.clone();
            self.older.failed.remove(&scope);
            self.older.loading.insert(scope.clone());
            let scope = scope.clone();
            let owner = Some(environment.clone());
            call_in(cx, owner, METHOD, request, move |this, answer, cx| {
                this.older.loading.remove(&scope);
                match answer {
                    Ok(page) => keep(cx, &environment, &before, Some((&held, PAGE_SIZE)), page),
                    Err(_) => {
                        this.older.failed.insert(scope);
                    }
                }
                cx.notify();
            });
        }
        cx.notify();
    }

    pub(super) fn recount_older(&mut self, cx: &mut Context<Self>) {
        for (environment, snapshot) in self.left_out() {
            let key = self.list.older_key;
            let Some(request) = self.older.recount(&environment, &snapshot, key) else {
                continue;
            };
            let before = snapshot
                .older_settled
                .map(|older| older.before.clone())
                .unwrap_or_default();
            let owner = Some(environment.clone());
            call_in(cx, owner, METHOD, request, move |this, answer, cx| {
                this.older.counting.remove(&environment);
                // A failed count waits for the next change.
                if let Ok(page) = answer {
                    keep(cx, &environment, &before, None, page);
                }
            });
        }
    }
}
