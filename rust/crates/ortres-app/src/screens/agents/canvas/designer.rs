//! The workflow designer over the page (`TeamDialogs.tsx`, `LegacyWorkflowDesigner.tsx`). It
//! changes the team at once; Cancel puts back what it was when the designer opened. While the
//! team works it only shows the workflow.

use gpui_kit::assets::IconName;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::json;

use super::super::confirm::{Answer, Confirm};
use super::super::fields::controls::{Block, Line, field, problem};
use super::super::fields::labelled;
use super::super::fields::strings::NAME_DELETED;
use super::super::kit;
use super::super::strings::with;
use super::super::workspace::document::{self as document, some_text, text};
use super::super::workspace::team_form::{is_name_deleted, is_name_taken, taken_words};
use super::super::workspace::workflow::{self, Snapshot};
use super::super::workspace::{Conversation, Workspace};
use super::board::{Board, Open};
use super::mermaid::{MermaidPanel, checks};
use super::strings as s;
use super::{ZOOM_STEP, percent, view_only};
use crate::theme::Theme;
use crate::ui::{Button, ButtonSize, ButtonVariant, IconButton, SegmentedTab, SegmentedTabs};

pub struct Closed;

/// The name, role and instructions of the picked agent.
struct Prompt {
    id: String,
    name: Line,
    role: Line,
    instructions: Block,
}

pub struct Designer {
    workspace: Entity<Workspace>,
    team: String,
    opened: Snapshot,
    board: Entity<Board>,
    /// Made when its tab opens, so it starts from the code of that moment.
    mermaid: Option<Entity<MermaidPanel>>,
    prompt: Option<Prompt>,
    prompt_open: bool,
    confirm: Option<Entity<Confirm>>,
    focus: FocusHandle,
    back: Option<FocusHandle>,
    _subscriptions: [Subscription; 3],
}

impl EventEmitter<Closed> for Designer {}

impl Designer {
    pub fn new(
        workspace: Entity<Workspace>,
        team: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let opened = workflow::snapshot(workspace.read(cx).doc(), &team);
        let board = {
            let (workspace, team) = (workspace.clone(), Conversation::Team(team.clone()));
            cx.new(|cx| {
                let mut board = Board::new(workspace, team, cx);
                board.designs = true;
                board.fit(cx);
                board
            })
        };
        let subscriptions = [
            cx.observe(&workspace, |_, _, cx| cx.notify()),
            cx.observe_in(&board, window, |this, _, window, cx| {
                this.follow_active(window, cx);
                cx.notify();
            }),
            cx.subscribe(&board, |this, _, Open(id), cx| {
                this.board
                    .update(cx, |board, cx| board.select_only(Some(id), cx));
            }),
        ];
        let back = window.focused(cx);
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        Self {
            workspace,
            team,
            opened,
            board,
            mermaid: None,
            prompt: None,
            prompt_open: true,
            confirm: None,
            focus,
            back,
            _subscriptions: subscriptions,
        }
    }

    pub fn board(&self) -> &Entity<Board> {
        &self.board
    }

    pub fn show_mermaid(&mut self, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.mermaid = on.then(|| {
            let (workspace, team) = (self.workspace.clone(), self.team.clone());
            cx.new(|cx| MermaidPanel::new(workspace, team, window, cx))
        });
        cx.notify();
    }

