//! The dialog that adds or changes a project script (`projectScriptEditor.tsx`).

use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::Button as KitButton;
use gpui_kit::component::input::{InputEvent, InputState, TextareaState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{Disableable as _, Icon};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::rules::{self, Draft};
use super::{ScriptsRow, strings};
use crate::data::{ORCHESTRATION_OPERATE, SETTINGS_WRITE};
use crate::live::commands::{Question, ask, holds, reason};
use crate::theme::Theme;
use crate::ui::dialog::open_with_content;
use crate::ui::input::{input_state, textarea_state};
use crate::ui::{Button, ButtonVariant, InputField, Switch, TextareaField};

/// The switches of the dialog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Toggle {
    OnCreate,
    Wait,
    OnSettle,
    StopOnSettle,
    OpenPreview,
}

pub struct Editor {
    owner: Entity<ScriptsRow>,
    /// `None` for a new script.
    id: Option<String>,
    draft: Draft,
    /// The shortcut before the change; one that stays the same is not sent.
    held_keybinding: String,
    name: Entity<InputState>,
    keybinding: Entity<InputState>,
    command: Entity<TextareaState>,
    preview_url: Entity<InputState>,
    saving: bool,
    error: Option<String>,
    _keys: Subscription,
    _typed: Subscription,
    _submits: [Subscription; 2],
}

impl Editor {
    pub fn open(
        owner: Entity<ScriptsRow>,
        id: Option<String>,
        draft: Draft,
        window: &mut Window,
        cx: &mut App,
    ) {
        let title = if id.is_some() {
            strings::EDIT_TITLE
        } else {
            strings::ADD_TITLE
        };
        let body = cx.new(|cx| Self::new(owner, id, draft, window, cx));
        let name = body.read(cx).name.clone();
        open_with_content(window, cx, move |dialog, _, _| {
            dialog
                .title(title)
                .w(px(512.))
                // A stray click beside it would throw away what was typed.
                .overlay_closable(false)
                .child(body.clone())
        });
        name.update(cx, |name, cx| name.focus(window, cx));
    }

