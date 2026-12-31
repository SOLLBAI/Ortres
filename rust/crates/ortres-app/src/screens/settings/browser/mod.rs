//! Settings → Browser (S9, #4173): agent access, browsing profile/link/preview/sleep/search/viewport/
//! zoom/appearance/recordings and the cookie import wizard from `BrowserSettingsPanel` and
//! `BrowserImportWizard.tsx`. Cookie import opens the web app; the desktop-only rows are disabled
//! on the web client as in the panel. State is recorded fixture data, mutations are one callback
//! (F4 `server.updateSettings`), and colours come from F2 `Theme`. Controls are private per F3
//! #4145 until F3 lands.

pub mod strings;

use std::sync::Arc;

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Map, Value, json};

use crate::theme::Theme;

pub use strings as copy;

type OnMutation = Arc<dyn Fn(&[(&str, Value)]) + Send + Sync>;

#[derive(Clone, Debug, PartialEq)]
pub struct BrowserProfile {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum LoadState {
    Loading,
    Failed,
    Disconnected,
    NoPermission,
    Ready,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BrowserModel {
    pub state: LoadState,
    pub desktop: bool,
    pub can_write: bool,
    pub agent_browser_access: String,
    pub profiles: Vec<BrowserProfile>,
    pub link_target: String,
    pub auto_show_floating_preview: bool,
    pub sleep_after_minutes: u32,
    pub search_engine: String,
    pub default_zoom: f32,
    pub appearance: String,
    pub recording_frame_rate: u32,
    pub recording_show_key_presses: bool,
    pub recording_show_mouse_presses: bool,
    pub import_source_profiles: Vec<ImportProfile>,
    pub import_target_profiles: Vec<BrowserProfile>,
    pub wizard_step: WizardStep,
    pub wizard_target: TargetSelection,
    pub busy: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ImportProfile {
    pub id: String,
    pub name: String,
    pub directory: String,
    pub cookie_count: Option<u32>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum TargetSelection {
    New,
    Existing(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum WizardStep {
    Quit,
    FullDiskAccess {
        resume: AccessResume,
        checked: bool,
    },
    Configure,
    Checking {
        check: CheckKind,
    },
    Importing,
    Done {
        imported: u32,
        skipped: u32,
        skipped_domains: Vec<String>,
        target_name: String,
    },
    Blocked {
        reason: String,
        message: Option<String>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccessResume {
    Configure,
    Import,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckKind {
    Browser,
    FullDiskAccess,
}

impl Default for BrowserModel {
    fn default() -> Self {
        Self {
            state: LoadState::Ready,
            desktop: true,
            can_write: true,
            agent_browser_access: "allow".to_owned(),
            profiles: Vec::new(),
            link_target: "preview".to_owned(),
            auto_show_floating_preview: true,
            sleep_after_minutes: 30,
            search_engine: "duckduckgo".to_owned(),
            default_zoom: 1.0,
            appearance: "system".to_owned(),
            recording_frame_rate: 30,
            recording_show_key_presses: false,
            recording_show_mouse_presses: false,
            import_source_profiles: Vec::new(),
            import_target_profiles: Vec::new(),
            wizard_step: WizardStep::Configure,
            wizard_target: TargetSelection::New,
            busy: None,
        }
    }
}

impl BrowserModel {
    pub fn from_fixture(value: &Value) -> Self {
        let settings = value.get("settings").cloned().unwrap_or_else(|| json!({}));
        let text = |key: &str, fallback: &str| {
            settings
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or(fallback)
                .to_owned()
        };
        let flag = |key: &str, fallback: bool| {
            settings
                .get(key)
                .and_then(Value::as_bool)
                .unwrap_or(fallback)
        };
        let profiles = |value: Option<&Value>| {
            value
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .map(|item| BrowserProfile {
                            id: item
                                .get("id")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_owned(),
                            name: item
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_owned(),
                        })
                        .collect()
                })
                .unwrap_or_default()
        };
        let state = match value.get("connection").and_then(Value::as_str) {
            Some("loading") => LoadState::Loading,
            Some("failed") => LoadState::Failed,
            Some("disconnected") => LoadState::Disconnected,
            _ if value.get("canManageAccess").and_then(Value::as_bool) == Some(false) => {
                LoadState::NoPermission
            }
            _ => LoadState::Ready,
        };
        let import_source_profiles = value
            .get("importSource")
            .and_then(|source| source.get("profiles"))
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|item| ImportProfile {
                        id: item
                            .get("id")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        name: item
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        directory: item
                            .get("directory")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        cookie_count: item
                            .get("cookieCount")
                            .and_then(Value::as_u64)
                            .map(|count| count as u32),
                    })
                    .collect()
            })
            .unwrap_or_default();
        let import_target_profiles = profiles(value.get("importTargetProfiles"));
        Self {
            state,
            desktop: value
                .get("desktop")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            can_write: value
                .get("canWrite")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            agent_browser_access: text("agentBrowserAccess", "allow"),
            profiles: profiles(settings.get("browserProfiles")),
            link_target: text("browserLinkTarget", "preview"),
            auto_show_floating_preview: flag("browserAutoShowFloatingPreview", true),
            sleep_after_minutes: settings
                .get("browserSleepAfterMinutes")
                .and_then(Value::as_u64)
                .unwrap_or(30) as u32,
            search_engine: text("browserSearchEngine", "duckduckgo"),
            default_zoom: settings
                .get("browserDefaultZoomFactor")
                .and_then(Value::as_f64)
                .unwrap_or(1.0) as f32,
            appearance: text("browserDefaultAppearance", "system"),
            recording_frame_rate: settings
                .get("browserRecordingFrameRate")
                .and_then(Value::as_u64)
                .unwrap_or(30) as u32,
            recording_show_key_presses: flag("browserRecordingShowKeyPresses", false),
            recording_show_mouse_presses: flag("browserRecordingShowMousePresses", false),
            import_source_profiles,
            import_target_profiles,
            ..Self::default()
        }
    }

    pub fn recorded() -> Self {
        Self::from_fixture(&serde_json::from_str(include_str!("fixture.json")).unwrap_or(json!({})))
    }

    pub fn can_mutate(&self) -> bool {
        self.state == LoadState::Ready && self.can_write
    }

    pub fn mutate(&mut self, changes: &[(&str, Value)], on_mutation: &OnMutation) {
        if !self.can_mutate() {
            return;
        }
        for (key, value) in changes {
            match *key {
                "browserAutoShowFloatingPreview" => {
                    if let Some(v) = value.as_bool() {
                        self.auto_show_floating_preview = v;
                    }
                }
                "browserSleepAfterMinutes" => {
                    if let Some(v) = value.as_u64() {
                        self.sleep_after_minutes = v as u32;
                    }
                }
                "browserRecordingShowKeyPresses" => {
                    if let Some(v) = value.as_bool() {
                        self.recording_show_key_presses = v;
                    }
                }
                "browserRecordingShowMousePresses" => {
                    if let Some(v) = value.as_bool() {
                        self.recording_show_mouse_presses = v;
                    }
                }
                "browserRecordingFrameRate" => {
                    if let Some(v) = value.as_u64() {
                        self.recording_frame_rate = v as u32;
                    }
                }
                "agentBrowserAccess" => {
                    if let Some(v) = value.as_str() {
                        self.agent_browser_access = v.to_owned();
                    }
                }
                "browserLinkTarget" => {
                    if let Some(v) = value.as_str() {
                        self.link_target = v.to_owned();
                    }
                }
                "browserSearchEngine" => {
                    if let Some(v) = value.as_str() {
                        self.search_engine = v.to_owned();
                    }
                }
                "browserDefaultAppearance" => {
                    if let Some(v) = value.as_str() {
                        self.appearance = v.to_owned();
                    }
                }
                "browserDefaultZoomFactor" => {
                    if let Some(v) = value.as_f64() {
                        self.default_zoom = (v as f32).clamp(0.5, 2.0);
                    }
                }
                _ => continue,
            }
        }
        on_mutation(changes);
    }

    /// Opens the web app on the browser import page; native cookie import is not implemented.
    pub fn import_wizard_step(&self) -> &WizardStep {
        &self.wizard_step
    }

    /// `initialTargetSelection` from `browserImportWizard.logic.ts`.
    pub fn initial_target_selection(
        can_create_profile: bool,
        targets: &[BrowserProfile],
    ) -> TargetSelection {
        if can_create_profile {
            return TargetSelection::New;
        }
        match targets.first() {
            Some(first) => TargetSelection::Existing(first.id.clone()),
            None => TargetSelection::New,
        }
    }

    /// `resolveWizardTarget`.
    pub fn resolve_target(
        &self,
        selection: &TargetSelection,
        new_profile_id: &str,
        targets: &[BrowserProfile],
    ) -> Option<WizardTarget> {
        match selection {
            TargetSelection::New => Some(WizardTarget {
                profile_id: new_profile_id.to_owned(),
                name: None,
            }),
            TargetSelection::Existing(id) => {
                targets
                    .iter()
                    .find(|profile| &profile.id == id)
                    .map(|profile| WizardTarget {
                        profile_id: profile.id.clone(),
                        name: Some(profile.name.clone()),
                    })
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct WizardTarget {
    pub profile_id: String,
    pub name: Option<String>,
}

/// `canCloseWizard`.
pub fn can_close_wizard(step: &WizardStep) -> bool {
    !matches!(step, WizardStep::Importing)
}

/// `initialWizardStep`.
pub fn initial_wizard_step(unavailable: Option<&str>, profile_count: usize) -> WizardStep {
    match unavailable {
        Some("browserRunning") => WizardStep::Quit,
        Some("needsFullDiskAccess") => WizardStep::FullDiskAccess {
            resume: AccessResume::Configure,
            checked: false,
        },
        Some(reason) => WizardStep::Blocked {
            reason: reason.to_owned(),
            message: None,
        },
        None if profile_count == 0 => WizardStep::Blocked {
            reason: "unknownSourceProfile".to_owned(),
            message: None,
        },
        None => WizardStep::Configure,
    }
}

/// `isRetryableReason`.
pub fn is_retryable_reason(reason: &str) -> bool {
    matches!(
        reason,
        "needsKeychainApproval"
            | "keychainItemMissing"
            | "keychainUnavailable"
            | "readFailed"
            | "sessionUnavailable"
            | "profileNotSaved"
    )
}

/// `formatSkippedDomains`.
pub fn format_skipped_domains(domains: &[String]) -> String {
    match domains {
        [] => String::new(),
        [one] => one.clone(),
        [first, second] => format!("{first} and {second}"),
        [first, second, third] => format!("{first}, {second} and {third}"),
        _ => format!(
            "{}, {}, {} and {} more",
            domains[0],
            domains[1],
            domains[2],
            domains.len() - 3
        ),
    }
}

pub struct BrowserScreen {
    theme: Theme,
    model: BrowserModel,
    on_mutation: OnMutation,
}

impl BrowserScreen {
    pub fn new(theme: Theme, model: BrowserModel, on_mutation: OnMutation) -> Self {
        Self {
            theme,
            model,
            on_mutation,
        }
    }

    pub fn model(&self) -> &BrowserModel {
        &self.model
    }

    fn patch(&mut self, changes: Vec<(&'static str, Value)>, cx: &mut Context<Self>) {
        let pairs: Vec<(&str, Value)> = changes;
        self.model.mutate(&pairs, &self.on_mutation);
        cx.notify();
    }
}

impl Render for BrowserScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme.clone();
        let muted = theme.colors.muted_foreground;
        let enabled = self.model.can_mutate();
        let desktop = self.model.desktop;
        let heading = |text: &'static str| {
            div()
                .text_size(theme.typography.text_2xs)
                .text_color(muted)
                .child(text)
        };
        let row = |title: String,
                   description: String,
                   control: AnyElement,
                   disabled: bool|
         -> AnyElement {
            let row = div()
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
                        .child(div().child(title))
                        .when(!description.is_empty(), |el| {
                            el.child(
                                div()
                                    .text_size(theme.typography.text_2xs)
                                    .text_color(muted)
                                    .child(description),
                            )
                        }),
                )
                .child(control)
                .into_any_element();
            if disabled {
                row.into_any_element()
            } else {
                row.into_any_element()
            }
        };
        let toggle = |key: &'static str, value: bool, disabled: bool, cx: &mut Context<Self>| {
            div()
                .id(SharedString::from(format!("browser-toggle-{key}")))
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
                .when(!disabled && enabled, |el| {
                    el.cursor_pointer().on_click(cx.listener(
                        move |this, _: &ClickEvent, _: &mut Window, cx| {
                            this.patch(vec![(key, json!(!value))], cx);
                        },
                    ))
                })
                .child(if value { "On" } else { "Off" })
                .into_any_element()
        };
        let button = |id: String,
                      label: &'static str,
                      changes: Vec<(&'static str, Value)>,
                      disabled: bool,
                      cx: &mut Context<Self>| {
            div()
                .id(SharedString::from(id))
                .px_2()
                .py_1()
                .rounded(theme.sizes.radius_sm)
                .border_1()
                .border_color(theme.colors.border)
                .bg(theme.colors.secondary)
                .text_color(theme.colors.secondary_foreground)
                .when(!disabled && enabled, |el| {
                    el.cursor_pointer().on_click(cx.listener(
                        move |this, _: &ClickEvent, _: &mut Window, cx| {
                            this.patch(changes.clone(), cx);
                        },
                    ))
                })
                .child(label)
                .into_any_element()
        };

        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .child(div().text_size(px(20.0)).child(copy::BROWSING))
            .child(button(
                "browser-import-cookies".to_owned(),
                copy::IMPORT_COOKIES,
                vec![],
                !enabled,
                cx,
            ));

        let content: AnyElement = match self.model.state {
            LoadState::Loading => div().text_color(muted).child("Loading…").into_any_element(),
            LoadState::Failed => div()
                .text_color(muted)
                .child("An error occurred.")
                .into_any_element(),
            LoadState::Disconnected => div()
                .text_color(muted)
                .child("Disconnected")
                .into_any_element(),
            LoadState::NoPermission => div()
                .text_color(muted)
                .child(copy::DESKTOP_ONLY)
                .into_any_element(),
            LoadState::Ready => {
                let agent = row(
                    copy::AGENT_BROWSER_ACCESS.to_owned(),
                    copy::AGENT_BROWSER_ACCESS_DESCRIPTION.to_owned(),
                    toggle(
                        "agentBrowserAccess",
                        self.model.agent_browser_access != "blocked",
                        false,
                        cx,
                    ),
                    false,
                );

                let desktop_message = (!desktop).then_some(copy::DESKTOP_ONLY);
                let mut browsing = vec![
                    row(
                        copy::AUTO_SHOW_FLOATING_PREVIEW.to_owned(),
                        desktop_message.unwrap_or_default().to_owned(),
                        toggle(
                            "browserAutoShowFloatingPreview",
                            self.model.auto_show_floating_preview,
                            !desktop,
                            cx,
                        ),
                        !desktop,
                    ),
                    row(
                        copy::SLEEP_HIDDEN_TABS.to_owned(),
                        format!("{} min", self.model.sleep_after_minutes),
                        div()
                            .px_2()
                            .py_1()
                            .rounded(theme.sizes.radius_sm)
                            .border_1()
                            .border_color(theme.colors.border)
                            .child(format!("{} min", self.model.sleep_after_minutes))
                            .into_any_element(),
                        !desktop,
                    ),
                    row(
                        "Search engine".to_owned(),
                        String::new(),
                        div()
                            .child(self.model.search_engine.clone())
                            .into_any_element(),
                        false,
                    ),
                ];
                for profile in &self.model.profiles {
                    browsing.push(row(
                        profile.name.clone(),
                        if profile.id == "profile-default" {
                            copy::DEFAULT.to_owned()
                        } else {
                            String::new()
                        },
                        button(
                            format!("browser-remove-{}", profile.id),
                            copy::REMOVE_PROFILE,
                            vec![],
                            !desktop,
                            cx,
                        ),
                        !desktop,
                    ));
                }
                let mut recordings = vec![
                    row(
                        "Frame rate".to_owned(),
                        format!("{} fps", self.model.recording_frame_rate),
                        div()
                            .child(format!("{} fps", self.model.recording_frame_rate))
                            .into_any_element(),
                        !desktop,
                    ),
                    row(
                        "Show key presses".to_owned(),
                        String::new(),
                        toggle(
                            "browserRecordingShowKeyPresses",
                            self.model.recording_show_key_presses,
                            !desktop,
                            cx,
                        ),
                        !desktop,
                    ),
                    row(
                        "Show mouse presses".to_owned(),
                        String::new(),
                        toggle(
                            "browserRecordingShowMousePresses",
                            self.model.recording_show_mouse_presses,
                            !desktop,
                            cx,
                        ),
                        !desktop,
                    ),
                ];
                let card = |rows: Vec<AnyElement>| {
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
                };
                let _ = &mut recordings;
                div()
                    .flex()
                    .flex_col()
                    .gap_6()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(heading(copy::AGENT_ACCESS))
                            .child(card(vec![agent])),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(heading(copy::BROWSING))
                            .child(card(browsing)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(heading(copy::RECORDINGS))
                            .child(card(recordings)),
                    )
                    .into_any_element()
            }
        };

        div()
            .id("settings-browser")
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
                    .child(header)
                    .child(content),
            )
    }
}

pub fn open_screen(
    cx: &mut App,
    theme: Theme,
    model: BrowserModel,
    on_mutation: OnMutation,
) -> Task<Result<(AnyWindowHandle, Entity<BrowserScreen>)>> {
    gpui_kit::open_window(WindowOptions::default(), cx, move |_, cx| {
        let theme = theme.clone();
        let model = model.clone();
        let on_mutation = Arc::clone(&on_mutation);
        cx.new(move |_| BrowserScreen::new(theme, model, on_mutation))
    })
}

/// The screen is written against recorded data. It opens the web app until it reads the server.
pub const SCREEN_ID: &str = "S9";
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
