//! The Workflow tab of a team (`WorkflowCanvasPanel` in `AgentsWorkspacePage.tsx`). An agent of its
//! own has no workflow, so it has no such tab.

use gpui_kit::assets::IconName;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::super::kit;
use super::super::workspace::lock::lock_reason;
use super::super::workspace::{Conversation, PageEvent, Workspace, document, workflow};
use super::board::{Board, Open};
use super::strings as s;
use super::{ZOOM_STEP, percent};
use crate::theme::Theme;
use crate::ui::{Button, ButtonSize, ButtonVariant, IconButton};

pub fn part(workspace: &Entity<Workspace>, team: &str, cx: &mut App) -> Option<AnyView> {
    let (workspace, team) = (workspace.clone(), team.to_owned());
    Some(cx.new(|cx| WorkflowTab::new(workspace, team, cx)).into())
}

pub struct WorkflowTab {
    workspace: Entity<Workspace>,
    team: String,
    board: Entity<Board>,
    _subscriptions: [Subscription; 3],
}

impl WorkflowTab {
    fn new(workspace: Entity<Workspace>, team: String, cx: &mut Context<Self>) -> Self {
        let board = {
            let (workspace, scope) = (workspace.clone(), Conversation::Team(team.clone()));
            cx.new(|cx| Board::new(workspace, scope, cx))
        };
        let subscriptions = [
            cx.observe(&workspace, |_, _, cx| cx.notify()),
            cx.observe(&board, |_, _, cx| cx.notify()),
            cx.subscribe(&board, |this, _, Open(id), cx| {
                let event = PageEvent::OpenAgent(id.clone());
                this.workspace.update(cx, |_, cx| cx.emit(event));
            }),
        ];
        Self {
            workspace,
            team,
            board,
            _subscriptions: subscriptions,
        }
    }

    fn empty(
        &self,
        can_edit: bool,
        lock: Option<String>,
        theme: &Theme,
        cx: &Context<Self>,
    ) -> Div {
        let words = if can_edit {
            s::DESIGN_ONE
        } else {
            s::CANNOT_EDIT
        };
        kit::centered(
            IconName::Workflow,
            s::NO_WORKFLOW,
            Some(words.into()),
            theme,
        )
        .when(can_edit, |this| {
            this.child(
                Button::new("workflow-design")
                    .label(s::DESIGN)
                    .icon(IconName::Workflow)
                    .size(ButtonSize::Sm)
                    .disabled(lock.is_some())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.workspace
                            .update(cx, |_, cx| cx.emit(PageEvent::DesignWorkflow));
                    })),
            )
            .when_some(lock, |this, lock| {
                this.child(
                    div()
                        .text_size(theme.typography.text_3xs)
                        .text_color(theme.colors.muted_foreground)
                        .child(lock),
                )
            })
        })
    }

    fn tools(&self, locked: bool, theme: &Theme, cx: &Context<Self>) -> Div {
        let board = self.board.read(cx);
        let tool = |id: &'static str, icon, label: &'static str| {
            IconButton::new(id, icon)
                .label(label)
                .size(ButtonSize::IconSm)
        };
        let change = |act: fn(&mut Board, &mut Context<Board>)| {
            cx.listener(move |this: &mut Self, _: &ClickEvent, _, cx| {
                this.board.update(cx, act);
            })
        };
        frosted(theme)
            .right_2()
            .flex()
            .items_center()
            .gap_1()
            .rounded(theme.sizes.radius_lg)
            .p(px(2.))
            .child(
                tool("workflow-connect", IconName::Workflow, s::CONNECT_AGENTS)
                    .variant(if board.connect {
                        ButtonVariant::Secondary
                    } else {
                        ButtonVariant::Ghost
                    })
                    .disabled(locked)
                    .on_click(change(|board, cx| board.set_connect(!board.connect, cx))),
            )
            .child(
                tool("workflow-fit", IconName::Maximize, s::FIT_WORKFLOW)
                    .variant(ButtonVariant::Ghost)
                    .on_click(change(Board::fit)),
            )
            .child(
                tool("workflow-out", IconName::ZoomOut, s::ZOOM_OUT)
                    .variant(ButtonVariant::Ghost)
                    .on_click(change(|board, cx| board.zoom_by(1. / ZOOM_STEP, cx))),
            )
            .child(percent(board.zoom(), px(32.), theme).text_size(theme.typography.text_4xs))
            .child(
                tool("workflow-in", IconName::ZoomIn, s::ZOOM_IN)
                    .variant(ButtonVariant::Ghost)
                    .on_click(change(|board, cx| board.zoom_by(ZOOM_STEP, cx))),
            )
    }
}

/// A small box over the canvas.
fn frosted(theme: &Theme) -> Div {
    div()
        .absolute()
        .top_2()
        .border_1()
        .border_color(theme.colors.border)
        .bg(theme.colors.background.opacity(0.9))
        .text_color(theme.colors.muted_foreground)
        .text_size(theme.typography.text_3xs)
}

impl Render for WorkflowTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let workspace = self.workspace.read(cx);
        let doc = workspace.doc();
        let lock = lock_reason(doc, &self.team);
        let deleted = document::group(doc, &self.team).is_some_and(document::is_deleted);
        let can_edit = workspace.can_edit() && !deleted;
        let is_empty = workflow::agents_in(doc, &Conversation::Team(self.team.clone())).is_empty();
        let pane = div().relative().size_full().min_h_0().flex().flex_col();
        if is_empty {
            return pane.child(self.empty(can_edit, lock, &theme, cx));
        }
        let locked = lock.is_some() || !can_edit;
        if self.board.read(cx).locked != locked {
            self.board.update(cx, |board, cx| {
                board.locked = locked;
                // Connect mode ends as soon as the workflow locks.
                board.set_connect(false, cx);
            });
        }
        let paused = lock.filter(|_| can_edit).map(|lock| {
            frosted(&theme)
                .left_2()
                .max_w(px(320.))
                .rounded(theme.sizes.radius_md)
                .px_2()
                .py_1()
                .line_height(relative(1.625))
                .child(
                    div()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.colors.foreground)
                        .child(s::PAUSED),
                )
                .child(lock)
        });
        let canvas = div()
            .relative()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(self.board.clone())
            .when(!can_edit, |this| {
                this.child(
                    frosted(&theme)
                        .left_2()
                        .rounded(theme.sizes.radius_md)
                        .px_2()
                        .py(px(2.))
                        .child(s::READ_ONLY),
                )
            })
            .children(paused)
            .when(can_edit, |this| this.child(self.tools(locked, &theme, cx)));
        pane.child(canvas)
    }
}
