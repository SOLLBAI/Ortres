//! The composer: a comment, or a review of the whole pull request. It stands under the page, and
//! floats over the code, which needs the room
//! (`PullRequestComposer.tsx`, `PullRequestCommentForm.tsx`, `PullRequestReviewForm.tsx`).

use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::component::Icon;
use gpui_kit::component::input::Escape;
use gpui_kit::component::select::SelectEvent;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use serde_json::json;

use super::strings as copy;
use super::textarea::{MarkdownTextarea, TextStart, TextareaChange};
use crate::live;
use crate::screens::pull_requests::code::model::{PendingComment, Progress};
use crate::screens::pull_requests::code::{review_key, sending};
use crate::screens::pull_requests::detail::model::{Detail, readable_failure};
use crate::screens::pull_requests::detail::{PullRequestScreen, Tab};
use crate::ui::select::{SelectList, SelectState, select_state};
use crate::ui::{
    Button, ButtonSize, ButtonVariant, IconButton, Select, SelectOption, SelectSize, ToastType,
};

/// Verdict, its name, in the order they are offered.
const VERDICTS: [(&str, &str); 3] = [
    ("comment", copy::COMMENT),
    ("approve", copy::APPROVE),
    ("request-changes", copy::REQUEST_CHANGES),
];

pub(super) struct Composer {
    review: bool,
    comment: Entity<MarkdownTextarea>,
    summary: Entity<MarkdownTextarea>,
    verdict: &'static str,
    verdicts: Vec<&'static str>,
    select: Entity<SelectState>,
    /// What the comment is being posted for.
    posting: Option<&'static str>,
    submitting: bool,
    _changes: Vec<Subscription>,
}

/// Forgejo wants a summary with a request for changes; an approval needs none anywhere.
pub(super) fn can_submit(verdict: &str, provider: &str, summary: &str, comments: usize) -> bool {
    let has_summary = !summary.trim().is_empty();
    if verdict == "request-changes" && provider == "forgejo" {
        return has_summary;
    }
    verdict == "approve" || has_summary || comments > 0
}

fn summary_placeholder(verdict: &str, provider: &str) -> &'static str {
    match (verdict, provider) {
        ("approve", _) => copy::SUMMARIZE_OPTIONAL,
        ("request-changes", "forgejo") => copy::SUMMARIZE_REQUIRED,
        _ => copy::SUMMARIZE_OR_LINES,
    }
}

