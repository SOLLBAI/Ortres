//! The small menus that set one thing of a team or a member: its access, the manager's mode, the
//! model and the thinking level (`TeamAccessMenu.tsx`, `DeputyModeMenu.tsx`,
//! `MemberAccessControl.tsx`).

use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button as KitButton, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{Disableable as _, Sizable as _, Size};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::Value;

use super::confirm::{Answer, Confirm};
use super::strings as s;
use super::team_settings::panel::{policy, policy_patch};
use super::team_settings::strings::POLICIES;
use super::workspace::Workspace;
use super::workspace::access::{mode_denial, mode_detail, resolve_mode, set_team_mode, team_mode};
use super::workspace::document::{self as document, text};
use super::workspace::form::{
    EXECUTION_MODES, effort_options, fit_effort, mode_label, shown_effort,
};
use super::workspace::providers::{find, model_label};
use crate::theme::Theme;

/// One choice of a menu, with a line that explains it.
#[derive(Clone)]
pub struct Entry {
    pub value: SharedString,
    pub label: SharedString,
    pub detail: Option<SharedString>,
    pub disabled: bool,
    /// Drawn under a line, apart from the choices above it.
    pub apart: bool,
}

impl Entry {
    pub fn new(value: impl Into<SharedString>, label: impl Into<SharedString>) -> Self {
        Self {
            value: value.into(),
            label: label.into(),
            detail: None,
            disabled: false,
            apart: false,
        }
    }

    pub fn detail(mut self, detail: impl Into<SharedString>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    pub fn apart(mut self) -> Self {
        self.apart = true;
        self
    }
}

/// Where a menu stands: beside its label in a list of settings, or in a bar under a chat.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    Form,
    Bar,
}

pub struct Pick {
    pub id: SharedString,
    /// What the button shows, and what assistive technology reads.
    pub label: SharedString,
    pub name: SharedString,
    pub icon: Option<IconName>,
    pub heading: Option<&'static str>,
    pub note: Option<&'static str>,
    pub options: Vec<Entry>,
    pub value: SharedString,
    pub place: Place,
    pub disabled: bool,
}

impl Pick {
    pub fn show(self, on_pick: impl Fn(&str, &mut Window, &mut App) + 'static) -> AnyElement {
        let (anchor, button) = match self.place {
            Place::Form => (Anchor::TopRight, KitButton::new(self.id).outline()),
            Place::Bar => (Anchor::BottomLeft, KitButton::new(self.id).ghost()),
        };
        let on_pick = Rc::new(on_pick);
        let (options, value) = (self.options, self.value);
        let (heading, note) = (self.heading, self.note);
        let explains = options.iter().any(|option| option.detail.is_some());
        button
            .with_size(Size::XSmall)
            .when_some(self.icon, |this, icon| this.icon(icon))
            .label(self.label)
            .dropdown_caret(true)
            .disabled(self.disabled)
            .accessibility_label(self.name)
            .dropdown_menu_with_anchor(anchor, move |menu, _, cx| {
                let theme = Theme::installed(cx).clone();
                let small = theme.typography.text_3xs;
                let muted = theme.colors.muted_foreground;
                let menu = menu
                    .scrollable(options.len() > 10)
                    .max_h(px(320.))
                    .when(explains, |menu| menu.min_w(px(288.)).max_w(px(288.)))
                    .when_some(heading, |menu, heading| menu.label(heading));
                options
                    .iter()
                    .fold(menu, |menu, option| {
                        let on_pick = on_pick.clone();
                        let picked = option.value.clone();
                        let item = match option.detail.clone() {
                            None => PopupMenuItem::new(option.label.clone()),
                            Some(detail) => {
                                let label = option.label.clone();
                                PopupMenuItem::element(move |_, _| {
                                    div()
                                        .min_w_0()
                                        .py_1()
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .child(label.clone()),
                                        )
                                        .child(
                                            div()
                                                .text_size(small)
                                                .text_color(muted)
                                                .child(detail.clone()),
                                        )
                                })
                                .accessibility_label(option.label.clone())
                            }
                        };
                        let menu = menu.when(option.apart, |menu| menu.separator());
                        menu.item(
                            item.checked(option.value == value)
                                .disabled(option.disabled)
                                .on_click(move |_, window, cx| on_pick(&picked, window, cx)),
                        )
                    })
                    .when_some(note, |menu, note| menu.label(note))
            })
            .into_any_element()
    }
}

/// The modes; one that the organization does not allow says so.
fn mode_options(workspace: &Workspace) -> Vec<Entry> {
    EXECUTION_MODES
        .map(|mode| {
            let denial = mode_denial(workspace.config(), mode);
            let mut entry = Entry::new(mode, mode_label(mode));
            entry.disabled = denial.is_some();
            entry.detail(denial.unwrap_or_else(|| mode_detail(mode).to_owned()))
        })
        .to_vec()
}

