//! Settings → Snap Shot (S23, #4187): snapshots settings, sound/effects and shortcut setup from
//! `SnapShotSettings.tsx`, `SnapShotSetupDialog.tsx`, `CaptureShortcutConfig.tsx` and their logic.
//! Recorded fixture state and one mutation callback (desktop bridge and client settings).

pub mod strings;
mod view;

use std::sync::Arc;

use gpui_kit::*;
use serde_json::{Value, json};

use crate::theme::Theme;

pub use strings as copy;
pub use view::SnapShotScreen;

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
            include_app_text: true,
            play_sound: true,
            sound: "soft-pop".to_owned(),
            flash: true,
            animate: true,
            setup: SnapShotState::default(),
            setup_open: false,
            setup_step: SetupStep::Access,
            setup_busy: false,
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
            include_app_text: flag(&settings, "snapShotIncludeAccessibility", true),
            play_sound: flag(&settings, "snapShotPlaySound", true),
            sound: text(&settings, "snapShotSound").unwrap_or_else(|| "soft-pop".to_owned()),
            flash: flag(&settings, "snapShotFlash", true),
            animate: flag(&settings, "snapShotAnimations", true),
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

    /// What the sound menu shows: the stored sound, or off.
    pub fn sound_selection(&self) -> &str {
        if self.play_sound { &self.sound } else { "off" }
    }

    /// `snapShotStatus`: the line under the switch.
    pub fn status(&self) -> String {
        let setup = &self.setup;
        if setup.mode == "unavailable" {
            return setup
                .message
                .clone()
                .unwrap_or_else(|| copy::NOT_SUPPORTED.to_owned());
        }
        let backend = capture_setup_backend(setup);
        let helper = |status: &Option<String>| match status.as_deref() {
            Some("ready") => None,
            Some("error") => Some(copy::CHECK_ACCESS_IN_SETUP),
            _ => Some(copy::INSTALL_HELPER_TO_CONTINUE),
        };
        let line = if !self.enabled {
            copy::TURN_ON_DESCRIPTION
        } else if setup.message.is_some() {
            copy::CAPTURE_NEEDS_ATTENTION
        } else if let Some(line) = helper(&setup.hyprland_status).filter(|_| backend == "hyprland")
        {
            line
        } else if backend == "gnome" && setup.gnome_status.as_deref() != Some("enabled") {
            copy::SET_UP_ACTIVE_WINDOW
        } else if let Some(line) = helper(&setup.kde_status).filter(|_| backend == "kde") {
            line
        } else if backend == "picker" {
            copy::MANUAL_CAPTURE_ONLY
        } else if setup.shortcut_pending {
            if backend == "hyprland" {
                copy::CONNECTING_SHORTCUT
            } else {
                copy::WAITING_FOR_PERMISSION
            }
        } else if setup.shortcut_verified {
            copy::READY_TO_CAPTURE
        } else if (backend == "niri" && setup.shortcut_binding)
            || (backend == "hyprland" && setup.shortcut_action_registered)
        {
            copy::USE_FROM_ANOTHER_APP
        } else if setup.shortcut_registered {
            if setup.shortcut_label.is_some() {
                copy::READY_TO_CAPTURE
            } else {
                copy::SHORTCUT_SAVED
            }
        } else {
            copy::FINISH_SHORTCUT
        };
        line.to_owned()
    }

    /// `snapShotShortcutStatus`, and the prompt while a shortcut is being recorded.
    pub fn shortcut_status(&self) -> Option<String> {
        let setup = &self.setup;
        if self.shortcut_recording {
            Some(copy::PRESS_SHORTCUT.to_owned())
        } else if setup.linux_backend.as_deref() == Some("hyprland") {
            setup.shortcut_message.clone()
        } else if setup.shortcut_pending {
            Some(copy::APPROVE_PERMISSION.to_owned())
        } else if setup.shortcut_registered {
            (setup.mode != "portal").then(|| copy::SHORTCUT_SAVED_SENTENCE.to_owned())
        } else {
            setup.shortcut_message.clone()
        }
    }

    /// `snapShotFeedbackUnavailableMessage`: why flash and animation cannot be shown.
    pub fn feedback_unavailable(&self) -> Option<&'static str> {
        let setup = &self.setup;
        if setup.mode != "portal" || setup.linux_feedback_available {
            return None;
        }
        let helper = |status: &Option<String>| {
            if status.as_deref() == Some("ready") {
                copy::EFFECTS_NOT_ON_DESKTOP
            } else {
                copy::EFFECTS_NEED_HELPER
            }
        };
        Some(match setup.linux_backend.as_deref() {
            Some("hyprland") => helper(&setup.hyprland_status),
            Some("kde") => helper(&setup.kde_status),
            Some("niri") => copy::EFFECTS_NOT_ON_NIRI,
            Some("gnome-extension") => copy::EFFECTS_NEED_EXTENSION_UPDATE,
            _ if capture_setup_backend(setup) == "gnome" => copy::EFFECTS_NEED_EXTENSION_SETUP,
            _ => copy::EFFECTS_NOT_ON_DESKTOP,
        })
    }

    /// Why app text cannot be captured here.
    pub fn app_text_unavailable(&self) -> Option<&'static str> {
        (self.setup.mode == "portal"
            && matches!(
                self.setup.linux_backend.as_deref(),
                Some("picker" | "screenshot-portal")
            ))
        .then_some(copy::SCREENSHOT_ONLY)
    }

    /// Whether the setup button can go away.
    pub fn setup_complete(&self) -> bool {
        self.setup.mac_screen_recording.is_some()
            && capture_setup_access_ready(&self.setup)
            && capture_setup_mac_permissions_ready(&self.setup, self.include_app_text)
            && self.setup.shortcut_registered
    }

    /// `snapShotSoundPatch` applied locally and sent through the callback.
    pub fn set_sound(&mut self, sound: &str, on_mutation: &OnMutation) {
        if !self.can_mutate() {
            return;
        }
        self.play_sound = sound != "off";
        if self.play_sound {
            self.sound = sound.to_owned();
        }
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
                    &json!({ "type": "updateSettings", "patch": { "snapShotIncludeAccessibility": self.include_app_text } }),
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
                    &json!({ "type": "updateSettings", "patch": { "snapShotAnimations": self.animate } }),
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
            Some("cancelShortcut") => {
                self.shortcut_draft.clear();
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
            _ => (),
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
