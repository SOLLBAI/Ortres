//! The workflow of a team as Mermaid code (`MermaidWorkflowPanel.tsx`, `WorkflowIssues.tsx`). The
//! preview is the canvas itself, as it would be after Apply.

use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::input::Textarea;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use ortres_shared::team_workflow::{WorkflowIssue, WorkflowIssueCode};
use serde_json::Value;

use super::super::fields::controls::Block;
use super::super::strings::with;
use super::super::workspace::document::{self as document, text};
use super::super::workspace::lock::lock_reason;
use super::super::workspace::{Conversation, PageEvent, Workspace, workflow};
use super::board::Board;
use super::strings as s;
use crate::theme::Theme;
use crate::ui::{Button, ButtonSize, ButtonVariant, IconButton};

/// How many names one problem lists.
const NAMES_SHOWN: usize = 6;

pub struct MermaidPanel {
    workspace: Entity<Workspace>,
    team: String,
    code: Block,
    copied: bool,
    /// The code that was applied last.
    applied: Option<String>,
    preview: Entity<Board>,
    _workspace: Subscription,
}

fn issue_words(issue: &WorkflowIssue, doc: &Value) -> String {
    let names: Vec<&str> = issue
        .agent_ids
        .iter()
        .take(NAMES_SHOWN)
        .map(|id| document::agent(doc, id).map_or(id.as_str(), |agent| text(agent, "name")))
        .collect();
    let more = if issue.agent_ids.len() > NAMES_SHOWN {
        "…"
    } else {
        ""
    };
    let detail = |key: &str| {
        issue
            .detail
            .as_ref()
            .and_then(|detail| detail.get(key))
            .copied()
            .unwrap_or_default()
            .to_string()
    };
    let words = match issue.code {
        WorkflowIssueCode::UnboundedLoop => s::LOOP,
        WorkflowIssueCode::TooDeep => s::TOO_DEEP,
        WorkflowIssueCode::TooManyReports => s::TOO_MANY,
        WorkflowIssueCode::Unreachable => s::UNREACHABLE,
        WorkflowIssueCode::Isolated => s::ISOLATED,
        WorkflowIssueCode::MissingHarness => s::NO_HARNESS,
    };
    let words = with(words, "depth", &detail("depth"));
    let words = with(&words, "limit", &detail("limit"));
    let words = with(&words, "reports", &detail("reports"));
    with(&words, "who", &format!("{}{more}", names.join(", ")))
}

/// `TeamWorkflowChecks`: one line for each problem, or that there is none.
pub fn checks(doc: &Value, team: &str, theme: &Theme) -> Div {
    let line = |icon: IconName, color: Hsla, words: String| {
        div()
            .flex()
            .items_start()
            .gap(px(6.))
            .text_size(theme.typography.text_3xs)
            .child(Icon::new(icon).size(px(14.)).flex_none().text_color(color))
            .child(div().min_w_0().child(words))
    };
    let issues = workflow::check(doc, team);
    let list = div().flex().flex_col().gap_1();
    if issues.is_empty() {
        return list.text_color(theme.colors.muted_foreground).child(line(
            IconName::CircleCheck,
            theme.colors.success_foreground,
            s::CHECKS_PASSED.to_owned(),
        ));
    }
    let color = theme.colors.warning_foreground;
    list.text_color(color).children(
        issues
            .iter()
            .map(|issue| line(IconName::TriangleAlert, color, issue_words(issue, doc))),
    )
}

impl MermaidPanel {
    pub fn new(
        workspace: Entity<Workspace>,
        team: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let code = workflow::to_mermaid(workspace.read(cx).doc(), &team);
        let code = Block::new(&code, "", window, cx, |this: &mut Self, _, _, cx| {
            this.copied = false;
            this.draw(cx);
        });
        let preview = {
            let (workspace, team) = (workspace.clone(), Conversation::Team(team.clone()));
            cx.new(|cx| Board::new(workspace, team, cx))
        };
        let follow = cx.observe(&workspace, |_, _, cx| cx.notify());
        let mut this = Self {
            workspace,
            team,
            code,
            copied: false,
            applied: None,
            preview,
            _workspace: follow,
        };
        this.draw(cx);
        this
    }

    fn typed(&self, cx: &App) -> String {
        self.code.state.read(cx).value().to_string()
    }

    /// The document as it would be after Apply.
    fn after(&self, cx: &App) -> Value {
        let workspace = self.workspace.read(cx);
        let mut doc = workspace.doc().clone();
        let provider = workspace.providers().first();
        workflow::apply_mermaid(&mut doc, &self.team, &self.typed(cx), provider);
        doc
    }

    fn draw(&mut self, cx: &mut Context<Self>) {
        let doc = Rc::new(self.after(cx));
        self.preview.update(cx, |board, cx| board.preview(doc, cx));
        cx.notify();
    }

    fn reset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let code = workflow::to_mermaid(self.workspace.read(cx).doc(), &self.team);
        self.code.follow(&code, window, cx);
        self.copied = false;
        self.draw(cx);
    }

    fn copy(&mut self, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(self.typed(cx)));
        self.copied = true;
        cx.notify();
    }

    pub fn apply(&mut self, cx: &mut Context<Self>) {
        let (team, code) = (self.team.clone(), self.typed(cx));
        self.applied = Some(code.clone());
        self.workspace.update(cx, |workspace, cx| {
            let provider = workspace.providers().first().cloned();
            workspace.edit(
                move |doc| workflow::apply_mermaid(doc, &team, &code, provider.as_ref()),
                cx,
            );
        });
        self.draw(cx);
    }

    fn ask_manager(&mut self, cx: &mut Context<Self>) {
        self.workspace.update(cx, |workspace, cx| {
            if workspace.ask_for_design(&self.team, cx) {
                cx.emit(PageEvent::OpenChat);
            }
        });
    }

    fn bar(theme: &Theme, title: &'static str) -> Div {
        div()
            .flex_none()
            .min_h(px(36.))
            .flex()
            .items_center()
            .gap_1()
            .border_b_1()
            .border_color(theme.colors.border)
            .px_2()
            .py(px(6.))
            .child(
                div()
                    .flex_1()
                    .text_size(theme.typography.text_3xs)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.colors.muted_foreground)
                    .child(title),
            )
    }

    fn note(theme: &Theme, words: String) -> Div {
        div()
            .flex_none()
            .border_b_1()
            .border_color(theme.colors.border)
            .px_3()
            .py(px(6.))
            .text_size(theme.typography.text_3xs)
            .line_height(relative(1.625))
            .child(words)
    }
}

