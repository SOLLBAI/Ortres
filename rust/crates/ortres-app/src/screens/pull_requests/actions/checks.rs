//! The checks: one line in the tab bar, and all of them behind it.

use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::component::Sizable;
use gpui_kit::component::button::{Button as KitButton, ButtonVariants};
use gpui_kit::component::popover::Popover;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use ortres_client::pull_request_checks::{PullRequestCheck, PullRequestCheckStatus as Status};

use super::strings as copy;
use crate::screens::pull_requests::detail::PullRequestScreen;
use crate::screens::pull_requests::detail::model::{Detail, counted};
use crate::screens::pull_requests::detail::parts::{
    check_look, checks_look, hinted, icon, is_workflow_approval,
};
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

/// What needs someone first, then what runs; the finished ones come last and may be folded.
pub(super) fn ordered_checks(checks: &[PullRequestCheck]) -> (Vec<&PullRequestCheck>, usize) {
    let group = |check: &PullRequestCheck| match check.status {
        Status::Failure | Status::Cancelled | Status::ActionRequired => 0,
        Status::Pending => 1,
        Status::Success | Status::Skipped | Status::Neutral => 2,
    };
    let mut ordered: Vec<_> = checks.iter().collect();
    ordered.sort_by_key(|check| group(check));
    let open = ordered.iter().filter(|check| group(check) < 2).count();
    (ordered, open)
}

fn check_row(theme: &Theme, id: String, check: &PullRequestCheck) -> impl IntoElement + use<> {
    let look = check_look(theme, check);
    let muted = theme.colors.muted_foreground;
    let hint = check
        .description
        .clone()
        .unwrap_or_else(|| check.name.clone());
    div()
        .flex()
        .items_center()
        .gap_2()
        .py_1()
        .text_xs()
        .child(icon(look.icon, 14., look.color))
        .child(
            hinted(
                format!("{id}-name"),
                hint,
                div().truncate().child(check.name.clone()),
            )
            .flex_1()
            .min_w_0(),
        )
        .child(div().flex_none().text_color(muted).child(look.label))
        .children(check.url.clone().map(|url| {
            Button::new(format!("{id}-details"))
                .label(copy::DETAILS)
                .size(ButtonSize::Xs)
                .variant(ButtonVariant::Link)
                .aria_label(format!("{} {}", copy::DETAILS, check.name))
                .on_click(move |_, _, cx| cx.open_url(&url))
        }))
}

impl PullRequestScreen {
    /// The rows of the Checks section of the summary.
    pub(in crate::screens::pull_requests) fn check_rows(&self) -> Vec<AnyElement> {
        self.checks()
            .iter()
            .enumerate()
            .map(|(index, check)| {
                check_row(&self.theme, format!("pull-request-check-{index}"), check)
                    .into_any_element()
            })
            .collect()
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
                .text_xs()
                .text_color(muted)
                .child(icon(AssetIcon::CircleDot, 14., muted))
                .child(summary)
                .into_any_element();
        };
        let look = checks_look(&self.theme, state);
        let trigger = KitButton::new("pull-request-checks")
            .ghost()
            .xsmall()
            .icon(icon(look.icon, 14., look.color))
            .label(summary.clone())
            .accessibility_label(copy::CHECKS_SUMMARY.replace("{summary}", look.label));
        let checks = self.checks().to_vec();
        let show_all = self.actions.show_all_checks;
        let theme = self.theme.clone();
        let screen = cx.entity().downgrade();
        Popover::new("pull-request-checks-popover")
            .anchor(Anchor::TopRight)
            .trigger(trigger)
            .content(move |_, _, _| {
                let (ordered, open) = ordered_checks(&checks);
                let folds = open > 0 && open < ordered.len();
                let shown = if folds && !show_all {
                    open
                } else {
                    ordered.len()
                };
                let rows = ordered.into_iter().take(shown).enumerate();
                let rows =
                    rows.map(|(index, check)| check_row(&theme, format!("check-{index}"), check));
                let screen = screen.clone();
                div()
                    .w(px(360.))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .child(look.label),
                    )
                    .child(div().text_xs().text_color(muted).child(summary.clone()))
                    .child(
                        div()
                            .id("pull-request-checks-list")
                            .max_h(px(256.))
                            .overflow_y_scroll()
                            .children(rows),
                    )
                    .when(folds, |list| {
                        list.child(
                            Button::new("pull-request-checks-all")
                                .label(if show_all {
                                    copy::SHOW_LESS
                                } else {
                                    copy::SHOW_ALL
                                })
                                .size(ButtonSize::Xs)
                                .variant(ButtonVariant::Ghost)
                                .on_click(move |_, _, cx| {
                                    let _ = screen.update(cx, |this, cx| {
                                        this.actions.show_all_checks = !show_all;
                                        cx.notify();
                                    });
                                }),
                        )
                    })
            })
            .into_any_element()
    }
}
