//! The list of files and models after an `@`, from
//! `apps/web/src/components/chat/useComposerMenuItems.ts`.

use std::sync::Arc;

use eframe::egui::{
    self, Align2, Area, Context, Frame, Id, Order, Rect, RichText, ScrollArea, Sense, Stroke, Vec2,
};
use ortres_client::composer_model_mentions::{
    format_composer_model_mention, rank_composer_model_mentions,
};
use ortres_client::model_search::ModelPickerSearchableModel;
use ortres_shared::composer_trigger::{
    PathTrigger, composer_file_link_basename, serialize_composer_file_link,
};
use ortres_shared::js_text::js_trim;
use ortres_shared::palette_search::nfc;
use serde_json::Value;

use super::backend::{Backend, Mailbox};
use crate::i18n::I18n;
use crate::views::color;
use crate::window_shell::ThemeTokens;

/// `COMPOSER_PATH_QUERY_DEBOUNCE_MS`
const SEARCH_DELAY_SECONDS: f64 = 0.12;
const MAX_QUERY_CHARS: usize = 256;
const ROW_HEIGHT: f32 = 28.0;
const MAX_ROWS: f32 = 8.0;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchTarget {
    pub cwd: String,
    pub query: String,
}

/// `ProjectEntry`
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub path: String,
    pub is_directory: bool,
}

impl Entry {
    pub fn read_all(found: &Value) -> Vec<Self> {
        let entries = found.get("entries").and_then(Value::as_array);
        entries
            .into_iter()
            .flatten()
            .filter_map(|entry| {
                Some(Self {
                    path: entry.get("path")?.as_str()?.to_owned(),
                    is_directory: entry.get("kind").and_then(Value::as_str) == Some("directory"),
                })
            })
            .collect()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Item {
    label: String,
    description: String,
    /// What accepting it writes.
    insertion: String,
    is_path: bool,
}

struct Model {
    instance_id: String,
    slug: String,
    label: String,
    searchable: ModelPickerSearchableModel,
}

#[derive(Default)]
pub struct Menu {
    trigger: Option<PathTrigger>,
    /// Where the mention starts that Escape closed the menu for.
    dismissed_at: Option<usize>,
    target: Option<SearchTarget>,
    /// When the target changed, until the search goes out.
    changed_at: Option<f64>,
    found: Option<(SearchTarget, Vec<Entry>)>,
    failure: Option<String>,
    models: Vec<Model>,
    config: Option<Arc<Value>>,
    items: Vec<Item>,
    highlighted: usize,
    scroll_to_highlighted: bool,
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key)?.as_str()
}

fn is_true(value: &Value, key: &str) -> bool {
    value.get(key) == Some(&Value::Bool(true))
}

/// `isProviderInstancePickerReady`
fn is_picker_ready(provider: &Value) -> bool {
    if !is_true(provider, "enabled")
        || !is_true(provider, "installed")
        || text(provider, "availability") == Some("unavailable")
    {
        return false;
    }
    let status = text(provider, "status");
    let models = provider.get("models").and_then(Value::as_array);
    let sub_providers = provider.get("subProviders").and_then(Value::as_array);
    let healthy = match status {
        Some("ready") => true,
        Some("warning") => sub_providers.into_iter().flatten().any(|sub_provider| {
            sub_provider.get("unavailableReason").is_none()
                && models.into_iter().flatten().any(|model| {
                    model.get("subProvider").is_some()
                        && model.get("subProvider") == sub_provider.get("name")
                })
        }),
        _ => false,
    };
    healthy
        || (sub_providers.is_none()
            && (is_true(provider, "modelsRetained")
                || (status == Some("warning")
                    && provider.get("auth").and_then(|auth| text(auth, "status"))
                        == Some("authenticated")
                    && models.is_some_and(|models| !models.is_empty()))))
}

fn read_models(config: &Value) -> Vec<Model> {
    let providers = config.get("providers").and_then(Value::as_array);
    let mut found = Vec::new();
    for provider in providers.into_iter().flatten() {
        let Some(instance_id) = text(provider, "instanceId").filter(|_| is_picker_ready(provider))
        else {
            continue;
        };
        let provider_name = text(provider, "displayName")
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .unwrap_or(instance_id);
        let models = provider.get("models").and_then(Value::as_array);
        for model in models.into_iter().flatten() {
            let Some(slug) = text(model, "slug") else {
                continue;
            };
            if is_true(model, "isLegacy") || model.get("unavailableReason").is_some() {
                continue;
            }
            let name = text(model, "name").unwrap_or(slug);
            let owned = |key| text(model, key).map(str::to_owned);
            found.push(Model {
                instance_id: instance_id.to_owned(),
                slug: slug.to_owned(),
                label: name.to_owned(),
                searchable: ModelPickerSearchableModel {
                    driver_kind: text(provider, "driver").unwrap_or_default().to_owned(),
                    provider_display_name: provider_name.to_owned(),
                    name: name.to_owned(),
                    slug: Some(slug.to_owned()),
                    short_name: owned("shortName"),
                    sub_provider: owned("subProvider"),
                    is_favorite: false,
                },
            });
        }
    }
    found
}

impl Menu {
    pub fn is_open(&self) -> bool {
        self.trigger.is_some()
    }

