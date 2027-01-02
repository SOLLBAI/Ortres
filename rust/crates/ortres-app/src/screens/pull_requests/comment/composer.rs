//! Writing a comment, at the end of the summary, and a review of the whole pull request, over the
//! page
//! (`PullRequestComposer.tsx`, `PullRequestCommentForm.tsx`, `PullRequestReviewForm.tsx`).

use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::component::Icon;
use gpui_kit::component::input::Escape;
use gpui_kit::component::select::SelectEvent;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use serde_json::json;

use super::form::CommentForm;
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

/// A comment that is being written.
pub(super) struct Writer {
    text: Entity<MarkdownTextarea>,
    form: Entity<CommentForm>,
    /// What the comment is being posted for.
    posting: Option<&'static str>,
    _changes: [Subscription; 2],
}

pub(super) struct Composer {
    summary: Entity<MarkdownTextarea>,
    verdict: &'static str,
    verdicts: Vec<&'static str>,
    select: Entity<SelectState>,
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
        let completes = self.completes(detail);
        let theme = self.theme.clone();
        let start = TextStart {
            label: copy::REVIEW_SUMMARY.into(),
            placeholder: summary_placeholder(verdict, &detail.provider).into(),
            value: String::new(),
            completes,
        };
        let summary = cx.new(|cx| {
            MarkdownTextarea::new(theme, "pull-request-review-summary", start, window, cx)
        });
        let options = verdicts
            .iter()
            .map(|(verdict, label)| SelectOption::new(*verdict, *label))
            .collect();
        let select = select_state(options, Some(0), window, cx);
        let provider = detail.provider.clone();
        let changes = vec![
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
            summary,
            verdict,
            verdicts: verdicts.iter().map(|(verdict, _)| *verdict).collect(),
            select,
            submitting: false,
            _changes: changes,
        }
    }

    /// The box under the last comment. Made, and emptied once its comment is sent, with the window
    /// at hand.
    pub(in crate::screens::pull_requests) fn prepare_writer(
        &mut self,
        detail: &Detail,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !detail.can_comment() {
            return;
        }
        if self.comments.writer.is_none() {
            self.comments.writer = Some(self.build_writer(detail, window, cx));
        }
        if !std::mem::take(&mut self.comments.clear_comment) {
            return;
        }
        if let Some(writer) = &self.comments.writer {
            writer.text.update(cx, |text, cx| {
                text.set_value("", window, cx);
                text.fit_lines(cx);
            });
            writer.form.update(cx, |form, cx| form.write(cx));
            self.summary_list.state.remeasure();
        }
    }

    fn build_writer(&self, detail: &Detail, window: &mut Window, cx: &mut Context<Self>) -> Writer {
        let start = TextStart {
            label: copy::COMMENT_ON_THIS
                .replace("{term}", detail.term().lower())
                .into(),
            placeholder: copy::LEAVE_A_COMMENT.into(),
            value: self.kept_comment(cx),
            completes: self.completes(detail),
        };
        let theme = self.theme.clone();
        let text =
            cx.new(|cx| MarkdownTextarea::new(theme, "pull-request-comment", start, window, cx));
        let (field, cwd) = (text.clone(), detail.workspace_root.clone());
        let form = cx.new(|cx| CommentForm::new("pull-request-comment-form", field, cwd, cx));
        let changes = [
            cx.subscribe(&text, |this, text, event, cx| match event {
                TextareaChange::Submit => this.post_comment("comment", cx),
                TextareaChange::Edited => {
                    if text.update(cx, |text, cx| text.fit_lines(cx)) {
                        this.summary_list.show_last();
                    }
                    let written = text.read(cx).value(cx);
                    this.keep_comment(&written, cx);
                    cx.notify();
                }
            }),
            cx.observe(&form, |this, _, cx| this.changed(cx)),
        ];
        Writer {
            text,
            form,
            posting: None,
            _changes: changes,
        }
    }

    /// Opens the composer where a review is written.
    pub(in crate::screens::pull_requests) fn open_review(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(detail) = self.detail.value.clone() else {
            return;
        };
        if self.comments.composer.is_none() {
            self.comments.composer = Some(self.build_composer(&detail, window, cx));
        }
        self.comments.composer_open = true;
        if let Some(composer) = &self.comments.composer {
            let summary = composer.summary.clone();
            summary.update(cx, |text, cx| text.focus(window, cx));
        }
        cx.notify();
    }

    fn post_comment(&mut self, then: &'static str, cx: &mut Context<Self>) {
        let (Some(writer), Some(reference)) = (&mut self.comments.writer, &self.reference) else {
            return;
        };
        let body = writer.text.read(cx).value(cx).trim().to_owned();
        if body.is_empty() || writer.posting.is_some() || self.actions.pending.is_some() {
            return;
        }
        writer.posting = Some(then);
        writer
            .text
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
                if let Some(writer) = &mut this.comments.writer {
                    writer.posting = None;
                    writer
                        .text
                        .update(cx, |text, cx| text.set_disabled(false, cx));
                }
                if !posted {
                    if then != "comment" {
                        this.actions.pending = None;
                    }
                    this.toast(ToastType::Error, copy::COMMENT_NOT_POSTED, None, cx);
                    return;
                }
                this.comments.clear_comment = true;
                this.keep_comment("", cx);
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
        if detail.verdicts().is_empty() {
            return None;
        }
        // The text can only be emptied with the window at hand.
        let clear = std::mem::take(&mut self.comments.clear_summary);
        if let Some(composer) = self.comments.composer.as_ref().filter(|_| clear) {
            composer
                .summary
                .update(cx, |text, cx| text.set_value("", window, cx));
        }
        let open = self.comments.composer_open;
        // Under the code it is about; an open one stays when the reader looks at another tab.
        if !open && !matches!(self.tab, Tab::Code | Tab::Guide) {
            return None;
        }
        let label = copy::REVIEW_OF.replace("{term}", detail.term().lower());
        let panel = self
            .comments
            .composer
            .as_ref()
            .filter(|_| open)
            .map(|composer| self.composer_panel(composer, detail, cx));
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
                        .on_click(cx.listener(|this, _, window, cx| this.open_review(window, cx))),
                    )
                })
                .into_any_element(),
        )
    }

    fn composer_panel(
        &self,
        composer: &Composer,
        detail: &Detail,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = &self.theme.colors;
        let title = copy::REVIEW_OF.replace("{term}", detail.term().lower());
        let form = self.review_form(composer, cx);
        div()
            .id("pull-request-composer-panel")
            .occlude()
            .w(px(440.))
            .max_w_full()
            .shadow_lg()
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

    /// The box, and what ends the pull request beside what sends the comment.
    pub(in crate::screens::pull_requests) fn comment_form(
        &self,
        detail: &Detail,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let writer = self.comments.writer.as_ref()?;
        let empty = writer.text.read(cx).value(cx).trim().is_empty();
        let locked = writer.posting.is_some() || self.actions.pending.is_some();
        let follow_up = if detail.is_open() && detail.can("close") {
            Some(("close", AssetIcon::GitPullRequestClosed))
        } else if detail.state == "closed" && detail.can("reopen") {
            Some(("reopen", AssetIcon::GitPullRequestArrow))
        } else {
            None
        };
        let follow_up = follow_up.map(|(action, glyph)| {
            let close = action == "close";
            let label = match (close, writer.posting == Some(action), empty) {
                (true, true, _) => copy::CLOSING,
                (false, true, _) => copy::REOPENING,
                (true, ..) if self.is_confirming("close-from-comment") => copy::CONFIRM_CLOSE,
                (true, _, true) => copy::CLOSE,
                (true, ..) => copy::CLOSE_WITH_COMMENT,
                (false, _, true) => copy::REOPEN,
                (false, ..) => copy::REOPEN_WITH_COMMENT,
            };
            Button::new("pull-request-end-from-comment")
                .label(label.replace("{term}", detail.term().lower()))
                .icon(glyph)
                .size(ButtonSize::Sm)
                .variant(ButtonVariant::Outline)
                .disabled(locked)
                .on_click(cx.listener(move |this, _, window, cx| {
                    if close && !this.confirm_or("close-from-comment", window, cx) {
                        return;
                    }
                    if empty {
                        this.perform(action, json!({}), cx);
                    } else {
                        this.post_comment(action, cx);
                    }
                }))
        });
        let send = Button::new("pull-request-post-comment")
            .label(if writer.posting == Some("comment") {
                copy::POSTING
            } else {
                copy::COMMENT
            })
            .size(ButtonSize::Sm)
            .disabled(empty || locked)
            .on_click(cx.listener(|this, _, _, cx| this.post_comment("comment", cx)));
        Some(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(writer.form.clone())
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .justify_end()
                        .gap_2()
                        .children(follow_up)
                        .child(send),
                )
                .into_any_element(),
        )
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

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;
    use crate::screens::pull_requests::detail::model::Target;
    use crate::screens::pull_requests::detail::summary::Row;
    use crate::screens::pull_requests::detail::tests::{ADDRESS, asked, connect};
    use crate::shell::route::Route;
    use crate::theme::Theme;

    #[gpui_kit::test]
    fn the_box_sends_what_is_written_and_empties(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply_to_gpui_kit(&Theme::light(), cx);
        });
        let (_runtime, server, _) = connect(cx, None);
        let target = Target::from_route(&Route::parse(ADDRESS));
        let (screen, cx) =
            cx.add_window_view(|_, cx| PullRequestScreen::live(Theme::light(), target, cx));
        cx.run_until_parked();
        screen.update_in(cx, |screen, window, cx| {
            assert_eq!(screen.summary_list.rows.last(), Some(&Row::Write));
            let text = screen.comments.writer.as_ref().unwrap().text.clone();
            text.update(cx, |text, cx| text.set_value("Looks good", window, cx));
            screen.post_comment("comment", cx);
        });
        cx.run_until_parked();
        let sent = asked(&server, "pullRequests.comment");
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["body"], "Looks good");
        screen.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        screen.read_with(cx, |screen, cx| {
            let writer = screen.comments.writer.as_ref().unwrap();
            assert_eq!(writer.text.read(cx).value(cx), "");
        });
    }

    #[gpui_kit::test]
    fn a_pull_request_nobody_answered_has_only_the_box(cx: &mut TestAppContext) {
        let (_runtime, _server, screen) = connect(cx, None);
        screen.update(cx, |screen, _| {
            screen.show_recorded_comments(true);
            let rows = &screen.summary_list.rows;
            assert!(!rows.contains(&Row::CommentsHead) && !rows.contains(&Row::Note));
            assert_eq!(rows.last(), Some(&Row::Write));
        });
    }
}
