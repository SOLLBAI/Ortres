//! Reads older settled threads, which the shell leaves out: pages for a project folder, and the
//! counts again when they may have changed (`state/olderSettledThreads.ts`).

use std::collections::HashSet;

use gpui_kit::Context;
use ortres_client::store::{OlderSettled, ShellSnapshot};
use serde_json::{Value, json};

use super::SidebarView;
use crate::live::{Live, call};

pub const METHOD: &str = "orchestration.getOlderSettledThreads";
/// `OLDER_SETTLED_PAGE_SIZE`.
pub const PAGE_SIZE: usize = 25;

/// The cut and list key the counts were read for.
type Counted = (String, i64, u64);

#[derive(Default)]
pub struct Older {
    pub loading: HashSet<String>,
    pub failed: HashSet<String>,
    counted: Option<Counted>,
    counting: bool,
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
    pub fn recount(&mut self, snapshot: &ShellSnapshot, key: u64) -> Option<Value> {
        let older = snapshot.older_settled.as_ref()?;
        let current = (older.before.clone(), older.as_of_sequence, key);
        let exact = match &self.counted {
            Some((before, at, held)) if *before == current.0 && *at == current.1 => *held == key,
            _ => snapshot.sequence == older.as_of_sequence,
        };
        if exact {
            self.counted = Some(current);
            return None;
        }
        if self.counting {
            return None;
        }
        self.counting = true;
        self.counted = Some(current);
        Some(json!({ "before": { "settledAt": older.before }, "limit": 0 }))
    }
}

/// Gives what the server answered to the store, which then tells every screen.
fn keep(cx: &Context<SidebarView>, before: &str, scope: Option<(&str, usize)>, page: Value) {
    let environment = Live::get(cx)
        .and_then(Live::data)
        .and_then(|data| data.environment(None).ok());
    if let Some(environment) = environment {
        environment.add_older_settled(before, scope, page);
    }
}

impl SidebarView {
    fn older_settled(&self) -> Option<&OlderSettled> {
        self.snapshot()?.older_settled.as_deref()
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
        let Some(older) = self.older_settled() else {
            return;
        };
        let request = page_request(older, &scope, project_ids);
        let before = older.before.clone();
        self.older.failed.remove(&scope);
        self.older.loading.insert(scope.clone());
        call(cx, METHOD, request, move |this, answer, cx| {
            this.older.loading.remove(&scope);
            match answer {
                Ok(page) => keep(cx, &before, Some((&scope, PAGE_SIZE)), page),
                Err(_) => {
                    this.older.failed.insert(scope);
                }
            }
            cx.notify();
        });
        cx.notify();
    }

    pub(super) fn recount_older(&mut self, cx: &mut Context<Self>) {
        let Some(shell) = self.shell.clone() else {
            return;
        };
        let Some(snapshot) = &shell.snapshot else {
            return;
        };
        let Some(request) = self.older.recount(snapshot, self.list.older_key) else {
            return;
        };
        let before = self
            .older_settled()
            .map(|older| older.before.clone())
            .unwrap_or_default();
        call(cx, METHOD, request, move |this, answer, cx| {
            this.older.counting = false;
            // A failed count waits for the next change.
            if let Ok(page) = answer {
                keep(cx, &before, None, page);
            }
        });
    }
}
