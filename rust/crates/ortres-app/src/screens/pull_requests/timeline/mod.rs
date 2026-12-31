//! The timeline of a pull request: when it opened, its commits, comments, reviews and end.

pub mod model;
mod strings;

use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use super::comment::strings as comment_copy;
use super::detail::model::{Commit, Detail, counted, login_of, short_sha};
use super::detail::parts::{avatar, diff_stat, hinted, icon, outcome_look, state_look};
use super::detail::{PullRequestScreen, Tab};
use crate::shell::Shell;
use crate::ui::{Button, ButtonSize, ButtonVariant, IconButton};
use model::{Conversation, Row, latest_verdicts, timeline, visible_body};
use strings as copy;

pub const SCREEN_ID: &str = "P4";
pub const IMPLEMENTED: bool = true;

/// The timeline is a tab of the pull request.
pub fn render(shell: &mut Shell, window: &mut Window, cx: &mut Context<Shell>) -> AnyElement {
    super::detail::render(shell, window, cx)
}

/// The rows of a tab and how far it is scrolled. Only rows on screen are drawn.
pub(super) struct TabList<R> {
    pub rows: Vec<R>,
    pub state: ListState,
}

impl<R> Default for TabList<R> {
    fn default() -> Self {
        Self {
            rows: Vec::new(),
            state: ListState::new(0, ListAlignment::Top, px(400.)),
        }
    }
}

impl<R: PartialEq> TabList<R> {
    /// Replaces only the rows that differ, so the reader keeps their place.
    pub fn sync(&mut self, rows: Vec<R>) {
        if self.rows == rows {
            return;
        }
        let same = |pairs: &mut dyn Iterator<Item = (&R, &R)>| {
            pairs.take_while(|(old, new)| old == new).count()
        };
        let head = same(&mut self.rows.iter().zip(&rows));
        let tail = same(
            &mut self.rows[head..]
                .iter()
                .rev()
                .zip(rows[head..].iter().rev()),
        );
        self.state
            .splice(head..self.rows.len() - tail, rows.len() - tail - head);
        self.rows = rows;
    }
}

pub struct Activities {
    pub(super) list: TabList<Row>,
    pub(super) newest_first: bool,
}

impl Default for Activities {
    fn default() -> Self {
        Self {
            list: TabList::default(),
            newest_first: true,
        }
    }
}

impl PullRequestScreen {
    pub(super) fn timeline_tab(&mut self, detail: &Detail, cx: &mut Context<Self>) -> AnyElement {
        let Some(activity) = self.activity.value.clone() else {
            return div()
                .p_4()
                .child(self.activity_missing(detail, cx))
                .into_any_element();
        };
        self.activities.list.sync(timeline(
            detail,
            &activity.commits,
            &self.conversations,
            self.activities.newest_first,
        ));
        list(
            self.activities.list.state.clone(),
            cx.processor(|this: &mut Self, index: usize, _, cx| this.timeline_row(index, cx)),
        )
        .size_full()
        .into_any_element()
    }

