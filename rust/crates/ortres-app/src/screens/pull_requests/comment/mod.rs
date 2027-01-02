//! Comments of a pull request: their cards, editing them, reactions, resolving a thread, and
//! the composer that writes a comment or a review.

pub(in crate::screens) mod card;
mod completion;
mod composer;
pub mod editor;
pub mod form;
mod format;
pub(in crate::screens) mod reactions;
pub mod strings;
pub mod textarea;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use ortres_client::pull_request_editing::can_resolve_pull_request_thread;
use serde_json::json;

use super::detail::model::{
    Comment, Detail, author_profile_url, counted, login_of, readable_failure,
};
use super::detail::parts::{avatar, edit_button, hinted, icon, outcome_look, text_link};
use super::detail::{PullRequestScreen, Tab};
use super::timeline::model::{Conversation, Outcome, ThreadPlace, review_outcome, visible_body};
use crate::live;
use crate::shell::Shell;
use crate::ui::markdown::{MarkdownOptions, markdown_view};
use crate::ui::{Button, ButtonSize, ButtonVariant, IconButton, ToastType};
use card::{Toggle, card, long_text};
use completion::Completes;
use composer::{Composer, Writer};
use editor::{EditorEvent, EditorStart, MarkdownEditor};
use reactions::PendingReaction;
use strings as copy;
use textarea::TextStart;

pub const SCREEN_ID: &str = "P6";
pub const IMPLEMENTED: bool = true;

/// Comments are written on the page of the pull request.
pub fn render(shell: &mut Shell, window: &mut Window, cx: &mut Context<Shell>) -> AnyElement {
    super::detail::render(shell, window, cx)
}

struct EditorSlot {
    editor: Entity<MarkdownEditor>,
    _events: Subscription,
}

#[derive(Default)]
pub struct Comments {
    /// Open editors by comment id; the description has its own key.
    editors: HashMap<String, EditorSlot>,
    reactions: Vec<PendingReaction>,
    /// Threads whose resolution is on its way.
    resolving: HashSet<String>,
    writer: Option<Writer>,
    /// The review, over the page while it is open.
    composer: Option<Composer>,
    composer_open: bool,
    /// Sent, so the next draw empties it.
    clear_comment: bool,
    clear_summary: bool,
}

impl Comments {
    /// A new read of the host has every reaction it answered for.
    pub(super) fn settle_reactions(&mut self) {
        self.reactions.retain(|reaction| reaction.sending);
    }
}

pub(super) const DESCRIPTION: &str = "description";

fn reply_key(thread: &str) -> String {
    format!("reply:{thread}")
}

/// Bodies longer than about 240 px start folded.
const FOLDED_LINES: usize = 12;
const LINE_CHARS: usize = 100;

pub(in crate::screens) fn is_long(body: &str) -> bool {
    body.lines()
        .map(|line| line.chars().count() / LINE_CHARS + 1)
        .sum::<usize>()
        > FOLDED_LINES
}

/// `COMMENTED` as `Commented`, `needs_work` as `Needs work`.
pub(super) fn review_state_label(state: &str) -> String {
    match state.trim().to_lowercase().as_str() {
        "commented" => copy::COMMENTED_STATE.to_owned(),
        "pending" => copy::PENDING_STATE.to_owned(),
        other => {
            let words = other.replace('_', " ");
            let mut letters = words.chars();
            letters.next().map_or_else(String::new, |first| {
                first.to_uppercase().chain(letters).collect()
            })
        }
    }
}

/// Where a card stands.
#[derive(Clone, Copy, Default)]
pub(super) struct Card<'a> {
    /// The thread it opens, with its id.
    pub thread: Option<(&'a str, &'a ThreadPlace)>,
    pub reply: bool,
    /// In a frame that folds, as on the overview; the timeline draws its own rail.
    pub framed: bool,
}