fn mode_icon(mode: &str) -> IconName {
    match mode {
        "manual" => IconName::Lock,
        "autonomous" => IconName::ShieldOff,
        _ => IconName::PenLine,
    }
}

/// The access of every member of a team. Full access asks first.
pub struct TeamAccess {
    workspace: Entity<Workspace>,
    team: String,
    place: Place,
    confirm: Option<Entity<Confirm>>,
    _workspace: Subscription,
}

impl TeamAccess {
    pub fn new(
        workspace: Entity<Workspace>,
        team: String,
        place: Place,
        cx: &mut Context<Self>,
    ) -> Self {
        let follow = cx.observe(&workspace, |_, _, cx| cx.notify());
        Self {
            workspace,
            team,
            place,
            confirm: None,
            _workspace: follow,
        }
    }

    fn set(&self, mode: &str, cx: &mut Context<Self>) {
        let (team, mode) = (self.team.clone(), mode.to_owned());
        self.workspace.update(cx, |workspace, cx| {
            workspace.edit(move |doc| set_team_mode(doc, &team, &mode), cx);
        });
    }

    pub fn pick(&mut self, mode: &str, window: &mut Window, cx: &mut Context<Self>) {
        if mode != "autonomous" {
            self.set(mode, cx);
            return;
        }
        let doc = self.workspace.read(cx).doc();
        let count = document::members(doc, &self.team).len().to_string();
        let title = s::with(s::FULL_ACCESS_FOR_ALL, "count", &count);
        let confirm = cx.new(|cx| Confirm::new(title, "", s::CONFIRM, window, cx));
        cx.subscribe(&confirm, |this, _, answer: &Answer, cx| {
            this.confirm = None;
            if matches!(answer, Answer::Confirmed(_)) {
                this.set("autonomous", cx);
            }
            cx.notify();
        })
        .detach();
        self.confirm = Some(confirm);
        cx.notify();
    }
}

impl Render for TeamAccess {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let workspace = self.workspace.read(cx);
        let doc = workspace.doc();
        let Some(group) = document::group(doc, &self.team) else {
            return div();
        };
        let mode = team_mode(group, &document::members(doc, &self.team));
        let label = mode.map_or(s::MIXED_ACCESS, mode_label);
        let value = mode.unwrap_or_default().to_owned();
        let shown = match self.place {
            Place::Form => label.to_owned(),
            Place::Bar => format!("{} {label}", s::ACCESS_IS),
        };
        let view = cx.weak_entity();
        let menu = Pick {
            id: "team-access".into(),
            label: shown.into(),
            name: s::with(s::TEAM_ACCESS, "mode", label).into(),
            icon: mode.map(mode_icon),
            heading: Some(s::ACCESS_FOR_ALL),
            note: Some(s::ACCESS_LATER),
            options: mode_options(workspace),
            value: value.clone().into(),
            place: self.place,
            disabled: !workspace.can_edit(),
        }
        .show(move |mode, window, cx| {
            if mode != value {
                let _ = view.update(cx, |this, cx| this.pick(mode, window, cx));
            }
        });
        div().child(menu).children(self.confirm.clone())
    }
}

/// When the manager of a team asks the user (`DeputyModeMenu`).
pub fn manager_mode(
    workspace: &Entity<Workspace>,
    team: &str,
    place: Place,
    cx: &App,
) -> Option<AnyElement> {
    let read = workspace.read(cx);
    let shown = policy(document::group(read.doc(), team)?).to_owned();
    let label = POLICIES
        .iter()
        .find(|(value, ..)| *value == shown)
        .map_or("", |(_, label, _)| *label);
    let (workspace, team) = (workspace.clone(), team.to_owned());
    let menu = Pick {
        id: "manager-mode".into(),
        label: match place {
            Place::Form => label.into(),
            Place::Bar => format!("{} {label}", s::MANAGER_IS).into(),
        },
        name: s::with(s::MANAGER_MODE_IS, "mode", label).into(),
        icon: (place == Place::Bar).then_some(IconName::Shield),
        heading: Some(s::MANAGER_MODE),
        note: None,
        options: POLICIES
            .iter()
            .map(|(value, label, hint)| Entry::new(*value, *label).detail(*hint))
            .collect(),
        value: shown.into(),
        place,
        disabled: !read.can_edit(),
    };
    Some(menu.show(move |mode, _, cx| {
        let patch = policy_patch(mode);
        workspace.update(cx, |workspace, cx| {
            workspace.update_group(&team, patch, cx);
        });
    }))
}

