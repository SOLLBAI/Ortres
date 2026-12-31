//! Settings → Labs (S17): `LabsSettingsPanel.tsx`. Old links to `/settings/beta` lead here too.

mod strings;
#[cfg(test)]
mod tests;

use std::sync::Arc;

use gpui_kit::*;
use serde_json::{Value, json};

use super::connected::{Form, Notice, ServerState, flag};
use super::fields::{self, Page, Place, Setting, Stored};
use crate::live::Live;
use crate::theme::Theme;
use crate::ui::{SettingsPageContainer, SettingsSection};

use strings as copy;

const MOST_SKIPPED_RUNS: i64 = 10_000;

pub struct LabsScreen {
    recorded: Option<Stored>,
    form: Form,
    notice: Option<Notice>,
    _live: Subscription,
}

impl Page for LabsScreen {
    fn form(&mut self) -> &mut Form {
        &mut self.form
    }
    fn tell(&mut self, notice: Notice) {
        self.notice = Some(notice);
    }
}

fn beta(key: &'static str, title: &'static str, description: &'static str) -> Setting {
    Setting {
        key,
        title,
        description: description.into(),
        place: Place::Server,
        default: json!(false),
        reset: None,
    }
}

fn skipped_runs() -> Setting {
    Setting {
        default: json!(500),
        reset: Some(copy::RESET_SKIPPED_RUNS),
        ..beta(
            "workflowSkippedRunsKept",
            copy::SKIPPED_RUNS_KEPT,
            copy::SKIPPED_RUNS_DESCRIPTION,
        )
    }
}

/// The settings of the server in the order of the page. Only a Mac takes the last one.
fn server_settings(config: &Value) -> Vec<Setting> {
    let mut settings = vec![
        beta(
            "guestSharingEnabled",
            copy::GUEST_LINKS,
            copy::GUEST_LINKS_DESCRIPTION,
        ),
        beta(
            "linkedEnvironmentsEnabled",
            copy::LINKED_ENVIRONMENTS,
            copy::LINKED_ENVIRONMENTS_DESCRIPTION,
        ),
        beta(
            "workflowsEnabled",
            copy::WORKFLOWS,
            copy::WORKFLOWS_DESCRIPTION,
        ),
    ];
    if flag(&config["settings"], "workflowsEnabled") == Some(true) {
        settings.push(skipped_runs());
    }
    settings.push(beta(
        "promptSuggestionsEnabled",
        copy::SUGGEST_NEXT_PROMPT,
        copy::PROMPT_SUGGESTIONS_DESCRIPTION,
    ));
    settings.push(beta(
        "simlockDeviceHostsEnabled",
        copy::SIMLOCK_HOSTS,
        copy::SIMLOCK_DESCRIPTION,
    ));
    let capabilities = &config["environment"]["capabilities"];
    if flag(capabilities, "fastWorktreeCheckout") == Some(true) {
        settings.push(beta(
            "fastWorktreeCheckout",
            copy::FAST_WORKTREE,
            copy::FAST_WORKTREE_DESCRIPTION,
        ));
    }
    settings
}

impl LabsScreen {
    pub fn new(_: &mut Window, cx: &mut Context<Self>) -> Self {
        Self {
            recorded: None,
            form: Form::default(),
            notice: None,
            _live: cx.observe_global::<Live>(|_, cx| cx.notify()),
        }
    }

    pub fn recorded(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut recorded: Value =
            serde_json::from_str(include_str!("fixture.json")).unwrap_or_default();
        Self {
            recorded: Some(Stored {
                device: recorded["preferences"].take(),
                config: Some(Arc::new(recorded["config"].take())),
                can_write: true,
            }),
            ..Self::new(window, cx)
        }
    }

    fn section(
        &mut self,
        stored: &Stored,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> SettingsSection {
        let sidebar = Setting {
            place: Place::Device,
            default: json!(true),
            ..beta(
                "boringSidebarEnabled",
                copy::BORING_SIDEBAR,
                copy::BORING_SIDEBAR_DESCRIPTION,
            )
        };
        let two_lines = Setting {
            place: Place::Device,
            ..beta(
                "boringSidebarMultilineRows",
                copy::BORING_SIDEBAR_MULTILINE,
                copy::BORING_SIDEBAR_MULTILINE_DESCRIPTION,
            )
        };
        let mut row = fields::switch(&sidebar, stored, cx);
        if stored.value(&sidebar) == true {
            row = row.nested(fields::switch(&two_lines, stored, cx));
        }
        let mut section = SettingsSection::new("beta", copy::BETA).child(row);
        let config = stored.config.clone();
        for setting in config.iter().flat_map(|config| server_settings(config)) {
            section = section.child(if setting.default == false {
                fields::switch(&setting, stored, cx)
            } else {
                fields::number(self, &setting, 0..=MOST_SKIPPED_RUNS, stored, window, cx)
            });
        }
        section
    }
}

impl Render for LabsScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let stored = self.recorded.clone().unwrap_or_else(|| Stored::read(cx));
        let theme = Theme::installed(cx).clone();
        let mut page = SettingsPageContainer::new("settings-labs-page");
        if let Some(notice) = &self.notice {
            page = page.child(notice.alert(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.notice = None;
                cx.notify();
            })));
        }
        if let Some(limited) = fields::limited_row(&stored) {
            page = page.child(limited);
        }
        page = page.child(self.section(&stored, window, cx));
        if self.recorded.is_none()
            && let Some(notice) = ServerState::read(cx).notice()
        {
            page = page.child(notice);
        }
        div()
            .id("settings-labs")
            .size_full()
            .overflow_y_scroll()
            .bg(theme.colors.background)
            .text_color(theme.colors.foreground)
            .child(page)
    }
}

pub const SCREEN_ID: &str = "S17";
pub const IMPLEMENTED: bool = true;

pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut Window,
    cx: &mut Context<crate::shell::Shell>,
) -> AnyElement {
    shell.view("main", SCREEN_ID, window, cx, LabsScreen::new)
}
