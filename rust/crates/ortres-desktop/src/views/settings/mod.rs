//! The core settings. This device's preferences change through [`Action::SetPreference`]; the
//! server's are written over RPC and read back from its config, so another client's change shows
//! here too. Every other section opens in the web app.

pub(crate) mod server;
mod store;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests;
mod widgets;

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError, channel};

use eframe::egui::{RichText, ScrollArea, Ui};
use ortres_i18n::locales::{SUPPORTED_LOCALES, SYSTEM_LANGUAGE, native_language_name};
use serde_json::{Value, json};

use super::{Action, ViewContext, color};
use crate::i18n::msg;
use crate::unported::{Screen, SettingsSection};
use server::{ServerRows, Target, UPDATE_SETTINGS};
pub use store::{
    COLLAPSED_PROJECTS, CONFIRM_THREAD_ARCHIVE, CONFIRM_THREAD_DELETE, Choice, ClientSettings,
    FOLLOW_UP_BEHAVIOR, Flag, LANGUAGE, PreferencesError, SEND_SHORTCUT, SHOW_SKILLS_IN_SLASH_MENU,
    THEME, TIMESTAMP_FORMAT, TOOL_CALL_VISIBILITY, default_path,
};
use widgets::{link, row, section, select, switch};

type Options = &'static [(&'static str, &'static str)];

const THEMES: Options = &[
    ("system", msg("System")),
    ("light", msg("Light")),
    ("dark", msg("Dark")),
];
const TIMESTAMP_FORMATS: Options = &[
    ("locale", msg("System default")),
    ("12-hour", msg("12-hour")),
    ("24-hour", msg("24-hour")),
];
const FOLLOW_UPS: Options = &[("queue", msg("Queue")), ("steer", msg("Steer"))];
const TOOL_CALLS: Options = &[
    ("showAll", msg("Show all")),
    ("hideSuccessful", msg("Hide successful")),
    ("hideAll", msg("Hide all")),
    ("zen", "Zen"),
];
const STREAMING_MODES: Options = &[
    ("turn", msg("Wait for the full response")),
    ("paragraph", msg("Show finished paragraphs")),
];

/// `ALL_SETTINGS_NAV_GROUPS` with `SETTINGS_SECTION_LABELS`.
const SECTIONS: &[(&str, &[(SettingsSection, &str)])] = &[
    (
        msg("Preferences"),
        &[
            (SettingsSection::General, msg("General")),
            (SettingsSection::Appearance, msg("Appearance")),
            (SettingsSection::Chat, msg("Chat")),
            (SettingsSection::Diffs, msg("Diffs & pull requests")),
            (SettingsSection::Keybindings, msg("Keybindings")),
            (SettingsSection::Voice, msg("Voice")),
            (SettingsSection::SnapShot, msg("SnapShots")),
        ],
    ),
    (
        msg("Agents"),
        &[
            (SettingsSection::Providers, msg("Providers")),
            (SettingsSection::AgentProfiles, msg("Agent profiles")),
            (SettingsSection::Skills, msg("Skills & MCP")),
            (SettingsSection::Inference, msg("Inference")),
            (SettingsSection::Threads, msg("Threads")),
            (SettingsSection::Browser, msg("Browser")),
            (SettingsSection::Devices, msg("Devices")),
            (SettingsSection::ScheduledTasks, msg("Scheduled tasks")),
        ],
    ),
    (
        msg("Code"),
        &[
            (SettingsSection::Projects, msg("Projects")),
            (
                SettingsSection::SourceControl,
                msg("Source control & issues"),
            ),
            (SettingsSection::Worktrees, msg("Worktrees")),
        ],
    ),
    (
        msg("Connections"),
        &[
            (SettingsSection::Connections, msg("Environments")),
            (SettingsSection::Access, msg("Sharing & access")),
            (SettingsSection::Secrets, msg("Secrets")),
        ],
    ),
    (
        msg("More"),
        &[
            (SettingsSection::Maintenance, msg("Maintenance")),
            (SettingsSection::Labs, msg("Labs")),
            (SettingsSection::About, msg("About")),
            (SettingsSection::Archived, msg("Archive")),
        ],
    ),
];

/// A write on its way: the control shows `value` until the server's config agrees.
struct Pending {
    value: Value,
    /// What the setting was when the write was sent.
    before: Option<Value>,
    result: Receiver<Result<(), String>>,
    accepted: bool,
}

#[derive(Default)]
pub struct Settings {
    /// Parsed once per config.
    cache: Option<(Arc<Value>, ServerRows)>,
    pending: HashMap<Target, Pending>,
    error: Option<String>,
    /// A failure to apply or save this device's preferences.
    preferences_error: Option<String>,
}

/// What a frame asked for.
#[derive(Default)]
struct Asked {
    action: Option<Action>,
    write: Option<(Target, Value)>,
}

fn set(key: &str, value: Value) -> Action {
    Action::SetPreference {
        key: key.to_owned(),
        value,
    }
}

