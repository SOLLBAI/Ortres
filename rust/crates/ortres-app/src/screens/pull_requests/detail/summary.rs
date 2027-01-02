//! The overview: the description and the conversations, and the people and labels of the header
//! (`PullRequestSummaryTab.tsx`).

use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::component::Sizable;
use gpui_kit::component::button::{Button as KitButton, ButtonVariants};
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use ortres_client::pull_request_editing::{settle_description_save, start_description_save};
use serde_json::json;

use super::PullRequestScreen;
use super::model::{Activity, Actor, Detail, Label, counted, login_of, readable_failure};
use super::parts::{avatar, edit_button, outcome_look};
use super::strings as copy;
use crate::live;
use crate::screens::pull_requests::comment::card::{card, long_text};
use crate::screens::pull_requests::comment::editor::EditorStart;
use crate::screens::pull_requests::comment::textarea::TextStart;
use crate::screens::pull_requests::comment::{DESCRIPTION, is_long};
use crate::screens::pull_requests::pickers::PickerKind;
use crate::screens::pull_requests::timeline::model::{
    CommentFilter, Conversation, Outcome, latest_verdicts, visible_body,
};
use crate::theme::Theme;
use crate::ui::{Button, ButtonSize, ButtonVariant, Failed, Skeleton, ToastType};

const PAGE: usize = 10;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Row {
    Description,
    CommentsHead,
    /// What stands where the conversations would.
    Note,
    Older,
    Conversation(String),
    /// Where a comment is written.
    Write,
}

/// How the reader looks at the conversations.
#[derive(Default)]
pub struct View {
    filter: CommentFilter,
    newest_first: bool,
    /// Pages past the first.
    more: usize,
}

/// The conversations on screen, and how many older ones are not.
pub(super) fn page(
    conversations: &[Conversation],
    filter: CommentFilter,
    shown: usize,
    oldest_first: bool,
) -> (Vec<&Conversation>, usize) {
    let passing: Vec<_> = conversations
        .iter()
        .filter(|it| it.passes(filter))
        .collect();
    let hidden = passing.len().saturating_sub(shown);
    let mut recent = passing[hidden..].to_vec();
    if !oldest_first {
        recent.reverse();
    }
    (recent, hidden)
}

/// Everyone asked for a review with the verdict they stand by, then the others who gave one.
pub(super) fn reviewers(
    detail: &Detail,
    activity: Option<&Activity>,
) -> Vec<(Option<Actor>, Option<(Outcome, bool)>)> {
    let requested = activity
        .and_then(|activity| activity.reviewers.as_ref())
        .unwrap_or(&detail.reviewers);
    let mut verdicts = activity
        .map(|activity| latest_verdicts(&activity.comments, &activity.commits))
        .unwrap_or_default();
    let mut people: Vec<_> = requested
        .iter()
        .map(|actor| {
            let index = verdicts.iter().position(|verdict| {
                verdict
                    .actor
                    .as_ref()
                    .is_some_and(|it| it.login.eq_ignore_ascii_case(&actor.login))
            });
            let verdict = index.map(|index| verdicts.remove(index));
            (
                Some(actor.clone()),
                verdict.map(|it| (it.outcome, it.stale)),
            )
        })
        .collect();
    people.extend(
        verdicts
            .into_iter()
            .map(|verdict| (verdict.actor, Some((verdict.outcome, verdict.stale)))),
    );
    people
}

pub(in crate::screens) fn label_chip(theme: &Theme, id: &str, label: &Label) -> AnyElement {
    let colors = &theme.colors;
    let dot = label_color(label.color.as_deref()).unwrap_or(colors.muted_foreground);
    let chip = div()
        .flex()
        .items_center()
        .gap_1()
        .px_2()
        .rounded_full()
        .border_1()
        .border_color(colors.input)
        .text_xs()
        .text_color(colors.foreground)
        .child(div().size(px(8.)).rounded_full().bg(dot))
        .child(label.name.clone());
    let hint = label
        .description
        .clone()
        .filter(|it| !it.is_empty())
        .unwrap_or_else(|| label.name.clone());
    super::parts::hinted(format!("{id}-{}", label.name), hint, chip).into_any_element()
}

/// Hosts send six hex digits; anything else has no colour.
pub(in crate::screens) fn label_color(color: Option<&str>) -> Option<Hsla> {
    let digits = color?.trim_start_matches('#');
    (digits.len() == 6 && digits.bytes().all(|it| it.is_ascii_hexdigit()))
        .then(|| Rgba::try_from(format!("#{digits}").as_str()).ok())
        .flatten()
        .map(Into::into)
}

