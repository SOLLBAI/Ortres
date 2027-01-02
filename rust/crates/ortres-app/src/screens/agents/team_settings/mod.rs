//! The settings window of a team (`TeamSettingsFrame.tsx`). Changes wait until they are saved.

pub mod panel;
pub mod strings;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::input::InputEvent;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use self::panel::{ManagerPanel, PanelEvent, Section};
use self::strings as s;
use super::confirm::{Answer, Confirm};
use super::fields::controls::Block;
use super::fields::frame;
use super::kit::{self, AvatarSize, avatar, pressable};
use super::strings::{CONFIRM, with};
use super::team_edit::strings::{DESCRIPTION, TEAM_PURPOSE};
use super::workspace::document::{self, flag, some_text, text};
use super::workspace::team_form::{changed_settings, manager_settings};
use super::workspace::{Workspace, edits, form};
use crate::shell::{Guarded, Proceed, Shell};
use crate::theme::Theme;
use crate::ui::{Button, ButtonSize, ButtonVariant, DraftInput};

pub const SCREEN_ID: &str = "A9";
pub const IMPLEMENTED: bool = true;

pub fn render(shell: &mut Shell, window: &mut Window, cx: &mut Context<Shell>) -> AnyElement {
    let team = team_in(shell.route().pathname())
        .unwrap_or_default()
        .to_owned();
    let workspace = Workspace::shared(cx);
    let key = format!("{SCREEN_ID}:{team}");
    shell.guarded_view("main", key, window, cx, |_, cx| {
        TeamSettings::new(workspace, team, cx)
    })
}

fn team_in(path: &str) -> Option<&str> {
    path.strip_prefix("/agents/teams/")?
        .strip_suffix("/settings")
        .filter(|id| !id.is_empty() && !id.contains('/'))
}

pub struct TeamSettings {
    workspace: Entity<Workspace>,
    team: String,
    section: Section,
    form: Option<Form>,
    /// The description of the team while it is being changed. It is saved by itself.
    describing: Option<Block>,
    /// The question that is open, and whether it is about full access.
    confirm: Option<(Entity<Confirm>, bool)>,
    /// Where the person was going when the page asked about its changes.
    away: Option<Proceed>,
    _workspace: Subscription,
}

struct Form {
    /// The settings when the window opened.
    initial: Value,
    draft: Value,
    /// The access that members who follow the team get on Save.
    access: Option<String>,
    panel: Entity<ManagerPanel>,
}

impl Form {
    fn changed(&self) -> Value {
        changed_settings(&self.draft, &self.initial)
    }

    fn is_dirty(&self) -> bool {
        self.access.is_some() || self.changed().as_object().is_some_and(|it| !it.is_empty())
    }
}

/// Members that follow the team's access.
fn following(doc: &Value, team: &str) -> Vec<String> {
    document::members(doc, team)
        .into_iter()
        .filter(|member| flag(member, "followsTeamAccess"))
        .map(|member| text(member, "id").to_owned())
        .collect()
}

/// Puts the changed settings on the team, and `access` on the members that follow it.
fn save_settings(doc: &mut Value, team: &str, changed: &Value, access: Option<&str>) {
    let mut patch = changed.clone();
    if patch.get("defaultExecutionMode") == Some(&Value::Null)
        && let Some(patch) = patch.as_object_mut()
    {
        patch.shift_remove("defaultExecutionMode");
    }
    if patch.as_object().is_some_and(|patch| !patch.is_empty()) {
        edits::update_group(doc, team, &patch);
    }
    if let Some(access) = access {
        for member in following(doc, team) {
            let patch = json!({ "executionMode": access, "followsTeamAccess": false });
            edits::update_agent(doc, &member, &patch);
        }
    }
}

impl TeamSettings {
    pub fn new(workspace: Entity<Workspace>, team: String, cx: &mut Context<Self>) -> Self {
        let changes = cx.observe(&workspace, |_, _, cx| cx.notify());
        Self {
            workspace,
            team,
            section: Section::Decisions,
            form: None,
            describing: None,
            confirm: None,
            away: None,
            _workspace: changes,
        }
    }