impl Render for MermaidPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let code = self.typed(cx);
        let doc = self.workspace.read(cx).doc();
        let lock = lock_reason(doc, &self.team);
        let locked = lock.is_some();
        let can_edit = self.workspace.read(cx).can_edit()
            && document::group(doc, &self.team)
                .is_some_and(|it| document::manager_id(it).is_some());
        let plan = workflow::plan(doc, &self.team, &code);
        let empty = plan.matched.is_empty() && plan.new_nodes.is_empty();
        let applied = self.applied.as_ref() == Some(&code);
        let muted = theme.colors.muted_foreground;
        let counts = [
            ("matched", plan.matched.len()),
            ("created", plan.new_nodes.len()),
            ("links", plan.links.len()),
            ("prompts", plan.prompts.len()),
        ]
        .into_iter()
        .fold(s::COUNTS.to_owned(), |words, (key, count)| {
            with(&words, key, &count.to_string())
        });
        let new_names: Vec<&str> = plan
            .new_nodes
            .iter()
            .map(|node| node.label.as_str())
            .collect();
        let foot = div()
            .flex_none()
            .flex()
            .flex_col()
            .gap_1()
            .border_t_1()
            .border_color(theme.colors.border)
            .px_3()
            .py_2()
            .text_size(theme.typography.text_3xs)
            .text_color(muted)
            .child(counts)
            .when(!new_names.is_empty(), |this| {
                this.child(with(s::NEW_MEMBERS, "names", &new_names.join(", ")))
            })
            .when(!empty, |this| {
                this.child(checks(&self.after(cx), &self.team, &theme))
            })
            .when(!plan.errors.is_empty(), |this| {
                this.child(
                    div()
                        .text_color(theme.colors.destructive_foreground)
                        .child(with(s::SKIPPED, "lines", &plan.errors.join(" · "))),
                )
            })
            .child(s::ARROWS);
        // As the web's box: no frame of its own, as tall as the panel leaves.
        let field = Textarea::new(&self.code.state)
            .appearance(false)
            .bordered(false)
            .h_full()
            .text_xs()
            .aria_label(s::CODE)
            .disabled(locked);
        let writing = div()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .flex()
            .flex_col()
            .child(
                Self::bar(&theme, s::CODE)
                    .when(can_edit, |this| {
                        this.child(
                            Button::new("mermaid-ask")
                                .icon(IconName::Bot)
                                .label(s::ASK_MANAGER)
                                .variant(ButtonVariant::Outline)
                                .size(ButtonSize::Xs)
                                .disabled(locked)
                                .on_click(cx.listener(|this, _, _, cx| this.ask_manager(cx))),
                        )
                    })
                    .child(
                        IconButton::new("mermaid-reset", IconName::RotateCcw)
                            .label(s::RESET)
                            .variant(ButtonVariant::Ghost)
                            .size(ButtonSize::IconXs)
                            .on_click(cx.listener(|this, _, window, cx| this.reset(window, cx))),
                    )
                    .child(
                        IconButton::new(
                            "mermaid-copy",
                            if self.copied {
                                IconName::Check
                            } else {
                                IconName::Copy
                            },
                        )
                        .label(s::COPY)
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::IconXs)
                        .on_click(cx.listener(|this, _, _, cx| this.copy(cx))),
                    ),
            )
            .children(lock.map(|lock| {
                Self::note(&theme, lock)
                    .bg(theme.colors.muted.opacity(0.4))
                    .text_color(muted)
            }))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .p_1()
                    .font_family(theme.typography.code_font_family.clone())
                    .child(field),
            )
            .child(foot);
        let prompts = plan.prompts.len().to_string();
        let shown = div()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .flex()
            .flex_col()
            .child(
                Self::bar(&theme, s::PREVIEW).child(
                    Button::new("mermaid-apply")
                        .label(if applied { s::APPLIED } else { s::APPLY })
                        .icon(IconName::Check)
                        .size(ButtonSize::Xs)
                        .disabled(empty || locked)
                        .on_click(cx.listener(|this, _, _, cx| this.apply(cx))),
                ),
            )
            .when(applied, |this| {
                this.child(
                    Self::note(&theme, with(s::APPLIED_DETAIL, "prompts", &prompts))
                        .bg(theme.colors.primary.opacity(0.1)),
                )
            })
            .child(if empty {
                div()
                    .py_8()
                    .text_center()
                    .text_size(theme.typography.text_2xs)
                    .text_color(muted)
                    .child(s::WRITE_ONE)
                    .into_any_element()
            } else {
                self.preview.clone().into_any_element()
            });
        let narrow = window.viewport_size().width < px(768.);
        div()
            .size_full()
            .min_h_0()
            .flex()
            .when(narrow, |this| this.flex_col())
            .child(writing.border_color(theme.colors.border).map(|this| {
                if narrow {
                    this.border_b_1()
                } else {
                    this.border_r_1()
                }
            }))
            .child(shown)
    }
}