impl PullRequestScreen {
    fn build_composer(
        &mut self,
        detail: &Detail,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Composer {
        let verdicts: Vec<_> = VERDICTS
            .into_iter()
            .filter(|(verdict, _)| detail.verdicts().contains(verdict))
            .collect();
        let verdict = verdicts.first().map_or("comment", |(verdict, _)| *verdict);
        let term = detail.term().lower();
        let completes = self.completes(detail);
        let theme = self.theme.clone();
        let mut text =
            |id: &'static str, label: String, placeholder: &'static str, cx: &mut Context<Self>| {
                let start = TextStart {
                    label: label.into(),
                    placeholder: placeholder.into(),
                    value: String::new(),
                    completes: completes.clone(),
                };
                let theme = theme.clone();
                cx.new(|cx| MarkdownTextarea::new(theme, id, start, window, cx))
            };
        let comment = text(
            "pull-request-comment",
            copy::COMMENT_ON_THIS.replace("{term}", term),
            copy::LEAVE_A_COMMENT,
            cx,
        );
        let summary = text(
            "pull-request-review-summary",
            copy::REVIEW_SUMMARY.to_owned(),
            summary_placeholder(verdict, &detail.provider),
            cx,
        );
        let options = verdicts
            .iter()
            .map(|(verdict, label)| SelectOption::new(*verdict, *label))
            .collect();
        let select = select_state(options, Some(0), window, cx);
        let provider = detail.provider.clone();
        let changes = vec![
            cx.subscribe(&comment, |this, _, event, cx| match event {
                TextareaChange::Submit => this.post_comment("comment", cx),
                TextareaChange::Edited => cx.notify(),
            }),
            cx.subscribe(&summary, |this, summary, event, cx| match event {
                TextareaChange::Submit => this.submit_review(cx),
                TextareaChange::Edited => {
                    let text = summary.read(cx).value(cx);
                    this.keep_summary(&text, cx);
                    cx.notify();
                }
            }),
            cx.subscribe_in(
                &select,
                window,
                move |this, _, event: &SelectEvent<SelectList>, window, cx| {
                    let SelectEvent::Confirm(Some(chosen)) = event else {
                        return;
                    };
                    let Some(composer) = &mut this.comments.composer else {
                        return;
                    };
                    if let Some((verdict, _)) = VERDICTS
                        .iter()
                        .find(|(verdict, _)| *verdict == chosen.as_ref())
                    {
                        composer.verdict = verdict;
                        let placeholder = summary_placeholder(verdict, &provider);
                        composer.summary.update(cx, |summary, cx| {
                            summary.set_placeholder(placeholder, window, cx);
                        });
                    }
                    cx.notify();
                },
            ),
        ];
        let kept = self.kept_summary(cx);
        if !kept.is_empty() {
            summary.update(cx, |summary, cx| summary.set_value(&kept, window, cx));
        }
        Composer {
            review: !detail.can_comment(),
            comment,
            summary,
            verdict,
            verdicts: verdicts.iter().map(|(verdict, _)| *verdict).collect(),
            select,
            posting: None,
            submitting: false,
            _changes: changes,
        }
    }

    fn open_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(detail) = self.detail.value.clone() else {
            return;
        };
        if self.comments.composer.is_none() {
            self.comments.composer = Some(self.build_composer(&detail, window, cx));
        }
        self.comments.composer_open = true;
        if let Some(composer) = &mut self.comments.composer {
            // A review that was started is what the reader comes back to.
            let started = !composer.summary.read(cx).value(cx).trim().is_empty();
            composer.review = !detail.can_comment() || (started && !composer.verdicts.is_empty());
            let text = if composer.review {
                composer.summary.clone()
            } else {
                composer.comment.clone()
            };
            text.update(cx, |text, cx| text.focus(window, cx));
        }
        cx.notify();
    }

    /// Opens the composer where a review is written.
    pub(in crate::screens::pull_requests) fn open_review(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_composer(window, cx);
        if let Some(composer) = &mut self.comments.composer {
            composer.review = true;
            let summary = composer.summary.clone();
            summary.update(cx, |text, cx| text.focus(window, cx));
        }
    }

    fn post_comment(&mut self, then: &'static str, cx: &mut Context<Self>) {
        let (Some(composer), Some(reference)) = (&mut self.comments.composer, &self.reference)
        else {
            return;
        };
        let body = composer.comment.read(cx).value(cx).trim().to_owned();
        if body.is_empty() || composer.posting.is_some() || self.actions.pending.is_some() {
            return;
        }
        composer.posting = Some(then);
        composer
            .comment
            .update(cx, |text, cx| text.set_disabled(true, cx));
        if then != "comment" {
            self.actions.pending = Some(then);
        }
        let payload = reference.with(json!({ "body": body }));
        live::call(
            cx,
            "pullRequests.comment",
            payload,
            move |this, result, cx| {
                let posted = result.is_ok();
                if let Some(composer) = &mut this.comments.composer {
                    composer.posting = None;
                    composer
                        .comment
                        .update(cx, |text, cx| text.set_disabled(false, cx));
                }
                if !posted {
                    if then != "comment" {
                        this.actions.pending = None;
                    }
                    this.toast(ToastType::Error, copy::COMMENT_NOT_POSTED, None, cx);
                    return;
                }
                this.comments.composer_open = false;
                this.comments.clear_comment = true;
                if then == "comment" {
                    this.load(cx);
                } else {
                    this.finish_action(then, json!({}), cx);
                    // The comment is there even if the host refuses the rest.
                    this.load_activity(cx);
                }
                cx.notify();
            },
        );
        cx.notify();
    }

