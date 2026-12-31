//! `ProjectWorktreeLayoutSettings.tsx`: the worktree commands a project's `t3.json` declares, and
//! whether each may run.

use gpui_kit::*;
use serde_json::{Value, json};

use super::copy;
use super::view::ProjectsScreen;
use crate::live::commands::reason;
use crate::live::{self, Live};
use crate::screens::settings::connected::{Notice, flag, holds_scope, list, text};
use crate::theme::Theme;
use crate::ui::{
    Badge, BadgeSize, BadgeVariant, Button, ButtonSize, ButtonVariant, SettingsRow, SettingsSection,
};

const FILESYSTEM_READ: &str = "filesystem:read";
const TERMINAL_OPERATE: &str = "terminal:operate";

/// What the server says about the shown project's commands.
#[derive(Default)]
pub(super) struct Layout {
    project: String,
    commands: Vec<Value>,
    error: Option<String>,
    is_loading: bool,
    /// The kind of the command whose approval is being saved.
    saving: Option<String>,
}

impl ProjectsScreen {
    fn load_layout(&mut self, project: &str, cx: &mut Context<Self>) {
        self.layout.is_loading = true;
        let asked = project.to_owned();
        live::call(
            cx,
            "workspace.layoutCommands",
            json!({ "projectId": project }),
            move |this: &mut Self, result, cx| {
                if this.layout.project != asked {
                    return;
                }
                this.layout.is_loading = false;
                match result {
                    Ok(answer) => {
                        this.layout.commands = list(&answer, "commands").to_vec();
                        this.layout.error = None;
                    }
                    Err(error) => this.layout.error = Some(reason(&error)),
                }
                cx.notify();
            },
        );
    }

    /// Approving sends the text on screen, so a file that changed since is not approved unseen.
    fn approve(&mut self, kind: String, command: Option<String>, cx: &mut Context<Self>) {
        let project = self.layout.project.clone();
        let failed = if command.is_some() {
            copy::APPROVE_FAILED
        } else {
            copy::REVOKE_FAILED
        };
        let payload = json!({
            "projectId": project,
            "approvals": [{ "kind": kind, "command": command }],
        });
        self.layout.saving = Some(kind);
        live::call(
            cx,
            "workspace.approveLayoutCommands",
            payload,
            move |this: &mut Self, result, cx| {
                if let Err(error) = result {
                    this.notice = Some(Notice::error(failed, reason(&error)));
                }
                if this.layout.project == project {
                    this.layout.saving = None;
                    this.load_layout(&project, cx);
                }
                cx.notify();
            },
        );
        cx.notify();
    }

    /// Nothing for a project without commands, which is most of them.
    pub(super) fn worktree_layout(
        &mut self,
        project: &str,
        is_scratch: bool,
        cx: &mut Context<Self>,
    ) -> Option<SettingsSection> {
        if is_scratch || Live::get(cx).and_then(Live::data).is_none() {
            return None;
        }
        if !holds_scope(FILESYSTEM_READ, cx) {
            return None;
        }
        if self.layout.project != project {
            self.layout = Layout {
                project: project.to_owned(),
                ..Layout::default()
            };
            self.load_layout(project, cx);
        }
        let theme = Theme::installed(cx).clone();
        let section = SettingsSection::new("projects-layout", copy::WORKTREE_LAYOUT);
        let note = |words: String| {
            div()
                .px_4()
                .py_2()
                .text_xs()
                .text_color(theme.colors.muted_foreground)
                .child(words)
        };
        if self.layout.commands.is_empty() {
            // A failed first read is not a project without commands.
            let error = self.layout.error.clone()?;
            let asked = project.to_owned();
            let retry = Button::new("projects-layout-retry")
                .label(copy::RETRY)
                .variant(ButtonVariant::Outline)
                .size(ButtonSize::Xs)
                .loading(self.layout.is_loading)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.load_layout(&asked, cx);
                }));
            return Some(
                section.child(
                    SettingsRow::new("projects-layout-failed", copy::LAYOUT_FAILED)
                        .description(error)
                        .control(retry),
                ),
            );
        }
        let may_approve = holds_scope(TERMINAL_OPERATE, cx);
        let is_locked = !may_approve || self.layout.saving.is_some() || self.layout.is_loading;
        let mut section = section.child(note(copy::LAYOUT_ABOUT.to_owned()));
        for held in &self.layout.commands {
            let kind = text(held, "kind").unwrap_or_default().to_owned();
            let command = text(held, "command").unwrap_or_default().to_owned();
            let is_approved = flag(held, "approved") == Some(true);
            let (title, about) = if kind == "remove" {
                (copy::REMOVE_COMMAND, copy::REMOVE_COMMAND_ABOUT)
            } else {
                (copy::CREATE_COMMAND, copy::CREATE_COMMAND_ABOUT)
            };
            let (words, variant) = if is_approved {
                (copy::APPROVED, BadgeVariant::Success)
            } else {
                (copy::NEEDS_APPROVAL, BadgeVariant::Warning)
            };
            let badge = Badge::new(format!("projects-layout-{kind}-state"), words)
                .variant(variant)
                .size(BadgeSize::Sm);
            let (sent, approved) = (kind.clone(), (!is_approved).then(|| command.clone()));
            let button = Button::new(format!("projects-layout-{kind}"))
                .label(if is_approved {
                    copy::REVOKE
                } else {
                    copy::APPROVE
                })
                .variant(if is_approved {
                    ButtonVariant::Ghost
                } else {
                    ButtonVariant::Outline
                })
                .size(ButtonSize::Xs)
                .disabled(is_locked)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.approve(sent.clone(), approved.clone(), cx);
                }));
            let shown = div()
                .px_3()
                .py_2()
                .rounded(theme.sizes.radius_lg)
                .border_1()
                .border_color(theme.colors.border)
                .text_xs()
                .font_family(theme.typography.code_font_family.clone())
                .child(command);
            section = section.child(
                SettingsRow::new(format!("projects-layout-{kind}-row"), title)
                    .title_suffix(badge)
                    .description(about)
                    .control(button)
                    .child(shown),
            );
        }
        if !may_approve {
            section = section.child(note(copy::CANNOT_APPROVE.to_owned()));
        }
        if let Some(error) = &self.layout.error {
            section = section.child(note(error.clone()));
        }
        Some(section)
    }
}
