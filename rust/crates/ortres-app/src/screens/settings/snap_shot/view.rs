//! The SnapShots page, built from the shared settings controls.

use gpui_kit::*;
use serde_json::{Value, json};

use super::{LoadState, OnMutation, SetupStep, SnapShotModel, capture_setup_backend, copy};
use crate::theme::Theme;
use crate::ui::{
    Button, ButtonSize, ButtonVariant, Choice, Dialog, SettingsPageContainer, SettingsRow,
    SettingsSection, Switch,
};

pub struct SnapShotScreen {
    theme: Theme,
    model: SnapShotModel,
    on_mutation: OnMutation,
    recorder: Option<(FocusHandle, Subscription)>,
}

/// A pressed combination as the web writes shortcuts; a key alone is not a global shortcut.
fn shortcut_text(keys: &Keystroke) -> Option<String> {
    let held = &keys.modifiers;
    if !(held.control || held.alt || held.platform)
        || ["control", "shift", "alt", "platform"].contains(&keys.key.as_str())
    {
        return None;
    }
    let mut parts: Vec<String> = [
        (held.control, "Ctrl"),
        (held.alt, "Alt"),
        (held.shift, "Shift"),
        (held.platform, "Meta"),
    ]
    .into_iter()
    .filter(|(is_held, _)| *is_held)
    .map(|(_, name)| name.to_owned())
    .collect();
    parts.push(keys.key.to_uppercase());
    Some(parts.join("+"))
}

impl SnapShotScreen {
    pub fn new(theme: Theme, model: SnapShotModel, on_mutation: OnMutation) -> Self {
        Self {
            theme,
            model,
            on_mutation,
            recorder: None,
        }
    }

    pub fn model(&self) -> &SnapShotModel {
        &self.model
    }

    fn dispatch(&mut self, action: Value, cx: &mut Context<Self>) {
        self.model.mutate(action, &self.on_mutation);
        cx.notify();
    }

    fn button(
        &self,
        id: &'static str,
        label: impl Into<SharedString>,
        action: Value,
        cx: &mut Context<Self>,
    ) -> Button {
        Button::new(id)
            .label(label)
            .variant(ButtonVariant::Outline)
            .size(ButtonSize::Xs)
            .disabled(!self.model.can_mutate())
            .on_click(
                cx.listener(move |this, _: &ClickEvent, _: &mut Window, cx| {
                    this.dispatch(action.clone(), cx);
                }),
            )
    }

    /// A switch that sends `action`; it is off and cannot be moved while `blocked`.
    fn switch(
        &self,
        id: &'static str,
        label: &'static str,
        checked: bool,
        blocked: bool,
        action: &'static str,
        cx: &mut Context<Self>,
    ) -> Switch {
        Switch::new(format!("snap-{id}"))
            .checked(checked && !blocked)
            .disabled(blocked || !self.model.can_mutate())
            .aria_label(label)
            .on_change(cx.listener(move |this, _: &bool, _: &mut Window, cx| {
                this.dispatch(json!({ "type": action }), cx);
            }))
    }

    fn enable_row(&self, cx: &mut Context<Self>) -> SettingsRow {
        let model = &self.model;
        let mut controls = div().flex().items_center().gap_2();
        if model.enabled && !model.setup_complete() {
            controls = controls.child(self.button(
                "snap-setup",
                model.setup_button_label(),
                json!({ "type": "openSetup" }),
                cx,
            ));
        }
        let switch = Switch::new("snap-enabled")
            .checked(model.enabled)
            .disabled(!model.can_mutate() || model.setup.mode == "unavailable")
            .aria_label(copy::ENABLE_SNAPSHOTS)
            .on_change(cx.listener(|this, next: &bool, _: &mut Window, cx| {
                this.dispatch(json!({ "type": "toggleEnabled" }), cx);
                if *next {
                    this.dispatch(json!({ "type": "openSetup" }), cx);
                }
            }));
        SettingsRow::new("snap-enabled-row", copy::SNAP_SHOTS)
            .description(model.description())
            .status(model.status())
            .control(controls.child(switch))
    }