    pub(in crate::screens::pull_requests) fn submit_review(&mut self, cx: &mut Context<Self>) {
        // What a chat added or another view is sending is only in the file.
        self.edit_pending(cx, |_| {});
        let (Some(composer), Some(reference)) = (&mut self.comments.composer, &self.reference)
        else {
            return;
        };
        let verdict = composer.verdict;
        let provider = self.detail.value.as_ref().map_or("", |it| &it.provider);
        let waiting = |comment: &&PendingComment| comment.progress == Progress::Waiting;
        let comments: Vec<_> = self.code.pending.iter().filter(waiting).collect();
        let body = composer.summary.read(cx).value(cx);
        if composer.submitting || !can_submit(verdict, provider, &body, comments.len()) {
            return;
        }
        let key = review_key(reference);
        composer.submitting = true;
        composer
            .summary
            .update(cx, |text, cx| text.set_disabled(true, cx));
        let sent: Vec<u64> = comments.iter().map(|comment| comment.id).collect();
        let comments: Vec<_> = comments.iter().map(|comment| &comment.payload).collect();
        let mut payload =
            reference.with(json!({ "verdict": verdict, "body": body, "comments": comments }));
        if let Some(head) = &self.shown_head {
            payload["expectedHeadSha"] = json!(head);
        }
        // On their way with the review, so nothing can post one of them a second time.
        self.edit_pending(cx, |comments| {
            for comment in comments {
                if sent.contains(&comment.id) {
                    comment.progress = Progress::Sending;
                }
            }
        });
        sending::send(cx, key, sent.clone(), payload, move |this, result, cx| {
            this.edit_pending(cx, |comments| sending::settle(comments, &sent, &result));
            if let Some(composer) = &mut this.comments.composer {
                composer.submitting = false;
                composer
                    .summary
                    .update(cx, |text, cx| text.set_disabled(false, cx));
            }
            match result {
                Ok(_) => {
                    let title = match verdict {
                        "approve" => copy::REVIEW_APPROVED.replace("{term}", this.term().title()),
                        "request-changes" => copy::CHANGES_REQUESTED.to_owned(),
                        _ => copy::REVIEW_SUBMITTED.to_owned(),
                    };
                    this.comments.composer_open = false;
                    this.comments.clear_summary = true;
                    this.keep_summary("", cx);
                    this.toast(ToastType::Success, title, None, cx);
                }
                Err(error) => {
                    let reason = readable_failure(&error, copy::REVIEW_REFUSED);
                    let title = copy::REVIEW_NOT_SUBMITTED;
                    this.toast(ToastType::Error, title, Some(reason), cx);
                }
            }
            // A refusal usually means new commits, so show what the host has now.
            this.load(cx);
        });
        cx.notify();
    }

