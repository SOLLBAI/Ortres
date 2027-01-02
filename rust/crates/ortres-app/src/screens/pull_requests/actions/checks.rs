//! The checks: one line in the header, and all of them on their tab.

use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use ortres_client::pull_request_checks::{PullRequestCheck, PullRequestCheckStatus as Status};

use super::strings as copy;
use crate::screens::pull_requests::comment::card::card;
use crate::screens::pull_requests::detail::model::{Detail, counted};
use crate::screens::pull_requests::detail::parts::{
    check_look, checks_look, hinted, icon, is_workflow_approval, text_link,
};
use crate::screens::pull_requests::detail::strings as detail_copy;
use crate::screens::pull_requests::detail::{PullRequestScreen, Tab};
use crate::theme::Theme;
use crate::ui::{Button, ButtonSize, ButtonVariant};

/// `2 of 5 failing`, `All checks passed`.
pub fn summarize_checks(checks: &[PullRequestCheck]) -> String {
    let total = checks.len();
    let count = |wanted: &[Status]| {
        checks
            .iter()
            .filter(|check| wanted.contains(&check.status))
            .count()
    };
    let failed = count(&[Status::Failure, Status::Cancelled]);
    let approvals = checks.iter().filter(|it| is_workflow_approval(it)).count() as u64;
    let actions = count(&[Status::ActionRequired]) as u64 - approvals;
    let running = count(&[Status::Pending]);
    let passed = count(&[Status::Success]);
    if total == 0 {
        copy::NO_CHECKS_REPORTED.to_owned()
    } else if failed > 0 {
        format!("{failed} of {total} failing")
    } else if approvals > 0 && actions > 0 {
        format!(
            "{} and {} awaiting action",
            counted(approvals, "workflow", "workflows"),
            counted(actions, "check", "checks")
        )
    } else if approvals > 0 {
        format!(
            "{} awaiting approval",
            counted(approvals, "workflow", "workflows")
        )
    } else if actions > 0 {
        format!("{} awaiting action", counted(actions, "check", "checks"))
    } else if running > 0 {
        format!("{running} of {total} running")
    } else if passed == total {
        copy::ALL_PASSED.to_owned()
    } else {
        format!("{passed} of {total} passing")
    }
}

/// What needs someone first, then what runs; the finished ones come last.
pub(super) fn check_groups(
    checks: &[PullRequestCheck],
) -> Vec<(&'static str, Vec<&PullRequestCheck>)> {
    let group = |check: &PullRequestCheck| match check.status {
        Status::Failure | Status::Cancelled => copy::FAILED,
        Status::ActionRequired | Status::Pending => copy::IN_PROGRESS,
        Status::Success => copy::PASSED,
        Status::Skipped | Status::Neutral => copy::SKIPPED,
    };
    [copy::FAILED, copy::IN_PROGRESS, copy::PASSED, copy::SKIPPED]
        .into_iter()
        .map(|name| {
            let members: Vec<_> = checks.iter().filter(|it| group(it) == name).collect();
            (name, members)
        })
        .filter(|(_, members)| !members.is_empty())
        .collect()
}

/// `first` has the line of the group above it already.
fn check_row(theme: &Theme, id: String, check: &PullRequestCheck, first: bool) -> AnyElement {
    let look = check_look(theme, check);
    let colors = theme.colors;
    // What the name of its group leaves open.
    let says = match check.status {
        Status::ActionRequired | Status::Cancelled | Status::Neutral => Some(look.label.to_owned()),
        _ => None,
    };
    let says = check
        .description
        .clone()
        .filter(|it| !it.is_empty())
        .or(says);
    div()
        .flex()
        .items_center()
        .gap_2()
        .px_3()
        .py_2()
        .text_sm()
        .when(!first, |row| row.border_t_1().border_color(colors.border))
        .child(icon(look.icon, 16., look.color))
        .child(
            hinted(
                format!("{id}-name"),
                check.name.clone(),
                div().truncate().child(check.name.clone()),
            )
            .flex_1()
            .min_w_0(),
        )
        .children(says.map(|says| {
            div()
                .min_w_0()
                .max_w(relative(0.5))
                .truncate()
                .text_xs()
                .text_color(colors.muted_foreground)
                .child(says)
        }))
        .children(check.url.clone().map(|url| {
            Button::new(format!("{id}-details"))
                .label(copy::DETAILS)
                .size(ButtonSize::Xs)
                .variant(ButtonVariant::Link)
                .aria_label(format!("{} {}", copy::DETAILS, check.name))
                .on_click(move |_, _, cx| cx.open_url(&url))
        }))
        .into_any_element()
}

