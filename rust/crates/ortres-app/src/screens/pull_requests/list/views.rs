//! The saved views of the list: a search, its filters and its order under a name
//! (`SavedViewsMenu.tsx`).

use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::component::Icon;
use gpui_kit::component::button::{Button as KitButton, ButtonVariants as _};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::*;
use ortres_client::thread_commands::uuid_v4;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::model::Search;
use super::{PullRequestList, strings as copy};
use crate::live::{self, Live};
use crate::theme::Theme;
use crate::ui::dialog::over_window;
use crate::ui::input::input_state;
use crate::ui::{Button, ButtonSize, ButtonVariant, Dialog, InputField};

/// Under this name the views are kept, as the web app names them.
const PREFERENCE: &str = "t3.pullRequests.savedViews";
const NAME_LIMIT: usize = 80;

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct SavedView {
    pub id: String,
    pub name: String,
    pub preferences: Value,
}

/// What the list holds of its views while it is open.
#[derive(Default)]
pub(super) struct Views {
    /// The view last chosen, which stays named while its filters are changed.
    selected: Option<String>,
    editor: Option<Editor>,
}

struct Editor {
    /// The view being renamed; `None` saves a new one.
    id: Option<String>,
    input: Entity<InputState>,
    focus: FocusHandle,
    failed: bool,
    _typing: Subscription,
}

fn read(cx: &App) -> Vec<SavedView> {
    Live::get(cx)
        .and_then(|live| live.preferences().values().get(PREFERENCE))
        .and_then(|value| serde_json::from_value(value.clone()).ok())
        .unwrap_or_default()
}

fn write(views: &[SavedView], cx: &mut App) -> bool {
    live::save_preferences(cx, &[(PREFERENCE, json!(views))]).is_ok()
}

/// Why `name` cannot be the name of a view (`savedViewNameError`).
pub fn name_error(name: &str, views: &[SavedView], editing: Option<&str>) -> Option<&'static str> {
    let name = name.trim();
    if name.is_empty() {
        return Some(copy::VIEW_NAME_MISSING);
    }
    if name.chars().count() > NAME_LIMIT {
        return Some(copy::VIEW_NAME_LONG);
    }
    let lower = name.to_lowercase();
    views
        .iter()
        .any(|view| Some(view.id.as_str()) != editing && view.name.to_lowercase() == lower)
        .then_some(copy::VIEW_NAME_TAKEN)
}