impl PullRequestScreen {
    pub(super) fn completes(&self, detail: &Detail) -> Option<Completes> {
        let capabilities = &detail.capabilities;
        (capabilities.mentions || !capabilities.reference_sigils.is_empty()).then(|| Completes {
            project_id: self
                .reference
                .as_ref()
                .map(|reference| reference.project_id.clone())
                .unwrap_or_default(),
            mentions: capabilities.mentions,
            sigils: capabilities.reference_sigils.clone(),
        })
    }

    pub(super) fn markdown(
        &self,
        id: String,
        body: &str,
        detail: &Detail,
    ) -> impl IntoElement + use<> {
        markdown_view(
            SharedString::from(id),
            body.to_owned(),
            MarkdownOptions {
                cwd: Some(detail.workspace_root.clone()),
                ..MarkdownOptions::default()
            },
        )
    }

    /// Opens the editor of `key`, unless it is open; `save` takes what was written.
    pub(super) fn open_editor(
        &mut self,
        key: &str,
        start: EditorStart,
        window: &mut Window,
        cx: &mut Context<Self>,
        save: impl Fn(&mut Self, String, &mut Context<Self>) + 'static,
    ) {
        if self.comments.editors.contains_key(key) {
            return;
        }
        let theme = self.theme.clone();
        let editor =
            cx.new(|cx| MarkdownEditor::new(theme, format!("edit-{key}"), start, window, cx));
        let owned = key.to_owned();
        let events = cx.subscribe(&editor, move |this, _, event, cx| match event {
            EditorEvent::Save(body) => {
                this.set_editor_saving(&owned, true, cx);
                save(this, body.clone(), cx);
            }
            EditorEvent::Cancel => this.close_editor(&owned, cx),
        });
        self.comments.editors.insert(
            key.to_owned(),
            EditorSlot {
                editor,
                _events: events,
            },
        );
        self.changed(cx);
    }

    pub(super) fn editor(&self, key: &str) -> Option<Entity<MarkdownEditor>> {
        self.comments.editors.get(key).map(|it| it.editor.clone())
    }

    pub(super) fn close_editor(&mut self, key: &str, cx: &mut Context<Self>) {
        self.comments.editors.remove(key);
        self.changed(cx);
    }

    pub(super) fn set_editor_saving(&mut self, key: &str, saving: bool, cx: &mut Context<Self>) {
        if let Some(editor) = self.editor(key) {
            editor.update(cx, |editor, cx| editor.set_saving(saving, cx));
        }
    }

    fn edit_comment(
        &mut self,
        comment: &Arc<Comment>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(detail) = self.detail.value.clone() else {
            return;
        };
        let start = EditorStart {
            text: TextStart {
                label: copy::EDIT_COMMENT.into(),
                value: comment.body.clone(),
                completes: self.completes(&detail),
                ..TextStart::default()
            },
            cwd: detail.workspace_root.clone(),
            allow_empty: false,
        };
        let (id, kind) = (comment.id.clone(), comment.kind.clone());
        self.open_editor(&comment.id, start, window, cx, move |this, body, cx| {
            let Some(reference) = &this.reference else {
                return;
            };
            let payload = reference.with(json!({ "commentId": id, "kind": kind, "body": body }));
            let id = id.clone();
            live::call(
                cx,
                "pullRequests.updateComment",
                payload,
                move |this, result, cx| {
                    if result.is_ok() {
                        this.close_editor(&id, cx);
                        this.load(cx);
                    } else {
                        // What was written stays, to try again.
                        this.set_editor_saving(&id, false, cx);
                        this.toast(ToastType::Error, copy::COMMENT_NOT_SAVED, None, cx);
                    }
                },
            );
        });
    }

