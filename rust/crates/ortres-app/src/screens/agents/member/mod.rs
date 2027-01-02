//! Screen A8 (Agents: settings of a member), a window over the Agents page
//! (`AgentDetailsWindow.tsx`, `AgentInspector.tsx`). Its instructions and avatar are drafts until
//! Save; every other field is saved as it changes.

mod strings;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button as KitButton, ButtonVariants as _};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::{Icon, Sizable as _, Size};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use self::strings as s;
use super::confirm::{Answer, Confirm};
use super::fields::controls::{Group, field, problem};
use super::fields::{AgentFields, Changed, frame, labelled, strings as f};
use super::kit::{self, AvatarSize};
use super::strings::{CONFIRM, with};
use super::workspace::document::{self as document, Status, flag, list, number, some_text, text};
use super::workspace::form::DEFAULT_DELEGATION_DEPTH;
use super::workspace::providers::find;
use super::workspace::team_form::{is_name_deleted, is_name_taken, taken_words};
use super::workspace::{Conversation, PageEvent, Workspace};
use crate::theme::Theme;
use crate::ui::{Button, ButtonSize, ButtonVariant, IconButton};

pub const SCREEN_ID: &str = "A8";
pub const IMPLEMENTED: bool = true;

/// This part has no address of its own; it opens on the Agents page.
pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut Window,
    cx: &mut Context<crate::shell::Shell>,
) -> AnyElement {
    super::render(shell, window, cx)
}

pub struct Closed;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tab {
    Instructions,
    Tasks,
    #[default]
    Settings,
}

impl Tab {
    const ALL: [Self; 3] = [Self::Instructions, Self::Tasks, Self::Settings];

    fn words(self) -> (&'static str, &'static str, IconName) {
        match self {
            Self::Instructions => (
                s::INSTRUCTIONS_TAB,
                s::INSTRUCTIONS_HINT,
                IconName::SquarePen,
            ),
            Self::Tasks => (s::TASKS_TAB, s::TASKS_HINT, IconName::Bot),
            Self::Settings => (s::SETTINGS_TAB, s::SETTINGS_HINT, IconName::Settings2),
        }
    }
}

/// What waits for Save. It is compared with what was saved when the window opened, so a change
/// made elsewhere meanwhile is neither shown as unsaved nor written back.
#[derive(Clone, Debug, PartialEq)]
struct Draft {
    instructions: String,
    avatar: Option<String>,
}

pub struct MemberWindow {
    workspace: Entity<Workspace>,
    id: String,
    tab: Tab,
    fields: Entity<AgentFields>,
    saved: Draft,
    draft: Draft,
    avatar_open: bool,
    avatar_before: Option<String>,
    /// A typed name that is not saved, because another agent has it.
    name: Option<String>,
    confirm: Option<Entity<Confirm>>,
    back: Option<FocusHandle>,
    focus: FocusHandle,
    _workspace: Subscription,
}

impl EventEmitter<Closed> for MemberWindow {}

impl MemberWindow {
    pub fn new(
        workspace: Entity<Workspace>,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let agent = document::agent(workspace.read(cx).doc(), &id)
            .cloned()
            .unwrap_or(Value::Null);
        let draft = Draft {
            instructions: text(&agent, "instructions").to_owned(),
            avatar: some_text(&agent, "avatar").map(str::to_owned),
        };
        let fields = {
            let (workspace, id) = (workspace.clone(), Some(id.clone()));
            cx.new(|cx| AgentFields::new(workspace, id, agent, cx))
        };
        cx.subscribe(&fields, |this, _, Changed(patch), cx| {
            this.change(patch, cx);
        })
        .detach();
        workspace.update(cx, Workspace::load_profiles);
        let follow = cx.observe(&workspace, |_, _, cx| cx.notify());
        let back = window.focused(cx);
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        Self {
            workspace,
            id,
            tab: Tab::default(),
            fields,
            saved: draft.clone(),
            draft,
            avatar_open: false,
            avatar_before: None,
            name: None,
            confirm: None,
            back,
            focus,
            _workspace: follow,
        }
    }

