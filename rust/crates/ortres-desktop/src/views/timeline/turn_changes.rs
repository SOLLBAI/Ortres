//! The line under a finished turn that says how much it changed and opens the diff.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use eframe::egui::{Button, Label, Role, Sense, Ui, WidgetInfo, vec2};
use ortres_client::store::{Rows as Table, ThreadProjection, VisibleRow};

use super::draw::Painter;
use super::tool_icon::{self, Icon};
use crate::i18n::I18n;
use crate::views::changes::turns::turns;
use crate::views::color;

const ICON_SIZE: f32 = 13.0;
const ICON_SPACE: f32 = 16.0;

#[derive(Clone, Debug, PartialEq)]
pub struct TurnChanges {
    pub run: String,
    label: String,
    added: u64,
    removed: u64,
}

/// What each turn changed, read again only when the server recorded something new.
#[derive(Default)]
pub struct ChangedTurns {
    source: Option<(Table, Table, String)>,
    by_run: HashMap<String, TurnChanges>,
}

impl ChangedTurns {
    pub fn follow(&mut self, projection: &ThreadProjection, i18n: &I18n) {
        let (checkpoints, scopes) = (&projection.checkpoints, &projection.checkpoint_scopes);
        let is_same = self.source.as_ref().is_some_and(|held| {
            Arc::ptr_eq(&held.0, checkpoints)
                && Arc::ptr_eq(&held.1, scopes)
                && held.2 == i18n.locale()
        });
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
        self.source = Some((
            Arc::clone(checkpoints),
            Arc::clone(scopes),
            i18n.locale().to_owned(),
        ));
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

impl Painter<'_> {
    pub(super) fn turn_changes(&mut self, ui: &mut Ui, changes: &TurnChanges) {
        ui.horizontal(|ui| {
            let (at, icon) = ui.allocate_exact_size(vec2(ICON_SPACE, ICON_SPACE), Sense::click());
            let muted = color(self.tokens.muted);
            tool_icon::draw(ui, at.center(), ICON_SIZE, Icon::Edit, muted);
            let button = ui.add(Button::new(self.small(&changes.label)).frame(false));
            button
                .widget_info(|| WidgetInfo::labeled(Role::Button, ui.is_enabled(), &changes.label));
            let removed = ui.visuals().error_fg_color;
            for (sign, count, tint) in [
                ("+", changes.added, crate::views::changes::ADDED),
                ("−", changes.removed, removed),
            ] {
                if count > 0 {
                    ui.add(Label::new(self.small(format!("{sign}{count}")).color(tint)));
                }
            }
            let button = button.on_hover_text(self.i18n.t("Open diff"));
            if icon.clicked() || button.clicked() {
                self.opened_changes = Some(changes.run.clone());
            }
        });
    }
}