    pub fn new(
        owner: Entity<ScriptsRow>,
        id: Option<String>,
        draft: Draft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut field = |hint: &'static str, value: &str| {
            let input = input_state(window, cx, hint);
            input.update(cx, |input, cx| {
                input.set_value(value.to_owned(), window, cx);
            });
            input
        };
        let name = field(strings::NAME_EXAMPLE, &draft.name);
        let keybinding = field(strings::PRESS_SHORTCUT, &draft.keybinding);
        let preview_url = field(strings::PREVIEW_EXAMPLE, &draft.preview_url);
        let command = textarea_state(window, cx, strings::COMMAND_EXAMPLE);
        command.update(cx, |input, cx| {
            input.set_value(draft.command.clone(), window, cx);
        });
        let view = cx.weak_entity();
        // Before the app's own shortcuts, which would otherwise run instead of being recorded.
        let keys = cx.intercept_keystrokes(move |event, window, cx| {
            let _ = view.update(cx, |this, cx| this.record_keys(event, window, cx));
        });
        // The last switch depends on whether there is an address.
        let typed = cx.observe(&preview_url, |_, _, cx| cx.notify());
        let submits = [&name, &preview_url].map(|field| {
            cx.subscribe_in(field, window, |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.submit(window, cx);
                }
            })
        });
        Self {
            owner,
            id,
            held_keybinding: draft.keybinding.clone(),
            draft,
            name,
            keybinding,
            command,
            preview_url,
            saving: false,
            error: None,
            _keys: keys,
            _typed: typed,
            _submits: submits,
        }
    }

    fn record_keys(&mut self, event: &KeystrokeEvent, window: &mut Window, cx: &mut Context<Self>) {
        let focus = self.keybinding.read(cx).focus_handle(cx);
        if !focus.is_focused(window) || !holds(cx, SETTINGS_WRITE) {
            return;
        }
        let next = match event.keystroke.key.as_str() {
            "tab" | "escape" => return,
            "backspace" | "delete" => String::new(),
            _ => rules::recorded_keybinding(&event.keystroke),
        };
        cx.stop_propagation();
        self.keybinding
            .update(cx, |input, cx| input.set_value(next, window, cx));
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        let mut draft = self.draft.clone();
        draft.name = self.name.read(cx).value().to_string();
        draft.command = self.command.read(cx).value().to_string();
        draft.preview_url = self.preview_url.read(cx).value().to_string();
        draft.keybinding = self.keybinding.read(cx).value().to_string();
        self.error = if holds(cx, ORCHESTRATION_OPERATE) {
            draft.problem().map(str::to_owned)
        } else {
            Some(strings::NOT_ALLOWED.to_owned())
        };
        cx.notify();
        if self.error.is_some() {
            return;
        }
        self.saving = true;
        let changed = draft.keybinding != self.held_keybinding;
        let keybinding = changed.then_some(draft.keybinding.as_str());
        let (view, handle) = (cx.weak_entity(), window.window_handle());
        let id = self.id.as_deref();
        self.owner.update(cx, |owner, cx| {
            owner.submit(id, &draft, keybinding, cx, move |_, answer, cx| {
                let failed = answer.err().map(|error| reason(&error));
                let is_saved = failed.is_none();
                let shown = view.update(cx, |this, cx| {
                    this.saving = false;
                    this.error = failed;
                    cx.notify();
                });
                if is_saved && shown.is_ok() {
                    let _ = handle.update(cx, |_, window, cx| window.close_dialog(cx));
                }
            });
        });
    }

    fn delete(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.id.clone() else {
            return;
        };
        let name = self.name.read(cx).value().to_string();
        let question = Question {
            title: strings::DELETE_TITLE.replace("{name}", &name).into(),
            description: strings::DELETE_DETAIL.into(),
            confirm: strings::DELETE_ACTION.into(),
            destructive: true,
        };
        let owner = self.owner.clone();
        ask(window, cx, question, move |window, cx| {
            let handle = window.window_handle();
            owner.update(cx, |owner, cx| owner.delete(&id, handle, cx));
            // The question closes by itself; this closes the dialog under it.
            window.defer(cx, |window, cx| window.close_dialog(cx));
        });
    }

    fn flag(&mut self, toggle: Toggle) -> &mut bool {
        match toggle {
            Toggle::OnCreate => &mut self.draft.on_create,
            Toggle::Wait => &mut self.draft.wait,
            Toggle::OnSettle => &mut self.draft.on_settle,
            Toggle::StopOnSettle => &mut self.draft.stop_on_settle,
            Toggle::OpenPreview => &mut self.draft.open_preview,
        }
    }

    fn render_switch(
        &mut self,
        toggle: Toggle,
        label: &'static str,
        applies: bool,
        disabled: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let checked = *self.flag(toggle);
        let view = cx.entity();
        h_flex()
            .justify_between()
            .gap_3()
            .px_3()
            .py_2()
            .rounded(theme.sizes.radius_md)
            .border_1()
            .border_color(theme.colors.border.opacity(0.7))
            .when(!applies, |line| line.opacity(0.6))
            .child(div().min_w_0().child(label))
            .child(
                Switch::new(format!("script-{toggle:?}"))
                    .checked(checked)
                    .disabled(disabled || !applies)
                    .aria_label(label)
                    .on_change(move |checked, _, cx| {
                        let checked = *checked;
                        view.update(cx, |this, cx| {
                            *this.flag(toggle) = checked;
                            cx.notify();
                        });
                    }),
            )
    }
}

fn field(label: &'static str, input: impl IntoElement) -> Div {
    v_flex()
        .gap_1p5()
        .child(div().font_weight(FontWeight::MEDIUM).child(label))
        .child(input)
}

