//! Reactions, shown as the reader left them while the host takes them
//! (`packages/client-runtime/src/state/pullRequestReactions.ts`).

use std::rc::Rc;

use gpui_kit::component::Sizable;
use gpui_kit::component::button::{Button as KitButton, ButtonVariants};
use gpui_kit::component::popover::Popover;
use gpui_kit::*;
use serde_json::json;

use super::strings as copy;
use crate::live;
use crate::screens::pull_requests::detail::PullRequestScreen;
use crate::screens::pull_requests::detail::model::{Reaction, counted};
use crate::ui::{Button, ButtonSize, ButtonVariant, ToastType};

/// Content, emoji and name, in the order they are offered.
const REACTIONS: [(&str, &str, &str); 8] = [
    ("thumbs-up", "👍", "thumbs up"),
    ("thumbs-down", "👎", "thumbs down"),
    ("laugh", "😄", "laugh"),
    ("hooray", "🎉", "hooray"),
    ("confused", "😕", "confused"),
    ("heart", "❤️", "heart"),
    ("rocket", "🚀", "rocket"),
    ("eyes", "👀", "eyes"),
];

/// A reaction on its way to the host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingReaction {
    pub subject: String,
    pub content: String,
    pub reacted: bool,
    /// Whether the host still has to answer. Once it did, the next read replaces this.
    pub sending: bool,
}

/// The host's reactions with the reader's own pending changes over them.
pub fn overlay(
    reactions: &[Reaction],
    subject: &str,
    pending: &[PendingReaction],
) -> Vec<Reaction> {
    let mut shown = reactions.to_vec();
    for change in pending.iter().filter(|change| change.subject == subject) {
        match shown
            .iter_mut()
            .find(|reaction| reaction.content == change.content)
        {
            Some(reaction) if reaction.viewer_has_reacted != change.reacted => {
                reaction.viewer_has_reacted = change.reacted;
                reaction.count = if change.reacted {
                    reaction.count + 1
                } else {
                    reaction.count.saturating_sub(1)
                };
            }
            None if change.reacted => shown.push(Reaction {
                content: change.content.clone(),
                count: 1,
                actors: Vec::new(),
                viewer_has_reacted: true,
            }),
            _ => {}
        }
    }
    shown.retain(|reaction| reaction.count > 0);
    let order = |reaction: &Reaction| {
        REACTIONS
            .iter()
            .position(|(content, _, _)| *content == reaction.content)
    };
    shown.sort_by_key(|reaction| order(reaction).unwrap_or(REACTIONS.len()));
    shown
}

/// `You, ada, and 2 others reacted with heart emoji`
pub(super) fn tooltip(reaction: &Reaction, name: &str) -> String {
    let actors = reaction.actors.len() as u64;
    let mut names: Vec<String> = Vec::new();
    if reaction.viewer_has_reacted && actors < reaction.count {
        names.push(copy::YOU.to_owned());
    }
    names.extend(reaction.actors.iter().cloned());
    names.truncate(3);
    let rest = reaction.count.saturating_sub(names.len() as u64);
    if rest > 0 {
        names.push(if names.is_empty() {
            counted(rest, "person", "people")
        } else {
            counted(rest, "other", "others")
        });
    }
    let list = match names.as_slice() {
        [] => String::new(),
        [one] => one.clone(),
        [one, two] => format!("{one} and {two}"),
        [first @ .., last] => format!("{}, and {last}", first.join(", ")),
    };
    format!("{list} reacted with {name} emoji")
}