impl PullRequestScreen {
    pub(super) fn sync_summary(&mut self) {
        let mut rows = vec![Row::Description];
        let view = &self.summary;
        let shown = PAGE * (view.more + 1);
        let (visible, hidden) = page(&self.conversations, view.filter, shown, !view.newest_first);
        let activity = self.activity.value.as_ref();
        let truncated = activity.is_some_and(|it| it.comments_truncated);
        let all_hidden = visible.is_empty() && !self.conversations.is_empty();
        // One comment has no order, and nobody wants a heading over none.
        if self.conversations.len() > 1 || all_hidden {
            rows.push(Row::CommentsHead);
        }
        if activity.is_none() || truncated || all_hidden {
            rows.push(Row::Note);
        }
        let pages = hidden > 0 || view.more > 0;
        if pages && !view.newest_first {
            rows.push(Row::Older);
        }
        rows.extend(visible.iter().map(|it| Row::Conversation(it.id.clone())));
        if pages && view.newest_first {
            rows.push(Row::Older);
        }
        let detail = self.detail.value.as_ref();
        if detail.is_some_and(|detail| detail.can_comment()) {
            rows.push(Row::Write);
        }
        self.summary_list.sync(rows);
    }

    pub(super) fn summary_tab(&mut self, cx: &mut Context<Self>) -> AnyElement {
        self.sync_summary();
        list(
            self.summary_list.state.clone(),
            cx.processor(|this: &mut Self, index: usize, _, cx| this.summary_row(index, cx)),
        )
        .size_full()
        .into_any_element()
    }

    fn summary_row(&mut self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let (Some(row), Some(detail)) = (
            self.summary_list.rows.get(index).cloned(),
            self.detail.value.clone(),
        ) else {
            return gpui_kit::Empty.into_any_element();
        };
        let content = match row {
            Row::Description => self.description_section(&detail, cx),
            Row::CommentsHead => self.comments_head(cx),
            Row::Note => self.comments_note(&detail, cx),
            Row::Older => self.older(cx),
            Row::Write => self
                .comment_form(&detail, cx)
                .unwrap_or_else(|| gpui_kit::Empty.into_any_element()),
            Row::Conversation(id) => {
                let conversations = self.conversations.clone();
                match conversations.iter().find(|it| it.id == id) {
                    Some(item) => self.conversation(item, &detail, cx),
                    None => gpui_kit::Empty.into_any_element(),
                }
            }
        };
        let last = index + 1 == self.summary_list.rows.len();
        let gap = match self.summary_list.rows.get(index) {
            Some(Row::CommentsHead) => 4.,
            _ => 16.,
        };
        div()
            .w_full()
            .px_4()
            .pt(px(gap))
            .when(last, |row| row.pb_6())
            .child(content)
            .into_any_element()
    }

    /// The labels, and who reviews it.
    pub(super) fn people(&self, detail: &Detail, cx: &mut Context<Self>) -> Div {
        let capable = &detail.capabilities;
        let people = reviewers(detail, self.activity.value.as_deref());
        let asks = capable.reviewers.request && capable.reviewers.list_candidates;
        // More than two are only their pictures.
        let named = people.len() <= 2;
        let faces = people.iter().enumerate().map(|(index, (actor, verdict))| {
            let id = format!("pull-request-reviewer-{index}");
            let face = self.reviewer(id, actor.as_ref(), *verdict);
            if !named {
                return face;
            }
            let login = login_of(actor.as_ref()).to_owned();
            let says = verdict.map(|(outcome, _)| outcome_look(&self.theme, outcome).label);
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .child(face)
                .child(match says {
                    Some(says) => format!("{login} · {says}"),
                    None => login,
                })
                .into_any_element()
        });
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .min_h(px(24.))
            .text_sm()
            .text_color(self.theme.colors.muted_foreground)
            .children(
                detail
                    .labels
                    .iter()
                    .map(|label| label_chip(&self.theme, "pull-request-label", label)),
            )
            .children(
                capable
                    .labels
                    .then(|| self.picker(PickerKind::Labels, detail, cx)),
            )
            .when(asks || !people.is_empty(), |row| {
                row.child(copy::REVIEWERS).children(faces)
            })
            .children(asks.then(|| self.picker(PickerKind::Reviewers, detail, cx)))
    }

    /// What the reader just saved, until the host says it back.
    fn description_text(&self, detail: &Detail) -> String {
        self.description
            .as_ref()
            .and_then(|draft| draft.body.clone())
            .unwrap_or_else(|| detail.body.clone())
    }