impl Render for Editor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let disabled = self.saving || !holds(cx, ORCHESTRATION_OPERATE);
        let has_url = !self.preview_url.read(cx).value().trim().is_empty();
        let help = |text: &'static str| {
            div()
                .text_xs()
                .text_color(theme.colors.muted_foreground)
                .child(text)
        };
        let glyph = rules::ICONS
            .into_iter()
            .find(|(id, _, _)| *id == self.draft.icon);
        let glyph = glyph.unwrap_or(rules::ICONS[0]).2;
        let view = cx.entity();
        let icons = KitButton::new("script-icon")
            .outline()
            .size(px(32.))
            .flex_shrink_0()
            .icon(glyph)
            .accessibility_label(strings::CHOOSE_ICON)
            .disabled(disabled)
            .dropdown_menu(move |menu, _, cx| {
                let current = view.read(cx).draft.icon.clone();
                rules::ICONS
                    .into_iter()
                    .fold(menu, |menu, (id, name, icon)| {
                        let view = view.clone();
                        menu.item(
                            PopupMenuItem::new(name)
                                .icon(Icon::new(icon))
                                .checked(id == current)
                                .on_click(move |_, _, cx| {
                                    view.update(cx, |this, cx| {
                                        this.draft.icon = id.to_owned();
                                        cx.notify();
                                    });
                                }),
                        )
                    })
            });
        let switches = [
            (Toggle::OnCreate, strings::ON_CREATE, true),
            (Toggle::Wait, strings::WAIT, self.draft.on_create),
            (Toggle::OnSettle, strings::WHEN_SETTLED, true),
            (Toggle::StopOnSettle, strings::STOP_SETTLED, true),
            (Toggle::OpenPreview, strings::AUTO_PREVIEW, has_url),
        ];
        let switches: Vec<_> = switches
            .into_iter()
            .map(|(toggle, label, applies)| {
                self.render_switch(toggle, label, applies, disabled, &theme, cx)
            })
            .collect();
        let save = match (self.saving, &self.id) {
            (true, _) => strings::SAVING,
            (false, Some(_)) => strings::SAVE_CHANGES,
            (false, None) => strings::SAVE_ACTION,
        };
        v_flex()
            .gap_4()
            .text_sm()
            .child(
                div()
                    .text_color(theme.colors.muted_foreground)
                    .child(strings::ABOUT),
            )
            .child(
                v_flex()
                    .id("script-fields")
                    .gap_4()
                    .max_h(px(520.))
                    .overflow_y_scroll()
                    .child(field(
                        strings::NAME,
                        h_flex().gap_2().child(icons).child(
                            div().flex_1().child(
                                InputField::new("script-name", self.name.clone())
                                    .aria_label(strings::NAME)
                                    .disabled(disabled),
                            ),
                        ),
                    ))
                    .child(
                        field(
                            strings::KEYBINDING,
                            InputField::new("script-keybinding", self.keybinding.clone())
                                .aria_label(strings::KEYBINDING)
                                .readonly(true)
                                .disabled(disabled || !holds(cx, SETTINGS_WRITE)),
                        )
                        .child(help(strings::KEYBINDING_HELP)),
                    )
                    .child(field(
                        strings::COMMAND,
                        TextareaField::new("script-command", self.command.clone())
                            .aria_label(strings::COMMAND)
                            .height(px(70.))
                            .disabled(disabled),
                    ))
                    .child(
                        field(
                            strings::PREVIEW_URL,
                            InputField::new("script-preview-url", self.preview_url.clone())
                                .aria_label(strings::PREVIEW_URL)
                                .disabled(disabled),
                        )
                        .child(help(strings::PREVIEW_HELP)),
                    )
                    .children(switches)
                    .children(
                        self.error
                            .clone()
                            .map(|error| div().text_color(theme.colors.destructive).child(error)),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .when(self.id.is_some(), |buttons| {
                        buttons.child(
                            Button::new("script-delete")
                                .label(strings::DELETE)
                                .variant(ButtonVariant::DestructiveOutline)
                                .disabled(disabled)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.delete(window, cx);
                                })),
                        )
                    })
                    .child(div().flex_1())
                    .child(
                        Button::new("script-cancel")
                            .label(strings::CANCEL)
                            .variant(ButtonVariant::Outline)
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("script-save")
                            .label(save)
                            .disabled(disabled)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.submit(window, cx);
                            })),
                    ),
            )
    }
}
