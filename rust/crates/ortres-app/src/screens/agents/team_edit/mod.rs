//! The window that makes a team (`CreateTeamForm.tsx`). You lead it; you pick the members, and
//! one of them is the manager.

pub mod details;
pub mod member;
pub mod picker;
pub mod strings;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::Value;

use self::details::team_name;
use self::member::{Done, MemberDialog};
use self::picker::{MemberPicker, Picked};
use self::strings as s;
use super::edit::close_button;
use super::fields::avatar::swatches;
use super::fields::controls::{Block, Line, caption, field, problem};
use super::fields::frame;
use super::kit::{self, AvatarSize, avatar, pressable, provider_model};
use super::strings::{count, with};
use super::team_settings::panel::{ManagerPanel, PanelEvent};
use super::workspace::document::{self, some_text, text};
use super::workspace::form::{self, ROLE_COLORS, merge};
use super::workspace::team_form::{
    Entry, NameProblem, TEAM_TEMPLATES, TeamDraft, build_team, entries_for_roles,
    entries_for_template, entry_values, manager_defaults, team_name_problem, unique_name,
};
use super::workspace::{Conversation, Workspace, edits, now_ms};
use crate::shell::Shell;
use crate::theme::Theme;
use crate::ui::{Button, ButtonSize, ButtonVariant, IconButton};

pub const SCREEN_ID: &str = "A7";
pub const IMPLEMENTED: bool = true;

pub fn render(shell: &mut Shell, window: &mut Window, cx: &mut Context<Shell>) -> AnyElement {
    let route = shell.route().clone();
    let (template, parent) = (route.query_value("template"), route.query_value("parent"));
    let workspace = Workspace::shared(cx);
    let key = format!("{SCREEN_ID}:{}", route.href());
    shell.view("main", key, window, cx, |window, cx| {
        CreateTeam::new(workspace, template, parent, window, cx)
    })
}

/// What a team template filled in, so the next one replaces only that.
struct Applied {
    id: &'static str,
    name: String,
    description: &'static str,
}

pub struct CreateTeam {
    workspace: Entity<Workspace>,
    template: Option<String>,
    parent: Option<String>,
    /// Set once the workspace was there to make the first members.
    started: bool,
    name: Line,
    description: Block,
    color: &'static str,
    members: Vec<Entry>,
    manager: Option<String>,
    settings: Value,
    applied: Option<Applied>,
    picker: Option<Entity<MemberPicker>>,
    panel: Option<Entity<ManagerPanel>>,
    editing: Option<(String, Entity<MemberDialog>)>,
    error: Option<SharedString>,
}