    fn shortcut_row(&mut self, window: &mut Window, cx: &mut Context<Self>) -> SettingsRow {
        let focus = match &self.recorder {
            Some((focus, _)) => focus.clone(),
            None => {
                let focus = cx.focus_handle();
                let subscription = cx.on_blur(&focus, window, |this, _, cx| {
                    if this.model.shortcut_recording {
                        this.model.shortcut_recording = false;
                        cx.notify();
                    }
                });
                self.recorder = Some((focus.clone(), subscription));
                focus
            }
        };
        let model = &self.model;
        let picker = model.setup.linux_backend.as_deref() == Some("picker");
        let managed = matches!(capture_setup_backend(&model.setup), "niri" | "hyprland");
        let mut row =
            SettingsRow::new("snap-shortcut-row", copy::CAPTURE_SHORTCUT).description(if picker {
                copy::CHOOSE_WINDOW_FROM_ANY_APP
            } else {
                copy::CAPTURE_WITHOUT_SWITCHING
            });
        if managed {
            return row.control(self.button(
                "snap-shortcut-change",
                copy::CHANGE_SHORTCUT,
                json!({ "type": "openSetup" }),
                cx,
            ));
        }
        if let Some(status) = model.shortcut_status() {
            row = row.status(status);
        }
        let saved = model.setup.shortcut_label.as_deref();
        let changed =
            !model.shortcut_draft.is_empty() && Some(model.shortcut_draft.as_str()) != saved;
        let label = if model.shortcut_recording {
            copy::PRESS_SHORTCUT_PROMPT.to_owned()
        } else if changed {
            model.shortcut_draft.clone()
        } else {
            saved.unwrap_or(copy::CHANGE_SHORTCUT).to_owned()
        };
        let record = Button::new("snap-shortcut")
            .label(label)
            .variant(ButtonVariant::Outline)
            .size(ButtonSize::Xs)
            .disabled(!model.can_mutate())
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                if let Some((focus, _)) = &this.recorder {
                    window.focus(focus, cx);
                }
                this.dispatch(json!({ "type": "startShortcutRecording" }), cx);
            }));
        let mut controls = div()
            .track_focus(&focus)
            .flex()
            .items_center()
            .gap_2()
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if !this.model.shortcut_recording {
                    return;
                }
                cx.stop_propagation();
                if event.keystroke.key == "escape" {
                    this.dispatch(json!({ "type": "cancelShortcut" }), cx);
                } else if let Some(shortcut) = shortcut_text(&event.keystroke) {
                    this.model.shortcut_recording = false;
                    this.dispatch(
                        json!({ "type": "setShortcutDraft", "shortcut": shortcut }),
                        cx,
                    );
                }
            }))
            .child(record);
        if changed {
            controls = controls
                .child(
                    self.button(
                        "snap-shortcut-save",
                        copy::SAVE,
                        json!({ "type": "saveShortcut" }),
                        cx,
                    )
                    .variant(ButtonVariant::Default),
                )
                .child(
                    self.button(
                        "snap-shortcut-cancel",
                        copy::CANCEL,
                        json!({ "type": "cancelShortcut" }),
                        cx,
                    )
                    .variant(ButtonVariant::Ghost),
                );
        }
        row.control(controls)
    }

    fn section(&mut self, window: &mut Window, cx: &mut Context<Self>) -> SettingsSection {
        let section =
            SettingsSection::new("snap-shot", copy::SNAP_SHOTS).child(self.enable_row(cx));
        if !self.model.enabled || self.model.setup.mode == "unavailable" {
            return section;
        }
        let shortcut = self.shortcut_row(window, cx);
        let model = &self.model;
        let no_text = model.app_text_unavailable();
        let switch = self.switch(
            "app-text",
            copy::INCLUDE_APP_TEXT,
            model.include_app_text,
            no_text.is_some(),
            "toggleIncludeAppText",
            cx,
        );
        let mut app_text = SettingsRow::new("snap-app-text-row", copy::INCLUDE_APP_TEXT_TITLE)
            .description(copy::INCLUDE_APP_TEXT_DESCRIPTION)
            .control(switch);
        if let Some(reason) = no_text {
            app_text = app_text.status(reason);
        }
        let sound = Choice::new("snap-sound", model.sound_selection().to_owned())
            .options([
                ("off", copy::OFF),
                ("soft-pop", copy::WHOOSH_DEFAULT),
                ("camera-shutter", copy::CLICK),
            ])
            .disabled(!model.can_mutate())
            .aria_label(copy::CAPTURE_SOUND)
            .on_pick(
                cx.listener(|this, value: &SharedString, _: &mut Window, cx| {
                    this.dispatch(json!({ "type": "setSound", "sound": value.as_ref() }), cx);
                }),
            );
        let no_effects = model.feedback_unavailable();
        let mut effects = Vec::new();
        for (id, title, description, label, checked, action) in [
            (
                "flash",
                copy::CAPTURE_FLASH,
                copy::FLASH_DESCRIPTION,
                copy::FLASH_CAPTURED_WINDOW,
                model.flash,
                "toggleFlash",
            ),
            (
                "animate",
                copy::CAPTURE_ANIMATIONS,
                copy::ANIMATE_DESCRIPTION,
                copy::ANIMATE_SNAPSHOTS,
                model.animate,
                "toggleAnimate",
            ),
        ] {
            let switch = self.switch(id, label, checked, no_effects.is_some(), action, cx);
            let mut row = SettingsRow::new(format!("snap-{id}-row"), title)
                .description(description)
                .control(switch);
            if let Some(reason) = no_effects {
                row = row.status(reason);
            }
            effects.push(row);
        }
        let mut section = section.child(app_text).child(shortcut).child(
            SettingsRow::new("snap-sound-row", copy::CAPTURE_SOUND)
                .description(copy::SOUND_DESCRIPTION)
                .control(sound),
        );
        for row in effects {
            section = section.child(row);
        }
        section
    }

    fn setup_dialog(&self, cx: &mut Context<Self>) -> Option<Dialog> {
        if !self.model.setup_open {
            return None;
        }
        let (step, text) = match self.model.setup_step {
            SetupStep::Access => (copy::ACCESS, copy::CAPTURE_READY),
            SetupStep::Shortcut => (copy::CHOOSE_SHORTCUT, copy::PRESS_SHORTCUT),
        };
        let close = self
            .button(
                "snap-setup-close",
                copy::CLOSE,
                json!({ "type": "closeSetup" }),
                cx,
            )
            .size(ButtonSize::Sm);
        let save = self
            .button(
                "snap-setup-save",
                copy::SAVE,
                json!({ "type": "saveSetup" }),
                cx,
            )
            .size(ButtonSize::Sm)
            .variant(ButtonVariant::Default);
        let listener = cx.listener(|this, _: &bool, _: &mut Window, cx| {
            this.dispatch(json!({ "type": "closeSetup" }), cx);
        });
        Some(
            Dialog::new("snap-setup-dialog")
                .open(true)
                .show_close_button(false)
                .title(copy::SET_UP_SNAPSHOTS)
                .description(step)
                .on_open_change(move |open, window, cx| listener(&open, window, cx))
                .child(div().px_6().pb_4().text_sm().child(text))
                .footer(div().flex().justify_end().gap_2().child(close).child(save)),
        )
    }
}

impl Render for SnapShotScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let notice = match self.model.state {
            LoadState::Loading => Some(copy::CHECKING_SNAPSHOTS),
            LoadState::Failed => Some(copy::CAPTURE_NEEDS_ATTENTION),
            LoadState::Disconnected => Some(copy::NOT_SUPPORTED),
            LoadState::NoPermission => Some(copy::DESKTOP_ONLY),
            LoadState::Ready if !self.model.desktop => Some(copy::DESKTOP_ONLY),
            LoadState::Ready => None,
        };
        let section = match notice {
            Some(notice) => SettingsSection::new("snap-shot", copy::SNAP_SHOTS).child(
                div()
                    .px_4()
                    .py_3()
                    .text_sm()
                    .text_color(self.theme.colors.muted_foreground)
                    .child(notice),
            ),
            None => self.section(window, cx),
        };
        let dialog = self.setup_dialog(cx);
        div()
            .relative()
            .size_full()
            .bg(self.theme.colors.background)
            .text_color(self.theme.colors.foreground)
            .child(
                div()
                    .id("settings-snap-shot")
                    .size_full()
                    .overflow_y_scroll()
                    .child(SettingsPageContainer::new("settings-snap-shot-page").child(section)),
            )
            .children(dialog)
    }
}
