//! Changes one member before its team is made (`MemberConfigDialog.tsx`).

use gpui_kit::assets::IconName;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use super::super::fields::controls::{caption, columns, field, problem};
use super::super::fields::{AgentFields, Changed, Kind, frame, labelled, strings as f};
use super::super::kit;
use super::super::strings::with;
use super::super::workspace::Workspace;
use super::super::workspace::document::{some_text, text};
use super::super::workspace::form::merge;
use super::super::workspace::team_form::{Entry, entry_values, is_taken, taken_words};
use super::strings as s;
use crate::theme::Theme;
use crate::ui::{Button, ButtonSize, ButtonVariant, Dialog, DialogPanel};

const GROUPS: [&str; 3] = ["member-model", "member-behaviour", "member-tools"];

/// The fields that were changed, or `None` when it was closed.
pub struct Done(pub Option<Value>);

pub struct MemberDialog {
    fields: Entity<AgentFields>,
    /// The names of the other members.
    others: Vec<String>,
    changed: Value,
    focus: FocusHandle,
    back: Option<FocusHandle>,
}

impl EventEmitter<Done> for MemberDialog {}

impl MemberDialog {
    pub fn new(
        workspace: Entity<Workspace>,
        entry: &Entry,
        others: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let values = entry_values(workspace.read(cx).doc(), entry).unwrap_or_else(|| json!({}));
        let agent = entry.copies.clone();
        let fields = cx.new(|cx| AgentFields::new(workspace, agent, values, cx));
        cx.subscribe(&fields, |this, _, Changed(patch), cx| {
            merge(&mut this.changed, patch);
            cx.notify();
        })
        .detach();
        cx.observe(&fields, |_, _, cx| cx.notify()).detach();
        let back = window.focused(cx);
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        Self {
            fields,
            others,
            changed: json!({}),
            focus,
            back,
        }
    }

    pub fn unfold(&mut self, cx: &mut Context<Self>) {
        self.fields.update(cx, |fields, cx| {
            for group in GROUPS {
                fields.unfold(group, true, cx);
            }
        });
    }

    #[cfg(test)]
    pub fn rename(&self, name: &str, cx: &mut Context<Self>) {
        let patch = json!({ "name": name });
        self.fields
            .update(cx, |fields, cx| fields.change(patch, cx));
    }

    /// Whether the name was changed to the one of another member.
    fn name_taken(&self) -> bool {
        is_taken(text(&self.changed, "name"), &self.others)
    }

    fn close(&mut self, save: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(back) = self.back.take() {
            window.focus(&back, cx);
        }
        cx.emit(Done(save.then(|| self.changed.take())));
    }

