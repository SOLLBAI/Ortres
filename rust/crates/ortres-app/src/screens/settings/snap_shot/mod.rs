//! Settings → Snap Shot (S23, #4187): snapshots settings, sound/effects and shortcut setup from
//! `SnapShotSettings.tsx`, `SnapShotSetupDialog.tsx`, `CaptureShortcutConfig.tsx` and their logic.
//! Recorded fixture state, one mutation callback (F4 desktop bridge/client settings), F2 theme
//! tokens, private controls per F3 #4145 until F3 lands.

pub mod strings;

use std::sync::Arc;

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use crate::theme::Theme;

pub use strings as copy;

type OnMutation = Arc<dyn Fn(&Value) + Send + Sync>;

#[derive(Clone, Debug, PartialEq)]
pub enum LoadState {
    Loading,
    Failed,
    Disconnected,
    NoPermission,
    Ready,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct SnapShotState {
    /// `direct`, `portal` or `unavailable`.
    pub mode: String,
    pub linux_backend: Option<String>,
    pub message: Option<String>,
    pub shortcut_registered: bool,
    pub shortcut_label: Option<String>,
    pub shortcut_pending: bool,
    pub shortcut_verified: bool,
    pub shortcut_binding: bool,
    pub shortcut_action_registered: bool,
    pub shortcut_message: Option<String>,
    pub gnome_status: Option<String>,
    pub kde_status: Option<String>,
    pub hyprland_status: Option<String>,
    pub linux_feedback_available: bool,
    pub desktop_name: Option<String>,
    pub mac_screen_recording: Option<bool>,
    pub mac_accessibility: Option<bool>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SnapShotModel {
    pub state: LoadState,
    pub can_write: bool,
    pub desktop: bool,
    pub enabled: bool,
    pub include_app_text: bool,
    pub play_sound: bool,
    pub sound: String,
    pub flash: bool,
    pub animate: bool,
    pub setup: SnapShotState,
    pub setup_open: bool,
    pub setup_step: SetupStep,
    pub setup_busy: bool,
    pub shortcut_dialog_open: bool,
    pub shortcut_recording: bool,
    pub shortcut_draft: String,
    pub shortcut_saved: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetupStep {
    Access,
    Shortcut,
}

impl Default for SnapShotModel {
    fn default() -> Self {
        Self {
            state: LoadState::Ready,
            can_write: true,
            desktop: true,
            enabled: false,
            include_app_text: false,
            play_sound: true,
            sound: "whoosh".to_owned(),
            flash: true,
            animate: true,
            setup: SnapShotState::default(),
            setup_open: false,
            setup_step: SetupStep::Access,
            setup_busy: false,
            shortcut_dialog_open: false,
            shortcut_recording: false,
            shortcut_draft: String::new(),
            shortcut_saved: false,
        }
    }
}

impl SnapShotModel {
    pub fn from_fixture(value: &Value) -> Self {
        let settings = value.get("settings").cloned().unwrap_or_else(|| json!({}));
        let state = value.get("state").cloned().unwrap_or_else(|| json!({}));
        let text =
            |value: &Value, key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned);
        let flag = |value: &Value, key: &str, fallback: bool| {
            value.get(key).and_then(Value::as_bool).unwrap_or(fallback)
        };
        let loading = match value.get("connection").and_then(Value::as_str) {
            Some("loading") => LoadState::Loading,
            Some("failed") => LoadState::Failed,
            Some("disconnected") => LoadState::Disconnected,
            _ if value.get("canManageAccess").and_then(Value::as_bool) == Some(false) => {
                LoadState::NoPermission
            }
            _ => LoadState::Ready,
        };
        Self {
            state: loading,
            can_write: flag(value, "canWrite", true),
            desktop: flag(value, "desktop", true),
            enabled: flag(&settings, "snapShotEnabled", false),
            include_app_text: flag(&settings, "snapShotIncludeAppText", false),
            play_sound: flag(&settings, "snapShotPlaySound", true),
            sound: text(&settings, "snapShotSound").unwrap_or_else(|| "whoosh".to_owned()),
            flash: flag(&settings, "snapShotFlash", true),
            animate: flag(&settings, "snapShotAnimate", true),
            setup: SnapShotState {
                mode: text(&state, "mode").unwrap_or_else(|| "direct".to_owned()),
                linux_backend: text(&state, "linuxBackend"),
                message: text(&state, "message"),
                shortcut_registered: flag(&state, "shortcutRegistered", false),
                shortcut_label: text(&state, "shortcutLabel"),
                shortcut_pending: flag(&state, "shortcutPending", false),
                shortcut_verified: flag(&state, "shortcutVerified", false),
                shortcut_binding: flag(&state, "shortcutBinding", false),
                shortcut_action_registered: flag(&state, "shortcutActionRegistered", false),
                shortcut_message: text(&state, "shortcutMessage"),
                gnome_status: text(&state, "gnomeStatus"),
                kde_status: text(&state, "kdeStatus"),
                hyprland_status: text(&state, "hyprlandStatus"),
                linux_feedback_available: flag(&state, "linuxFeedbackAvailable", false),
                desktop_name: text(&state, "desktopName"),
                mac_screen_recording: state.get("macScreenRecording").and_then(Value::as_bool),
                mac_accessibility: state.get("macAccessibility").and_then(Value::as_bool),
            },
            ..Self::default()
        }
    }

    pub fn recorded() -> Self {
        Self::from_fixture(&serde_json::from_str(include_str!("fixture.json")).unwrap_or(json!({})))
    }

    pub fn can_mutate(&self) -> bool {
        self.state == LoadState::Ready && self.can_write
    }

    /// `snapShotDescription`.
    pub fn description(&self) -> &'static str {
        if self.setup.mode == "portal" && capture_setup_backend(&self.setup) == "picker" {
            "Automatic capture isn't available here. Choose a window instead."
        } else {
            copy::CAPTURE_DESCRIPTION
        }
    }

    /// `snapShotSetupButtonLabel`.
    pub fn setup_button_label(&self) -> String {
        if capture_setup_access_ready(&self.setup) {
            return copy::MANAGE_CAPTURE.to_owned();
        }
        match capture_setup_desktop_name(&self.setup) {
            Some(desktop) => format!("Set up {desktop} capture"),
            None => copy::CONTINUE_SETUP.to_owned(),
        }
    }

    /// `snapShotSoundPatch` applied locally and sent through the callback.
    pub fn set_sound(&mut self, sound: &str, on_mutation: &OnMutation) {
        if !self.can_mutate() {
            return;
        }
        self.sound = sound.to_owned();
        self.play_sound = sound != "off";
        let patch = if sound == "off" {
            json!({ "snapShotPlaySound": false })
        } else {
            json!({ "snapShotPlaySound": true, "snapShotSound": sound })
        };
        on_mutation(&json!({ "type": "updateSettings", "patch": patch }));
    }

    pub fn mutate(&mut self, action: Value, on_mutation: &OnMutation) {
        if !self.can_mutate() {
            return;
        }
        match action.get("type").and_then(Value::as_str) {
            Some("toggleEnabled") => {
                self.enabled = !self.enabled;
                on_mutation(
                    &json!({ "type": "updateSettings", "patch": { "snapShotEnabled": self.enabled } }),
                );
            }
            Some("toggleIncludeAppText") => {
                self.include_app_text = !self.include_app_text;
                on_mutation(
                    &json!({ "type": "updateSettings", "patch": { "snapShotIncludeAppText": self.include_app_text } }),
                );
            }
            Some("toggleFlash") => {
                self.flash = !self.flash;
                on_mutation(
                    &json!({ "type": "updateSettings", "patch": { "snapShotFlash": self.flash } }),
                );
            }
            Some("toggleAnimate") => {
                self.animate = !self.animate;
                on_mutation(
                    &json!({ "type": "updateSettings", "patch": { "snapShotAnimate": self.animate } }),
                );
            }
            Some("setSound") => {
                if let Some(sound) = action.get("sound").and_then(Value::as_str) {
                    self.set_sound(sound, on_mutation);
                }
            }
            Some("openSetup") => {
                self.setup_open = true;
                self.setup_step = capture_setup_initial_step(&self.setup, None);
                on_mutation(&json!({ "type": "refreshDesktopSnapShotState" }));
            }
            Some("closeSetup") => self.setup_open = false,
            Some("setupStep") => {
                if let Some(step) = action.get("step").and_then(Value::as_str) {
                    self.setup_step = if step == "shortcut" {
                        SetupStep::Shortcut
                    } else {
                        SetupStep::Access
                    };
                }
            }
            Some("openShortcut") => self.shortcut_dialog_open = true,
            Some("closeShortcut") => {
                self.shortcut_dialog_open = false;
                self.shortcut_recording = false;
            }
            Some("startShortcutRecording") => {
                self.shortcut_recording = true;
                on_mutation(
                    &json!({ "type": "setSnapShotShortcutSuppressed", "suppressed": true }),
                );
            }
            Some("setShortcutDraft") => {
                if let Some(shortcut) = action.get("shortcut").and_then(Value::as_str) {
                    self.shortcut_draft = shortcut.to_owned();
                }
            }
            Some("saveShortcut") => {
                if self.shortcut_draft.trim().is_empty() {
                    return;
                }
                self.shortcut_recording = false;
                self.shortcut_saved = true;
                self.setup.shortcut_registered = true;
                self.setup.shortcut_label = Some(self.shortcut_draft.clone());
                on_mutation(
                    &json!({ "type": "applySnapShotShortcut", "shortcut": self.shortcut_draft }),
                );
            }
            Some("removeShortcut") => {
                self.shortcut_draft.clear();
                self.shortcut_dialog_open = false;
                self.shortcut_recording = false;
                on_mutation(&json!({ "type": "removeSnapShotShortcut" }));
            }
            Some("saveSetup") => {
                self.setup_busy = true;
                on_mutation(
                    &json!({ "type": "saveSnapShotSetup", "includeAppText": self.include_app_text }),
                );
            }
            Some("setupDone") => {
                self.setup_busy = false;
                self.setup_open = false;
            }
            _ => return,
        }
    }
}

/// `snapShotSetupDialog.logic.ts`: the backend the desktop is using.
pub fn capture_setup_backend(state: &SnapShotState) -> &'static str {
    if state.mode != "portal" {
        return "direct";
    }
    match state.linux_backend.as_deref() {
        Some("niri") => "niri",
        Some("kde") => "kde",
        Some("hyprland") => "hyprland",
        Some("screenshot-portal") => "portal",
        Some("picker") if state.gnome_status.as_deref() == Some("unsupported") => "picker",
        Some("gnome-extension") => "gnome",
        _ if state.gnome_status.is_some() => "gnome",
        _ => "picker",
    }
}