    pub fn show(&mut self, tab: Tab, cx: &mut Context<Self>) {
        self.tab = tab;
        cx.notify();
    }

    fn change(&mut self, patch: &Value, cx: &mut Context<Self>) {
        if let Some(instructions) = patch.get("instructions") {
            self.draft.instructions = instructions.as_str().unwrap_or_default().to_owned();
        } else if let Some(avatar) = patch.get("avatar") {
            self.draft.avatar = avatar.as_str().map(str::to_owned);
        } else if let Some(name) = patch.get("name").and_then(Value::as_str)
            && is_name_taken(self.workspace.read(cx).doc(), &self.id, name)
        {
            self.name = Some(name.to_owned());
        } else {
            if patch.get("name").is_some() {
                self.name = None;
            }
            self.write(patch.clone(), cx);
        }
        cx.notify();
    }

    fn write(&self, patch: Value, cx: &mut Context<Self>) {
        self.workspace.update(cx, |workspace, cx| {
            workspace.update_agent(&self.id, patch.clone(), cx);
            workspace.sync_profile(&self.id, &patch, cx);
        });
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let mut patch = json!({});
        if self.draft.instructions != self.saved.instructions {
            patch["instructions"] = json!(self.draft.instructions);
        }
        if self.draft.avatar != self.saved.avatar {
            patch["avatar"] = json!(self.draft.avatar);
        }
        self.write(patch, cx);
        self.saved = self.draft.clone();
        cx.notify();
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.draft == self.saved {
            self.leave(window, cx);
            return;
        }
        let name = document::agent(self.workspace.read(cx).doc(), &self.id)
            .map(|agent| text(agent, "name").to_owned())
            .unwrap_or_default();
        let title = with(s::DISCARD, "name", &name);
        let confirm = cx.new(|cx| Confirm::new(title, "", CONFIRM, window, cx));
        cx.subscribe_in(&confirm, window, |this, _, answer, window, cx| {
            this.confirm = None;
            if matches!(answer, Answer::Confirmed(_)) {
                this.leave(window, cx);
            }
            cx.notify();
        })
        .detach();
        self.confirm = Some(confirm);
        cx.notify();
    }

    fn leave(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(back) = self.back.take() {
            window.focus(&back, cx);
        }
        cx.emit(Closed);
    }