    fn timeline_row(&mut self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let (Some(row), Some(detail), Some(activity)) = (
            self.activities.list.rows.get(index).cloned(),
            self.detail.value.clone(),
            self.activity.value.clone(),
        ) else {
            return gpui_kit::Empty.into_any_element();
        };
        let muted = self.theme.colors.muted_foreground;
        let conversations = self.conversations.clone();
        let (marker, body) = match row {
            Row::Opened => self.lifecycle(copy::OPENED_EVENT, "open", &detail.created_at, &detail),
            Row::Merged => {
                let at = detail.merged_at.clone().unwrap_or_default();
                self.lifecycle(copy::MERGED_EVENT, "merged", &at, &detail)
            }
            Row::Closed => {
                let at = detail.closed_at.clone().unwrap_or_default();
                self.lifecycle(copy::CLOSED_EVENT, "closed", &at, &detail)
            }
            Row::Commit(index) => {
                let Some(commit) = activity.commits.get(index) else {
                    return gpui_kit::Empty.into_any_element();
                };
                (
                    self.commit_marker(commit),
                    self.commit_row(commit, detail, cx),
                )
            }
            Row::Comments(members) => {
                let items: Vec<_> = members
                    .iter()
                    .filter_map(|index| conversations.get(*index))
                    .collect();
                let marker = icon(AssetIcon::MessageSquare, 14., muted).into_any_element();
                (marker, self.comment_group(&items, &detail, cx))
            }
            Row::Conversation(index) => {
                let Some(item) = conversations.get(index) else {
                    return gpui_kit::Empty.into_any_element();
                };
                let stale = item.thread.is_none()
                    && !latest_verdicts(&activity.comments, &activity.commits)
                        .iter()
                        .any(|verdict| {
                            !verdict.stale
                                && Some(verdict.outcome) == item.outcome()
                                && login_of(verdict.actor.as_ref())
                                    == login_of(item.root.author.as_ref())
                        });
                let marker = avatar(&self.theme, item.root.author.as_ref(), 24.)
                    .when(stale || item.finished(), |it| it.opacity(0.45))
                    .into_any_element();
                let body = if item.thread.is_some() {
                    self.thread_row(item, &detail, cx)
                } else {
                    self.verdict_row(item, &detail, stale, cx)
                };
                (marker, body)
            }
        };
        let last = index + 1 == self.activities.list.rows.len();
        div()
            .relative()
            .flex()
            .gap_3()
            .px_4()
            .pt(px(if index == 0 { 16. } else { 0. }))
            .pb_5()
            .text_xs()
            .when(!last, |row| {
                row.child(
                    div()
                        .absolute()
                        .left(px(29.))
                        .top(px(if index == 0 { 44. } else { 28. }))
                        .bottom_0()
                        .w(px(1.))
                        .bg(self.theme.colors.border),
                )
            })
            .child(
                div()
                    .flex_none()
                    .size(px(28.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(marker),
            )
            .child(div().flex_1().min_w_0().min_h(px(28.)).child(body))
            .into_any_element()
    }

    fn lifecycle(
        &self,
        event: &str,
        state: &str,
        at: &str,
        detail: &Detail,
    ) -> (AnyElement, AnyElement) {
        let look = state_look(&self.theme, state, false);
        let body = self
            .line()
            .child(
                div()
                    .font_weight(FontWeight::MEDIUM)
                    .child(event.replace("{term}", detail.term().title())),
            )
            .child(self.time(at));
        (
            icon(look.icon, 16., look.color).into_any_element(),
            body.into_any_element(),
        )
    }

    fn line(&self) -> Div {
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .min_h(px(28.))
            .gap_2()
    }

    fn time(&self, at: &str) -> Div {
        div()
            .flex_none()
            .text_color(self.theme.colors.muted_foreground)
            .child(self.ago(at))
    }

    fn commit_marker(&self, commit: &Commit) -> AnyElement {
        if commit.authors.is_empty() {
            let muted = self.theme.colors.muted_foreground;
            return icon(AssetIcon::GitCommitHorizontal, 14., muted).into_any_element();
        }
        avatar(&self.theme, commit.authors.first(), 24.).into_any_element()
    }

    fn commit_row(&self, commit: &Commit, detail: &Detail, cx: &mut Context<Self>) -> AnyElement {
        let headline = if commit.message_headline.is_empty() {
            copy::UNTITLED_COMMIT.to_owned()
        } else {
            commit.message_headline.clone()
        };
        let oid = commit.oid.clone();
        self.line()
            .id(SharedString::from(format!("timeline-commit-{oid}")))
            .flex_nowrap()
            .when(detail.capabilities.diff, |row| {
                row.role(Role::Button)
                    .tab_index(0)
                    .cursor_pointer()
                    .hover(|row| row.text_color(self.theme.colors.foreground))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.select_tab(Tab::Code, cx);
                        this.select_commit(Some(oid.clone()), cx);
                    }))
            })
            .child(div().min_w_0().truncate().child(headline))
            .child(
                div()
                    .flex_none()
                    .font_family(self.theme.typography.code_font_family.clone())
                    .text_color(self.theme.colors.muted_foreground)
                    .child(short_sha(&commit.oid).to_owned()),
            )
            .child(self.time(&commit.committed_date))
            .children(
                commit
                    .additions
                    .zip(commit.deletions)
                    .map(|(additions, deletions)| diff_stat(&self.theme, additions, deletions)),
            )
            .into_any_element()
    }

    /// The row that opens and closes what is under `key`.
    fn fold_button(
        &self,
        key: String,
        label: String,
        open: bool,
        cx: &mut Context<Self>,
    ) -> Button {
        Button::new(key.clone())
            .label(label)
            .icon(if open {
                AssetIcon::ChevronDown
            } else {
                AssetIcon::ChevronRight
            })
            .size(ButtonSize::Xs)
            .variant(ButtonVariant::Ghost)
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_fold(&key, cx)))
    }

    fn comment_group(
        &self,
        items: &[&Conversation],
        detail: &Detail,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(first) = items.first() else {
            return gpui_kit::Empty.into_any_element();
        };
        let mut authors: Vec<_> = items
            .iter()
            .map(|item| login_of(item.root.author.as_ref()))
            .collect();
        authors.sort_unstable();
        authors.dedup();
        let key = format!("timeline-comments:{}", first.id);
        let open = self.is_unfolded(&key, false);
        let label = counted(items.len() as u64, "comment", "comments");
        let shell = div().flex().flex_col().gap_3().child(
            self.line()
                .child(self.fold_button(key, label, open, cx))
                .child(
                    div()
                        .text_color(self.theme.colors.muted_foreground)
                        .child(format!(
                            "{} · {}",
                            counted(authors.len() as u64, "author", "authors"),
                            self.ago(&first.root.created_at)
                        )),
                ),
        );
        if !open {
            return shell.into_any_element();
        }
        let cards: Vec<_> = items
            .iter()
            .flat_map(|item| self.conversation_cards(item, detail, true, cx))
            .collect();
        shell.children(cards).into_any_element()
    }

    fn thread_row(
        &self,
        item: &Conversation,
        detail: &Detail,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted = self.theme.colors.muted_foreground;
        let key = format!("timeline-thread:{}", item.id);
        let open = self.is_unfolded(&key, !item.finished());
        let place = item.thread.as_ref();
        let label = place
            .and_then(model::ThreadPlace::location)
            .unwrap_or_else(|| copy::OVERVIEW.to_owned());
        let replies = item.replies.len() + place.map_or(0, |place| place.more_replies);
        let note = |text: &'static str| div().flex_none().text_color(muted).child(text);
        let shell = div().flex().flex_col().gap_2().child(
            self.line()
                .child(self.fold_button(key, label, open, cx))
                .when(item.resolved(), |row| {
                    row.child(note(comment_copy::RESOLVED))
                })
                .when(item.finished() && !item.resolved(), |row| {
                    row.child(note(comment_copy::REVIEW_DISMISSED))
                })
                .when(place.is_some_and(|place| place.is_outdated), |row| {
                    row.child(note(comment_copy::OUTDATED))
                })
                .when(!open, |row| {
                    let login = login_of(item.root.author.as_ref());
                    let text = if replies > 0 {
                        format!(
                            "· {login} · {}",
                            counted(replies as u64, "reply", "replies")
                        )
                    } else {
                        format!("· {login}")
                    };
                    row.child(div().text_color(muted).child(text))
                })
                .child(self.time(&item.root.created_at)),
        );
        if !open {
            return shell.into_any_element();
        }
        shell
            .children(self.conversation_cards(item, detail, true, cx))
            .into_any_element()
    }

    fn verdict_row(
        &self,
        item: &Conversation,
        detail: &Detail,
        stale: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(outcome) = item.outcome() else {
            return gpui_kit::Empty.into_any_element();
        };
        let look = outcome_look(&self.theme, outcome);
        let muted = self.theme.colors.muted_foreground;
        let color = if stale { muted } else { look.color };
        let hint = if stale {
            copy::EARLIER.replace("{verdict}", look.label)
        } else {
            look.label.to_owned()
        };
        let line = self
            .line()
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(login_of(item.root.author.as_ref()).to_owned()),
            )
            .child(hinted(
                format!("verdict-{}", item.id),
                hint,
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .text_color(color)
                    .child(icon(look.icon, 12., color))
                    .child(look.label.to_lowercase()),
            ))
            .child(self.time(&item.root.created_at))
            .children(item.root.url.clone().map(|url| {
                IconButton::new(
                    format!("verdict-{}-open", item.id),
                    Icon::new(AssetIcon::ExternalLink),
                )
                .label(copy::OPEN_ACTIVITY)
                .tooltip(copy::OPEN_ACTIVITY)
                .size(ButtonSize::IconXs)
                .variant(ButtonVariant::GhostMuted)
                .on_click(move |_, _, cx| cx.open_url(&url))
            }));
        let has_text = visible_body(&item.root.body).is_some();
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(line)
            .when(has_text, |shell| {
                shell.children(self.conversation_cards(item, detail, true, cx))
            })
            .into_any_element()
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
