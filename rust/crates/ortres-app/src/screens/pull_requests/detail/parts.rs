//! Small pieces every tab of a pull request draws: icons, people, states, diff counts.

use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::component::Icon;
use gpui_kit::*;
use ortres_client::pull_request_checks::{PullRequestCheck, PullRequestCheckStatus};

use super::model::{Actor, ChecksState, grouped};
use super::strings as copy;
use crate::screens::pull_requests::actions::strings as actions_copy;
use crate::screens::pull_requests::comment::strings as comment_copy;
use crate::screens::pull_requests::list::parts::{Close, close_button};
use crate::screens::pull_requests::timeline::model::Outcome;
use crate::theme::Theme;
use crate::ui::{ButtonSize, ButtonVariant, IconButton, Tooltip};

pub fn icon(name: AssetIcon, size: f32, color: Hsla) -> Icon {
    Icon::new(name).size(px(size)).text_color(color)
}

/// The first letter of a login in a circle; the native app loads no pictures of people.
pub fn avatar(theme: &Theme, actor: Option<&Actor>, size: f32) -> Div {
    let picture = actor
        .and_then(|actor| actor.avatar_url.as_deref())
        .filter(|url| url.starts_with("https://"));
    if let Some(url) = picture {
        return div().flex_none().size(px(size)).child(
            img(SharedString::from(url.to_owned()))
                .size_full()
                .rounded_full()
                .object_fit(ObjectFit::Cover),
        );
    }
    let initial = actor
        .and_then(|actor| actor.login.chars().next())
        .map_or_else(|| "?".to_owned(), |c| c.to_uppercase().to_string());
    div()
        .flex_none()
        .size(px(size))
        .rounded_full()
        .bg(theme.colors.muted)
        .text_color(theme.colors.muted_foreground)
        .text_size(px(size * 0.5))
        .flex()
        .items_center()
        .justify_center()
        .child(initial)
}

/// Names what `child` stands for on hover and to a screen reader.
pub fn hinted(
    id: impl Into<SharedString>,
    hint: impl Into<SharedString>,
    child: impl IntoElement,
) -> Stateful<Div> {
    let hint = hint.into();
    div()
        .id(ElementId::Name(id.into()))
        .aria_label(hint.clone())
        .child(child)
        .tooltip(move |window, cx| Tooltip::new(hint.clone()).build(window, cx))
}

/// Text that opens or copies something, underlined on hover like a link.
/// The pencil that edits something, seen while the pointer or the keyboard is in `group`.
pub fn edit_button(
    id: &str,
    label: &'static str,
    group: impl Into<SharedString>,
    edit: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    div()
        .id(SharedString::from(format!("{id}-reveal")))
        .flex_none()
        .focusable()
        .opacity(0.)
        .group_hover(group, |button| button.opacity(1.))
        .in_focus(|button| button.opacity(1.))
        .child(
            IconButton::new(id.to_owned(), Icon::new(AssetIcon::Pencil))
                .label(label)
                .tooltip(label)
                .size(ButtonSize::IconXs)
                .variant(ButtonVariant::GhostMuted)
                .on_click(edit),
        )
}

pub fn text_link(
    id: impl Into<SharedString>,
    label: impl IntoElement,
    hint: impl Into<SharedString>,
    open: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    hinted(id, hint, label)
        .role(Role::Button)
        .tab_index(0)
        .min_w_0()
        .truncate()
        .cursor_pointer()
        .hover(|link| link.underline())
        .focus_visible(|link| link.underline())
        .on_click(open)
}

pub struct StateLook {
    pub label: &'static str,
    pub icon: AssetIcon,
    pub color: Hsla,
}

pub fn state_look(theme: &Theme, state: &str, is_draft: bool) -> StateLook {
    let colors = &theme.colors;
    let (label, icon, color) = match state {
        "merged" => (copy::MERGED, AssetIcon::GitMerge, colors.guest),
        "closed" => (
            copy::CLOSED,
            AssetIcon::GitPullRequestClosed,
            colors.destructive_foreground,
        ),
        _ if is_draft => (
            copy::DRAFT,
            AssetIcon::GitPullRequestDraft,
            colors.muted_foreground,
        ),
        _ => (
            copy::OPEN,
            AssetIcon::GitPullRequestArrow,
            colors.success_foreground,
        ),
    };
    StateLook { label, icon, color }
}