    fn face(&self, agent: &Value, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let face = kit::avatar(
            text(agent, "name"),
            text(agent, "color"),
            self.draft.avatar.as_deref(),
            AvatarSize::Md,
            false,
            theme,
        );
        let (view, fields) = (cx.weak_entity(), self.fields.clone());
        Popover::new("member-avatar")
            .open(self.avatar_open)
            .on_open_change(cx.listener(|this, open: &bool, _, cx| {
                this.avatar_open = *open;
                if *open {
                    this.avatar_before.clone_from(&this.draft.avatar);
                }
                cx.notify();
            }))
            .trigger(
                KitButton::new("member-face")
                    .ghost()
                    .with_size(Size::Size(px(40.)))
                    .accessibility_label(s::CHANGE_AVATAR)
                    .child(face),
            )
            .content(move |_, _, cx| {
                let picker = fields.update(cx, |fields, cx| fields.avatar("Agent", cx));
                let (cancelled, done) = (view.clone(), view.clone());
                div()
                    .w(px(288.))
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .child(f::AVATAR),
                    )
                    .child(picker)
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_1()
                            .child(
                                Button::new("member-avatar-cancel")
                                    .label(s::CANCEL)
                                    .variant(ButtonVariant::Ghost)
                                    .size(ButtonSize::Xs)
                                    .on_click(move |_, _, cx| {
                                        let _ = cancelled.update(cx, |this, cx| {
                                            this.draft.avatar.clone_from(&this.avatar_before);
                                            this.avatar_open = false;
                                            cx.notify();
                                        });
                                    }),
                            )
                            .child(
                                Button::new("member-avatar-done")
                                    .label(s::DONE)
                                    .size(ButtonSize::Xs)
                                    .on_click(move |_, _, cx| {
                                        let _ = done.update(cx, |this, cx| {
                                            this.avatar_open = false;
                                            cx.notify();
                                        });
                                    }),
                            ),
                    )
            })
            .into_any_element()
    }

    fn tab_items(&self, theme: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        Tab::ALL
            .map(|tab| {
                let active = tab == self.tab;
                let (label, _, icon) = tab.words();
                let circle = div()
                    .size(px(20.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .border_1()
                    .map(|this| {
                        if active {
                            this.border_color(theme.colors.primary)
                                .bg(theme.colors.primary)
                                .text_color(theme.colors.primary_foreground)
                        } else {
                            this.border_color(theme.colors.border)
                        }
                    })
                    .child(Icon::new(icon).size(px(12.)))
                    .into_any_element();
                frame::rail_item(label, Some(circle), None, label, active, theme)
                    .on_click(cx.listener(move |this, _, _, cx| this.show(tab, cx)))
                    .into_any_element()
            })
            .into()
    }

    fn rail(&self, agent: &Value, theme: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let hint: Vec<&str> = [text(agent, "role"), text(agent, "harness")]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect();
        let status = Status::parse(text(agent, "status"));
        let in_team = some_text(agent, "groupId").is_some();
        let remove = if in_team {
            s::KICK_AGENT
        } else {
            s::DELETE_AGENT
        };
        let task = text(agent, "currentTask").trim();
        let id = self.id.clone();
        let workspace = self.workspace.read(cx);
        let can_edit = workspace.can_edit();
        let is_saving = workspace.is_saving_profile();
        let profile = workspace.has_profile(agent, cx).map(|is_linked| {
            Button::new("member-profile")
                .icon(IconName::UserRoundCog)
                .label(if is_linked {
                    s::UPDATE_PROFILE
                } else {
                    s::SAVE_AS_PROFILE
                })
                .variant(ButtonVariant::Outline)
                .size(ButtonSize::Xs)
                .disabled(is_saving || !can_edit)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.workspace
                        .update(cx, |workspace, cx| workspace.save_as_profile(&this.id, cx));
                }))
        });
        let mut rail = vec![
            frame::rail_header(
                self.face(agent, theme, cx),
                None,
                text(agent, "name").to_owned(),
                hint.join(" · "),
                theme,
            )
            .into_any_element(),
            div()
                .mb_3()
                .flex()
                .items_center()
                .gap_1()
                .px_1()
                .when(status.is_working(), |this| {
                    this.child(kit::status_pill(status, 0, false, theme))
                })
                .child(div().flex_1())
                .children(profile)
                .child(
                    IconButton::new("member-delete", IconName::Trash)
                        .label(remove)
                        .tooltip(remove)
                        .variant(ButtonVariant::GhostMuted)
                        .size(ButtonSize::Icon)
                        .disabled(!can_edit)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let event = PageEvent::Delete(Conversation::Agent(id.clone()));
                            this.workspace.update(cx, |_, cx| cx.emit(event));
                        })),
                )
                .into_any_element(),
        ];
        if status == Status::Running && !task.is_empty() {
            rail.push(
                div()
                    .mb_3()
                    .px_1()
                    .line_clamp(2)
                    .text_ellipsis()
                    .text_size(theme.typography.text_3xs)
                    .text_color(theme.colors.muted_foreground)
                    .child(with(s::WORKING_ON, "task", task))
                    .into_any_element(),
            );
        }
        rail.push(
            div()
                .flex()
                .flex_col()
                .gap(px(2.))
                .children(self.tab_items(theme, cx))
                .into_any_element(),
        );
        rail
    }

    fn instructions(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        self.fields.update(cx, |fields, cx| {
            let how = fields.block("instructions", f::INSTRUCTIONS, "", px(160.), window, cx);
            let best = fields.line("specialization", f::BEST_AT, "", false, window, cx);
            div()
                .flex()
                .flex_col()
                .gap_3()
                .child(labelled(f::INSTRUCTIONS, None, how, cx))
                .child(labelled(f::BEST_AT, None, best, cx))
        })
    }

    fn tasks(&self, agent: &Value, theme: &Theme, cx: &App) -> Div {
        let doc = self.workspace.read(cx).doc();
        let color = kit::stored_color(text(agent, "color"), theme);
        let muted = theme.colors.muted_foreground;
        let mut tasks = list(doc, "tasks")
            .iter()
            .filter(|task| text(task, "agentId") == self.id)
            .peekable();
        let stack = div().flex().flex_col().gap_2();
        if tasks.peek().is_none() {
            return stack.child(
                div()
                    .rounded(theme.sizes.radius_lg)
                    .border_1()
                    .border_dashed()
                    .border_color(theme.colors.border)
                    .p_3()
                    .text_size(theme.typography.text_2xs)
                    .text_color(muted)
                    .child(s::NO_TASKS),
            );
        }
        stack.children(tasks.map(|task| {
            div()
                .rounded(theme.sizes.radius_lg)
                .border_1()
                .border_color(theme.colors.border)
                .bg(theme.colors.muted.opacity(0.5))
                .px(px(10.))
                .py_2()
                .text_color(muted)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .text_size(theme.typography.text_2xs)
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .child(text(task, "title").to_owned()),
                        )
                        .child(
                            div()
                                .flex_none()
                                .text_size(theme.typography.text_4xs)
                                .child(status_words(text(task, "status"))),
                        ),
                )
                .child(progress(number(task, "progress"), color, theme).mt_1())
                .when_some(some_text(task, "result"), |this, result| {
                    this.child(
                        div()
                            .mt_1()
                            .truncate()
                            .text_size(theme.typography.text_3xs)
                            .child(result.to_owned()),
                    )
                })
        }))
    }

    fn settings(
        &self,
        agent: &Value,
        group: Option<&Value>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = Theme::installed(cx).clone();
        let parents: Vec<(String, String)> = list(self.workspace.read(cx).doc(), "agents")
            .iter()
            .filter(|other| {
                text(other, "id") != self.id
                    && some_text(other, "groupId") == some_text(agent, "groupId")
            })
            .map(|other| (text(other, "id").to_owned(), text(other, "name").to_owned()))
            .collect();
        let harness = text(agent, "harness");
        let provider = find(
            self.workspace.read(cx).providers(),
            text(agent, "providerInstanceId"),
        );
        let advanced = !text(agent, "worktree").is_empty()
            || agent["maxDelegationDepth"] != json!(DEFAULT_DELEGATION_DEPTH)
            || harness != text(agent, "providerLabel")
                && provider.is_none_or(|provider| provider.label != harness);
        let changed = || Some((f::CHANGED.into(), false));
        let team_default = group.and_then(|group| some_text(group, "defaultExecutionMode"));
        let taken = self.name.is_some();
        let team = some_text(agent, "groupId");
        let is_deleted = self
            .name
            .as_deref()
            .is_some_and(|name| is_name_deleted(self.workspace.read(cx).doc(), team, name));
        let name_problem = if is_deleted {
            f::NAME_DELETED
        } else {
            taken_words(self.name.as_deref().unwrap_or_default())
        };
        self.fields.update(cx, |fields, cx| {
            let name = fields.line("name", f::NAME, "", taken, window, cx);
            let job = fields.line(
                "role",
                f::JOB_TITLE,
                f::JOB_TITLE_EXAMPLE,
                false,
                window,
                cx,
            );
            let does = fields.block(
                "description",
                f::DESCRIPTION,
                s::WHAT_IT_DOES,
                px(64.),
                window,
                cx,
            );
            let about = Group {
                id: "member-about",
                title: s::ABOUT,
                hint: None,
                status: None,
                fold: None,
            }
            .show(
                vec![
                    field(f::NAME, None, name, &theme)
                        .when(taken, |this| this.child(problem(name_problem, &theme)))
                        .into_any_element(),
                    labelled(f::JOB_TITLE, Some(s::SHOWN_UNDER_NAME), job, cx),
                    labelled(f::DESCRIPTION, None, does, cx),
                    fields
                        .colors("member-color", f::AGENT_COLOR, false, cx)
                        .into_any_element(),
                ],
                &theme,
            );
            let model_status = if fields.model_missing(cx) {
                Some((f::NEEDS_ATTENTION.into(), true))
            } else if some_text(agent, "effort").is_some()
                || group.is_some() && !flag(agent, "followsTeamAccess")
            {
                changed()
            } else {
                None
            };
            let model = fields.group(
                "member-model",
                f::MODEL_AND_ACCESS,
                f::MODEL_AND_ACCESS_HINT,
                model_status,
                cx,
                |fields, cx| {
                    let provider = fields.provider(false, false, "", window, cx);
                    let model = fields.model(f::CHOOSE_MODEL, false, window, cx);
                    let access = fields.access(team_default, window, cx);
                    let mut parts = vec![
                        labelled(f::PROVIDER, None, provider, cx),
                        labelled(f::MODEL, None, model, cx),
                    ];
                    if let Some(effort) = fields.effort(window, cx) {
                        parts.push(labelled(f::EFFORT, None, effort, cx));
                    }
                    parts.push(labelled(f::ACCESS_MODE, Some(s::ACCESS_HINT), access, cx));
                    parts
                },
            );
            let tools_status = fields.tools_status(true, cx);
            let tools = fields.group(
                "member-tools",
                f::TOOLS_AND_SKILLS,
                f::TOOLS_AND_SKILLS_HINT,
                tools_status,
                cx,
                |fields, cx| fields.pickers(window, cx),
            );
            let advanced = fields.group(
                "member-advanced",
                s::ADVANCED,
                s::ADVANCED_HINT,
                advanced.then(changed).flatten(),
                cx,
                |fields, cx| {
                    let harness = fields.line("harness", f::HARNESS, "", false, window, cx);
                    let worktree =
                        fields.line("worktree", f::WORKTREE, f::WORKTREE_PATH, false, window, cx);
                    let depth = fields.depth(window, cx);
                    let parent = fields.parent(&parents, window, cx);
                    vec![
                        labelled(f::HARNESS, Some(s::HARNESS_HINT), harness, cx),
                        labelled(f::WORKTREE, Some(s::WORKTREE_HINT), worktree, cx),
                        labelled(f::DEPTH, Some(s::DEPTH_HINT), depth, cx),
                        field(f::PARENT, None, parent, &theme).into_any_element(),
                    ]
                },
            );
            div()
                .flex()
                .flex_col()
                .gap_4()
                .child(about)
                .child(model)
                .child(tools)
                .child(advanced)
        })
    }
}