pub fn capture_setup_desktop_name(state: &SnapShotState) -> Option<&'static str> {
    if state.mode != "portal" {
        return None;
    }
    match state
        .desktop_name
        .as_deref()
        .or_else(|| Some(capture_setup_backend(state)))
    {
        Some("gnome") => Some("GNOME"),
        Some("kde") => Some("KDE Plasma"),
        Some("niri") => Some("Niri"),
        Some("hyprland") => Some("Hyprland"),
        _ => None,
    }
}

pub fn capture_setup_access_ready(state: &SnapShotState) -> bool {
    if state.mode == "unavailable" || state.message.is_some() {
        return false;
    }
    match capture_setup_backend(state) {
        "gnome" => {
            state.gnome_status.as_deref() == Some("enabled")
                && state.linux_backend.as_deref() == Some("gnome-extension")
        }
        "kde" => state.kde_status.as_deref() == Some("ready"),
        "hyprland" => state.hyprland_status.as_deref() == Some("ready"),
        _ => true,
    }
}

pub fn capture_setup_mac_permissions_ready(
    state: &SnapShotState,
    include_accessibility: bool,
) -> bool {
    let Some(screen_recording) = state.mac_screen_recording else {
        return true;
    };
    screen_recording && (!include_accessibility || state.mac_accessibility.unwrap_or(false))
}