    fn open_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = self.workspace.read(cx);
        let Some(group) = document::group(workspace.doc(), &self.team) else {
            return;
        };
        let initial = manager_settings(group);
        let (workspace, settings) = (self.workspace.clone(), initial.clone());
        let section = Some(self.section);
        let panel = cx.new(|cx| ManagerPanel::new(workspace, settings, section, window, cx));
        cx.subscribe_in(&panel, window, |this, _, event, window, cx| match event {
            PanelEvent::Changed(patch) => {
                if let Some(form) = &mut this.form {
                    form::merge(&mut form.draft, patch);
                }
                cx.notify();
            }
            PanelEvent::ApplyAccess => this.apply_access(window, cx),
        })
        .detach();
        self.form = Some(Form {
            draft: initial.clone(),
            initial,
            access: None,
            panel,
        });
    }

    fn apply_access(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mode = self
            .form
            .as_ref()
            .and_then(|form| some_text(&form.draft, "defaultExecutionMode"));
        if mode == Some("autonomous") {
            let count = following(self.workspace.read(cx).doc(), &self.team).len();
            let count = count.to_string();
            let title = with(s::GIVE_FULL, "count", &count);
            let detail = with(s::GIVE_FULL_DETAIL, "count", &count);
            self.ask(true, title, detail, s::APPLY_TO_ALL, window, cx);
        } else {
            self.stage_access();
        }
        cx.notify();
    }

    fn stage_access(&mut self) {
        if let Some(form) = &mut self.form {
            form.access = some_text(&form.draft, "defaultExecutionMode").map(str::to_owned);
        }
    }

    fn ask(
        &mut self,
        full_access: bool,
        title: String,
        detail: String,
        action: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let confirm = cx.new(|cx| Confirm::new(title, detail, action, window, cx));
        cx.subscribe(&confirm, |this, _, answer, cx| {
            let full_access = this.confirm.take().is_some_and(|(_, access)| access);
            let away = this.away.take();
            if matches!(answer, Answer::Confirmed(_)) {
                if full_access {
                    this.stage_access();
                } else if let Some(go) = away {
                    this.form = None;
                    cx.defer(go);
                }
            }
            cx.notify();
        })
        .detach();
        self.confirm = Some((confirm, full_access));
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let Some(form) = &self.form else { return };
        if !form.is_dirty() || !self.workspace.read(cx).can_edit() {
            return;
        }
        let (team, changed) = (self.team.clone(), form.changed());
        let access = form.access.clone();
        self.workspace.update(cx, |workspace, cx| {
            workspace.edit(
                move |doc| save_settings(doc, &team, &changed, access.as_deref()),
                cx,
            );
        });
        self.form = None;
        crate::shell::close_modal(cx);
    }

    pub fn pick(&mut self, section: Section, cx: &mut Context<Self>) {
        self.section = section;
        cx.notify();
    }

    /// Turns the description into a field.
    fn describe(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let doc = self.workspace.read(cx).doc();
        let Some(group) = document::group(doc, &self.team) else {
            return;
        };
        let before = text(group, "description").to_owned();
        let block = Block::growing(
            &before,
            TEAM_PURPOSE,
            (3, 8),
            window,
            cx,
            |_: &mut Self, _, _, _| {},
        );
        cx.subscribe(&block.state, |this, _, event, cx| {
            if matches!(
                event,
                InputEvent::PressEnter { shift: false, .. } | InputEvent::Blur
            ) {
                this.end_describe(cx);
            }
        })
        .detach();
        block.state.update(cx, |state, cx| state.focus(window, cx));
        self.describing = Some(block);
        cx.notify();
    }

    fn end_describe(&mut self, cx: &mut Context<Self>) {
        let Some(block) = self.describing.take() else {
            return;
        };
        let typed = block.state.read(cx).value().trim().to_owned();
        let doc = self.workspace.read(cx).doc();
        let same = document::group(doc, &self.team)
            .is_some_and(|group| text(group, "description") == typed);
        if !same {
            let (team, patch) = (self.team.clone(), json!({ "description": typed }));
            self.workspace
                .update(cx, |workspace, cx| workspace.update_group(&team, patch, cx));
        }
        cx.notify();
    }

    fn description(&self, group: &Value, theme: &Theme, cx: &Context<Self>) -> AnyElement {
        let words = some_text(group, "description").unwrap_or(s::NO_DESCRIPTION);
        let words = frame::rail_hint(words.to_owned(), theme);
        if !self.workspace.read(cx).can_edit() {
            return words.into_any_element();
        }
        pressable("team-description", theme)
            .aria_label(s::EDIT_DESCRIPTION)
            .tooltip(kit::hint(s::EDIT_DESCRIPTION))
            .flex()
            .items_start()
            .gap_1()
            .rounded(theme.sizes.radius_md)
            .on_click(cx.listener(|this, _, window, cx| this.describe(window, cx)))
            .child(words.flex_1().min_w_0())
            .child(
                Icon::new(IconName::Pencil)
                    .size_3()
                    .flex_none()
                    .mt(px(2.))
                    .text_color(theme.colors.muted_foreground),
            )
            .into_any_element()
    }

    fn rail(&self, group: &Value, theme: &Theme, cx: &Context<Self>) -> Vec<AnyElement> {
        let name = text(group, "name");
        let face = avatar(
            name,
            text(group, "color"),
            some_text(group, "avatar"),
            AvatarSize::Lg,
            true,
            theme,
        );
        let under = self
            .describing
            .is_none()
            .then(|| self.description(group, theme, cx));
        let header =
            frame::rail_header_over(face, Some(s::SETTINGS), name.to_owned(), under, theme);
        let mut rail = vec![header.into_any_element()];
        // The place beside the picture is too narrow to write in.
        rail.extend(self.describing.as_ref().map(|block| {
            div()
                .mb_4()
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                    if event.keystroke.key == "escape" {
                        cx.stop_propagation();
                        this.describing = None;
                        cx.notify();
                    }
                }))
                .child(
                    DraftInput::new("team-describe", block.state.clone(), TEAM_PURPOSE)
                        .height(px(72.), px(200.))
                        .aria_label(DESCRIPTION),
                )
                .into_any_element()
        }));
        rail.extend(Section::ALL.map(|section| {
            frame::rail_item(
                section.label(),
                None,
                Some(Icon::new(section.icon()).size(px(14.)).into_any_element()),
                section.label(),
                section == self.section,
                theme,
            )
            .on_click(cx.listener(move |this, _, _, cx| this.pick(section, cx)))
            .into_any_element()
        }));
        rail
    }
}