    fn description_section(&self, detail: &Detail, cx: &mut Context<Self>) -> AnyElement {
        const ID: &str = "pull-request-description";
        let editor = self.editor(DESCRIPTION);
        let colors = self.theme.colors;
        let author = detail.author.as_ref();
        let head = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .text_sm()
            .text_color(colors.muted_foreground)
            .child(avatar(&self.theme, author, 20.))
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(colors.foreground)
                    .child(login_of(author).to_owned()),
            )
            .child(format!("{} {}", copy::OPENED, self.ago(&detail.created_at)));
        let mut tools = Vec::new();
        if detail.can_edit() && editor.is_none() {
            tools.push(
                edit_button(
                    "pull-request-edit-description",
                    copy::EDIT_DESCRIPTION,
                    ID,
                    cx.listener(|this, _, window, cx| this.edit_description(window, cx)),
                )
                .into_any_element(),
            );
        }
        let open = editor.is_some() || self.is_unfolded(DESCRIPTION, true);
        let mut body = match editor {
            Some(editor) => vec![div().p_3().child(editor).into_any_element()],
            None => {
                let text = self.description_text(detail);
                let text = visible_body(&text).unwrap_or(copy::NO_DESCRIPTION);
                let key = "description:more";
                let more =
                    is_long(text).then(|| (self.is_unfolded(key, false), self.toggle(key, cx)));
                long_text(
                    &self.theme,
                    ID,
                    self.markdown(ID.to_owned(), text, detail),
                    more,
                )
            }
        };
        let reactions = self
            .activity
            .value
            .as_ref()
            .map(|it| it.reactions.clone())
            .unwrap_or_default();
        body.extend(
            self.reaction_bar("", &reactions, detail.capabilities.reactions, cx)
                .map(|bar| div().px_4().py_3().child(bar).into_any_element()),
        );
        let fold = Some((open, self.toggle(DESCRIPTION, cx)));
        card(&self.theme, ID, fold, head, tools, body)
    }

    fn edit_description(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(detail) = self.detail.value.clone() else {
            return;
        };
        let term = detail.term();
        let start = EditorStart {
            text: TextStart {
                label: copy::DESCRIPTION_LABEL
                    .replace("{term}", term.title())
                    .into(),
                placeholder: copy::DESCRIBE.replace("{term}", term.lower()).into(),
                value: self.description_text(&detail),
                completes: self.completes(&detail),
            },
            cwd: detail.workspace_root.clone(),
            allow_empty: true,
        };
        self.open_editor(DESCRIPTION, start, window, cx, |this, body, cx| {
            let (Some(detail), Some(reference)) = (&this.detail.value, &this.reference) else {
                return;
            };
            this.description = Some(start_description_save(
                this.description.as_ref(),
                &detail.url,
                detail.observed_at,
                &body,
            ));
            let key = detail.url.clone();
            let payload = reference.with(json!({ "body": body }));
            live::call(
                cx,
                "pullRequests.update",
                payload,
                move |this, result, cx| {
                    this.description =
                        settle_description_save(this.description.as_ref(), &key, result.is_ok());
                    match result {
                        Ok(_) => {
                            this.close_editor(DESCRIPTION, cx);
                            this.load(cx);
                        }
                        Err(error) => {
                            // What was written stays, to try again.
                            this.set_editor_saving(DESCRIPTION, false, cx);
                            let reason = readable_failure(&error, "");
                            let reason = Some(reason).filter(|it| !it.is_empty());
                            this.toast(ToastType::Error, copy::DESCRIPTION_NOT_SAVED, reason, cx);
                        }
                    }
                },
            );
        });
    }

    fn comments_head(&self, cx: &mut Context<Self>) -> AnyElement {
        let filter = self.summary.filter;
        let total: usize = self
            .conversations
            .iter()
            .map(|it| it.members().count())
            .sum();
        let passing: usize = self
            .conversations
            .iter()
            .filter(|it| it.passes(filter))
            .map(|it| it.members().count())
            .sum();
        let screen = cx.entity().downgrade();
        let filter_menu = KitButton::new("pull-request-filter-comments")
            .ghost()
            .xsmall()
            .icon(AssetIcon::ListFilter)
            .label(if total > passing {
                format!("{} hidden", total - passing)
            } else {
                copy::FILTER.to_owned()
            })
            .accessibility_label(copy::FILTER_COMMENTS)
            .dropdown_menu(move |menu, _, _| {
                let choice = |label: &'static str, on: bool, change: fn(&mut CommentFilter)| {
                    let screen = screen.clone();
                    PopupMenuItem::new(label)
                        .checked(on)
                        .on_click(move |_, _, cx| {
                            let _ = screen.update(cx, |this, cx| {
                                change(&mut this.summary.filter);
                                this.changed(cx);
                            });
                        })
                };
                menu.label(copy::SHOW)
                    .item(choice(copy::BOT_COMMENTS, filter.bots, |it| {
                        it.bots = !it.bots;
                    }))
                    .item(choice(copy::RESOLVED_OR_DISMISSED, filter.resolved, |it| {
                        it.resolved = !it.resolved;
                    }))
            });
        let oldest = !self.summary.newest_first;
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_end()
            .pt_2()
            .when(total > 0, |head| {
                head.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(filter_menu)
                        .child(
                            Button::new("pull-request-comment-order")
                                .label(if oldest {
                                    copy::OLDEST_FIRST
                                } else {
                                    copy::NEWEST_FIRST
                                })
                                .icon(AssetIcon::ArrowDownUp)
                                .aria_label(if oldest {
                                    copy::SHOW_NEWEST_COMMENTS
                                } else {
                                    copy::SHOW_OLDEST_COMMENTS
                                })
                                .size(ButtonSize::Xs)
                                .variant(ButtonVariant::Ghost)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.summary.newest_first = !this.summary.newest_first;
                                    this.changed(cx);
                                })),
                        ),
                )
            })
            .into_any_element()
    }

    /// Loading, or why there is no activity to show.
    pub(in crate::screens::pull_requests) fn activity_missing(
        &self,
        detail: &Detail,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match &self.activity.error {
            Some(error) if !self.activity.pending => Failed::new(
                "pull-request-activity-failed",
                copy::ACTIVITY_NOT_LOADED.replace("{term}", detail.term().lower()),
            )
            .description(readable_failure(error, ""))
            .retry_label(copy::RETRY)
            .on_retry(cx.listener(|this, _, _, cx| {
                this.load_activity(cx);
                cx.notify();
            }))
            .into_any_element(),
            _ => div()
                .id("pull-request-activity-loading")
                .aria_label(copy::LOADING)
                .flex()
                .flex_col()
                .gap_3()
                .child(Skeleton::new("activity-loading-1").size(px(480.), px(48.)))
                .child(Skeleton::new("activity-loading-2").size(px(480.), px(48.)))
                .into_any_element(),
        }
    }

    fn comments_note(&self, detail: &Detail, cx: &mut Context<Self>) -> AnyElement {
        let Some(activity) = &self.activity.value else {
            return self.activity_missing(detail, cx);
        };
        let loaded: usize = self
            .conversations
            .iter()
            .map(|it| it.members().count())
            .sum();
        let filtered = self
            .conversations
            .iter()
            .all(|it| !it.passes(self.summary.filter));
        let mut notes = Vec::new();
        if activity.comments_truncated {
            let text = if loaded == 1 {
                copy::PARTIALLY_LOADED_ONE
            } else {
                copy::PARTIALLY_LOADED
            };
            notes.push(text.replace("{count}", &loaded.to_string()));
        }
        if loaded == 1 && filtered {
            notes.push(copy::ONLY_COMMENT_HIDDEN.to_owned());
        } else if loaded > 1 && filtered {
            notes.push(copy::ALL_COMMENTS_HIDDEN.replace("{count}", &loaded.to_string()));
        }
        div()
            .px_3()
            .flex()
            .flex_col()
            .gap_2()
            .text_xs()
            .text_color(self.theme.colors.muted_foreground)
            .children(notes.into_iter().map(|note| div().child(note)))
            .into_any_element()
    }

    fn older(&self, cx: &mut Context<Self>) -> AnyElement {
        let view = &self.summary;
        let shown = PAGE * (view.more + 1);
        let (_, hidden) = page(&self.conversations, view.filter, shown, !view.newest_first);
        let label = if hidden > 0 {
            let next = counted(
                hidden.min(PAGE) as u64,
                "older conversation",
                "older conversations",
            );
            format!("Show {next} ({hidden} hidden)")
        } else {
            copy::SHOW_ONLY_RECENT.replace("{count}", &PAGE.to_string())
        };
        div()
            .flex()
            .child(
                Button::new("pull-request-older-conversations")
                    .label(label)
                    .size(ButtonSize::Xs)
                    .variant(ButtonVariant::Outline)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.summary.more = if hidden > 0 { this.summary.more + 1 } else { 0 };
                        this.changed(cx);
                    })),
            )
            .into_any_element()
    }
}