fn status_words(status: &str) -> &'static str {
    match status {
        "running" => s::RUNNING,
        "completed" => s::COMPLETED,
        "failed" => s::FAILED,
        "stopped" => s::STOPPED,
        _ => s::QUEUED,
    }
}

/// A thin bar that is full at 100.
pub fn progress(percent: f64, color: Hsla, theme: &Theme) -> Div {
    let part = (percent / 100.).clamp(0., 1.) as f32;
    div()
        .h_1()
        .overflow_hidden()
        .rounded_full()
        .bg(theme.colors.muted)
        .child(div().h_full().rounded_full().bg(color).w(relative(part)))
}

impl Render for MemberWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let doc = self.workspace.read(cx).doc();
        let Some(agent) = document::agent(doc, &self.id).cloned() else {
            // Deleted here or in another app: there is nothing left to show.
            cx.defer_in(window, |this, window, cx| this.leave(window, cx));
            return Empty.into_any_element();
        };
        let group = some_text(&agent, "groupId")
            .and_then(|id| document::group(doc, id))
            .cloned();
        let mut shown = agent.clone();
        shown["instructions"] = json!(self.draft.instructions);
        shown["avatar"] = json!(self.draft.avatar);
        if let Some(name) = &self.name {
            shown["name"] = json!(name);
        }
        self.fields.update(cx, |fields, _| fields.follow(&shown));

        let (label, hint, _) = self.tab.words();
        let close = IconButton::new("member-close", IconName::X)
            .label(s::CLOSE_DETAILS)
            .variant(ButtonVariant::Ghost)
            .size(ButtonSize::IconSm)
            .on_click(cx.listener(|this, _, window, cx| this.close(window, cx)))
            .into_any_element();
        let content = match self.tab {
            Tab::Instructions => self.instructions(window, cx),
            Tab::Tasks => self.tasks(&agent, &theme, cx),
            Tab::Settings => self.settings(&agent, group.as_ref(), window, cx),
        };
        let dirty = self.draft != self.saved;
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
                Button::new("member-done")
                    .label(s::CLOSE)
                    .variant(ButtonVariant::GhostMuted)
                    .size(ButtonSize::Sm)
                    .on_click(cx.listener(|this, _, window, cx| this.close(window, cx))),
            )
            .when(dirty, |this| {
                this.child(
                    Button::new("member-save")
                        .label(s::SAVE)
                        .icon(IconName::Check)
                        .size(ButtonSize::Sm)
                        .on_click(cx.listener(|this, _, _, cx| this.save(cx))),
                )
            });
        let narrow = frame::is_narrow(window);
        let column = div()
            .child(frame::header(label, Some(hint.into()), Some(close), &theme))
            .when(narrow, |this| {
                this.child(
                    div()
                        .flex()
                        .flex_none()
                        .gap(px(2.))
                        .border_b_1()
                        .border_color(theme.colors.border)
                        .px_2()
                        .py(px(6.))
                        .children(self.tab_items(&theme, cx)),
                )
            })
            .child(frame::body("member-body", content, window))
            .child(footer);
        let rail = self.rail(&agent, &theme, cx);
        let size = window.viewport_size();
        let margin = if narrow { px(0.) } else { px(32.) };
        let panel = div()
            .id("member-window")
            .role(Role::Dialog)
            .aria_label(s::WINDOW)
            .occlude()
            .w((size.width - margin).min(px(1280.)))
            .h((size.height - margin).min(px(960.)))
            .overflow_hidden()
            .when(!narrow, |this| {
                this.rounded(theme.sizes.radius_2xl)
                    .border_1()
                    .border_color(crate::ui::dialog::miniwindow_border(
                        theme.colors.foreground,
                        theme.appearance == crate::theme::Appearance::Dark,
                    ))
                    .shadow_lg()
            })
            .child(frame::frame(rail, column, window, &theme))
            .children(self.confirm.clone());
        let backdrop = div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .child(crate::ui::dialog::fade_backdrop(
                div()
                    .absolute()
                    .inset_0()
                    .bg(crate::ui::dialog::miniwindow_shade(
                        theme.colors.background,
                        theme.appearance == crate::theme::Appearance::Dark,
                    )),
                "member-window-shade-in",
            ))
            .child(panel);
        let view = cx.weak_entity();
        kit::modal(backdrop, &self.focus, window, move |window, cx| {
            let _ = view.update(cx, |this, cx| this.close(window, cx));
        })
        .into_any_element()
    }
}
