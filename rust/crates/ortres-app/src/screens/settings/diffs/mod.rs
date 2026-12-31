//! Settings → Diffs & pull requests and Settings → Worktrees (S13): `DiffsSettingsPanel`,
//! `WorktreesSettings.tsx` and `BranchNamingSettings.tsx`.

mod strings;
#[cfg(test)]
mod tests;

use std::sync::Arc;

use gpui_kit::*;
use serde_json::{Value, json};

use super::connected::{Form, Notice, ServerState, flag};
use super::fields::{self, Page, Place, Setting, Stored};
use super::storage::{StorageModel, StorageScreen};
use crate::live::Live;
use crate::theme::Theme;
use crate::ui::{Choice, SettingsPageContainer, SettingsRow, SettingsSection};

use strings as copy;

const FILES_COLLAPSED: &str = "diffFilesCollapsed";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Panel {
    Diffs,
    Worktrees,
}

pub struct DiffsScreen {
    panel: Panel,
    recorded: Option<Stored>,
    form: Form,
    notice: Option<Notice>,
    is_advanced_open: bool,
    /// The rules that delete worktrees, made when the Worktrees page first shows.
    cleanup: Option<Entity<StorageScreen>>,
    _live: Subscription,
}

impl Page for DiffsScreen {
    fn form(&mut self) -> &mut Form {
        &mut self.form
    }
    fn tell(&mut self, notice: Notice) {
        self.notice = Some(notice);
    }
}