fn translated(cx: &ViewContext<'_>, options: Options) -> Vec<(&'static str, String)> {
    options
        .iter()
        .map(|(value, label)| {
            let label = if *value == "zen" {
                cx.i18n.in_context("tool call visibility", label)
            } else {
                cx.i18n.t(label)
            };
            (*value, label)
        })
        .collect()
}

impl Settings {
    pub fn report_preferences_error(&mut self, error: Option<String>) {
        self.preferences_error = error;
    }

    pub fn show(&mut self, ui: &mut Ui, cx: &ViewContext<'_>) -> Option<Action> {
        let session = cx.server.and_then(|server| server.connection.session());
        let config = session.as_ref().and_then(|session| session.server_config());
        let asked = self.draw(ui, cx, config.as_ref());
        if let Some((target, value)) = asked.write
            && let (Some(server), Some(session), Some((_, rows))) =
                (cx.server, session, &self.cache)
            && let Some(payload) = rows.request(&target, &value)
        {
            let (done, result) = channel();
            let rpc = session.rpc().clone();
            let ctx = ui.ctx().clone();
            server.runtime().spawn(async move {
                let answer = rpc.call(UPDATE_SETTINGS, payload).await;
                // A closed channel means the window dropped the view.
                let _ = done.send(answer.map(drop).map_err(|error| error.to_string()));
                ctx.request_repaint();
            });
            let pending = Pending {
                before: rows.value(&target),
                value,
                result,
                accepted: false,
            };
            self.pending.insert(target, pending);
            self.error = None;
            ui.ctx().request_repaint();
        }
        asked.action
    }

    /// Takes in a new config and the answers to earlier writes.
    fn sync(&mut self, config: Option<&Arc<Value>>) {
        let Some(config) = config else {
            self.cache = None;
            return;
        };
        if !self
            .cache
            .as_ref()
            .is_some_and(|(held, _)| Arc::ptr_eq(held, config))
        {
            self.cache = ServerRows::read(config).map(|rows| (Arc::clone(config), rows));
        }
        let rows = self.cache.as_ref().map(|(_, rows)| rows);
        let error = &mut self.error;
        self.pending.retain(|target, pending| {
            match pending.result.try_recv() {
                Ok(Ok(())) => pending.accepted = true,
                Ok(Err(message)) => {
                    *error = Some(message);
                    return false;
                }
                // Disconnected after the answer was already read.
                Err(TryRecvError::Disconnected) if !pending.accepted => return false,
                Err(_) => {}
            }
            if !pending.accepted {
                return true;
            }
            // The config stream may trail the answer.
            let now = rows.and_then(|rows| rows.value(target));
            now.as_ref() != Some(&pending.value) && now == pending.before
        });
    }