    fn follow_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let active = self.board.read(cx).active.clone();
        if self.prompt.as_ref().map(|prompt| &prompt.id) == active.as_ref() {
            return;
        }
        self.prompt = None;
        let Some(agent) = active
            .as_ref()
            .and_then(|id| document::agent(self.workspace.read(cx).doc(), id))
            .cloned()
        else {
            return;
        };
        let write = |key: &'static str| {
            move |this: &mut Self, value: String, _: &mut Window, cx: &mut Context<Self>| {
                let Some(prompt) = &this.prompt else {
                    return;
                };
                if key == "name" && is_name_taken(this.workspace.read(cx).doc(), &prompt.id, &value)
                {
                    cx.notify();
                    return;
                }
                let (id, patch) = (prompt.id.clone(), json!({ key: value }));
                this.workspace
                    .update(cx, |workspace, cx| workspace.update_agent(&id, patch, cx));
            }
        };
        self.prompt = Some(Prompt {
            id: text(&agent, "id").to_owned(),
            name: Line::new(text(&agent, "name"), "", window, cx, write("name")),
            role: Line::new(text(&agent, "role"), s::NO_ROLE, window, cx, write("role")),
            instructions: Block::new(
                text(&agent, "instructions"),
                s::PROMPT_EXAMPLE,
                window,
                cx,
                write("instructions"),
            ),
        });
    }

    fn is_changed(&self, cx: &App) -> bool {
        self.opened.is_changed(self.workspace.read(cx).doc())
    }

    fn leave(&mut self, discard: bool, window: &mut Window, cx: &mut Context<Self>) {
        if discard {
            let opened = self.opened.clone();
            self.workspace.update(cx, |workspace, cx| {
                workspace.edit(move |doc| opened.restore(doc), cx);
            });
        }
        if let Some(back) = self.back.take() {
            window.focus(&back, cx);
        }
        cx.emit(Closed);
    }

    /// Leaves, after a question when the workflow changed: `cancel` for the Cancel button, else
    /// the cross or Escape, which can also save.
    fn ask_leave(&mut self, cancel: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_changed(cx) {
            self.leave(false, window, cx);
            return;
        }
        let team = document::group(self.workspace.read(cx).doc(), &self.team)
            .map(|group| text(group, "name").to_owned())
            .unwrap_or_default();
        let confirm = cx.new(|cx| {
            if cancel {
                let detail = with(s::DISCARD_DETAIL, "team", &team);
                Confirm::new(s::DISCARD_TITLE, detail, s::DISCARD, window, cx).stay(s::KEEP_EDITING)
            } else {
                let detail = with(s::SAVE_DETAIL, "team", &team);
                Confirm::new(s::SAVE_TITLE, detail, s::SAVE, window, cx)
                    .stay(s::KEEP_EDITING)
                    .other(s::DISCARD)
                    .harmless()
            }
        });
        cx.subscribe_in(&confirm, window, move |this, _, answer, window, cx| {
            this.confirm = None;
            match answer {
                Answer::Cancelled => {}
                Answer::Confirmed(_) => this.leave(cancel, window, cx),
                Answer::Other => this.leave(true, window, cx),
            }
            cx.notify();
        })
        .detach();
        self.confirm = Some(confirm);
        cx.notify();
    }

    fn tools(&self, lock: Option<&String>, wide: bool, theme: &Theme, cx: &Context<Self>) -> Div {
        let board = self.board.read(cx);
        let locked = lock.is_some();
        let members = document::members(self.workspace.read(cx).doc(), &self.team);
        let has_selection = members
            .iter()
            .any(|member| board.selected.contains(text(member, "id")));
        let tool = |id: &'static str,
                    icon: IconName,
                    label: &'static str,
                    active: bool,
                    disabled: bool,
                    act: fn(&mut Self, &mut Context<Self>)| {
            Button::new(id)
                .when(wide, |this| this.label(label))
                .aria_label(label)
                .icon(icon)
                .variant(if active {
                    ButtonVariant::Secondary
                } else {
                    ButtonVariant::Ghost
                })
                .size(ButtonSize::Xs)
                .disabled(disabled)
                .on_click(cx.listener(move |this, _, _, cx| act(this, cx)))
        };
        let hint = match lock {
            Some(lock) => lock.clone(),
            None if board.connect => s::DRAG_TO_LINK.to_owned(),
            None => s::DRAG_TO_MOVE.to_owned(),
        };
        let small = theme.typography.text_3xs;
        div()
            .flex_none()
            .flex()
            .items_center()
            .gap_1()
            .border_b_1()
            .border_color(theme.colors.border)
            .px_2()
            .py_1()
            .child(tool(
                "designer-connect",
                IconName::Link2,
                s::CONNECT,
                board.connect && !locked,
                locked,
                |this, cx| {
                    this.board
                        .update(cx, |board, cx| board.set_connect(!board.connect, cx));
                },
            ))
            .child(tool(
                "designer-unlink",
                IconName::Unlink,
                s::UNLINK,
                false,
                locked || !has_selection,
                |this, cx| this.board.update(cx, Board::unlink_selected),
            ))
            .child(tool(
                "designer-dependencies",
                IconName::Waypoints,
                s::DEPENDENCIES,
                board.dependencies_only,
                false,
                |this, cx| {
                    this.board.update(cx, |board, cx| {
                        board.dependencies_only = !board.dependencies_only;
                        cx.notify();
                    });
                },
            ))
            .when(self.prompt.is_some() && !locked, |this| {
                let (icon, label) = if self.prompt_open {
                    (IconName::PanelRightClose, s::HIDE_PANEL)
                } else {
                    (IconName::PanelRightOpen, s::SHOW_PANEL)
                };
                this.child(tool(
                    "designer-prompt",
                    icon,
                    label,
                    self.prompt_open,
                    false,
                    |this, cx| {
                        this.prompt_open = !this.prompt_open;
                        cx.notify();
                    },
                ))
            })
            .child(
                div()
                    .ml_2()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(small)
                    .text_color(theme.colors.muted_foreground)
                    .child(hint),
            )
            .child(tool(
                "designer-fit",
                IconName::Maximize,
                s::FIT,
                false,
                false,
                |this, cx| this.board.update(cx, Board::fit),
            ))
            .child(tool(
                "designer-out",
                IconName::ZoomOut,
                s::ZOOM_OUT,
                false,
                false,
                |this, cx| {
                    this.board
                        .update(cx, |board, cx| board.zoom_by(1. / ZOOM_STEP, cx));
                },
            ))
            .child(percent(board.zoom(), px(36.), theme).text_size(small))
            .child(tool(
                "designer-in",
                IconName::ZoomIn,
                s::ZOOM_IN,
                false,
                false,
                |this, cx| {
                    this.board
                        .update(cx, |board, cx| board.zoom_by(ZOOM_STEP, cx));
                },
            ))
    }

    fn prompt_panel(&self, prompt: &Prompt, theme: &Theme, cx: &Context<Self>) -> Div {
        let taken = is_name_taken(
            self.workspace.read(cx).doc(),
            &prompt.id,
            &prompt.name.state.read(cx).value(),
        );
        let doc = self.workspace.read(cx).doc();
        let team = document::agent(doc, &prompt.id).and_then(|it| some_text(it, "groupId"));
        let why = if is_name_deleted(doc, team, &prompt.name.state.read(cx).value()) {
            NAME_DELETED
        } else {
            taken_words(&prompt.name.state.read(cx).value())
        };
        let named = |label: &'static str, field: AnyElement| labelled(label, None, field, cx);
        div()
            .w(px(288.))
            .flex_none()
            .flex()
            .flex_col()
            .gap_3()
            .border_l_1()
            .border_color(theme.colors.border)
            .bg(theme.colors.background)
            .p_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_size(theme.typography.text_3xs)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.colors.muted_foreground)
                            .child(s::AGENT_INSTRUCTIONS),
                    )
                    .child(
                        IconButton::new("designer-prompt-close", IconName::X)
                            .label(s::CLOSE)
                            .variant(ButtonVariant::Ghost)
                            .size(ButtonSize::IconXs)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.board
                                    .update(cx, |board, cx| board.select_only(None, cx));
                            })),
                    ),
            )
            .child(
                field(
                    s::NAME,
                    None,
                    prompt.name.field("designer-name", s::NAME).invalid(taken),
                    theme,
                )
                .when(taken, |this| this.child(problem(why, theme))),
            )
            .child(named(
                s::ROLE,
                prompt
                    .role
                    .field("designer-role", s::ROLE)
                    .into_any_element(),
            ))
            .child(named(
                s::PROMPT,
                prompt
                    .instructions
                    .field("designer-instructions", s::PROMPT, px(240.))
                    .into_any_element(),
            ))
    }
}