    pub(in crate::screens::pull_requests) fn composer(
        &mut self,
        detail: &Detail,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let can_comment = detail.can_comment();
        if !can_comment && detail.verdicts().is_empty() {
            return None;
        }
        // The text can only be emptied with the window at hand.
        let clear_comment = std::mem::take(&mut self.comments.clear_comment);
        let clear_summary = std::mem::take(&mut self.comments.clear_summary);
        if let Some(composer) = &self.comments.composer {
            for (clear, text) in [
                (clear_comment, &composer.comment),
                (clear_summary, &composer.summary),
            ] {
                if clear {
                    text.update(cx, |text, cx| text.set_value("", window, cx));
                }
            }
        }
        let open = self.comments.composer_open;
        let docked = self.tab != Tab::Code;
        let term = detail.term().lower();
        let label = if can_comment {
            copy::COMMENT_ON
        } else {
            copy::REVIEW_OF
        }
        .replace("{term}", term);
        let panel = self
            .comments
            .composer
            .as_ref()
            .filter(|_| open)
            .map(|composer| self.composer_panel(composer, detail, docked, cx));
        if docked {
            let form = panel.unwrap_or_else(|| self.closed_composer(label, can_comment, cx));
            return Some(
                div()
                    .flex_none()
                    .px_3()
                    .pt_2()
                    .pb_3()
                    .child(form)
                    .into_any_element(),
            );
        }
        Some(
            div()
                .absolute()
                .bottom_3()
                .right_4()
                .flex()
                .flex_col()
                .items_end()
                .gap_2()
                .children(panel)
                .when(!open, |corner| {
                    corner.child(
                        IconButton::new(
                            "pull-request-composer",
                            Icon::new(AssetIcon::MessageSquare),
                        )
                        .label(label.clone())
                        .tooltip(label)
                        .variant(ButtonVariant::Glass)
                        .on_click(
                            cx.listener(|this, _, window, cx| this.open_composer(window, cx)),
                        ),
                    )
                })
                .into_any_element(),
        )
    }

    /// Looks like the field it turns into.
    fn closed_composer(
        &self,
        label: String,
        can_comment: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = self.theme.colors;
        let words = if can_comment {
            copy::LEAVE_A_COMMENT.to_owned()
        } else {
            label.clone()
        };
        div()
            .id("pull-request-composer")
            .role(Role::Button)
            .aria_label(label)
            .tab_index(0)
            .flex()
            .items_center()
            .gap_2()
            .min_h(px(40.))
            .px_3()
            .rounded(self.theme.sizes.radius_xl)
            .border_1()
            .border_color(colors.border)
            .bg(colors.popover)
            .text_sm()
            .text_color(colors.muted_foreground)
            .cursor_text()
            .hover(|field| field.border_color(colors.ring))
            .focus_visible(|field| field.border_color(colors.ring))
            .on_click(cx.listener(|this, _, window, cx| this.open_composer(window, cx)))
            .child(
                Icon::new(AssetIcon::MessageSquare)
                    .size(px(14.))
                    .text_color(colors.muted_foreground),
            )
            .child(words)
            .into_any_element()
    }

