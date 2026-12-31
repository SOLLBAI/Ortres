//! Changes the name, description and avatar of a team (`EditTeamDialog.tsx`).

use gpui_kit::component::input::InputEvent;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use super::super::fields::avatar::{AvatarPicker, Picked};
use super::super::fields::controls::{Block, Line, field, problem};
use super::super::kit;
use super::super::workspace::document::{self, some_text, text};
use super::super::workspace::team_form::{NameProblem, TEAM_NAME_MAX, team_name_problem};
use super::super::workspace::{Workspace, now_ms};
use super::strings as s;
use crate::theme::Theme;
use crate::ui::{Button, ButtonSize, ButtonVariant, Dialog, DialogPanel};

pub struct Closed;

pub struct EditTeam {
    workspace: Entity<Workspace>,
    team: String,
    color: String,
    old_name: String,
    name: Line,
    description: Block,
    avatar: Entity<AvatarPicker>,
    picked: Option<String>,
    back: Option<FocusHandle>,
    focus: FocusHandle,
}

impl EventEmitter<Closed> for EditTeam {}

/// Cuts a typed name at the length the web app allows.
pub fn team_name(typed: &str) -> String {
    typed.chars().take(TEAM_NAME_MAX).collect()
}

impl EditTeam {
    pub fn new(
        workspace: Entity<Workspace>,
        team: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let group = document::group(workspace.read(cx).doc(), &team)
            .cloned()
            .unwrap_or(Value::Null);
        let old_name = text(&group, "name").to_owned();
        let name = Line::new(&old_name, "", window, cx, |_: &mut Self, _, _, cx| {
            cx.notify();
        });
        cx.subscribe_in(&name.state, window, |this, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.save(window, cx);
            }
        })
        .detach();
        let avatar = cx.new(|_| AvatarPicker::new());
        cx.subscribe(&avatar, |this, _, Picked(avatar), cx| {
            this.picked.clone_from(avatar);
            cx.notify();
        })
        .detach();
        let back = window.focused(cx);
        name.focus(window, cx);
        Self {
            description: Block::new(
                text(&group, "description"),
                s::TEAM_PURPOSE,
                window,
                cx,
                |_: &mut Self, _, _, _| {},
            ),
            workspace,
            team,
            color: text(&group, "color").to_owned(),
            picked: some_text(&group, "avatar").map(str::to_owned),
            old_name,
            name,
            avatar,
            back,
            focus: cx.focus_handle(),
        }
    }

    fn problem(&self, cx: &App) -> Option<NameProblem> {
        team_name_problem(
            &team_name(&self.name.state.read(cx).value()),
            document::list(self.workspace.read(cx).doc(), "groups"),
            Some(&self.team),
            now_ms(),
        )
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.problem(cx).is_some() {
            self.name.focus(window, cx);
            return;
        }
        let patch = json!({
            "name": team_name(&self.name.state.read(cx).value()).trim(),
            "description": self.description.state.read(cx).value().trim(),
            "avatar": self.picked,
        });
        let team = self.team.clone();
        self.workspace
            .update(cx, |workspace, cx| workspace.update_group(&team, patch, cx));
        self.close(window, cx);
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(back) = self.back.take() {
            window.focus(&back, cx);
        }
        cx.emit(Closed);
    }
}

impl Render for EditTeam {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let wrong = self.problem(cx);
        let typed = self.name.state.read(cx).value().trim().to_owned();
        let shown = if typed.is_empty() {
            self.old_name.clone()
        } else {
            typed
        };
        self.avatar.update(cx, |avatar, _| {
            avatar.follow(&shown, &self.color, self.picked.as_deref());
        });
        let name = field(
            s::TEAM_NAME,
            None,
            self.name
                .field("team-name", s::TEAM_NAME)
                .invalid(wrong.is_some()),
            &theme,
        )
        .when_some(wrong, |this, wrong| {
            this.child(problem(
                match wrong {
                    NameProblem::Missing => s::GIVE_A_NAME,
                    NameProblem::Duplicate => s::NAME_TAKEN,
                    NameProblem::Deleted => s::NAME_DELETED,
                },
                &theme,
            ))
        });
        let description = self
            .description
            .field("team-description", s::DESCRIPTION, px(56.));
        let panel = DialogPanel::new("edit-team-panel")
            .child(name)
            .child(field(s::DESCRIPTION, None, description, &theme))
            .child(field(s::TEAM_AVATAR, None, self.avatar.clone(), &theme));
        let can_edit = self.workspace.read(cx).can_edit();
        let this = cx.weak_entity();
        let escape = this.clone();
        let dialog = Dialog::new("edit-team")
            .open(true)
            .max_width(px(448.))
            .title(s::EDIT_TEAM)
            .description(s::EDIT_TEAM_HINT)
            .child(panel)
            .footer(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        Button::new("edit-team-cancel")
                            .label(s::CANCEL)
                            .variant(ButtonVariant::Outline)
                            .size(ButtonSize::Sm)
                            .on_click(cx.listener(|this, _, window, cx| this.close(window, cx))),
                    )
                    .child(
                        Button::new("edit-team-save")
                            .label(s::SAVE)
                            .size(ButtonSize::Sm)
                            .disabled(wrong.is_some() || !can_edit)
                            .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
                    ),
            )
            .on_open_change(move |_, window, cx| {
                let _ = this.update(cx, |this, cx| this.close(window, cx));
            });
        kit::modal(dialog, &self.focus, window, move |window, cx| {
            let _ = escape.update(cx, |this, cx| this.close(window, cx));
        })
    }
}