pub fn capture_setup_shortcut_ready(state: &SnapShotState, unsaved: bool) -> bool {
    if unsaved || !capture_setup_access_ready(state) {
        return false;
    }
    match state.linux_backend.as_deref() {
        Some("hyprland") => state.shortcut_action_registered,
        Some("niri") => state.shortcut_binding,
        _ => state.shortcut_registered || state.shortcut_pending,
    }
}

pub fn capture_setup_initial_step(
    state: &SnapShotState,
    requested: Option<SetupStep>,
) -> SetupStep {
    if !capture_setup_access_ready(state) {
        return SetupStep::Access;
    }
    match requested {
        Some(step) => step,
        None => {
            if (state.mode == "direct" && !state.shortcut_registered)
                || capture_setup_backend(state) == "picker"
            {
                SetupStep::Access
            } else {
                SetupStep::Shortcut
            }
        }
    }
}

pub fn capture_setup_should_disable_on_close(was_enabled: bool, completed: bool) -> bool {
    !was_enabled && !completed
}

pub struct SnapShotScreen {
    theme: Theme,
    model: SnapShotModel,
    on_mutation: OnMutation,
}

impl SnapShotScreen {
    pub fn new(theme: Theme, model: SnapShotModel, on_mutation: OnMutation) -> Self {
        Self {
            theme,
            model,
            on_mutation,
        }
    }