fn setting(
    place: Place,
    key: &'static str,
    (title, description, reset): (&'static str, &'static str, &'static str),
    default: Value,
) -> Setting {
    Setting {
        key,
        title,
        description: description.into(),
        place,
        default,
        reset: Some(reset),
    }
}

impl DiffsScreen {
    pub fn new(panel: Panel, _: &mut Window, cx: &mut Context<Self>) -> Self {
        Self {
            panel,
            recorded: None,
            form: Form::default(),
            notice: None,
            is_advanced_open: false,
            cleanup: None,
            _live: cx.observe_global::<Live>(|_, cx| cx.notify()),
        }
    }

    pub fn recorded(panel: Panel, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut recorded: Value =
            serde_json::from_str(include_str!("fixture.json")).unwrap_or_default();
        Self {
            recorded: Some(Stored {
                device: recorded["preferences"].take(),
                config: Some(Arc::new(recorded["config"].take())),
                can_write: true,
            }),
            is_advanced_open: true,
            ..Self::new(panel, window, cx)
        }
    }

    fn diffs(&self, stored: &Stored, cx: &mut Context<Self>) -> Vec<SettingsSection> {
        let layout = setting(
            Place::Device,
            "diffLayout",
            (
                copy::DIFF_LAYOUT,
                copy::DIFF_LAYOUT_DESCRIPTION,
                copy::RESET_DIFF_LAYOUT,
            ),
            json!("stacked"),
        );
        let whitespace = setting(
            Place::Device,
            "diffIgnoreWhitespace",
            (
                copy::HIDE_WHITESPACE,
                copy::HIDE_WHITESPACE_DESCRIPTION,
                copy::RESET_DIFF_WHITESPACE,
            ),
            json!(true),
        );
        let files = setting(
            Place::Device,
            FILES_COLLAPSED,
            (
                copy::DEFAULT_DIFF_FILE_STATE,
                copy::DEFAULT_DIFF_FILE_STATE_DESCRIPTION,
                copy::RESET_DEFAULT_DIFF_FILE_STATE,
            ),
            json!(true),
        );
        let is_collapsed = stored.value(&files) == true;
        let screen = cx.weak_entity();
        let file_state = Choice::new(FILES_COLLAPSED, is_collapsed.to_string())
            .options([("false", copy::EXPANDED), ("true", copy::COLLAPSED)])
            .aria_label(copy::DEFAULT_DIFF_FILE_STATE)
            .on_pick(move |value, _, cx| {
                let value = json!(value.as_ref() == "true");
                let _ = screen.update(cx, |this, cx| {
                    fields::save(this, Place::Device, FILES_COLLAPSED, value, cx);
                });
            });
        let proactive = setting(
            Place::Device,
            "proactivePanelsEnabled",
            (
                copy::PROACTIVE_PANELS,
                copy::PROACTIVE_PANELS_DESCRIPTION,
                copy::RESET_PROACTIVE_PANELS,
            ),
            json!(false),
        );
        let links = setting(
            Place::Device,
            "pullRequestLinksOpenInApp",
            (
                copy::LINKS_IN_APP,
                copy::LINKS_IN_APP_DESCRIPTION,
                copy::RESET_LINKS_IN_APP,
            ),
            json!(true),
        );
        let layouts = [
            ("stacked", copy::STACKED.into()),
            ("split", copy::SPLIT.into()),
        ];
        let colors = setting(
            Place::Device,
            "diffColorScheme",
            (
                copy::DIFF_COLORS,
                copy::DIFF_COLORS_DESCRIPTION,
                copy::RESET_DIFF_COLORS,
            ),
            json!("red-green"),
        );
        let schemes = [
            ("red-green", copy::RED_GREEN.into()),
            ("blue-orange", copy::BLUE_ORANGE.into()),
        ];
        vec![
            SettingsSection::new("diffs", copy::DIFFS)
                .child(fields::choice(&colors, &schemes, stored, cx))
                .child(fields::choice(&layout, &layouts, stored, cx))
                .child(fields::switch(&whitespace, stored, cx))
                .child(fields::row(&files, stored, cx).control(file_state)),
            SettingsSection::new("pull-requests", copy::PULL_REQUESTS)
                .child(fields::switch(&proactive, stored, cx))
                .child(fields::switch(&links, stored, cx)),
        ]
    }

    fn creation(
        &mut self,
        stored: &Stored,
        config: &Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> SettingsSection {
        let mut section = SettingsSection::new("worktree-creation", copy::CREATION);
        let capabilities = &config["environment"]["capabilities"];
        if flag(capabilities, "worktreesDirectory") == Some(true) {
            let folder = setting(
                Place::Server,
                "worktreesDirectory",
                (
                    copy::WORKTREE_LOCATION,
                    copy::WORKTREE_LOCATION_DESCRIPTION,
                    copy::RESET_WORKTREE_LOCATION,
                ),
                json!(""),
            );
            section = section.child(fields::text(
                self,
                &folder,
                copy::DEFAULT,
                stored,
                window,
                cx,
            ));
        }
        let remote = setting(
            Place::Server,
            "newWorktreesStartFromOrigin",
            (
                copy::START_FROM_REMOTE,
                copy::START_FROM_REMOTE_DESCRIPTION,
                copy::RESET_START_FROM_REMOTE,
            ),
            json!(true),
        );
        let submodules = setting(
            Place::Server,
            "worktreeSubmodules",
            (
                copy::SUBMODULES,
                copy::SUBMODULES_DESCRIPTION,
                copy::RESET_SUBMODULES,
            ),
            Value::Null,
        );
        let rows = if self.is_advanced_open {
            vec![submodules_row(&submodules, stored, cx).into_any_element()]
        } else {
            Vec::new()
        };
        section
            .child(fields::switch(&remote, stored, cx))
            .child(fields::advanced(
                "worktrees-advanced",
                rows,
                self.is_advanced_open,
                cx,
                |this| this.is_advanced_open = !this.is_advanced_open,
            ))
    }

    fn cleanup(&mut self, cx: &mut Context<Self>) -> Entity<StorageScreen> {
        let is_recorded = self.recorded.is_some();
        self.cleanup
            .get_or_insert_with(|| {
                cx.new(|cx| {
                    let screen = if is_recorded {
                        let theme = Theme::installed(cx).clone();
                        StorageScreen::new(theme, StorageModel::recorded(), Arc::new(|_| {}))
                    } else {
                        StorageScreen::connected(cx)
                    };
                    screen.rules_only()
                })
            })
            .clone()
    }

    fn branches(
        &mut self,
        stored: &Stored,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> SettingsSection {
        let naming = setting(
            Place::Server,
            "branchNamingMode",
            (
                copy::WORKTREE_BRANCH_NAMING,
                copy::BRANCH_NAMING_DESCRIPTION,
                copy::RESET_BRANCH_NAMING,
            ),
            json!("static"),
        );
        let modes = [
            ("static", copy::STATIC_PREFIX.into()),
            ("semantic", copy::SEMANTIC_PREFIX.into()),
            ("custom", copy::CUSTOM_INSTRUCTIONS.into()),
        ];
        let mode = stored.value(&naming);
        let mut row = fields::choice(&naming, &modes, stored, cx);
        if mode == "semantic" {
            row = row.status(copy::SEMANTIC_DESCRIPTION);
        }
        let section = SettingsSection::new("worktree-branches", copy::BRANCHES).child(row);
        if mode == "static" {
            let prefix = setting(
                Place::Server,
                "branchNamePrefix",
                (
                    copy::BRANCH_PREFIX,
                    copy::BRANCH_PREFIX_DESCRIPTION,
                    copy::RESET_BRANCH_PREFIX,
                ),
                json!("ortres"),
            );
            let row = fields::text(self, &prefix, copy::NO_PREFIX, stored, window, cx);
            return section.child(row);
        }
        if mode == "custom" {
            let instructions = setting(
                Place::Server,
                "branchNameInstructions",
                (
                    copy::BRANCH_INSTRUCTIONS,
                    copy::BRANCH_INSTRUCTIONS_DESCRIPTION,
                    copy::RESET_BRANCH_INSTRUCTIONS,
                ),
                json!(""),
            );
            let example = copy::BRANCH_INSTRUCTIONS_PLACEHOLDER;
            return section.child(fields::area(
                self,
                &instructions,
                example,
                stored,
                window,
                cx,
            ));
        }
        section
    }
}

/// Without a choice the server fetches submodules recursively.
fn submodules_row(
    setting: &Setting,
    stored: &Stored,
    cx: &mut Context<DiffsScreen>,
) -> SettingsRow {
    let screen = cx.weak_entity();
    let value = stored.value(setting);
    let choice = Choice::new(
        setting.key,
        value.as_str().unwrap_or("recursive").to_owned(),
    )
    .options(copy::SUBMODULE_MODES)
    .disabled(stored.is_locked(Place::Server))
    .aria_label(setting.title)
    .on_pick(move |value, _, cx| {
        let value = json!(value.as_ref());
        let _ = screen.update(cx, |this, cx| {
            fields::save(this, Place::Server, "worktreeSubmodules", value, cx);
        });
    });
    fields::row(setting, stored, cx).control(choice)
}

impl Render for DiffsScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let stored = self.recorded.clone().unwrap_or_else(|| Stored::read(cx));
        let theme = Theme::installed(cx).clone();
        let mut page = SettingsPageContainer::new("settings-diffs-page");
        if let Some(notice) = &self.notice {
            page = page.child(notice.alert(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.notice = None;
                cx.notify();
            })));
        }
        match (self.panel, stored.config.clone()) {
            (Panel::Diffs, _) => {
                for section in self.diffs(&stored, cx) {
                    page = page.child(section);
                }
            }
            (Panel::Worktrees, Some(config)) => {
                if let Some(limited) = fields::limited_row(&stored) {
                    page = page.child(limited);
                }
                page = page
                    .child(self.creation(&stored, &config, window, cx))
                    .child(self.branches(&stored, window, cx))
                    .child(self.cleanup(cx));
            }
            (Panel::Worktrees, None) => {
                if let Some(notice) = ServerState::read(cx).notice() {
                    page = page.child(notice);
                }
            }
        }
        div()
            .id("settings-diffs")
            .size_full()
            .overflow_y_scroll()
            .bg(theme.colors.background)
            .text_color(theme.colors.foreground)
            .child(page)
    }
}

pub const SCREEN_ID: &str = "S13";
pub const IMPLEMENTED: bool = true;

pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut Window,
    cx: &mut Context<crate::shell::Shell>,
) -> AnyElement {
    let (key, panel) = if shell.route().pathname() == "/settings/worktrees" {
        ("S13-worktrees", Panel::Worktrees)
    } else {
        (SCREEN_ID, Panel::Diffs)
    };
    shell.view("main", key, window, cx, move |window, cx| {
        DiffsScreen::new(panel, window, cx)
    })
}