    fn composer_panel(
        &self,
        composer: &Composer,
        detail: &Detail,
        docked: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = &self.theme.colors;
        let term = detail.term().lower();
        let both = detail.can_comment() && !composer.verdicts.is_empty();
        let mode = |label: &'static str, review: bool, cx: &mut Context<Self>| {
            Button::new(format!("pull-request-composer-{label}"))
                .label(label)
                .size(ButtonSize::Xs)
                .variant(if composer.review == review {
                    ButtonVariant::Secondary
                } else {
                    ButtonVariant::Ghost
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(composer) = &mut this.comments.composer {
                        composer.review = review;
                    }
                    cx.notify();
                }))
        };
        let title = if both {
            div()
                .id("pull-request-composer-mode")
                .aria_label(copy::COMPOSER_MODE)
                .flex()
                .gap_1()
                .child(mode(copy::COMMENT, false, cx))
                .child(mode(copy::REVIEW, true, cx))
                .into_any_element()
        } else {
            let title = if composer.review {
                copy::REVIEW_OF
            } else {
                copy::COMMENT_ON
            };
            title.replace("{term}", term).into_any_element()
        };
        let form = if composer.review {
            self.review_form(composer, cx)
        } else {
            self.comment_form(composer, detail, cx)
        };
        div()
            .id("pull-request-composer-panel")
            .occlude()
            .max_w_full()
            .map(|panel| {
                if docked {
                    panel.w_full()
                } else {
                    panel.w(px(440.)).shadow_lg()
                }
            })
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .text_sm()
            .rounded(self.theme.sizes.radius_xl)
            .border_1()
            .border_color(colors.border)
            .bg(colors.popover)
            .text_color(colors.popover_foreground)
            .on_action(cx.listener(|this, _: &Escape, _, cx| {
                this.comments.composer_open = false;
                cx.notify();
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(title)
                    .child(
                        IconButton::new("pull-request-composer-close", Icon::new(AssetIcon::X))
                            .label(copy::CLOSE_COMPOSER)
                            .size(ButtonSize::IconXs)
                            .variant(ButtonVariant::Ghost)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.comments.composer_open = false;
                                cx.notify();
                            })),
                    ),
            )
            .child(form)
            .into_any_element()
    }

    fn comment_form(
        &self,
        composer: &Composer,
        detail: &Detail,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let empty = composer.comment.read(cx).value(cx).trim().is_empty();
        let locked = composer.posting.is_some() || self.actions.pending.is_some();
        let follow_up = if detail.is_open() && detail.can("close") {
            let label = if composer.posting == Some("close") {
                copy::CLOSING
            } else if self.is_confirming("close-with-comment") {
                copy::CONFIRM_CLOSE
            } else {
                copy::CLOSE_WITH_COMMENT
            };
            Some(
                Button::new("pull-request-close-with-comment")
                    .label(label)
                    .icon(AssetIcon::GitPullRequestClosed)
                    .variant(ButtonVariant::DestructiveOutline)
                    .on_click(cx.listener(|this, _, window, cx| {
                        if this.confirm_or("close-with-comment", window, cx) {
                            this.post_comment("close", cx);
                        }
                    })),
            )
        } else if detail.state == "closed" && detail.can("reopen") {
            Some(
                Button::new("pull-request-reopen-with-comment")
                    .label(if composer.posting == Some("reopen") {
                        copy::REOPENING
                    } else {
                        copy::REOPEN_WITH_COMMENT
                    })
                    .icon(AssetIcon::GitPullRequestArrow)
                    .variant(ButtonVariant::Outline)
                    .on_click(cx.listener(|this, _, _, cx| this.post_comment("reopen", cx))),
            )
        } else {
            None
        };
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(composer.comment.clone())
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .justify_end()
                    .gap_2()
                    .children(follow_up.map(|it| it.size(ButtonSize::Xs).disabled(empty || locked)))
                    .child(
                        Button::new("pull-request-post-comment")
                            .label(if composer.posting == Some("comment") {
                                copy::POSTING
                            } else {
                                copy::COMMENT
                            })
                            .icon(AssetIcon::Send)
                            .size(ButtonSize::Xs)
                            .variant(ButtonVariant::Outline)
                            .disabled(empty || locked)
                            .on_click(
                                cx.listener(|this, _, _, cx| this.post_comment("comment", cx)),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn review_form(&self, composer: &Composer, cx: &mut Context<Self>) -> AnyElement {
        let summary = composer.summary.read(cx).value(cx);
        let provider = self.detail.value.as_ref().map_or("", |it| &it.provider);
        let ready = !composer.submitting
            && can_submit(
                composer.verdict,
                provider,
                &summary,
                self.waiting_comments().count(),
            );
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(composer.summary.clone())
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_end()
                    .gap_2()
                    .when(composer.verdicts.len() > 1, |row| {
                        row.child(
                            div().w(px(170.)).child(
                                Select::new("pull-request-verdict", composer.select.clone())
                                    .size(SelectSize::Sm)
                                    .disabled(composer.submitting)
                                    .aria_label(copy::REVIEW_VERDICT),
                            ),
                        )
                    })
                    .child(
                        Button::new("pull-request-submit-review")
                            .label(if composer.submitting {
                                copy::SUBMITTING
                            } else {
                                copy::SUBMIT_REVIEW
                            })
                            .size(ButtonSize::Xs)
                            .disabled(!ready)
                            .on_click(cx.listener(|this, _, _, cx| this.submit_review(cx))),
                    ),
            )
            .into_any_element()
    }
}