    fn content(&self, window: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let theme = Theme::installed(cx).clone();
        let narrow = frame::is_narrow(window);
        let taken = self.name_taken();
        let why = taken_words(text(&self.changed, "name"));
        self.fields.update(cx, |fields, cx| {
            let values = fields.values();
            let name = some_text(values, "name")
                .unwrap_or(s::NEW_MEMBER)
                .to_owned();
            let role = some_text(values, "role").unwrap_or(s::NO_ROLE).to_owned();
            let head = div()
                .child(caption(name))
                .child(
                    div()
                        .text_size(theme.typography.text_3xs)
                        .text_color(theme.colors.muted_foreground)
                        .child(role),
                )
                .into_any_element();
            let picker = fields.avatar("Member", cx);
            let line = fields.line("name", f::NAME, "", taken, window, cx);
            let job = fields.line(
                "role",
                f::JOB_TITLE,
                f::JOB_TITLE_EXAMPLE,
                false,
                window,
                cx,
            );
            let handles = fields.block(
                "description",
                f::DESCRIPTION,
                s::MEMBER_HANDLES,
                px(56.),
                window,
                cx,
            );
            let has = |key| some_text(fields.values(), key).is_some();
            let filled = (has("instructions") || has("specialization"))
                .then(|| (s::FILLED_IN.into(), false));
            let model = if fields.model_missing(cx) {
                Some((f::NEEDS_ATTENTION.into(), true))
            } else {
                (fields.values()["followsTeamAccess"] == false).then(|| (f::CHANGED.into(), false))
            };
            let tools = fields.tools_status(false, cx);
            let [model_id, behaviour_id, tools_id] = GROUPS;
            vec![
                head,
                labelled(f::AVATAR, None, picker, cx),
                fields
                    .colors("member-color", s::MEMBER_COLOR, true, cx)
                    .into_any_element(),
                columns(
                    narrow,
                    [
                        field(f::NAME, None, line, &theme)
                            .when(taken, |this| this.child(problem(why, &theme)))
                            .into_any_element(),
                        labelled(f::JOB_TITLE, Some(s::SHOWN_UNDER_NAME), job, cx),
                    ],
                )
                .into_any_element(),
                labelled(f::DESCRIPTION, None, handles, cx),
                fields.group(
                    model_id,
                    f::MODEL_AND_ACCESS,
                    f::MODEL_AND_ACCESS_HINT,
                    model,
                    cx,
                    |fields, cx| {
                        let provider = fields.provider(true, false, s::NO_PROVIDER, window, cx);
                        let model = fields.model(f::DEFAULT_MODEL, false, window, cx);
                        let access = fields.access(None, window, cx);
                        let parts = [
                            labelled(f::PROVIDER, None, provider, cx),
                            labelled(f::MODEL, None, model, cx),
                            labelled(s::ACCESS, Some(s::ACCESS_HINT), access, cx),
                        ];
                        vec![columns(narrow, parts).into_any_element()]
                    },
                ),
                fields.group(
                    behaviour_id,
                    s::BEHAVIOUR,
                    s::BEHAVIOUR_HINT,
                    filled,
                    cx,
                    |fields, cx| {
                        let how = fields.block(
                            "instructions",
                            f::INSTRUCTIONS,
                            s::HOW_TO_WORK,
                            px(76.),
                            window,
                            cx,
                        );
                        let best = fields.line("specialization", f::BEST_AT, "", false, window, cx);
                        vec![
                            labelled(f::INSTRUCTIONS, None, how, cx),
                            labelled(f::BEST_AT, None, best, cx),
                        ]
                    },
                ),
                fields.group(
                    tools_id,
                    f::TOOLS_AND_SKILLS,
                    f::TOOLS_AND_SKILLS_HINT,
                    tools,
                    cx,
                    |fields, cx| {
                        let lists = [
                            fields
                                .capability_rows(Kind::Skills, f::NO_SKILLS, false, cx)
                                .into_any_element(),
                            fields
                                .capability_rows(Kind::Integrations, s::NO_INTEGRATIONS, false, cx)
                                .into_any_element(),
                        ];
                        vec![
                            columns(narrow, lists).into_any_element(),
                            fields
                                .server_rows(s::MCP_AND_TOOLS, false, cx)
                                .into_any_element(),
                        ]
                    },
                ),
            ]
        })
    }
}

impl Render for MemberDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let name = some_text(self.fields.read(cx).values(), "name")
            .unwrap_or("member")
            .to_owned();
        let panel = self
            .content(window, cx)
            .into_iter()
            .fold(DialogPanel::new("member-panel"), DialogPanel::child);
        let this = cx.weak_entity();
        let escape = this.clone();
        let dialog = Dialog::new("member-dialog")
            .open(true)
            .max_width(px(672.))
            .title(with(s::EDIT, "name", &name))
            .description(s::MEMBER_HINT)
            .child(panel)
            .footer(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        Button::new("member-cancel")
                            .label(s::CANCEL)
                            .variant(ButtonVariant::GhostMuted)
                            .size(ButtonSize::Sm)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.close(false, window, cx);
                            })),
                    )
                    .child(
                        Button::new("member-save")
                            .label(s::SAVE_MEMBER)
                            .icon(IconName::Check)
                            .size(ButtonSize::Sm)
                            .disabled(self.name_taken())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.close(true, window, cx);
                            })),
                    ),
            )
            .on_open_change(move |_, window, cx| {
                let _ = this.update(cx, |this, cx| this.close(false, window, cx));
            });
        kit::modal(dialog, &self.focus, window, move |window, cx| {
            let _ = escape.update(cx, |this, cx| this.close(false, window, cx));
        })
    }
}