/// The state of a page, outlined in its own colour.
pub fn state_badge(label: impl Into<SharedString>, color: Hsla) -> Div {
    div()
        .flex_none()
        .px(px(10.))
        .py(px(1.))
        .rounded_full()
        .border_1()
        .border_color(color)
        .text_sm()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(color)
        .child(label.into())
}

/// A page without its header, where it can still be closed.
pub fn closable(close: Option<&Close>, page: AnyElement) -> AnyElement {
    let Some(close) = close else {
        return page;
    };
    div()
        .relative()
        .size_full()
        .child(page)
        .child(
            div()
                .absolute()
                .top_3()
                .right_4()
                .child(close_button(close)),
        )
        .into_any_element()
}

pub fn checks_look(theme: &Theme, state: ChecksState) -> StateLook {
    let colors = &theme.colors;
    let (label, icon, color) = match state {
        ChecksState::Passing => (
            actions_copy::CHECKS_PASSED,
            AssetIcon::CircleCheck,
            colors.success_foreground,
        ),
        ChecksState::Failing => (
            actions_copy::CHECKS_FAILED,
            AssetIcon::CircleX,
            colors.destructive_foreground,
        ),
        ChecksState::Pending => (
            actions_copy::CHECKS_PENDING,
            AssetIcon::CircleDot,
            colors.warning_foreground,
        ),
    };
    StateLook { label, icon, color }
}

/// A workflow that waits for someone to let it run, not for a person to do something.
pub fn is_workflow_approval(check: &PullRequestCheck) -> bool {
    check.status == PullRequestCheckStatus::ActionRequired
        && check
            .url
            .as_deref()
            .and_then(|url| url.split_once("/actions/runs/"))
            .is_some_and(|(_, rest)| {
                let digits =
                    rest.len() - rest.trim_start_matches(|c: char| c.is_ascii_digit()).len();
                digits > 0 && matches!(rest.as_bytes().get(digits), None | Some(b'/'))
            })
}

pub fn check_look(theme: &Theme, check: &PullRequestCheck) -> StateLook {
    use PullRequestCheckStatus as Status;
    let colors = &theme.colors;
    let quiet = colors.muted_foreground;
    let (label, icon, color) = match check.status {
        Status::Pending => (
            actions_copy::RUNNING,
            AssetIcon::CircleDashed,
            colors.warning_foreground,
        ),
        Status::ActionRequired => (
            if is_workflow_approval(check) {
                actions_copy::AWAITING_APPROVAL
            } else {
                actions_copy::AWAITING_ACTION
            },
            AssetIcon::CircleDot,
            colors.warning_foreground,
        ),
        Status::Success => (
            actions_copy::PASSED,
            AssetIcon::CircleCheck,
            colors.success_foreground,
        ),
        Status::Failure => (
            actions_copy::FAILED,
            AssetIcon::CircleX,
            colors.destructive_foreground,
        ),
        Status::Cancelled => (
            actions_copy::CANCELLED,
            AssetIcon::OctagonX,
            colors.destructive_foreground,
        ),
        Status::Skipped => (actions_copy::SKIPPED, AssetIcon::CircleSlash, quiet),
        Status::Neutral => (actions_copy::NEUTRAL, AssetIcon::CircleDashed, quiet),
    };
    StateLook { label, icon, color }
}

pub fn outcome_look(theme: &Theme, outcome: Outcome) -> StateLook {
    let colors = &theme.colors;
    let (label, icon, color) = match outcome {
        Outcome::Approved => (
            comment_copy::APPROVED,
            AssetIcon::CircleCheck,
            colors.success_foreground,
        ),
        Outcome::ChangesRequested => (
            comment_copy::CHANGES_REQUESTED,
            AssetIcon::CircleX,
            colors.destructive_foreground,
        ),
        Outcome::Dismissed => (
            comment_copy::REVIEW_DISMISSED,
            AssetIcon::CircleSlash,
            colors.muted_foreground,
        ),
    };
    StateLook { label, icon, color }
}

pub fn diff_stat(theme: &Theme, additions: u64, deletions: u64) -> Div {
    div()
        .flex()
        .flex_none()
        .gap_1()
        .font_family(theme.typography.code_font_family.clone())
        .child(
            div()
                .text_color(theme.diff.addition_foreground)
                .child(format!("+{}", grouped(additions))),
        )
        .child(
            div()
                .text_color(theme.diff.deletion_foreground)
                .child(format!("-{}", grouped(deletions))),
        )
}