    pub fn has_items(&self) -> bool {
        self.is_open() && !self.items.is_empty()
    }

    /// Follows the caret. `cwd` is `None` until the thread's folder is known.
    pub fn track(&mut self, trigger: Option<PathTrigger>, cwd: Option<&str>, now: f64) {
        let start = trigger.as_ref().map(|trigger| trigger.range_start);
        if self.dismissed_at.is_some() && self.dismissed_at != start {
            self.dismissed_at = None;
        }
        let Some(trigger) = trigger.filter(|_| self.dismissed_at.is_none()) else {
            self.trigger = None;
            self.target = None;
            self.changed_at = None;
            return;
        };
        let target = cwd.map(|cwd| SearchTarget {
            cwd: cwd.to_owned(),
            query: js_trim(&trigger.query)
                .chars()
                .take(MAX_QUERY_CHARS)
                .collect(),
        });
        let changed = self.trigger.as_ref().map(|held| &held.query) != Some(&trigger.query);
        self.trigger = Some(trigger);
        if self.target != target {
            self.failure = None;
            self.changed_at = target.is_some().then_some(now);
            self.target = target;
        }
        if changed {
            self.highlighted = 0;
            self.scroll_to_highlighted = true;
            self.rebuild();
        }
    }

    /// Sends the search once typing pauses, and picks up a changed list of models.
    pub fn poll(&mut self, backend: &dyn Backend, mailbox: &Mailbox, now: f64) {
        if !self.is_open() {
            return;
        }
        let config = backend.config();
        let same = match (&self.config, &config) {
            (Some(held), Some(config)) => Arc::ptr_eq(held, config),
            (None, None) => true,
            _ => false,
        };
        if !same {
            self.models = config.as_deref().map(read_models).unwrap_or_default();
            self.config = config;
            self.rebuild();
        }
        let (Some(changed_at), Some(target)) = (self.changed_at, &self.target) else {
            return;
        };
        let wait = changed_at + SEARCH_DELAY_SECONDS - now;
        if wait > 0.0 {
            mailbox
                .ctx
                .request_repaint_after(std::time::Duration::from_secs_f64(wait));
        } else {
            self.changed_at = None;
            backend.search(target.clone(), mailbox.clone());
        }
    }

    pub fn receive(&mut self, target: SearchTarget, result: Result<Vec<Entry>, String>) {
        if self.target.as_ref() != Some(&target) {
            return;
        }
        match result {
            Ok(entries) => {
                self.found = Some((target, entries));
                self.rebuild();
            }
            Err(failure) => self.failure = Some(failure),
        }
    }

    fn is_searching(&self) -> bool {
        self.target.is_some()
            && self.failure.is_none()
            && self.found.as_ref().map(|(target, _)| target) != self.target.as_ref()
    }

    fn rebuild(&mut self) {
        let Some(trigger) = &self.trigger else {
            return;
        };
        let models = rank_composer_model_mentions(&self.models, &trigger.query, |model: &Model| {
            model.searchable.clone()
        });
        self.items = models
            .into_iter()
            .map(|model| Item {
                label: model.label.clone(),
                description: model.searchable.provider_display_name.clone(),
                insertion: format_composer_model_mention(&model.instance_id, &model.slug),
                is_path: false,
            })
            .collect();
        // Another folder's files would insert paths that do not exist here.
        let cwd = self.target.as_ref().map(|target| &target.cwd);
        let entries = self
            .found
            .iter()
            .filter(|(target, _)| Some(&target.cwd) == cwd)
            .flat_map(|(_, entries)| entries);
        self.items.extend(entries.map(|entry| {
            let name = composer_file_link_basename(&entry.path);
            let directory = entry.path[..entry.path.len() - name.len()].trim_end_matches('/');
            Item {
                label: nfc(name) + if entry.is_directory { "/" } else { "" },
                description: nfc(directory),
                insertion: serialize_composer_file_link(&entry.path),
                is_path: true,
            }
        }));
        self.highlighted = self.highlighted.min(self.items.len().saturating_sub(1));
    }