impl PullRequestList {
    fn selected_view<'a>(&self, views: &'a [SavedView]) -> Option<&'a SavedView> {
        let named = views
            .iter()
            .find(|view| Some(&view.id) == self.views.selected.as_ref());
        named.or_else(|| {
            let now = self.search.preferences();
            views.iter().find(|view| view.preferences == now)
        })
    }

    fn apply_view(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let views = read(cx);
        let Some(view) = views.iter().find(|view| view.id == id) else {
            return;
        };
        self.views.selected = Some(view.id.clone());
        let search = Search::from_preferences(&view.preferences);
        let query = search.query.clone();
        self.input
            .update(cx, |input, cx| input.set_value(query, window, cx));
        // The field's own change waits and would ask the same question again.
        self.change(cx, |held| *held = search);
        cx.notify();
    }

    fn update_view(&mut self, id: &str, cx: &mut Context<Self>) {
        let mut views = read(cx);
        if let Some(view) = views.iter_mut().find(|view| view.id == id) {
            view.preferences = self.search.preferences();
        }
        write(&views, cx);
        cx.notify();
    }

    fn delete_view(&mut self, id: &str, cx: &mut Context<Self>) {
        let mut views = read(cx);
        views.retain(|view| view.id != id);
        if write(&views, cx) {
            self.views.selected = None;
        }
        cx.notify();
    }

    fn edit_view(&mut self, id: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let name = match &id {
            Some(id) => read(cx)
                .into_iter()
                .find(|view| view.id == *id)
                .map(|view| view.name)
                .unwrap_or_default(),
            None if self.search.involvement == "reviewing" => copy::VIEW_PLACEHOLDER.to_owned(),
            None => String::new(),
        };
        let input = input_state(window, cx, copy::VIEW_PLACEHOLDER);
        input.update(cx, |input, cx| {
            input.set_value(name, window, cx);
            input.focus(window, cx);
        });
        let typing = cx.subscribe_in(&input, window, |this, _, event, _, cx| match event {
            InputEvent::PressEnter { .. } => this.save_view(cx),
            InputEvent::Change => cx.notify(),
            _ => {}
        });
        self.views.editor = Some(Editor {
            id,
            input,
            focus: cx.focus_handle(),
            failed: false,
            _typing: typing,
        });
        cx.notify();
    }

    fn save_view(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = &self.views.editor else {
            return;
        };
        let name = editor.input.read(cx).value().trim().to_owned();
        let editing = editor.id.clone();
        let mut views = read(cx);
        if name_error(&name, &views, editing.as_deref()).is_some() {
            return;
        }
        let id = match editing {
            Some(id) => {
                if let Some(view) = views.iter_mut().find(|view| view.id == id) {
                    view.name = name;
                }
                id
            }
            None => {
                let Ok(id) = uuid_v4() else {
                    return;
                };
                views.push(SavedView {
                    id: id.clone(),
                    name,
                    preferences: self.search.preferences(),
                });
                id
            }
        };
        if write(&views, cx) {
            self.views.selected = Some(id);
            self.views.editor = None;
        } else if let Some(editor) = &mut self.views.editor {
            editor.failed = true;
        }
        cx.notify();
    }

    fn close_editor(&mut self, cx: &mut Context<Self>) {
        self.views.editor = None;
        cx.notify();
    }

    /// The "Views" button of the toolbar and its menu.
    pub(super) fn views_button(&self, cx: &mut Context<Self>) -> AnyElement {
        let views = read(cx);
        let selected = self.selected_view(&views);
        let now = self.search.preferences();
        let modified = selected.is_some_and(|view| view.preferences != now);
        let mut label = selected.map_or(copy::VIEWS, |view| &view.name).to_owned();
        if modified {
            label.push_str(" *");
        }
        let selected = selected.map(|view| view.id.clone());
        let screen = cx.entity().downgrade();
        KitButton::new("list-views")
            .secondary()
            .outline()
            .icon(AssetIcon::Bookmark)
            .label(label)
            .dropdown_caret(true)
            .accessibility_label(copy::SAVED_VIEWS)
            .dropdown_menu(move |mut menu, _, _| {
                for view in &views {
                    let current = selected.as_ref() == Some(&view.id) && !modified;
                    let icon = if current {
                        AssetIcon::Check
                    } else {
                        AssetIcon::Bookmark
                    };
                    let (screen, id) = (screen.clone(), view.id.clone());
                    menu = menu.item(
                        PopupMenuItem::new(view.name.clone())
                            .icon(Icon::new(icon))
                            .on_click(move |_, window, cx| {
                                let _ =
                                    screen.update(cx, |this, cx| this.apply_view(&id, window, cx));
                            }),
                    );
                }
                if !views.is_empty() {
                    menu = menu.separator();
                }
                let held = screen.clone();
                menu = menu.item(
                    PopupMenuItem::new(copy::SAVE_VIEW)
                        .icon(Icon::new(AssetIcon::Plus))
                        .on_click(move |_, window, cx| {
                            let _ = held.update(cx, |this, cx| this.edit_view(None, window, cx));
                        }),
                );
                let Some(id) = selected.clone() else {
                    return menu;
                };
                if modified {
                    let (screen, id) = (screen.clone(), id.clone());
                    menu = menu.item(PopupMenuItem::new(copy::UPDATE_VIEW).on_click(
                        move |_, _, cx| {
                            let _ = screen.update(cx, |this, cx| this.update_view(&id, cx));
                        },
                    ));
                }
                let (held, renamed) = (screen.clone(), id.clone());
                let screen = screen.clone();
                menu.item(
                    PopupMenuItem::new(copy::RENAME_VIEW).on_click(move |_, window, cx| {
                        let id = Some(renamed.clone());
                        let _ = held.update(cx, |this, cx| this.edit_view(id, window, cx));
                    }),
                )
                .item(
                    PopupMenuItem::new(copy::DELETE_VIEW).on_click(move |_, _, cx| {
                        let _ = screen.update(cx, |this, cx| this.delete_view(&id, cx));
                    }),
                )
            })
            .into_any_element()
    }

    /// The dialog that names a view.
    pub(super) fn view_dialog(
        &self,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let editor = self.views.editor.as_ref()?;
        let written = editor.input.read(cx).value();
        let wrong = name_error(&written, &read(cx), editor.id.as_deref());
        // An empty field only holds the button back.
        let said = if editor.failed {
            Some(copy::VIEW_SAVE_FAILED)
        } else {
            wrong.filter(|_| !written.is_empty())
        };
        let title = if editor.id.is_some() {
            copy::RENAME_VIEW_TITLE
        } else {
            copy::SAVE_VIEW_TITLE
        };
        let body = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(div().text_sm().child(copy::VIEW_NAME))
            .child(
                InputField::new("list-view-name", editor.input.clone())
                    .aria_label(copy::VIEW_NAME)
                    .into_any_element(),
            )
            .children(said.map(|said| {
                div()
                    .text_sm()
                    .text_color(theme.colors.destructive)
                    .child(said)
            }));
        let footer = div()
            .flex()
            .gap_2()
            .child(
                Button::new("list-view-cancel")
                    .label(copy::CANCEL)
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Sm)
                    .on_click(cx.listener(|this, _, _, cx| this.close_editor(cx))),
            )
            .child(
                Button::new("list-view-save")
                    .label(copy::SAVE)
                    .size(ButtonSize::Sm)
                    .disabled(wrong.is_some())
                    .on_click(cx.listener(|this, _, _, cx| this.save_view(cx))),
            );
        let screen = cx.entity().downgrade();
        let escaped = screen.clone();
        let dialog = Dialog::new("list-view")
            .open(true)
            .title(title)
            .description(copy::VIEW_HINT)
            .child(body)
            .footer(footer)
            .on_open_change(move |_, _, cx| {
                let _ = screen.update(cx, |this, cx| this.close_editor(cx));
            });
        let layer = over_window(dialog, &editor.focus, window, move |_, cx| {
            let _ = escaped.update(cx, |this, cx| this.close_editor(cx));
        });
        Some(layer.into_any_element())
    }
}