impl Render for Designer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let doc = self.workspace.read(cx).doc();
        let Some(group) = document::group(doc, &self.team).filter(|it| !document::is_deleted(it))
        else {
            // Deleted in another app: there is nothing left to design.
            cx.defer_in(window, |this, window, cx| this.leave(false, window, cx));
            return Empty.into_any_element();
        };
        let lock = view_only(self.workspace.read(cx), &self.team);
        let title = if lock.is_some() {
            s::VIEW_TITLE
        } else {
            s::TITLE
        };
        let title = with(title, "team", text(group, "name"));
        let checked = checks(doc, &self.team, &theme);
        let dirty = self.is_changed(cx);
        if self.board.read(cx).locked != lock.is_some() {
            let locked = lock.is_some();
            self.board.update(cx, |board, cx| {
                board.locked = locked;
                board.set_connect(false, cx);
            });
        }
        let size = window.viewport_size();
        let narrow = size.width < px(640.);
        let view = cx.weak_entity();
        let tabs = SegmentedTabs::new(
            "designer-tabs",
            vec![
                SegmentedTab::new("designer", s::DESIGNER),
                SegmentedTab::new("mermaid", s::MERMAID),
            ],
            if self.mermaid.is_some() {
                "mermaid"
            } else {
                "designer"
            },
        )
        .on_change(move |tab, window, cx| {
            let on = tab == "mermaid";
            let _ = view.update(cx, |this, cx| this.show_mermaid(on, window, cx));
        });
        let header = div()
            .flex_none()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x_3()
            .gap_y_1()
            .px_4()
            .pt_3()
            .pb_2()
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title),
            )
            .child(div().w(px(208.)).child(tabs))
            .child(div().flex_1())
            .child(
                IconButton::new("designer-close", IconName::X)
                    .label(s::CLOSE)
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::IconSm)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.ask_leave(false, window, cx);
                    })),
            )
            .child(div().w_full().child(checked));
        let content = match &self.mermaid {
            Some(mermaid) => mermaid.clone().into_any_element(),
            None => div()
                .size_full()
                .min_h_0()
                .flex()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .flex()
                        .flex_col()
                        .child(self.tools(lock.as_ref(), size.width >= px(1024.), &theme, cx))
                        .child(self.board.clone()),
                )
                .children(
                    self.prompt
                        .as_ref()
                        .filter(|_| self.prompt_open && lock.is_none())
                        .map(|prompt| self.prompt_panel(prompt, &theme, cx)),
                )
                .into_any_element(),
        };
        let can_save = dirty || lock.is_none();
        let footer = div()
            .flex_none()
            .flex()
            .items_center()
            .gap_2()
            .border_t_1()
            .border_color(theme.colors.border)
            .px_4()
            .py(px(10.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(theme.typography.text_3xs)
                    .text_color(theme.colors.muted_foreground)
                    .child(match (dirty, &lock) {
                        (true, _) => s::UNSAVED.to_owned(),
                        (false, None) => s::NO_CHANGES.to_owned(),
                        (false, Some(lock)) => lock.clone(),
                    }),
            )
            .child(
                Button::new("designer-cancel")
                    .label(if can_save { s::CANCEL } else { s::CLOSE })
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Sm)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.ask_leave(true, window, cx);
                    })),
            )
            .when(can_save, |this| {
                this.child(
                    Button::new("designer-save")
                        .label(s::SAVE)
                        .size(ButtonSize::Sm)
                        .on_click(cx.listener(|this, _, window, cx| this.leave(false, window, cx))),
                )
            });
        let (width, height) = if narrow {
            (size.width, size.height)
        } else {
            (
                (size.width * 0.95).min(px(1800.)),
                (size.height * 0.92).min(px(1200.)),
            )
        };
        let panel = div()
            .id("workflow-designer")
            .role(Role::Dialog)
            .aria_label(s::DESIGN)
            .occlude()
            .w(width)
            .h(height)
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(theme.colors.popover)
            .text_color(theme.colors.popover_foreground)
            .when(!narrow, |this| {
                this.rounded(theme.sizes.radius_2xl)
                    .border_1()
                    .border_color(crate::ui::dialog::miniwindow_border(
                        theme.colors.foreground,
                        theme.appearance == crate::theme::Appearance::Dark,
                    ))
                    .shadow_lg()
            })
            .child(header)
            .child(
                div()
                    .mx_2()
                    .mb_2()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .overflow_hidden()
                    .rounded(theme.sizes.radius_lg)
                    .border_1()
                    .border_color(theme.colors.foreground.opacity(0.2))
                    .child(content),
            )
            .child(footer)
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
                "workflow-window-shade-in",
            ))
            .child(panel);
        let view = cx.weak_entity();
        kit::modal(backdrop, &self.focus, window, move |window, cx| {
            let _ = view.update(cx, |this, cx| this.ask_leave(false, window, cx));
        })
        .into_any_element()
    }
}