/// A member's own access. A pick stops it from following the team.
pub fn member_access(
    workspace: &Entity<Workspace>,
    agent: &Value,
    group: Option<&Value>,
    cx: &App,
) -> AnyElement {
    let mode = resolve_mode(agent, group);
    let (held, id) = (workspace.clone(), text(agent, "id").to_owned());
    Pick {
        id: "member-access".into(),
        label: mode_label(mode).into(),
        name: match group {
            Some(_) => format!("Permissions: {}", mode_label(mode)).into(),
            None => format!("Access mode: {}", mode_label(mode)).into(),
        },
        icon: Some(mode_icon(mode)),
        heading: None,
        note: None,
        options: mode_options(workspace.read(cx)),
        value: mode.to_owned().into(),
        place: Place::Bar,
        disabled: !workspace.read(cx).can_edit(),
    }
    .show(move |mode, _, cx| {
        let patch = serde_json::json!({ "executionMode": mode, "followsTeamAccess": false });
        held.update(cx, |workspace, cx| workspace.update_agent(&id, patch, cx));
    })
}

/// The models of the agent's own provider. A working agent keeps its model.
pub fn model(
    id: impl Into<SharedString>,
    label: Option<&'static str>,
    place: Place,
    workspace: &Entity<Workspace>,
    agent: &Value,
    cx: &App,
) -> Option<AnyElement> {
    let read = workspace.read(cx);
    let provider_id = text(agent, "providerInstanceId");
    let provider = find(read.providers(), provider_id)?;
    let slug = text(agent, "model").to_owned();
    if provider.models.is_empty() {
        return None;
    }
    let shown = match label {
        Some(label) => label.to_owned(),
        None => model_label(read.providers(), provider_id, &slug),
    };
    let (held, agent_id) = (workspace.clone(), text(agent, "id").to_owned());
    let menu = Pick {
        id: id.into(),
        label: shown.into(),
        name: label.unwrap_or(super::fields::strings::MODEL).into(),
        icon: None,
        heading: None,
        note: None,
        options: provider
            .models
            .iter()
            .map(|model| Entry::new(model.slug.clone(), model.name.clone()))
            .collect(),
        value: slug.into(),
        place,
        disabled: !read.can_edit() || !document::can_change_model(read.doc(), agent),
    };
    Some(menu.show(move |slug, _, cx| {
        let (agent_id, slug) = (agent_id.clone(), slug.to_owned());
        held.update(cx, |workspace, cx| {
            let mut patch = serde_json::json!({ "model": slug });
            if let Some(agent) = document::agent(workspace.doc(), &agent_id) {
                fit_effort(agent, &mut patch, workspace.providers());
            }
            workspace.edit(
                move |doc| {
                    let free = document::agent(doc, &agent_id)
                        .is_some_and(|agent| document::can_change_model(doc, agent));
                    if free {
                        super::workspace::edits::update_agent(doc, &agent_id, &patch);
                    }
                },
                cx,
            );
        });
    }))
}

/// A model button that gives way to the controls beside it when its name is long.
pub fn bounded(model: AnyElement) -> Div {
    div()
        .min_w_0()
        .max_w(px(200.))
        .overflow_hidden()
        .child(model)
}

/// The thinking level of the agent's model, or words that the model has no choice of it.
pub fn effort(workspace: &Entity<Workspace>, agent: &Value, cx: &App) -> AnyElement {
    let read = workspace.read(cx);
    let Some(levels) = effort_options(read.providers(), agent) else {
        let theme = Theme::installed(cx);
        return div()
            .flex_none()
            .whitespace_nowrap()
            .rounded_full()
            .border_1()
            .border_color(theme.colors.border.opacity(0.7))
            .px_2()
            .py_1()
            .text_size(theme.typography.text_3xs)
            .text_color(theme.colors.muted_foreground)
            .child(s::NO_EFFORT)
            .into_any_element();
    };
    let value = shown_effort(agent, levels).to_owned();
    let options: Vec<Entry> = document::list(levels, "options")
        .iter()
        .map(|option| {
            Entry::new(
                text(option, "id").to_owned(),
                text(option, "label").to_owned(),
            )
        })
        .collect();
    let label = options
        .iter()
        .find(|option| option.value == value)
        .map_or_else(
            || super::fields::strings::CHOOSE_EFFORT.into(),
            |option| option.label.clone(),
        );
    let (held, id) = (workspace.clone(), text(agent, "id").to_owned());
    let menu = Pick {
        id: "member-effort".into(),
        name: format!("{}: {label}", super::fields::strings::EFFORT).into(),
        label,
        icon: Some(IconName::Gauge),
        heading: None,
        note: None,
        options,
        value: value.into(),
        place: Place::Bar,
        disabled: !read.can_edit(),
    };
    menu.show(move |level, _, cx| {
        let patch = serde_json::json!({ "effort": level });
        held.update(cx, |workspace, cx| workspace.update_agent(&id, patch, cx));
    })
}