/// Takes the content and whether it is on from now on.
pub type React = Rc<dyn Fn(&'static str, bool, &mut App)>;

/// The reactions under `subject`, and the button that adds one.
pub fn reaction_bar(
    subject: &str,
    shown: &[Reaction],
    can_react: bool,
    react: &React,
) -> Option<AnyElement> {
    if shown.is_empty() && !can_react {
        return None;
    }
    let mut bar = div().flex().flex_wrap().items_center().gap_1();
    for reaction in shown {
        let Some((content, emoji, name)) = REACTIONS
            .iter()
            .find(|(content, _, _)| *content == reaction.content)
        else {
            continue;
        };
        let reacted = reaction.viewer_has_reacted;
        let react = react.clone();
        bar = bar.child(
            Button::new(format!("reaction-{subject}-{content}"))
                .label(format!("{emoji} {}", reaction.count))
                .size(ButtonSize::Xs)
                .variant(if reacted {
                    ButtonVariant::Secondary
                } else {
                    ButtonVariant::Outline
                })
                .disabled(!can_react)
                .tooltip(tooltip(reaction, name))
                .aria_label(format!("{name}, {}", reaction.count))
                .on_click(move |_, _, cx| react(content, !reacted, cx)),
        );
    }
    if can_react {
        bar = bar.child(reaction_picker(subject, shown, react));
    }
    Some(bar.into_any_element())
}

fn reaction_picker(subject: &str, shown: &[Reaction], react: &React) -> impl IntoElement + use<> {
    let mine: Vec<String> = shown
        .iter()
        .filter(|reaction| reaction.viewer_has_reacted)
        .map(|reaction| reaction.content.clone())
        .collect();
    let (react, subject) = (react.clone(), subject.to_owned());
    let trigger = KitButton::new(SharedString::from(format!("add-reaction-{subject}")))
        .ghost()
        .xsmall()
        // The app's icon set has no smile.
        .label("🙂")
        .accessibility_label(copy::ADD_REACTION);
    Popover::new(SharedString::from(format!("reaction-picker-{subject}")))
        .trigger(trigger)
        .content(move |_, _, cx| {
            let popover = cx.entity().downgrade();
            let buttons = REACTIONS.iter().map(|(content, emoji, name)| {
                let reacted = mine.iter().any(|it| it == content);
                let (react, popover) = (react.clone(), popover.clone());
                Button::new(format!("pick-{subject}-{content}"))
                    .label(*emoji)
                    .size(ButtonSize::Xs)
                    .variant(if reacted {
                        ButtonVariant::Secondary
                    } else {
                        ButtonVariant::Ghost
                    })
                    .aria_label(*name)
                    .on_click(move |_, window, cx| {
                        let _ = popover.update(cx, |popover, cx| popover.dismiss(window, cx));
                        react(content, !reacted, cx);
                    })
            });
            div().flex().gap_1().children(buttons)
        })
}

impl PullRequestScreen {
    pub(in crate::screens::pull_requests) fn reaction_bar(
        &self,
        subject: &str,
        reactions: &[Reaction],
        can_react: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let shown = overlay(reactions, subject, &self.comments.reactions);
        let (screen, target) = (cx.entity().downgrade(), subject.to_owned());
        let react: React = Rc::new(move |content, reacted, cx| {
            let _ = screen.update(cx, |this, cx| {
                this.react(target.clone(), content, reacted, cx);
            });
        });
        reaction_bar(subject, &shown, can_react, &react)
    }

    fn react(
        &mut self,
        subject: String,
        content: &'static str,
        reacted: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(reference) = &self.reference else {
            return;
        };
        let mut payload = reference.with(json!({ "content": content, "reacted": reacted }));
        // The description is the pull request itself.
        if !subject.is_empty() {
            payload["subjectId"] = json!(subject);
        }
        let change = PendingReaction {
            subject,
            content: content.to_owned(),
            reacted,
            sending: true,
        };
        self.comments
            .reactions
            .retain(|it| it.subject != change.subject || it.content != change.content);
        self.comments.reactions.push(change.clone());
        live::call(
            cx,
            "pullRequests.setReaction",
            payload,
            move |this, result, cx| {
                let saved = result.is_ok();
                let pending = &mut this.comments.reactions;
                if let Some(index) = pending.iter().position(|it| *it == change) {
                    if saved {
                        pending[index].sending = false;
                    } else {
                        pending.remove(index);
                    }
                }
                if saved {
                    this.load_activity(cx);
                } else {
                    this.toast(ToastType::Error, copy::REACTION_NOT_SAVED, None, cx);
                }
                this.changed(cx);
            },
        );
        self.changed(cx);
    }
}