impl CreateTeam {
    pub fn new(
        workspace: Entity<Workspace>,
        template: Option<String>,
        parent: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&workspace, |_, _, cx| cx.notify()).detach();
        let notify = |_: &mut Self, _: String, _: &mut Window, cx: &mut Context<Self>| cx.notify();
        let name = Line::new("", s::TEAM_NAME_EXAMPLE, window, cx, notify);
        name.focus(window, cx);
        Self {
            workspace,
            template,
            parent,
            started: false,
            name,
            description: Block::new("", s::TEAM_PURPOSE, window, cx, notify),
            color: ROLE_COLORS[0],
            members: Vec::new(),
            manager: None,
            settings: manager_defaults(),
            applied: None,
            picker: None,
            panel: None,
            editing: None,
            error: None,
        }
    }

    /// The form with the first template picked, for pictures.
    pub fn show(
        &mut self,
        member: bool,
        advanced: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.start(window, cx);
        self.apply_template(Some(0), window, cx);
        if advanced {
            self.show_advanced(window, cx);
        }
        if let Some(key) = self.members.get(1).map(|member| member.key.clone())
            && member
        {
            self.edit_member(&key, window, cx);
            if let Some((_, dialog)) = &self.editing {
                dialog.update(cx, MemberDialog::unfold);
            }
        }
    }

    fn typed_name(&self, cx: &App) -> String {
        team_name(&self.name.state.read(cx).value())
    }

    fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.started = true;
        let template = self
            .template
            .as_deref()
            .and_then(form::template)
            .filter(|template| template.team);
        if let Some(template) = template {
            self.name.follow(template.name, window, cx);
            self.description.follow(template.description, window, cx);
            self.color = template.color;
            let provider = self.workspace.read(cx).providers().first();
            self.members = entries_for_roles(template.roles, provider);
        }
        let workspace = self.workspace.clone();
        let picker = cx.new(|cx| MemberPicker::new(workspace, window, cx));
        cx.subscribe(&picker, |this, _, Picked(members), cx| {
            this.members.clone_from(members);
            cx.notify();
        })
        .detach();
        self.picker = Some(picker);
    }

    /// `normalizeDeputy`: the picked manager, else the first member.
    fn manager_key(&self) -> Option<&str> {
        let picked = self.manager.as_deref();
        self.members
            .iter()
            .map(|member| member.key.as_str())
            .find(|key| Some(*key) == picked)
            .or_else(|| self.members.first().map(|member| member.key.as_str()))
    }

    fn name_problem(&self, cx: &App) -> Option<NameProblem> {
        let teams = document::list(self.workspace.read(cx).doc(), "groups");
        team_name_problem(&self.typed_name(cx), teams, None, now_ms())
    }

    fn apply_template(
        &mut self,
        index: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let next = index.and_then(|index| TEAM_TEMPLATES.get(index));
        if next.map(|next| next.id) == self.applied.as_ref().map(|applied| applied.id) {
            return;
        }
        let workspace = self.workspace.read(cx);
        let mut members = std::mem::take(&mut self.members);
        members.retain(|member| !member.from_template);
        if let Some(next) = next {
            let taken = members
                .iter()
                .filter_map(|member| entry_values(workspace.doc(), member))
                .map(|values| text(&values, "name").to_owned())
                .collect();
            let mut added = entries_for_template(next, workspace.providers().first(), taken);
            self.manager = added.first().map(|member| member.key.clone());
            added.append(&mut members);
            members = added;
        }
        self.members = members;
        let teams: Vec<String> = document::list(workspace.doc(), "groups")
            .iter()
            .map(|team| text(team, "name").to_owned())
            .collect();
        // What the user typed stays; what is empty or came from a template follows.
        let before = self.applied.take();
        let name = next.map_or_else(String::new, |next| unique_name(next.name, &teams));
        let description = next.map_or("", |next| next.description);
        let typed = self.typed_name(cx);
        if typed.trim().is_empty() || before.as_ref().is_some_and(|it| it.name == typed) {
            self.name.follow(&name, window, cx);
        }
        let typed = self.description.state.read(cx).value().to_string();
        if typed.trim().is_empty() || before.is_some_and(|it| it.description == typed) {
            self.description.follow(description, window, cx);
        }
        self.applied = next.map(|next| Applied {
            id: next.id,
            name,
            description,
        });
        cx.notify();
    }

    fn edit_member(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.members.iter().find(|member| member.key == key) else {
            return;
        };
        let workspace = self.workspace.clone();
        let dialog = cx.new(|cx| MemberDialog::new(workspace, entry, window, cx));
        cx.subscribe(&dialog, |this, _, Done(patch), cx| {
            if let Some((key, _)) = this.editing.take()
                && let Some(patch) = patch
                && let Some(member) = this.members.iter_mut().find(|member| member.key == key)
            {
                merge(&mut member.settings, patch);
                // An edited member is the user's own now.
                member.from_template = false;
            }
            cx.notify();
        })
        .detach();
        self.editing = Some((key.to_owned(), dialog));
        cx.notify();
    }

    fn show_advanced(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.panel.take().is_none() {
            let (workspace, settings) = (self.workspace.clone(), self.settings.clone());
            let panel = cx.new(|cx| ManagerPanel::new(workspace, settings, None, window, cx));
            cx.subscribe(&panel, |this, _, event, cx| {
                if let PanelEvent::Changed(patch) = event {
                    merge(&mut this.settings, patch);
                    cx.notify();
                }
            })
            .detach();
            self.panel = Some(panel);
        }
        cx.notify();
    }

    fn create(&mut self, cx: &mut Context<Self>) {
        let name = self.typed_name(cx);
        let workspace = self.workspace.read(cx);
        let (Some(manager_key), true) = (self.manager_key(), workspace.can_edit()) else {
            return;
        };
        let description = self.description.state.read(cx).value().to_string();
        let draft = TeamDraft {
            name: &name,
            description: &description,
            color: self.color,
            members: &self.members,
            manager_key,
            manager: &self.settings,
            parent_id: self.parent.as_deref(),
        };
        let Some((group, members, manager)) = build_team(workspace.doc(), &draft)
            .filter(|(_, members, _)| members.len() == self.members.len())
        else {
            self.error = Some(s::MEMBER_GONE.into());
            cx.notify();
            return;
        };
        let id = text(&group, "id").to_owned();
        self.workspace.update(cx, |workspace, cx| {
            workspace.edit(
                move |doc| edits::add_team(doc, &group, &members, &manager),
                cx,
            );
        });
        crate::shell::navigate(Conversation::Team(id).path(), cx);
    }

    fn templates(&self, theme: &Theme, cx: &Context<Self>) -> Div {
        let applied = self.applied.as_ref().map(|applied| applied.id);
        let all = std::iter::once(None).chain((0..TEAM_TEMPLATES.len()).map(Some));
        let buttons = all.map(|index| {
            let template = index.and_then(|index| TEAM_TEMPLATES.get(index));
            let picked = template.map(|template| template.id) == applied;
            Button::new(format!(
                "team-template-{}",
                template.map_or("empty", |template| template.id)
            ))
            .label(template.map_or(s::EMPTY_TEAM, |template| template.name))
            .variant(if picked {
                ButtonVariant::Secondary
            } else {
                ButtonVariant::Outline
            })
            .size(ButtonSize::Sm)
            .on_click(
                cx.listener(move |this, _, window, cx| this.apply_template(index, window, cx)),
            )
        });
        let words = TEAM_TEMPLATES
            .iter()
            .find(|template| Some(template.id) == applied)
            .map_or_else(
                || s::PICK_YOUR_OWN.to_owned(),
                |template| with(s::CAN_CHANGE, "summary", template.description),
            );
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(caption(s::START_FROM_TEMPLATE))
            .child(div().flex().flex_wrap().gap(px(6.)).children(buttons))
            .child(small(words, theme))
    }

    fn identity(
        &self,
        wrong: Option<NameProblem>,
        narrow: bool,
        theme: &Theme,
        cx: &Context<Self>,
    ) -> Div {
        let typed = self.typed_name(cx);
        let shown = if typed.is_empty() { s::TEAM } else { &typed };
        let face = avatar(shown, self.color, None, AvatarSize::Lg, true, theme);
        let taken = match wrong {
            Some(NameProblem::Duplicate) => Some(s::NAME_TAKEN),
            Some(NameProblem::Deleted) => Some(s::NAME_DELETED),
            _ => None,
        };
        let this = cx.weak_entity();
        let colors = swatches(
            "team-color",
            s::TEAM_COLOR,
            self.color,
            true,
            theme,
            move |color, _, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.color = color;
                    cx.notify();
                });
            },
        );
        let name = self.name.field("team-name", s::TEAM_NAME);
        div()
            .flex()
            .when(narrow, |this| this.flex_col())
            .items_start()
            .gap_3()
            .child(face)
            .child(
                div()
                    .flex_1()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        field(s::TEAM_NAME, None, name, theme)
                            .children(taken.map(|words| problem(words, theme))),
                    )
                    .child(colors)
                    .child(
                        self.description
                            .field("team-description", s::TEAM_PURPOSE, px(56.)),
                    ),
            )
    }

    fn row(&self, member: &Entry, theme: &Theme, cx: &Context<Self>) -> Div {
        let workspace = self.workspace.read(cx);
        let values = entry_values(workspace.doc(), member);
        let gone = values.is_none();
        let values = values.unwrap_or(Value::Null);
        let name = some_text(&values, "name")
            .unwrap_or(s::MISSING_AGENT)
            .to_owned();
        let is_manager = self.manager_key() == Some(member.key.as_str());
        let key = member.key.clone();
        let mut detail = if gone {
            String::new()
        } else {
            provider_model(workspace.providers(), &values)
        };
        for (list, one) in [("skills", "skill"), ("mcpServers", "extra tool")] {
            let held = document::list(&values, list).len();
            if held > 0 {
                detail.push_str(&format!(" · {}", count(held, one)));
            }
        }
        let radio_hover = theme.colors.primary.opacity(0.6);
        let radio = pressable(SharedString::from(format!("manager-{key}")), theme)
            .role(Role::RadioButton)
            .aria_label(with(s::MAKE_MANAGER, "name", &name))
            .aria_selected(is_manager)
            .flex_none()
            .size_4()
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .map(|this| {
                if is_manager {
                    this.border_color(theme.colors.primary)
                        .bg(theme.colors.primary)
                        .text_color(theme.colors.primary_foreground)
                        .child(Icon::new(IconName::Check).size(px(10.)))
                } else {
                    this.border_color(theme.colors.border)
                        .hover(move |style| style.border_color(radio_hover))
                }
            })
            .on_click(cx.listener({
                let key = key.clone();
                move |this, _, _, cx| {
                    this.manager = Some(key.clone());
                    cx.notify();
                }
            }));
        let tag = |words: &'static str| {
            div()
                .flex()
                .items_center()
                .gap(px(2.))
                .rounded(theme.sizes.radius_sm)
                .px_1()
                .text_size(theme.typography.text_4xs)
                .child(words)
        };
        let title = div()
            .flex()
            .items_center()
            .gap_1()
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .child(name.clone()),
            )
            .when(is_manager, |this| {
                this.child(
                    tag(s::MANAGER)
                        .bg(theme.colors.primary.opacity(0.1))
                        .text_color(theme.colors.primary)
                        .font_weight(FontWeight::MEDIUM),
                )
            })
            .when(member.copies.is_none(), |this| {
                this.child(
                    tag(s::NEW)
                        .bg(theme.colors.muted)
                        .text_color(theme.colors.muted_foreground),
                )
            });
        let (edit, remove) = (key.clone(), key.clone());
        div()
            .flex()
            .items_center()
            .gap(px(10.))
            .border_t_1()
            .border_color(theme.colors.border.opacity(0.6))
            .px_3()
            .py_2()
            .child(radio)
            .child(avatar(
                &name,
                text(&values, "color"),
                some_text(&values, "avatar"),
                AvatarSize::Sm,
                false,
                theme,
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(title)
                    .child(small(detail, theme).truncate()),
            )
            .child(
                IconButton::new(format!("edit-{key}"), IconName::Pencil)
                    .label(with(s::EDIT, "name", &name))
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::IconSm)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.edit_member(&edit, window, cx);
                    })),
            )
            .child(
                IconButton::new(format!("remove-{key}"), IconName::X)
                    .label(with(s::REMOVE, "name", &name))
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::IconSm)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.members.retain(|member| member.key != remove);
                        cx.notify();
                    })),
            )
    }

    fn member_list(&self, theme: &Theme, cx: &Context<Self>) -> Div {
        let you = div()
            .flex()
            .items_center()
            .gap(px(10.))
            .px_3()
            .py(px(10.))
            .child(
                div()
                    .flex_none()
                    .size_8()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .bg(theme.colors.primary.opacity(0.15))
                    .text_color(theme.colors.primary)
                    .child(Icon::new(IconName::Crown).size_4()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(caption(s::YOU))
                    .child(small(s::YOU_LEAD, theme)),
            );
        let rows = self
            .members
            .iter()
            .map(|member| self.row(member, theme, cx));
        div()
            .rounded(theme.sizes.radius_xl)
            .border_1()
            .border_color(theme.colors.border)
            .bg(theme.colors.card.opacity(0.5))
            .child(you)
            .when(self.members.is_empty(), |this| {
                this.child(
                    div()
                        .border_t_1()
                        .border_color(theme.colors.border.opacity(0.6))
                        .px_3()
                        .py_4()
                        .text_center()
                        .text_size(theme.typography.text_2xs)
                        .text_color(theme.colors.muted_foreground)
                        .child(s::NO_MEMBERS),
                )
            })
            .children(rows)
    }

    fn advanced(&self, theme: &Theme, cx: &Context<Self>) -> Div {
        let open = self.panel.is_some();
        let words = if self.settings == manager_defaults() {
            s::RECOMMENDED
        } else {
            s::NOT_RECOMMENDED
        };
        div()
            .rounded(theme.sizes.radius_xl)
            .border_1()
            .border_color(theme.colors.border)
            .bg(theme.colors.card.opacity(0.4))
            .child(
                pressable("team-advanced", theme)
                    .aria_label(s::ADVANCED)
                    .aria_expanded(open)
                    .flex()
                    .items_center()
                    .gap_3()
                    .rounded(theme.sizes.radius_xl)
                    .px_3()
                    .py(px(10.))
                    .on_click(cx.listener(|this, _, window, cx| this.show_advanced(window, cx)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(caption(s::ADVANCED))
                            .child(small(words, theme).truncate()),
                    )
                    .child(
                        Icon::new(if open {
                            IconName::ChevronUp
                        } else {
                            IconName::ChevronDown
                        })
                        .size_4()
                        .text_color(theme.colors.muted_foreground),
                    ),
            )
            .children(self.panel.clone().map(|panel| {
                div()
                    .border_t_1()
                    .border_color(theme.colors.border.opacity(0.6))
                    .p_3()
                    .child(panel)
            }))
    }

    fn footer(&self, wrong: Option<NameProblem>, theme: &Theme, cx: &Context<Self>) -> Div {
        let doc = self.workspace.read(cx).doc();
        let manager = self
            .members
            .iter()
            .find(|member| Some(member.key.as_str()) == self.manager_key());
        let words: SharedString = match (&self.error, wrong, manager) {
            (Some(error), ..) => error.clone(),
            (_, Some(NameProblem::Missing), _) => s::NAME_THE_TEAM.into(),
            (_, Some(NameProblem::Duplicate), _) => s::NAME_TAKEN.into(),
            (_, Some(NameProblem::Deleted), _) => s::NAME_DELETED.into(),
            (.., None) => s::ADD_A_MANAGER.into(),
            (.., Some(manager)) => {
                let members = count(self.members.len(), "AI member");
                let manager = entry_values(doc, manager).unwrap_or_default();
                let words = with(s::READY, "members", &members);
                with(&words, "manager", text(&manager, "name")).into()
            }
        };
        let failed = self.error.is_some();
        let blocked = wrong.is_some() || manager.is_none() || !self.workspace.read(cx).can_edit();
        frame::footer(theme)
            .child(
                Button::new("team-cancel")
                    .label(s::CANCEL)
                    .variant(ButtonVariant::GhostMuted)
                    .size(ButtonSize::Sm)
                    .on_click(|_, _, cx| crate::shell::close_modal(cx)),
            )
            .child(
                small(words, theme)
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_right()
                    .when(failed, |this| this.text_color(theme.colors.destructive)),
            )
            .child(
                Button::new("team-create")
                    .label(s::CREATE)
                    .icon(IconName::Check)
                    .size(ButtonSize::Sm)
                    .disabled(blocked)
                    .on_click(cx.listener(|this, _, _, cx| this.create(cx))),
            )
    }
}

fn small(words: impl Into<SharedString>, theme: &Theme) -> Div {
    div()
        .text_size(theme.typography.text_3xs)
        .text_color(theme.colors.muted_foreground)
        .child(words.into())
}

impl Render for CreateTeam {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let close =
            close_button("team-close", s::CLOSE).on_click(|_, _, cx| crate::shell::close_modal(cx));
        let header = frame::header(
            s::TITLE,
            Some(s::TITLE_HINT.into()),
            Some(close.into_any_element()),
            &theme,
        );
        if let Some(state) = kit::without_workspace(&self.workspace, &theme, cx) {
            let content = div()
                .child(header)
                .child(div().flex_1().min_h_0().child(state));
            return frame::frame(Vec::new(), content, window, &theme);
        }
        if !self.started {
            self.start(window, cx);
        }
        let wrong = self.name_problem(cx);
        if let Some(picker) = &self.picker {
            picker.update(cx, |picker, _| picker.follow(&self.members));
        }
        let has_provider = !self.workspace.read(cx).providers().is_empty();
        let read_only = !self.workspace.read(cx).can_operate();
        let members = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(caption(s::MEMBERS))
                    .child(small(s::PICK_MANAGER, &theme)),
            )
            .child(self.member_list(&theme, cx))
            .children(self.picker.clone())
            .child(small(s::MANAGER_HANDS_OUT, &theme));
        let body = div()
            .flex()
            .flex_col()
            .gap_5()
            .when(has_provider, |this| this.child(self.templates(&theme, cx)))
            .child(self.identity(wrong, frame::is_narrow(window), &theme, cx))
            .child(members)
            .child(self.advanced(&theme, cx));
        let content = div()
            .child(header)
            .when(read_only, |this| this.child(kit::read_only(&theme)))
            .child(frame::body("team-form", body, window))
            .child(self.footer(wrong, &theme, cx));
        let icon = div()
            .mt(px(2.))
            .flex_none()
            .size_8()
            .flex()
            .items_center()
            .justify_center()
            .rounded(theme.sizes.radius_lg)
            .border_1()
            .border_color(theme.colors.border)
            .bg(theme.colors.background)
            .child(
                Icon::new(IconName::Users)
                    .size_4()
                    .text_color(theme.colors.primary),
            );
        let rail = vec![
            frame::rail_header(
                icon.into_any_element(),
                None,
                s::NEW_TEAM,
                s::NEW_TEAM_HINT,
                &theme,
            )
            .into_any_element(),
            small(s::RAIL_NOTE, &theme).px_1().into_any_element(),
        ];
        frame::frame(rail, content, window, &theme)
            .children(self.editing.as_ref().map(|(_, dialog)| dialog.clone()))
    }
}
