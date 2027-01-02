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
use crate::ui::{ButtonSize, ButtonVariant, IconButton};
use model::{Conversation, Row, latest_verdicts, timeline, visible_body};
use strings as copy;

pub const SCREEN_ID: &str = "P4";
pub const IMPLEMENTED: bool = true;

/// The timeline is a tab of the pull request.
pub fn render(shell: &mut Shell, window: &mut Window, cx: &mut Context<Shell>) -> AnyElement {
    super::detail::render(shell, window, cx)
}

/// The rows of a tab and how far it is scrolled. Only rows on screen are drawn.
pub(in crate::screens) struct TabList<R> {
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

    /// The last row grew while it was written in, and stays in view.
    pub fn show_last(&self) {
        self.state.remeasure();
        self.state
            .scroll_to_reveal_item(self.rows.len().saturating_sub(1));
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
        .min_h(crate::ui::LEAST_LIST_HEIGHT)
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
                    self.commit_row(commit, &detail, cx),
                )
            }
            Row::Comments(members) => {
                let items: Vec<_> = members
                    .iter()
                    .filter_map(|index| conversations.get(*index))
                    .collect();
                let actor = items.iter().find_map(|item| item.root.author.as_ref());
                let open = items
                    .first()
                    .is_some_and(|first| self.is_unfolded(&group_key(first), false));
                let marker = match actor {
                    Some(actor) => avatar(&self.theme, Some(actor), 28.)
                        .when(!open, |it| it.opacity(0.45))
                        .into_any_element(),
                    None => icon(AssetIcon::MessageSquare, 14., muted).into_any_element(),
                };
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
                let folded =
                    item.thread.is_some() && !self.is_unfolded(&thread_key(item), !item.finished());
                let marker = avatar(&self.theme, item.root.author.as_ref(), 28.)
                    .when(folded, |it| it.opacity(0.45))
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
        let top = if index == 0 { 20. } else { 0. };
        let row = div()
            .relative()
            .flex()
            .gap_4()
            .w_full()
            .max_w(px(768.))
            .pt(px(top))
            .pb_5()
            .text_xs()
            .when(!last, |row| {
                row.child(
                    div()
                        .absolute()
                        .left(px(15.))
                        .top(px(top + 36.))
                        .bottom_0()
                        .w(px(1.))
                        .bg(self.theme.colors.border),
                )
            })
            .child(
                div()
                    .flex_none()
                    .size(px(32.))
                    .mt(px(4.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(marker),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .justify_center()
                    .flex_1()
                    .min_w_0()
                    .min_h(px(40.))
                    .child(body),
            );
        div()
            .w_full()
            .flex()
            .justify_center()
            .px_4()
            .child(row)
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
        let actor = match state {
            "open" => detail.author.as_ref(),
            _ => None,
        };
        let body = div()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .children(actor.map(|actor| actor.login.clone()))
                    .child(event.replace("{term}", detail.term().title())),
            )
            .child(self.time(at));
        (
            icon(look.icon, 14., self.theme.colors.muted_foreground).into_any_element(),
            body.into_any_element(),
        )
    }

    /// The small second line under a row's title.
    fn meta(&self) -> Div {
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .text_size(self.theme.typography.text_2xs)
            .text_color(self.theme.colors.muted_foreground)
    }

    fn time(&self, at: &str) -> Div {
        self.meta().child(self.ago(at))
    }

    fn commit_marker(&self, commit: &Commit) -> AnyElement {
        if commit.authors.is_empty() {
            let muted = self.theme.colors.muted_foreground;
            return icon(AssetIcon::GitCommitHorizontal, 14., muted).into_any_element();
        }
        avatar(&self.theme, commit.authors.first(), 28.).into_any_element()
    }

    fn commit_row(&self, commit: &Commit, detail: &Detail, cx: &mut Context<Self>) -> AnyElement {
        let headline = if commit.message_headline.is_empty() {
            copy::UNTITLED_COMMIT.to_owned()
        } else {
            commit.message_headline.clone()
        };
        let oid = commit.oid.clone();
        let colors = &self.theme.colors;
        div()
            .id(SharedString::from(format!("timeline-commit-{oid}")))
            .flex()
            .items_center()
            .gap(px(10.))
            .when(detail.capabilities.diff, |row| {
                row.role(Role::Button)
                    .aria_label(copy::VIEW_COMMIT.replace("{sha}", &oid))
                    .tab_index(0)
                    .cursor_pointer()
                    .hover(|row| row.text_color(colors.primary))
                    .focus_visible(|row| row.text_color(colors.primary))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.select_tab(Tab::Code, cx);
                        this.select_commit(Some(oid.clone()), cx);
                    }))
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(headline),
                    )
                    .child(
                        self.meta()
                            .text_size(self.theme.typography.text_3xs)
                            .child(
                                div()
                                    .font_family(self.theme.typography.code_font_family.clone())
                                    .child(short_sha(&commit.oid).to_owned()),
                            )
                            .child(self.ago(&commit.committed_date)),
                    ),
            )
            .children(
                commit
                    .additions
                    .zip(commit.deletions)
                    .map(|(additions, deletions)| {
                        diff_stat(&self.theme, additions, deletions)
                            .text_size(self.theme.typography.text_3xs)
                    }),
            )
            .into_any_element()
    }

    /// The line that opens and closes what is under `key`.
    fn fold_row(
        &self,
        key: String,
        name: String,
        open: bool,
        content: AnyElement,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let colors = &self.theme.colors;
        div()
            .id(SharedString::from(key.clone()))
            .role(Role::Button)
            .aria_label(name)
            .aria_expanded(open)
            .tab_index(0)
            .flex()
            .items_center()
            .gap_2()
            .py_2()
            .cursor_pointer()
            .hover(|row| row.text_color(colors.foreground).opacity(1.))
            .focus_visible(|row| row.text_color(colors.foreground))
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_fold(&key, cx)))
            .child(content)
            .child(icon(
                if open {
                    AssetIcon::ChevronUp
                } else {
                    AssetIcon::ChevronDown
                },
                14.,
                colors.muted_foreground,
            ))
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
        let key = group_key(first);
        let open = self.is_unfolded(&key, false);
        let label = counted(items.len() as u64, "comment", "comments");
        let content = div()
            .flex_1()
            .min_w_0()
            .child(div().font_weight(FontWeight::SEMIBOLD).child(label.clone()))
            .child(
                div()
                    .truncate()
                    .text_size(self.theme.typography.text_3xs)
                    .text_color(self.theme.colors.muted_foreground)
                    .child(format!(
                        "{} · {}",
                        counted(authors.len() as u64, "author", "authors"),
                        self.ago(&first.root.created_at)
                    )),
            );
        let head = self
            .fold_row(key, label, open, content.into_any_element(), cx)
            .when(!open, |head| {
                head.opacity(0.55)
                    .text_color(self.theme.colors.muted_foreground)
            });
        let shell = div().flex().flex_col().child(head);
        if !open {
            return shell.into_any_element();
        }
        let cards: Vec<_> = items
            .iter()
            .flat_map(|item| self.conversation_cards(item, detail, false, cx))
            .collect();
        shell.children(cards).into_any_element()
    }

    fn thread_row(
        &self,
        item: &Conversation,
        detail: &Detail,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = &self.theme.colors;
        let muted = colors.muted_foreground;
        let key = thread_key(item);
        let open = self.is_unfolded(&key, !item.finished());
        let place = item.thread.as_ref();
        let location = place.and_then(model::ThreadPlace::location);
        let label = location
            .clone()
            .unwrap_or_else(|| copy::OVERVIEW.to_owned());
        let replies = item.replies.len() + place.map_or(0, |place| place.more_replies);
        let note = |text: &'static str| {
            div()
                .flex_none()
                .font_weight(FontWeight::MEDIUM)
                .child(text)
        };
        let content = div()
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap_2()
            .when(location.is_some(), |row| {
                row.child(icon(AssetIcon::FileCode, 12., muted))
            })
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .when(location.is_some(), |name| {
                        name.font_family(self.theme.typography.code_font_family.clone())
                    })
                    .child(label.clone()),
            )
            .when(item.resolved(), |row| {
                row.child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap_1()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(colors.success_foreground)
                        .child(icon(AssetIcon::CircleCheck, 12., colors.success_foreground))
                        .child(comment_copy::RESOLVED),
                )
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
                row.child(div().flex_none().child(text))
            });
        let head = self
            .fold_row(key, label, open, content.into_any_element(), cx)
            .px_2()
            .text_size(self.theme.typography.text_2xs)
            .text_color(muted);
        let shell = div().flex().flex_col().child(head);
        if !open {
            return shell.into_any_element();
        }
        shell
            .children(self.conversation_cards(item, detail, false, cx))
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
        let name = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(login_of(item.root.author.as_ref()).to_owned()),
            )
            .child(hinted(
                format!("verdict-{}", item.id),
                hint,
                div()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(color)
                    .when(stale, |label| label.opacity(0.7))
                    .child(look.label.to_lowercase()),
            ));
        let line = div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(name)
                    .child(self.time(&item.root.created_at)),
            )
            .children(self.reaction_bar(
                &item.root.id,
                &item.root.reactions,
                detail.can_react(&item.root),
                cx,
            ))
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
        let text = visible_body(&item.root.body).map(|body| {
            div()
                .text_sm()
                .child(self.markdown(format!("verdict-{}", item.root.id), body, detail))
        });
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(line)
            .children(text)
            .into_any_element()
    }
}

fn group_key(first: &Conversation) -> String {
    format!("timeline-comments:{}", first.id)
}

fn thread_key(item: &Conversation) -> String {
    format!("timeline-thread:{}", item.id)
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
