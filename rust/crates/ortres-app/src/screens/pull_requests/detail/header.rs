//! The top of the page: where the pull request lives, its title, its branches and the tabs.

use std::rc::Rc;

use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::component::button::{Button as KitButton, ButtonVariants};
use gpui_kit::component::input::{Escape, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::{Disableable, Sizable};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use serde_json::json;

use super::model::{
    Detail, Freshness, author_profile_url, counted, grouped, is_stacked_base, readable_failure,
    repository_url,
};
use super::parts::{
    avatar, checks_look, diff_stat, edit_button, hinted, icon, state_badge, state_look, text_link,
};
use super::strings as copy;
use super::{PullRequestScreen, Tab};
use crate::live;
use crate::screens::pull_requests::list::parts::{Pick, ViewTab, close_button, view_tabs};
use crate::screens::pull_requests::timeline::model::{Outcome, latest_verdicts};
use crate::ui::{
    Badge, BadgeSize, BadgeVariant, Button, ButtonSize, ButtonVariant, InputField, InputSize,
    ToastType,
};

impl PullRequestScreen {
    pub(super) fn header(
        &mut self,
        detail: &Detail,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let look = state_look(&self.theme, &detail.state, detail.is_draft);
        div()
            .flex()
            .flex_col()
            .px_4()
            .pt_3()
            .pb_3()
            .gap_2()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(self.crumbs(detail))
                    .child(div().flex_1())
                    .when(detail.visibility.as_deref() == Some("private"), |row| {
                        row.child(
                            Badge::new("pull-request-private", copy::PRIVATE)
                                .variant(BadgeVariant::Outline)
                                .size(BadgeSize::Control),
                        )
                    })
                    .children(self.stack_controls(detail, cx))
                    .children(self.checkout_controls(detail, cx))
                    .child(state_badge(look.label, look.color))
                    .child(self.actions_menu(detail, cx))
                    .children(self.close.as_ref().map(close_button)),
            )
            .child(self.title_row(detail, window, cx))
            .child(self.author_row(detail, cx))
            .child(self.branch_row(detail, cx))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_x_4()
                    .gap_y_2()
                    .child(self.people(detail, cx).flex_1().min_w(px(200.)))
                    .child(self.checks_line(detail, cx)),
            )
            .when(
                detail.is_open() && detail.mergeability == "waiting-for-approval",
                |header| {
                    header.child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .text_xs()
                            .text_color(self.theme.colors.warning_foreground)
                            .child(icon(
                                AssetIcon::TriangleAlert,
                                14.,
                                self.theme.colors.warning_foreground,
                            ))
                            .child(copy::WAITING_FOR_APPROVAL),
                    )
                },
            )
    }

    /// Check out, and Resolve conflicts where there are some.
    fn checkout_controls(&self, detail: &Detail, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut controls = Vec::new();
        if detail.workspace_root.is_empty() {
            return controls;
        }
        let allowed = super::allowed("git.preparePullRequestThread", cx);
        let disabled = self.handoff || !allowed;
        if detail.is_open() && detail.mergeability == "conflicting" {
            controls.push(
                KitButton::new("pull-request-resolve")
                    .outline()
                    .small()
                    .border_color(self.theme.colors.input)
                    .label(copy::RESOLVE_CONFLICTS)
                    .disabled(disabled)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.hand_off(true, true, window, cx);
                    }))
                    .into_any_element(),
            );
        }
        let screen = cx.entity().downgrade();
        let trigger = KitButton::new("pull-request-check-out")
            .outline()
            .small()
            .border_color(self.theme.colors.input)
            .icon(AssetIcon::GitBranch)
            .label(copy::CHECK_OUT)
            .dropdown_caret(true)
            .loading(self.handoff)
            .disabled(disabled)
            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                let item = |label: &'static str, worktree: bool| {
                    let screen = screen.clone();
                    PopupMenuItem::new(label).on_click(move |_, window, cx| {
                        let _ = screen.update(cx, |this, cx| {
                            this.hand_off(worktree, false, window, cx);
                        });
                    })
                };
                menu.item(item(copy::IN_A_WORKTREE, true))
                    .item(item(copy::IN_THIS_REPOSITORY, false))
            });
        controls.push(trigger.into_any_element());
        controls
    }

    fn crumbs(&self, detail: &Detail) -> impl IntoElement + use<> {
        let look = state_look(&self.theme, &detail.state, detail.is_draft);
        let muted = self.theme.colors.muted_foreground;
        let link = self.theme.colors.info_foreground;
        let url = detail.url.clone();
        let number = format!(
            "{} ({})",
            copy::OPEN_NUMBER_ON_HOST
                .replace("{term}", detail.term().lower())
                .replace("{number}", &detail.number.to_string()),
            look.label
        );
        let repository = detail.repository.clone();
        let repository = match repository_url(&detail.url) {
            Some(url) => text_link(
                "pull-request-repository",
                repository.clone(),
                copy::OPEN_REPOSITORY.replace("{repository}", &repository),
                move |_, _, cx| cx.open_url(&url),
            )
            .into_any_element(),
            None => div()
                .min_w_0()
                .truncate()
                .child(repository)
                .into_any_element(),
        };
        div()
            .flex()
            .min_w_0()
            .items_center()
            .gap_2()
            .text_sm()
            .text_color(muted)
            .child(repository)
            .child(
                text_link(
                    "pull-request-number",
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(format!("#{}", detail.number))
                        .child(icon(AssetIcon::ExternalLink, 14., link)),
                    number,
                    move |_, _, cx| cx.open_url(&url),
                )
                .flex_none()
                .text_color(link),
            )
    }

    fn title_row(
        &mut self,
        detail: &Detail,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if let Some(state) = &self.title {
            let empty = state.read(cx).value().trim().is_empty();
            return div()
                .flex()
                .flex_col()
                .gap_2()
                .capture_action(cx.listener(|this, _: &Escape, _, cx| {
                    this.close_title();
                    cx.stop_propagation();
                    cx.notify();
                }))
                .child(
                    InputField::new("pull-request-title-input", state.clone())
                        .size(InputSize::Sm)
                        .aria_label(copy::TITLE.replace("{term}", detail.term().title())),
                )
                .child(
                    div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .child(
                            Button::new("pull-request-title-cancel")
                                .label(copy::CANCEL)
                                .size(ButtonSize::Xs)
                                .variant(ButtonVariant::Ghost)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.close_title();
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("pull-request-title-save")
                                .label(copy::SAVE)
                                .size(ButtonSize::Xs)
                                .variant(ButtonVariant::Outline)
                                .disabled(empty)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.save_title(window, cx);
                                })),
                        ),
                )
                .into_any_element();
        }
        let _ = window;
        let title = self.title_saving.as_ref().unwrap_or(&detail.title).clone();
        div()
            .group("pull-request-title")
            .flex()
            .items_start()
            .gap_1()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_lg()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title.clone()),
            )
            .when(detail.can_edit() && self.title_saving.is_none(), |row| {
                row.child(edit_button(
                    "pull-request-edit-title",
                    copy::EDIT_TITLE,
                    "pull-request-title",
                    cx.listener(move |this, _, window, cx| this.edit_title(&title, window, cx)),
                ))
            })
            .into_any_element()
    }

    fn close_title(&mut self) {
        self.title = None;
        self.title_subscription = None;
    }

    fn edit_title(&mut self, title: &str, window: &mut Window, cx: &mut Context<Self>) {
        let title = title.to_owned();
        let state = cx.new(|cx| InputState::new(window, cx).default_value(title));
        self.title_subscription =
            Some(
                cx.subscribe_in(&state, window, |this, _, event, window, cx| match event {
                    InputEvent::PressEnter { .. } => this.save_title(window, cx),
                    InputEvent::Change => cx.notify(),
                    _ => {}
                }),
            );
        state.update(cx, |state, cx| state.focus(window, cx));
        self.title = Some(state);
        cx.notify();
    }

    fn save_title(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(state), Some(detail), Some(reference)) =
            (&self.title, &self.detail.value, &self.reference)
        else {
            return;
        };
        let title = state.read(cx).value().trim().to_owned();
        let unchanged = title.is_empty() || title == detail.title;
        let payload = reference.with(json!({ "title": title }));
        self.close_title();
        cx.notify();
        if unchanged {
            return;
        }
        // The new title shows while the host takes it.
        self.title_saving = Some(title.clone());
        let handle = window.window_handle();
        live::call(
            cx,
            "pullRequests.update",
            payload,
            move |this, result, cx| {
                match result {
                    Ok(_) => this.load(cx),
                    Err(error) => {
                        this.title_saving = None;
                        let reason = readable_failure(&error, copy::TITLE_REFUSED);
                        this.toast(ToastType::Error, copy::TITLE_NOT_SAVED, Some(reason), cx);
                        // What was typed comes back, once this update is over.
                        cx.spawn(async move |this, cx| {
                            let _ = handle.update(cx, |_, window, cx| {
                                let _ =
                                    this.update(cx, |this, cx| this.edit_title(&title, window, cx));
                            });
                        })
                        .detach();
                    }
                }
            },
        );
    }

    /// Text that copies itself, and says so for a moment.
    fn copyable(
        &self,
        id: &'static str,
        value: String,
        label: String,
        copied: &'static str,
        glyph: Option<AssetIcon>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let (shown, hint) = if self.is_copied(&value) {
            (copy::COPIED.to_owned(), copied.to_owned())
        } else {
            (value.clone(), format!("{label}: {value}"))
        };
        text_link(
            id,
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .child(div().min_w_0().truncate().child(shown))
                .children(glyph.map(|it| icon(it, 14., self.theme.colors.muted_foreground))),
            hint,
            cx.listener(move |this, _, _, cx| this.copy(value.clone(), cx)),
        )
    }

    fn author_row(&self, detail: &Detail, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let login = super::model::login_of(detail.author.as_ref()).to_owned();
        let profile = author_profile_url(&detail.provider, &login, &detail.url);
        let mono = self.theme.typography.code_font_family.clone();
        div()
            .flex()
            .items_center()
            .gap_2()
            .text_sm()
            .text_color(self.theme.colors.muted_foreground)
            .child(avatar(&self.theme, detail.author.as_ref(), 20.))
            .child(match profile {
                Some(url) => text_link(
                    "pull-request-author",
                    login.clone(),
                    copy::OPEN_PROFILE.replace("{login}", &login),
                    move |_, _, cx| cx.open_url(&url),
                )
                .flex_none()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(self.theme.colors.foreground)
                .into_any_element(),
                None => login.into_any_element(),
            })
            .child("·")
            .child(format!(
                "{} {}",
                copy::UPDATED,
                self.ago(&detail.updated_at)
            ))
            .child(div().flex_1())
            .children(detail.checkout_command().map(|command| {
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .text_xs()
                    .font_family(mono)
                    .child(self.copyable(
                        "pull-request-checkout",
                        command,
                        copy::COPY_CHECKOUT_COMMAND.to_owned(),
                        copy::CHECKOUT_COMMAND_COPIED,
                        Some(AssetIcon::Copy),
                        cx,
                    ))
            }))
    }

    fn branch_row(&self, detail: &Detail, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let colors = &self.theme.colors;
        let stacked = is_stacked_base(&detail.base_branch, &self.refs);
        let base = detail.base_branch.clone();
        let base = match detail.freshness() {
            Some(freshness) => self.behind_base(&base, stacked, freshness, cx),
            None => {
                let hint = if stacked {
                    copy::STACKED_ON.replace("{base}", &base)
                } else {
                    base.clone()
                };
                hinted(
                    "pull-request-base",
                    hint,
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .when(stacked, |row| {
                            row.child(icon(AssetIcon::Layers, 12., colors.muted_foreground))
                        })
                        .child(div().truncate().child(base)),
                )
                .min_w_0()
                .into_any_element()
            }
        };
        div()
            .flex()
            .items_center()
            .gap_2()
            .text_xs()
            .text_color(colors.muted_foreground)
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(px(6.))
                    .font_family(self.theme.typography.code_font_family.clone())
                    .child(base)
                    .child(hinted(
                        "pull-request-receives",
                        copy::RECEIVES_CHANGES,
                        icon(AssetIcon::ArrowLeft, 14., colors.muted_foreground),
                    ))
                    .child(div().min_w_0().overflow_hidden().child(self.copyable(
                        "pull-request-head",
                        detail.head_branch.clone(),
                        copy::COPY_BRANCH.replace("{term}", detail.term().lower()),
                        copy::BRANCH_COPIED,
                        None,
                        cx,
                    ))),
            )
            .child(icon(AssetIcon::Files, 14., colors.muted_foreground))
            .child(counted(detail.changed_files, "file", "files"))
            .child(diff_stat(&self.theme, detail.additions, detail.deletions))
    }

    fn behind_base(
        &self,
        base: &str,
        stacked: bool,
        freshness: Freshness,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let summary = match freshness.behind_by {
            Some(by) => copy::BEHIND_BASE_BY
                .replace("{base}", base)
                .replace("{commits}", &counted(by, "commit", "commits")),
            None => copy::BEHIND_BASE.replace("{base}", base),
        };
        let trigger = KitButton::new("pull-request-base")
            .ghost()
            .xsmall()
            .icon(if stacked {
                AssetIcon::Layers
            } else {
                AssetIcon::TriangleAlert
            })
            .label(base.to_owned())
            .text_color(self.theme.colors.warning_foreground)
            .accessibility_label(summary.clone());
        let screen = cx.entity().downgrade();
        let busy = self.actions.pending.is_some();
        let muted = self.theme.colors.muted_foreground;
        Popover::new("pull-request-base-popover")
            .trigger(trigger)
            .content(move |_, _, cx| {
                let popover = cx.entity().downgrade();
                let buttons = freshness.methods.iter().map(|method| {
                    let (screen, popover, method) =
                        (screen.clone(), popover.clone(), method.clone());
                    let label = if method == "rebase" {
                        copy::UPDATE_WITH_REBASE
                    } else {
                        copy::UPDATE_BRANCH
                    };
                    Button::new(format!("pull-request-update-{method}"))
                        .label(label)
                        .size(ButtonSize::Xs)
                        .variant(ButtonVariant::Outline)
                        .disabled(busy)
                        .on_click(move |_, window, cx| {
                            let _ = popover.update(cx, |popover, cx| popover.dismiss(window, cx));
                            let _ = screen.update(cx, |this, cx| {
                                let extra = json!({ "updateMethod": method });
                                this.perform("update-branch", extra, cx);
                            });
                        })
                });
                div()
                    .max_w(px(320.))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .text_xs()
                    .child(summary.clone())
                    .child(div().text_color(muted).child(copy::CLEANLY_MERGED))
                    .child(div().flex().gap_2().mt_1().children(buttons))
            })
            .into_any_element()
    }

    pub(in crate::screens::pull_requests) fn select_tab(
        &mut self,
        tab: Tab,
        cx: &mut Context<Self>,
    ) {
        self.tab = tab;
        if tab == Tab::Code {
            self.open_code(cx);
        }
        cx.notify();
    }

    pub(super) fn tab_bar(
        &self,
        detail: &Detail,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let mut tabs = vec![("overview", Tab::Summary, copy::TAB_SUMMARY)];
        if self.guide.enabled {
            tabs.push(("guide", Tab::Guide, copy::TAB_GUIDE));
        }
        tabs.push(("timeline", Tab::Timeline, copy::TAB_TIMELINE));
        if detail.capabilities.diff {
            tabs.push(("code", Tab::Code, copy::TAB_CODE));
        }
        tabs.push(("checks", Tab::Checks, copy::CHECKS));
        let current = tabs.iter().find(|(_, tab, _)| *tab == self.tab);
        let current = current.map(|(id, ..)| *id);
        let shown = tabs
            .iter()
            .map(|&(id, tab, label)| ViewTab {
                id,
                label,
                after: self
                    .checks_state()
                    .filter(|_| tab == Tab::Checks)
                    .map(|state| {
                        let look = checks_look(&self.theme, state);
                        icon(look.icon, 14., look.color).into_any_element()
                    }),
            })
            .collect();
        let screen = cx.entity().downgrade();
        let pick: Pick = Rc::new(move |chosen, _, cx| {
            let Some((_, tab, _)) = tabs.iter().find(|(id, ..)| *id == chosen) else {
                return;
            };
            let _ = screen.update(cx, |this, cx| this.select_tab(*tab, cx));
        });
        let strip = view_tabs(
            &self.theme,
            "pull-request-tab",
            copy::TABS,
            shown,
            current,
            pick,
        );
        let border = self.theme.colors.border;
        div()
            .border_t_1()
            .border_color(border)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_x_2()
                    .pl_1()
                    .pr_4()
                    .child(strip)
                    .child(div().flex_1())
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .children(self.primary_action(detail, cx)),
                    ),
            )
            .when(self.tab == Tab::Timeline, |bar| {
                bar.child(
                    div()
                        .flex()
                        .justify_end()
                        .px_4()
                        .py_1()
                        .border_t_1()
                        .border_color(border)
                        .child(self.timeline_counts(cx)),
                )
            })
    }

    fn timeline_counts(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = self.theme.colors.muted_foreground;
        let activity = self.activity.value.as_deref();
        let failed = activity.is_none() && self.activity.error.is_some();
        let count = |number: Option<usize>| match number {
            Some(number) => grouped(number as u64),
            None if failed => "-".to_owned(),
            None => "…".to_owned(),
        };
        let label = |number: Option<usize>, one: &str, many: &str, unavailable: &str| {
            if failed {
                unavailable.to_owned()
            } else {
                counted(number.unwrap_or(0) as u64, one, many)
            }
        };
        let comments = activity.map(super::model::Activity::total_comments);
        let commits = activity.map(|activity| activity.commits.len());
        let approvals = activity
            .filter(|activity| !activity.comments_truncated)
            .map_or(0, |activity| {
                latest_verdicts(&activity.comments, &activity.commits)
                    .iter()
                    .filter(|verdict| verdict.outcome == Outcome::Approved && !verdict.stale)
                    .count()
            });
        let part = |id: &'static str, hint: String, name: AssetIcon, text: String, color: Hsla| {
            hinted(
                id,
                hint,
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .text_color(color)
                    .child(icon(name, 12., color))
                    .child(text),
            )
        };
        let newest = self.activities.newest_first;
        div()
            .flex()
            .items_center()
            .gap_2()
            .text_size(self.theme.typography.text_2xs)
            .child(part(
                "pull-request-comment-count",
                label(comments, "comment", "comments", copy::COMMENTS_UNAVAILABLE),
                AssetIcon::MessageSquare,
                count(comments),
                muted,
            ))
            .child(part(
                "pull-request-commit-count",
                label(commits, "commit", "commits", copy::COMMITS_UNAVAILABLE),
                AssetIcon::GitCommitHorizontal,
                count(commits),
                muted,
            ))
            .when(approvals > 0, |row| {
                row.child(part(
                    "pull-request-approval-count",
                    counted(approvals as u64, "approval", "approvals"),
                    AssetIcon::CircleCheck,
                    grouped(approvals as u64),
                    self.theme.colors.success_foreground,
                ))
            })
            .child(
                Button::new("pull-request-timeline-order")
                    .label(if newest {
                        copy::NEWEST_FIRST
                    } else {
                        copy::OLDEST_FIRST
                    })
                    .icon(AssetIcon::ArrowDownUp)
                    .size(ButtonSize::Xs)
                    .variant(ButtonVariant::GhostMuted)
                    .aria_label(if newest {
                        copy::SHOW_OLDEST_ACTIVITY
                    } else {
                        copy::SHOW_NEWEST_ACTIVITY
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.activities.newest_first = !this.activities.newest_first;
                        this.changed(cx);
                    })),
            )
            .into_any_element()
    }
}