    fn draw(&mut self, ui: &mut Ui, cx: &ViewContext<'_>, config: Option<&Arc<Value>>) -> Asked {
        self.sync(config);
        let mut asked = Asked::default();
        ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            ui.set_max_width(720.0);
            ui.heading(cx.i18n.t("Settings"));
            for error in [&self.preferences_error, &self.error].into_iter().flatten() {
                ui.colored_label(ui.visuals().error_fg_color, cx.i18n.t(error));
            }
            self.device(ui, cx, &mut asked);
            self.server(ui, cx, &mut asked);
            for (heading, sections) in SECTIONS {
                section(ui, cx, &cx.i18n.t(heading));
                for (target, label) in *sections {
                    if link(ui, cx, &cx.i18n.t(label)) {
                        asked.action = Some(Action::Open(Screen::Settings(*target)));
                    }
                }
            }
        });
        asked
    }

    /// The preferences of this device.
    fn device(&self, ui: &mut Ui, cx: &ViewContext<'_>, asked: &mut Asked) {
        let settings = cx.preferences;
        let choose = |ui: &mut Ui,
                      asked: &mut Asked,
                      title: &str,
                      description: Option<&str>,
                      choice: Choice,
                      options: &[(&str, String)]| {
            row(ui, cx, title, description, |ui| {
                if let Some(value) = select(ui, choice.key, settings.choice(choice), options) {
                    asked.action = Some(set(choice.key, json!(value)));
                }
            });
        };
        let toggle = |ui: &mut Ui, asked: &mut Asked, title: &str, text: &str, flag: Flag| {
            row(ui, cx, title, Some(text), |ui| {
                if let Some(value) = switch(ui, cx, flag.key, title, settings.flag(flag)) {
                    asked.action = Some(set(flag.key, json!(value)));
                }
            });
        };

        section(ui, cx, &cx.i18n.t("Display"));
        choose(
            ui,
            asked,
            &cx.i18n.t("Theme"),
            None,
            THEME,
            &translated(cx, THEMES),
        );
        let mut languages = vec![(SYSTEM_LANGUAGE, cx.i18n.t("System default"))];
        languages.extend(
            SUPPORTED_LOCALES
                .iter()
                .map(|locale| (*locale, native_language_name(locale).to_owned())),
        );
        choose(
            ui,
            asked,
            &cx.i18n.t("Language"),
            Some(
                &cx.i18n
                    .t("System default follows your browser or OS language."),
            ),
            LANGUAGE,
            &languages,
        );
        choose(
            ui,
            asked,
            &cx.i18n.t("Time format"),
            Some(
                &cx.i18n
                    .t("System default follows your browser or OS clock preference."),
            ),
            TIMESTAMP_FORMAT,
            &translated(cx, TIMESTAMP_FORMATS),
        );

        section(ui, cx, &cx.i18n.t("Confirmations"));
        toggle(
            ui,
            asked,
            &cx.i18n.t("Archive confirmation"),
            &cx.i18n.t(
                "Require a second click on the inline archive action before a thread is archived.",
            ),
            CONFIRM_THREAD_ARCHIVE,
        );
        toggle(
            ui,
            asked,
            &cx.i18n.t("Delete confirmation"),
            &cx.i18n
                .t("Ask before deleting a thread and its chat history."),
            CONFIRM_THREAD_DELETE,
        );

        section(ui, cx, &cx.i18n.t("Chat"));
        let modifier = if cfg!(target_os = "macos") {
            "⌘"
        } else {
            "Ctrl"
        };
        let shortcuts = [
            ("enter", "Enter".to_owned()),
            (
                "mod-enter-multiline",
                cx.i18n.with(
                    "{modifierLabel} + Enter for multiline prompts",
                    &[("modifierLabel", modifier)],
                ),
            ),
            (
                "mod-enter",
                cx.i18n.with(
                    "{modifierLabel} + Enter always",
                    &[("modifierLabel", modifier)],
                ),
            ),
        ];
        choose(
            ui,
            asked,
            &cx.i18n.t("Send shortcut"),
            Some(
                &cx.i18n
                    .t("Choose when Enter sends a prompt or inserts a new line"),
            ),
            SEND_SHORTCUT,
            &shortcuts,
        );
        choose(
            ui,
            asked,
            &cx.i18n.t("Follow-up behavior"),
            None,
            FOLLOW_UP_BEHAVIOR,
            &translated(cx, FOLLOW_UPS),
        );
        choose(
            ui,
            asked,
            &cx.i18n.t("Tool calls in chat"),
            Some(&cx.i18n.t(
                "Hide the commands, edits, and searches agents run. Hide successful keeps failures. Zen shows only final answers. Approvals, questions, and errors always show.",
            )),
            TOOL_CALL_VISIBILITY,
            &translated(cx, TOOL_CALLS),
        );
    }

    /// The settings the server holds.
    fn server(&self, ui: &mut Ui, cx: &ViewContext<'_>, asked: &mut Asked) {
        let Some((_, rows)) = &self.cache else {
            section(ui, cx, &cx.i18n.t("Providers"));
            let text = RichText::new(cx.i18n.t("Not connected to a server"));
            ui.label(text.color(color(cx.tokens.muted)));
            return;
        };
        let waiting = |target: &Target| self.pending.get(target).map(|pending| &pending.value);
        let toggle = |ui: &mut Ui,
                      asked: &mut Asked,
                      key: &str,
                      title: &str,
                      description: Option<&str>,
                      target: Target,
                      on: bool| {
            let pending = waiting(&target);
            let on = pending.and_then(Value::as_bool).unwrap_or(on);
            let free = pending.is_none();
            row(ui, cx, title, description, |ui| {
                ui.add_enabled_ui(free, |ui| {
                    if let Some(value) = switch(ui, cx, key, title, on) {
                        asked.write = Some((target, json!(value)));
                    }
                });
            });
        };

        section(ui, cx, &cx.i18n.t("Server"));
        let pending = waiting(&Target::ResponseStreaming);
        let mode = pending
            .and_then(Value::as_str)
            .unwrap_or(&rows.response_streaming);
        let modes = translated(cx, STREAMING_MODES);
        row(ui, cx, &cx.i18n.t("Response streaming"), None, |ui| {
            ui.add_enabled_ui(pending.is_none(), |ui| {
                if let Some(value) = select(ui, "responseStreamingMode", mode, &modes) {
                    asked.write = Some((Target::ResponseStreaming, json!(value)));
                }
            });
        });
        toggle(
            ui,
            asked,
            "keepAwakeWhileAgentsWork",
            &cx.i18n.t("Keep awake while agents work"),
            Some(&cx.i18n.t(
                "Stop the computer from going to sleep while agents are working, and let it sleep once they finish. Closing a laptop lid still puts it to sleep.",
            )),
            Target::KeepAwake,
            rows.keep_awake,
        );

        section(ui, cx, &cx.i18n.t("Providers"));
        for provider in &rows.providers {
            toggle(
                ui,
                asked,
                &provider.instance_id,
                &provider.name,
                None,
                Target::Provider(provider.instance_id.clone()),
                provider.enabled,
            );
        }
    }
}

#[cfg(test)]
impl Settings {
    pub(crate) fn rows(&self) -> Option<&ServerRows> {
        self.cache.as_ref().map(|(_, rows)| rows)
    }

    /// No write is waiting, and none failed.
    pub(crate) fn idle(&self) -> bool {
        self.pending.is_empty() && self.error.is_none()
    }
}