impl PullRequestScreen {
    /// Every check, one frame for each way it can stand.
    pub(in crate::screens::pull_requests) fn checks_tab(
        &self,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = self.theme.colors;
        let checks = self.checks();
        let note = if self.detail.error.is_some() {
            Some(detail_copy::CHECKS_OUT_OF_DATE)
        } else {
            checks.is_empty().then_some(copy::NO_CHECKS)
        };
        let groups = check_groups(checks).into_iter().map(|(name, members)| {
            let color = match name {
                copy::FAILED => colors.destructive_foreground,
                copy::IN_PROGRESS => colors.warning_foreground,
                copy::PASSED => colors.success_foreground,
                _ => colors.muted_foreground,
            };
            let id = format!("checks-{}", name.to_lowercase().replace(' ', "-"));
            let head = div()
                .flex()
                .gap_2()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .child(name)
                .child(div().text_color(color).child(members.len().to_string()));
            let rows = members.into_iter().enumerate();
            let rows = rows
                .map(|(index, check)| {
                    check_row(&self.theme, format!("{id}-{index}"), check, index == 0)
                })
                .collect();
            let key = format!("card:{id}");
            let fold = Some((self.is_unfolded(&key, true), self.toggle(&key, cx)));
            card(&self.theme, &id, fold, head, Vec::new(), rows)
        });
        div()
            .id("pull-request-checks-tab")
            .size_full()
            .overflow_y_scroll()
            .p_4()
            .flex()
            .flex_col()
            .gap_4()
            .children(note.map(|note| {
                div()
                    .text_sm()
                    .text_color(colors.muted_foreground)
                    .child(note)
            }))
            .children(groups)
            .into_any_element()
    }

    pub(in crate::screens::pull_requests) fn checks_line(
        &self,
        detail: &Detail,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if detail.is_open()
            && detail.workflow_approvals_required > 0
            && detail.can("approve-workflows")
        {
            let label = if self.actions.pending == Some("approve-workflows") {
                copy::APPROVING
            } else if self.is_confirming("approve-workflows") {
                copy::CONFIRM_APPROVE
            } else {
                copy::APPROVE_WORKFLOWS
            };
            return Button::new("pull-request-approve-workflows")
                .label(label)
                .icon(if self.is_confirming("approve-workflows") {
                    AssetIcon::Check
                } else {
                    AssetIcon::Play
                })
                .size(ButtonSize::Xs)
                .variant(ButtonVariant::Outline)
                .disabled(self.actions.pending.is_some())
                .on_click(cx.listener(|this, _, window, cx| {
                    this.two_step("approve-workflows", window, cx);
                }))
                .into_any_element();
        }
        let summary = summarize_checks(self.checks());
        let muted = self.theme.colors.muted_foreground;
        let Some(state) = self.checks_state() else {
            return div()
                .flex()
                .items_center()
                .gap_1()
                .text_sm()
                .text_color(muted)
                .child(icon(AssetIcon::CircleDot, 14., muted))
                .child(summary)
                .into_any_element();
        };
        let look = checks_look(&self.theme, state);
        text_link(
            "pull-request-checks",
            div()
                .flex()
                .items_center()
                .gap_1()
                .child(icon(look.icon, 14., look.color))
                .child(summary),
            copy::CHECKS_SUMMARY.replace("{summary}", look.label),
            cx.listener(|this, _, _, cx| this.select_tab(Tab::Checks, cx)),
        )
        .flex_none()
        .text_sm()
        .text_color(look.color)
        .into_any_element()
    }
}