/// The web's modal asks before every way of closing it.
impl Guarded for TeamSettings {
    fn unsaved(&self, cx: &App) -> bool {
        // A team that is gone takes its draft along: nothing may hold the person on its page.
        let doc = self.workspace.read(cx).doc();
        self.form.as_ref().is_some_and(Form::is_dirty)
            && document::group(doc, &self.team).is_some_and(|group| !document::is_deleted(group))
    }

    fn ask_leave(&mut self, go: Proceed, window: &mut Window, cx: &mut Context<Self>) {
        self.away = Some(go);
        if !matches!(self.confirm, Some((_, false))) {
            self.ask(false, s::DISCARD.into(), String::new(), CONFIRM, window, cx);
        }
        cx.notify();
    }
}

impl Render for TeamSettings {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let title = frame::header(s::TEAM_SETTINGS, None, None, &theme);
        if let Some(state) = kit::without_workspace(&self.workspace, &theme, cx) {
            let content = div()
                .child(title)
                .child(div().flex_1().min_h_0().child(state));
            // A draft may be open still, and its question has to show.
            let confirm = self.confirm.as_ref().map(|(confirm, _)| confirm.clone());
            return frame::frame(Vec::new(), content, window, &theme)
                .relative()
                .children(confirm);
        }
        let group = document::group(self.workspace.read(cx).doc(), &self.team)
            .filter(|group| !document::is_deleted(group))
            .cloned();
        let Some(group) = group else {
            crate::shell::navigate("/agents", cx);
            return div();
        };
        if self.form.is_none() {
            self.open_form(window, cx);
        }
        let workspace = self.workspace.read(cx);
        let can_edit = workspace.can_edit();
        let members = following(workspace.doc(), &self.team).len();
        let section = self.section;
        let dirty = self.form.as_ref().is_some_and(Form::is_dirty);
        let panel = self.form.as_ref().map(|form| {
            form.panel.update(cx, |panel, _| {
                panel.follow(&form.draft, Some(section));
                panel.set_members(members, !can_edit);
            });
            form.panel.clone()
        });
        let footer = frame::footer(&theme)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(theme.typography.text_3xs)
                    .text_color(theme.colors.muted_foreground)
                    .when(dirty, |this| this.child(s::UNSAVED)),
            )
            .child(
                Button::new("team-settings-close")
                    .label(s::CLOSE)
                    .variant(ButtonVariant::GhostMuted)
                    .size(ButtonSize::Sm)
                    .on_click(|_, _, cx| crate::shell::close_modal(cx)),
            )
            .child(
                Button::new("team-settings-save")
                    .label(s::SAVE)
                    .size(ButtonSize::Sm)
                    .disabled(!dirty || !can_edit)
                    .on_click(cx.listener(|this, _, _, cx| this.save(cx))),
            );
        let content = div()
            .child(title)
            .when(!can_edit, |this| this.child(kit::read_only(&theme)))
            .child(frame::body("team-settings", div().children(panel), window))
            .child(footer);
        let rail = self.rail(&group, &theme, cx);
        frame::frame(rail, content, window, &theme)
            .relative()
            .children(self.confirm.as_ref().map(|(confirm, _)| confirm.clone()))
    }
}