    pub fn model(&self) -> &SnapShotModel {
        &self.model
    }
}

impl Render for SnapShotScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme.clone();
        let muted = theme.colors.muted_foreground;
        let enabled = self.model.can_mutate();
        let button = |id: String, label: &str, action: Value, cx: &mut Context<Self>| {
            div()
                .id(SharedString::from(id))
                .px_2()
                .py_1()
                .rounded(theme.sizes.radius_sm)
                .border_1()
                .border_color(theme.colors.border)
                .bg(theme.colors.secondary)
                .text_color(theme.colors.secondary_foreground)
                .when(enabled, |el| {
                    el.cursor_pointer().on_click(cx.listener(
                        move |this, _: &ClickEvent, _: &mut Window, cx| {
                            let on = Arc::clone(&this.on_mutation);
                            this.model.mutate(action.clone(), &on);
                            cx.notify();
                        },
                    ))
                })
                .child(label.to_owned())
                .into_any_element()
        };
        let row = |title: &str, description: &str, control: AnyElement| {
            div()
                .flex()
                .justify_between()
                .items_center()
                .gap_4()
                .py_3()
                .border_b_1()
                .border_color(theme.colors.border)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(div().child(title.to_owned()))
                        .when(!description.is_empty(), |el| {
                            el.child(
                                div()
                                    .text_size(theme.typography.text_2xs)
                                    .text_color(muted)
                                    .child(description.to_owned()),
                            )
                        }),
                )
                .child(control)
                .into_any_element()
        };
        let toggle = |action: Value, value: bool, cx: &mut Context<Self>| {
            div()
                .id(SharedString::from(format!("snap-toggle-{action}")))
                .px_2()
                .py_1()
                .rounded(theme.sizes.radius_sm)
                .border_1()
                .border_color(theme.colors.border)
                .bg(if value {
                    theme.colors.accent
                } else {
                    theme.colors.muted
                })
                .text_color(if value {
                    theme.colors.accent_foreground
                } else {
                    theme.colors.muted_foreground
                })
                .child(if value { "On" } else { "Off" })
                .when(enabled, |el| {
                    el.cursor_pointer().on_click(cx.listener(
                        move |this, _: &ClickEvent, _: &mut Window, cx| {
                            let on = Arc::clone(&this.on_mutation);
                            this.model.mutate(action.clone(), &on);
                            cx.notify();
                        },
                    ))
                })
                .into_any_element()
        };
        let content: AnyElement = match self.model.state {
            LoadState::Loading => div()
                .text_color(muted)
                .child(copy::CHECKING_SNAPSHOTS)
                .into_any_element(),
            LoadState::Failed => div()
                .text_color(muted)
                .child(copy::CAPTURE_NEEDS_ATTENTION)
                .into_any_element(),
            LoadState::Disconnected => div()
                .text_color(muted)
                .child(copy::NOT_SUPPORTED)
                .into_any_element(),
            LoadState::NoPermission => div()
                .text_color(muted)
                .child(copy::DESKTOP_ONLY)
                .into_any_element(),
            LoadState::Ready => {
                let rows = vec![
                    row(
                        copy::ENABLE_SNAPSHOTS,
                        self.model.description(),
                        toggle(json!({ "type": "toggleEnabled" }), self.model.enabled, cx),
                    ),
                    row(
                        copy::INCLUDE_APP_TEXT,
                        copy::INCLUDE_APP_TEXT_DESCRIPTION,
                        toggle(
                            json!({ "type": "toggleIncludeAppText" }),
                            self.model.include_app_text,
                            cx,
                        ),
                    ),
                    row(
                        copy::SOUND_DESCRIPTION,
                        "",
                        div()
                            .flex()
                            .gap_2()
                            .child(button(
                                "snap-sound-off".to_owned(),
                                copy::OFF,
                                json!({ "type": "setSound", "sound": "off" }),
                                cx,
                            ))
                            .child(button(
                                "snap-sound-whoosh".to_owned(),
                                copy::WHOOSH_DEFAULT,
                                json!({ "type": "setSound", "sound": "whoosh" }),
                                cx,
                            ))
                            .child(button(
                                "snap-sound-click".to_owned(),
                                copy::CLICK,
                                json!({ "type": "setSound", "sound": "click" }),
                                cx,
                            ))
                            .into_any_element(),
                    ),
                    row(
                        copy::FLASH_CAPTURED_WINDOW,
                        copy::FLASH_DESCRIPTION,
                        toggle(json!({ "type": "toggleFlash" }), self.model.flash, cx),
                    ),
                    row(
                        copy::ANIMATE_SNAPSHOTS,
                        copy::ANIMATE_DESCRIPTION,
                        toggle(json!({ "type": "toggleAnimate" }), self.model.animate, cx),
                    ),
                    row(
                        copy::SHORTCUT,
                        self.model
                            .setup
                            .shortcut_label
                            .as_deref()
                            .unwrap_or(copy::PRESS_SHORTCUT),
                        div()
                            .flex()
                            .gap_2()
                            .child(button(
                                "snap-setup".to_owned(),
                                &self.model.setup_button_label(),
                                json!({ "type": "openSetup" }),
                                cx,
                            ))
                            .child(button(
                                "snap-shortcut".to_owned(),
                                copy::CHANGE_SHORTCUT,
                                json!({ "type": "openShortcut" }),
                                cx,
                            ))
                            .into_any_element(),
                    ),
                ];
                div()
                    .flex()
                    .flex_col()
                    .rounded(theme.sizes.radius_xl)
                    .border_1()
                    .border_color(theme.colors.border)
                    .bg(theme.colors.card)
                    .px_4()
                    .children(rows)
                    .into_any_element()
            }
        };
        div()
            .id("settings-snap-shot")
            .size_full()
            .bg(theme.colors.background)
            .text_color(theme.colors.foreground)
            .text_size(theme.typography.interface_size)
            .child(
                div()
                    .max_w(px(900.0))
                    .mx_auto()
                    .p_8()
                    .flex()
                    .flex_col()
                    .gap_6()
                    .child(div().text_size(px(20.0)).child(copy::SNAP_SHOTS))
                    .when(self.model.setup_open, |el| {
                        let step_title = match self.model.setup_step {
                            SetupStep::Access => copy::ACCESS,
                            SetupStep::Shortcut => copy::CHOOSE_SHORTCUT,
                        };
                        el.child(
                            div()
                                .rounded(theme.sizes.radius_xl)
                                .border_1()
                                .border_color(theme.colors.border)
                                .bg(theme.colors.card)
                                .p_4()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .child(step_title)
                                .child(match self.model.setup_step {
                                    SetupStep::Access => copy::CAPTURE_READY,
                                    SetupStep::Shortcut => copy::PRESS_SHORTCUT,
                                })
                                .child(
                                    div()
                                        .flex()
                                        .gap_2()
                                        .child(button(
                                            "snap-setup-close".to_owned(),
                                            copy::CLOSE,
                                            json!({ "type": "closeSetup" }),
                                            cx,
                                        ))
                                        .child(button(
                                            "snap-setup-next".to_owned(),
                                            copy::SAVE,
                                            json!({ "type": "saveSetup" }),
                                            cx,
                                        )),
                                ),
                        )
                    })
                    .when(self.model.shortcut_dialog_open, |el| {
                        el.child(
                            div()
                                .rounded(theme.sizes.radius_xl)
                                .border_1()
                                .border_color(theme.colors.border)
                                .bg(theme.colors.card)
                                .p_4()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .child(copy::CHANGE_SHORTCUT)
                                .child(copy::PRESS_SHORTCUT)
                                .child(div().child(self.model.shortcut_draft.clone()))
                                .child(
                                    div()
                                        .flex()
                                        .gap_2()
                                        .child(button(
                                            "snap-shortcut-start".to_owned(),
                                            copy::PRESS_SHORTCUT,
                                            json!({ "type": "startShortcutRecording" }),
                                            cx,
                                        ))
                                        .child(button(
                                            "snap-shortcut-cancel".to_owned(),
                                            copy::CANCEL,
                                            json!({ "type": "closeShortcut" }),
                                            cx,
                                        ))
                                        .child(button(
                                            "snap-shortcut-save".to_owned(),
                                            copy::SAVE,
                                            json!({ "type": "saveShortcut" }),
                                            cx,
                                        ))
                                        .child(button(
                                            "snap-shortcut-remove".to_owned(),
                                            copy::REMOVE_SHORTCUT,
                                            json!({ "type": "removeShortcut" }),
                                            cx,
                                        )),
                                ),
                        )
                    })
                    .child(content),
            )
    }
}

pub fn open_screen(
    cx: &mut App,
    theme: Theme,
    model: SnapShotModel,
    on_mutation: OnMutation,
) -> Task<Result<(AnyWindowHandle, Entity<SnapShotScreen>)>> {
    gpui_kit::open_window(WindowOptions::default(), cx, move |_, cx| {
        let theme = theme.clone();
        let model = model.clone();
        let on_mutation = Arc::clone(&on_mutation);
        cx.new(move |_| SnapShotScreen::new(theme, model, on_mutation))
    })
}

/// The screen is written against recorded data. It opens the web app until it reads the server.
pub const SCREEN_ID: &str = "S23";
pub const IMPLEMENTED: bool = false;

pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut gpui_kit::Window,
    cx: &mut gpui_kit::Context<crate::shell::Shell>,
) -> gpui_kit::AnyElement {
    crate::shell::render_placeholder(shell, window, cx)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "tests.rs"]
mod tests;
