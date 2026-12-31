//! The line under a finished turn that says how much it changed and opens the diff.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use ortres_client::store::{Rows as Table, ThreadProjection, VisibleRow};

use super::turns::turns;
use super::words::I18n;

#[derive(Clone, Debug, PartialEq)]
pub struct TurnChanges {
    pub run: String,
    pub label: String,
    pub added: u64,
    pub removed: u64,
}

/// What each turn changed, read again only when the server recorded something new.
#[derive(Default)]
pub struct ChangedTurns {
    source: Option<(Table, Table)>,
    by_run: HashMap<String, TurnChanges>,
}

impl ChangedTurns {
    pub fn follow(&mut self, projection: &ThreadProjection, i18n: &I18n) {
        let (checkpoints, scopes) = (&projection.checkpoints, &projection.checkpoint_scopes);
        let is_same = self
            .source
            .as_ref()
            .is_some_and(|held| Arc::ptr_eq(&held.0, checkpoints) && Arc::ptr_eq(&held.1, scopes));
        if is_same {
            return;
        }
        self.by_run = turns(checkpoints, scopes)
            .into_iter()
            .filter(|turn| turn.files > 0)
            .map(|turn| {
                let label = i18n.plural(
                    "{count, plural, one {Changed {count} file} other {Changed {count} files}}",
                    turn.files,
                );
                let changes = TurnChanges {
                    run: turn.run.clone(),
                    label,
                    added: turn.added,
                    removed: turn.removed,
                };
                (turn.run, changes)
            })
            .collect();
        self.source = Some((Arc::clone(checkpoints), Arc::clone(scopes)));
    }

    /// For each item, the turn that ends with it.
    pub fn at_ends(&self, items: &[VisibleRow]) -> Vec<Option<TurnChanges>> {
        let mut ends = vec![None; items.len()];
        let mut seen = HashSet::new();
        for (end, row) in ends.iter_mut().zip(items).rev() {
            if seen.len() == self.by_run.len() {
                break;
            }
            let changes = row.item.str("runId").and_then(|run| self.by_run.get(run));
            if let Some(changes) = changes
                && seen.insert(changes.run.as_str())
            {
                *end = Some(changes.clone());
            }
        }
        ends
    }
}
