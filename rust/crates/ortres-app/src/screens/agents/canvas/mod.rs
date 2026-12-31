//! Screen A2 (Agents: the canvas): the Workflow tab of a conversation, and the designer over the
//! page (`WorkflowCanvasPanel` in `AgentsWorkspacePage.tsx`).

pub mod board;
pub mod designer;
mod geometry;
mod mermaid;
mod strings;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;

use gpui_kit::assets::IconName;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use self::board::{Board, Open};
use self::strings as s;
use super::kit;
use super::workspace::document;
use super::workspace::lock::lock_reason;
use super::workspace::workflow;
use super::workspace::{Conversation, PageEvent, Workspace};
use crate::theme::Theme;
use crate::ui::{Button, ButtonSize, ButtonVariant, IconButton};

pub const SCREEN_ID: &str = "A2";
pub const IMPLEMENTED: bool = true;

/// How much one press of a zoom button changes.
const ZOOM_STEP: f32 = 1.15;

/// This part has no address of its own; it opens on the Agents page.
pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut Window,
    cx: &mut Context<crate::shell::Shell>,
) -> AnyElement {
    super::render(shell, window, cx)
}

pub fn part(
    workspace: &Entity<Workspace>,
    conversation: &Conversation,
    _: &mut Window,
    cx: &mut App,
) -> Option<AnyView> {
    let (workspace, conversation) = (workspace.clone(), conversation.clone());
    Some(
        cx.new(|cx| WorkflowTab::new(workspace, conversation, cx))
            .into(),
    )
}

pub struct WorkflowTab {
    workspace: Entity<Workspace>,
    conversation: Conversation,
    board: Entity<Board>,
    _subscriptions: [Subscription; 3],
}

impl WorkflowTab {
    fn new(
        workspace: Entity<Workspace>,
        conversation: Conversation,
        cx: &mut Context<Self>,
    ) -> Self {
        let board = {
            let (workspace, conversation) = (workspace.clone(), conversation.clone());
            cx.new(|cx| Board::new(workspace, conversation, cx))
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
            conversation,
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
        let is_team = matches!(self.conversation, Conversation::Team(_));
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
        .when(can_edit && is_team, |this| {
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

fn percent(zoom: f32, width: Pixels, theme: &Theme) -> Div {
    div()
        .w(width)
        .text_center()
        .text_color(theme.colors.muted_foreground)
        .child(format!("{}%", (zoom * 100.).round()))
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
        let (lock, deleted) = match &self.conversation {
            Conversation::Team(id) => (
                lock_reason(doc, id),
                document::group(doc, id).is_some_and(document::is_deleted),
            ),
            Conversation::Agent(_) => (None, false),
        };
        let can_edit = workspace.can_edit() && !deleted;
        let is_empty = workflow::agents_in(doc, &self.conversation).is_empty();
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
        // Above the canvas and not over it, so it hides no card and no button.
        let paused = lock.filter(|_| can_edit).map(|lock| {
            div()
                .flex_none()
                .m_2()
                .mb_0()
                .px_2()
                .py_1()
                .border_1()
                .border_color(theme.colors.border)
                .rounded(theme.sizes.radius_md)
                .text_color(theme.colors.muted_foreground)
                .text_size(theme.typography.text_3xs)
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
            .when(can_edit, |this| this.child(self.tools(locked, &theme, cx)));
        pane.children(paused).child(canvas)
    }
}