    pub fn dismiss(&mut self) {
        self.dismissed_at = self.trigger.take().map(|trigger| trigger.range_start);
        self.target = None;
        self.changed_at = None;
    }

    pub fn move_highlight(&mut self, down: bool) {
        let count = self.items.len();
        if count > 0 {
            let step = if down { 1 } else { count - 1 };
            self.highlighted = (self.highlighted + step) % count;
            self.scroll_to_highlighted = true;
        }
    }

    /// The mention to replace and its text. `None` while the files shown answer an older query.
    pub fn accept(&self) -> Option<(PathTrigger, String)> {
        let item = self.items.get(self.highlighted)?;
        if item.is_path && self.is_searching() {
            return None;
        }
        Some((self.trigger.clone()?, format!("{} ", item.insertion)))
    }

    /// Draws above `anchor`. Returns whether a row was clicked; it is then the highlighted one.
    pub fn show(&mut self, ctx: &Context, anchor: Rect, i18n: &I18n, tokens: &ThemeTokens) -> bool {
        if !self.is_open() {
            return false;
        }
        let mut clicked = false;
        Area::new(Id::unique("composer-menu"))
            .order(Order::Foreground)
            .pivot(Align2::LEFT_BOTTOM)
            .fixed_pos(anchor.left_top() - Vec2::new(0.0, 6.0))
            .show(ctx, |ui| {
                Frame::new()
                    .fill(color(tokens.card))
                    .stroke(Stroke::new(1.0, color(tokens.border)))
                    .corner_radius(10)
                    .inner_margin(4)
                    .show(ui, |ui| {
                        ui.set_width(anchor.width() - 10.0);
                        if self.items.is_empty() {
                            let message = if let Some(failure) = &self.failure {
                                i18n.t(failure)
                            } else if self.is_searching() {
                                i18n.t("Searching workspace files...")
                            } else {
                                i18n.t("No matching files or folders.")
                            };
                            ui.add_space(4.0);
                            ui.label(RichText::new(message).color(color(tokens.muted)));
                            ui.add_space(4.0);
                        } else {
                            clicked = self.rows(ui, tokens);
                        }
                    });
            });
        clicked
    }

    fn rows(&mut self, ui: &mut egui::Ui, tokens: &ThemeTokens) -> bool {
        ui.spacing_mut().item_spacing.y = 0.0;
        let mut area = ScrollArea::vertical()
            .max_height(ROW_HEIGHT * MAX_ROWS)
            .auto_shrink([false, true]);
        if std::mem::take(&mut self.scroll_to_highlighted) {
            // Keeps a row above and below in sight.
            let top = (self.highlighted as f32 - MAX_ROWS / 2.0).max(0.0) * ROW_HEIGHT;
            area = area.vertical_scroll_offset(top);
        }
        let mut clicked = None;
        area.show_rows(ui, ROW_HEIGHT, self.items.len(), |ui, visible| {
            for index in visible {
                let item = &self.items[index];
                let size = Vec2::new(ui.available_width(), ROW_HEIGHT);
                let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
                let response = ui.interact(
                    rect,
                    Id::unique(("composer-menu-row", index)),
                    Sense::click(),
                );
                if index == self.highlighted || response.hovered() {
                    ui.painter()
                        .rect_filled(rect, 6, color(tokens.accent).gamma_multiply(0.14));
                }
                response.widget_info(|| {
                    egui::WidgetInfo::selected(
                        egui::Role::ListBoxOption,
                        true,
                        index == self.highlighted,
                        &item.label,
                    )
                });
                let mut content = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(rect.shrink2(Vec2::new(8.0, 0.0)))
                        .layout(egui::Layout::left_to_right(egui::Align::Center)),
                );
                content.spacing_mut().item_spacing.x = 8.0;
                content.add(egui::Label::new(&item.label).selectable(false).truncate());
                let description = RichText::new(&item.description)
                    .small()
                    .color(color(tokens.muted));
                content.add(egui::Label::new(description).selectable(false).truncate());
                if response.clicked() {
                    clicked = Some(index);
                }
            }
        });
        if let Some(index) = clicked {
            self.highlighted = index;
        }
        clicked.is_some()
    }
}