    fn resolve_button(
        &self,
        detail: &Detail,
        id: &str,
        place: &ThreadPlace,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let allowed = detail.capabilities.review.resolve
            && can_resolve_pull_request_thread(
                detail.viewer_permissions.resolve,
                place.can_resolve,
            );
        if !allowed {
            return None;
        }
        let resolved = place.is_resolved;
        let thread = id.to_owned();
        Some(
            Button::new(format!("resolve-{id}"))
                .label(if resolved {
                    copy::UNRESOLVE
                } else {
                    copy::RESOLVE
                })
                .size(ButtonSize::Xs)
                .variant(ButtonVariant::Ghost)
                .loading(self.comments.resolving.contains(id))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.set_resolved(thread.clone(), !resolved, cx);
                }))
                .into_any_element(),
        )
    }

    fn set_resolved(&mut self, thread: String, resolved: bool, cx: &mut Context<Self>) {
        let Some(reference) = &self.reference else {
            return;
        };
        let payload = reference.with(json!({ "threadId": thread, "resolved": resolved }));
        if !self.comments.resolving.insert(thread.clone()) {
            return;
        }
        live::call(
            cx,
            "pullRequests.setThreadResolution",
            payload,
            move |this, result, cx| {
                this.comments.resolving.remove(&thread);
                if result.is_ok() {
                    this.load(cx);
                } else {
                    let title = copy::CONVERSATION_NOT_UPDATED;
                    this.toast(ToastType::Error, title, None, cx);
                }
            },
        );
        cx.notify();
    }

    /// Who wrote it, when, and the verdict it carries.
    fn comment_identity(&self, comment: &Comment, detail: &Detail, card: Card<'_>) -> Div {
        let muted = self.theme.colors.muted_foreground;
        let author = comment.author.as_ref();
        let login = login_of(author).to_owned();
        let name = match author_profile_url(&detail.provider, &login, &detail.url) {
            Some(url) if author.is_some() => text_link(
                format!("author-{}", comment.id),
                login.clone(),
                crate::screens::pull_requests::detail::strings::OPEN_PROFILE
                    .replace("{login}", &login),
                move |_, _, cx| cx.open_url(&url),
            )
            .into_any_element(),
            _ => div().child(login).into_any_element(),
        };
        let name = div()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(self.theme.colors.foreground)
            .child(name);
        let mut row = div()
            .flex()
            .flex_wrap()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap_2();
        row = if card.framed {
            row.text_sm().child(avatar(&self.theme, author, 20.))
        } else {
            row.text_xs()
        };
        row = row.child(name);
        row = row.child(div().text_color(muted).child(if comment.kind == "review" {
            copy::REVIEWED
        } else {
            copy::COMMENTED
        }));
        match review_outcome(comment.review_state.as_deref()) {
            Some(outcome) => {
                let look = outcome_look(&self.theme, outcome);
                row = row.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .text_color(look.color)
                        .child(icon(look.icon, 12., look.color))
                        .child(look.label),
                );
            }
            None => {
                if let Some(state) = &comment.review_state {
                    row = row.child(div().text_color(muted).child(review_state_label(state)));
                }
            }
        }
        row.child(div().text_color(muted).child(self.ago(&comment.created_at)))
    }

    /// Turns the fold `key` around.
    pub(super) fn toggle(&self, key: &str, cx: &mut Context<Self>) -> Toggle {
        let key = key.to_owned();
        Box::new(cx.listener(move |this, _, _, cx| this.toggle_fold(&key, cx)))
    }

    /// What can be done with a comment, its reactions left out.
    fn comment_tools(
        &self,
        comment: &Arc<Comment>,
        detail: &Detail,
        card: Card<'_>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut tools = Vec::new();
        if detail.can_edit_comment(comment) && self.editor(&comment.id).is_none() {
            let edited = Arc::clone(comment);
            tools.push(
                edit_button(
                    &format!("edit-{}-open", comment.id),
                    copy::EDIT_COMMENT,
                    format!("comment-{}", comment.id),
                    cx.listener(move |this, _, window, cx| this.edit_comment(&edited, window, cx)),
                )
                .into_any_element(),
            );
        }
        if let Some((id, place)) = card.thread {
            tools.extend(self.resolve_button(detail, id, place, cx));
        }
        tools
    }

    fn open_on_host(comment: &Comment) -> Option<AnyElement> {
        let url = comment.url.clone()?;
        Some(
            IconButton::new(
                format!("open-{}", comment.id),
                Icon::new(AssetIcon::ExternalLink),
            )
            .label(copy::OPEN_ON_HOST)
            .tooltip(copy::OPEN_ON_HOST)
            .size(ButtonSize::IconXs)
            .variant(ButtonVariant::GhostMuted)
            .on_click(move |_, _, cx| cx.open_url(&url))
            .into_any_element(),
        )
    }

    pub(super) fn comment_card(
        &self,
        comment: &Arc<Comment>,
        detail: &Detail,
        card: Card<'_>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if card.framed {
            return self.framed_comment(comment, detail, card, cx);
        }
        let mut tools = self.comment_tools(comment, detail, card, cx);
        tools.extend(self.reaction_bar(
            &comment.id,
            &comment.reactions,
            detail.can_react(comment),
            cx,
        ));
        tools.extend(Self::open_on_host(comment));
        let body = match self.editor(&comment.id) {
            Some(editor) => Some(div().p_3().child(editor).into_any_element()),
            None => {
                visible_body(&comment.body).map(|body| self.comment_body(comment, body, detail, cx))
            }
        };
        div()
            .group(SharedString::from(format!("comment-{}", comment.id)))
            .w_full()
            .flex()
            .flex_col()
            .py_2()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .child(self.comment_identity(comment, detail, card))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_1()
                            .children(tools),
                    ),
            )
            .children(body)
            .into_any_element()
    }

    fn framed_comment(
        &self,
        comment: &Arc<Comment>,
        detail: &Detail,
        place: Card<'_>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = format!("comment-{}", comment.id);
        let editing = self.editor(&comment.id);
        let written = visible_body(&comment.body);
        let mut tools = self.comment_tools(comment, detail, place, cx);
        tools.extend(Self::open_on_host(comment));
        let reactions = self.reaction_bar(
            &comment.id,
            &comment.reactions,
            detail.can_react(comment),
            cx,
        );
        let head = self.comment_identity(comment, detail, place);
        if editing.is_none() && written.is_none() {
            tools.extend(reactions);
            return card(&self.theme, &id, None, head, tools, Vec::new());
        }
        let key = format!("card:{}", comment.id);
        let open = editing.is_some() || self.is_unfolded(&key, true);
        let mut body = Vec::new();
        if !place.reply {
            body.extend(self.comment_place(comment, place));
        }
        match (editing, written) {
            (Some(editor), _) => body.push(div().p_3().child(editor).into_any_element()),
            (None, written) => {
                let written = written.unwrap_or_default();
                let key = format!("body:{}", comment.id);
                let more = is_long(written)
                    .then(|| (self.is_unfolded(&key, false), self.toggle(&key, cx)));
                let text = self.markdown(id.clone(), written, detail);
                body.extend(long_text(&self.theme, &id, text, more));
            }
        }
        body.extend(reactions.map(|bar| div().px_4().pb_3().child(bar).into_any_element()));
        let fold = Some((open, self.toggle(&key, cx)));
        card(&self.theme, &id, fold, head, tools, body)
    }

    /// The lines of the code a comment is about.
    fn comment_place(&self, comment: &Comment, card: Card<'_>) -> Option<AnyElement> {
        let place = card.thread.map(|(_, place)| place);
        let location = place
            .and_then(ThreadPlace::location)
            .or_else(|| comment.path.clone())?;
        Some(
            div()
                .flex()
                .gap_2()
                .px_4()
                .pt_3()
                .text_xs()
                .text_color(self.theme.colors.muted_foreground)
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .font_family(self.theme.typography.code_font_family.clone())
                        .child(location),
                )
                .when(place.is_some_and(|place| place.is_outdated), |row| {
                    row.child(copy::OUTDATED)
                })
                .into_any_element(),
        )
    }

    fn comment_body(
        &self,
        comment: &Arc<Comment>,
        body: &str,
        detail: &Detail,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let long = is_long(body);
        let key = format!("body:{}", comment.id);
        let unfolded = !long || self.is_unfolded(&key, false);
        div()
            .px_2()
            .pt_3()
            .pb_2()
            .text_sm()
            .child(
                div()
                    .when(!unfolded, |text| text.max_h(px(240.)).overflow_hidden())
                    .child(self.markdown(format!("comment-{}", comment.id), body, detail)),
            )
            .when(long, |shell| {
                shell.child(
                    Button::new(format!("fold-{}", comment.id))
                        .label(if unfolded {
                            copy::SHOW_LESS
                        } else {
                            copy::SHOW_FULL
                        })
                        .size(ButtonSize::Xs)
                        .variant(ButtonVariant::GhostMuted)
                        .on_click(self.toggle(&key, cx)),
                )
            })
            .into_any_element()
    }

    /// The replies the host kept back.
    pub(super) fn more_replies(&self, id: &str, place: &ThreadPlace) -> Option<AnyElement> {
        if !place.has_more {
            return None;
        }
        let label = if place.more_replies > 0 {
            counted(place.more_replies as u64, "more reply", "more replies")
        } else {
            copy::MORE_REPLIES.to_owned()
        };
        Some(
            div()
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .py_1()
                .text_xs()
                .text_color(self.theme.colors.muted_foreground)
                .child(label)
                .children(place.url.clone().map(|url| {
                    Button::new(format!("more-replies-{id}"))
                        .label(copy::VIEW_ON_HOST)
                        .size(ButtonSize::Xs)
                        .variant(ButtonVariant::Link)
                        .on_click(move |_, _, cx| cx.open_url(&url))
                }))
                .into_any_element(),
        )
    }

    fn replies(
        &self,
        item: &Conversation,
        detail: &Detail,
        framed: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if item.replies.is_empty() {
            return None;
        }
        let card = Card {
            reply: true,
            framed,
            ..Card::default()
        };
        let replies: Vec<_> = item
            .replies
            .iter()
            .map(|reply| self.comment_card(reply, detail, card, cx))
            .collect();
        Some(
            div()
                .ml_4()
                .pl_3()
                .border_l_2()
                .border_color(self.theme.colors.border)
                .flex()
                .flex_col()
                .gap_2()
                .children(replies)
                .into_any_element(),
        )
    }

    fn reply_box(&self, thread: &str, cx: &mut Context<Self>) -> AnyElement {
        if let Some(editor) = self.editor(&reply_key(thread)) {
            return editor.into_any_element();
        }
        let id = thread.to_owned();
        div()
            .flex()
            .child(
                Button::new(format!("reply-{thread}"))
                    .label(copy::REPLY)
                    .size(ButtonSize::Xs)
                    .variant(ButtonVariant::Ghost)
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.open_reply(&id, window, cx)),
                    ),
            )
            .into_any_element()
    }

    pub(super) fn open_reply(&mut self, thread: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(detail) = self.detail.value.clone() else {
            return;
        };
        let start = EditorStart {
            text: TextStart {
                label: copy::REPLY_TO.into(),
                placeholder: copy::REPLY.into(),
                completes: self.completes(&detail),
                ..TextStart::default()
            },
            cwd: detail.workspace_root.clone(),
            allow_empty: false,
        };
        let key = reply_key(thread);
        let thread = thread.to_owned();
        self.open_editor(&key, start, window, cx, move |this, body, cx| {
            let Some(reference) = &this.reference else {
                return;
            };
            let payload = reference.with(json!({ "threadId": thread, "body": body.trim() }));
            let key = reply_key(&thread);
            live::call(
                cx,
                "pullRequests.replyToThread",
                payload,
                move |this, result, cx| match result {
                    Ok(_) => {
                        this.close_editor(&key, cx);
                        this.load(cx);
                    }
                    Err(error) => {
                        this.set_editor_saving(&key, false, cx);
                        let reason = Some(readable_failure(&error, ""));
                        this.toast(ToastType::Error, copy::REPLY_NOT_POSTED, reason, cx);
                    }
                },
            );
        });
        if let Some(editor) = self.editor(&key) {
            editor.update(cx, |editor, _| {
                editor.submits_as((copy::REPLY, copy::REPLYING));
            });
        }
    }

    /// The comment, its replies, and what the host kept back.
    pub(super) fn conversation_cards(
        &self,
        item: &Conversation,
        detail: &Detail,
        framed: bool,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let thread = item.thread.as_ref().map(|place| (item.id.as_str(), place));
        let card = Card {
            thread,
            framed,
            ..Card::default()
        };
        let mut parts = vec![self.comment_card(&item.root, detail, card, cx)];
        parts.extend(self.replies(item, detail, framed, cx));
        if let Some((id, place)) = thread {
            parts.extend(self.more_replies(id, place));
            // As in the web app, a conversation is answered beside the code it is about.
            if self.tab == Tab::Code
                && detail.capabilities.review.reply
                && detail.viewer_permissions.comment
            {
                parts.push(self.reply_box(id, cx));
            }
        }
        parts
    }

    /// A conversation of the summary. A finished one is one line until it is opened.
    pub(super) fn conversation(
        &self,
        item: &Conversation,
        detail: &Detail,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut shell = div().flex().flex_col().gap_2();
        if !item.finished() {
            return shell
                .children(self.conversation_cards(item, detail, true, cx))
                .into_any_element();
        }
        let key = format!("finished:{}", item.id);
        let open = self.is_unfolded(&key, false);
        let muted = self.theme.colors.muted_foreground;
        let replies = item.replies.len() + item.thread.as_ref().map_or(0, |it| it.more_replies);
        let label = if item.resolved() {
            copy::RESOLVED
        } else {
            copy::REVIEW_DISMISSED
        };
        let preview = visible_body(&item.root.body)
            .and_then(|body| body.lines().find(|line| !line.trim().is_empty()))
            .map(str::to_owned);
        shell = shell.child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .py_1()
                .rounded(self.theme.sizes.radius_lg)
                .border_1()
                .border_color(self.theme.colors.border)
                .text_xs()
                .text_color(muted)
                .child(avatar(&self.theme, item.root.author.as_ref(), 18.))
                .child(
                    div()
                        .flex_none()
                        .child(login_of(item.root.author.as_ref()).to_owned()),
                )
                .when(replies > 0, |row| {
                    row.child(
                        div()
                            .flex_none()
                            .child(counted(replies as u64, "reply", "replies")),
                    )
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .children(preview.filter(|_| !open)),
                )
                .child(
                    Button::new(format!("finished-{}", item.id))
                        .label(label)
                        .icon(if open {
                            AssetIcon::ChevronDown
                        } else {
                            AssetIcon::ChevronRight
                        })
                        .size(ButtonSize::Xs)
                        .variant(ButtonVariant::GhostMuted)
                        .on_click(cx.listener(move |this, _, _, cx| this.toggle_fold(&key, cx))),
                ),
        );
        if open {
            shell = shell.children(self.conversation_cards(item, detail, true, cx));
        }
        shell.into_any_element()
    }

    /// The verdict a reviewer stands by, over their initial.
    pub(super) fn reviewer(
        &self,
        id: String,
        actor: Option<&super::detail::model::Actor>,
        verdict: Option<(Outcome, bool)>,
    ) -> AnyElement {
        let name = actor.map_or_else(|| "ghost".to_owned(), |actor| actor.full_name());
        let hint = match verdict {
            Some((outcome, stale)) => {
                let label = outcome_look(&self.theme, outcome).label;
                let earlier = if stale { " earlier changes" } else { "" };
                format!("{name}: {label}{earlier}")
            }
            None => name,
        };
        let badge = verdict.map(|(outcome, stale)| {
            let look = outcome_look(&self.theme, outcome);
            let color = if stale {
                self.theme.colors.muted_foreground
            } else {
                look.color
            };
            div()
                .absolute()
                .bottom(px(-3.))
                .right(px(-3.))
                .rounded_full()
                .bg(self.theme.colors.background)
                .child(icon(look.icon, 10., color))
        });
        hinted(
            id,
            hint,
            div()
                .relative()
                .child(avatar(&self.theme, actor, 20.))
                .children(badge),
        )
        .into_any_element()
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
