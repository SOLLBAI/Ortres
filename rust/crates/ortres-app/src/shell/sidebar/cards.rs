//! The parts of a row beside its title: the marks, the status, and the lines of a card
//! (`SidebarThreadRow.tsx`).

use gpui_kit::assets::IconName;
use gpui_kit::base::h_flex;
use gpui_kit::component::button::{Button as KitButton, ButtonVariants as _};
use gpui_kit::component::menu::DropdownMenu as _;
use gpui_kit::component::{Icon, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::list::{Kind, ThreadRow};
use super::marks::{PrBadge, PrState, pull_request_badge};
use super::menu::{OnPick, Pick, fill, snooze_entries};
use super::model::{Section, Status};
use super::rows::{Tone, trailing_label};
use super::{SidebarView, snooze, strings};
use crate::live::commands::twelve_hour;
use crate::screens::thread::page::Layout;
use crate::theme::{self, Theme};
use crate::ui::{InlineButton, Tooltip};

/// `formatWorkingDurationLabel`
pub fn working_duration(elapsed_ms: i64) -> String {
    let seconds = elapsed_ms.max(0) / 1000;
    let minutes = seconds / 60;
    if seconds < 60 {
        format!("{seconds}s")
    } else if minutes < 60 {
        format!("{minutes}m")
    } else {
        format!("{}h {}m", minutes / 60, minutes % 60)
    }
}

/// `TOP_STATUS_ICONS`
pub(super) fn status_icon(row: &ThreadRow) -> Option<IconName> {
    Some(match row.status {
        Status::Preparing | Status::Working => IconName::CircleDashed,
        Status::Waiting => IconName::CircleDotDashed,
        Status::Input => IconName::MessageCircleQuestionMark,
        Status::Request => IconName::UserRound,
        Status::Approval => IconName::ShieldQuestionMark,
        Status::Failed | Status::Limited => IconName::CircleAlert,
        Status::Ready if row.woke => IconName::AlarmClock,
        Status::Ready if row.unread => IconName::CircleCheck,
        Status::Ready => return None,
    })
}

fn pr_icon(badge: &PrBadge, theme: &Theme) -> (IconName, Hsla) {
    let colors = &theme.colors;
    let tone = match badge.state {
        PrState::Open => colors.success_foreground,
        PrState::Closed => colors.error_foreground,
        PrState::Merged => theme::github_alert_colors(theme, "important").1,
        PrState::Draft | PrState::Unknown => colors.muted_foreground,
    };
    let icon = match badge.state {
        _ if badge.is_stack => IconName::Layers,
        PrState::Draft => IconName::GitPullRequestDraft,
        PrState::Closed => IconName::GitPullRequestClosed,
        PrState::Merged => IconName::GitMerge,
        PrState::Open | PrState::Unknown => IconName::GitPullRequestArrow,
    };
    (icon, tone)
}

/// An icon and a short text that opens something (`ThreadLinkBadge`).
fn link_badge(
    id: &'static str,
    icon: IconName,
    tone: Hsla,
    text: String,
    label: String,
) -> Stateful<Div> {
    let hint = SharedString::from(label.clone());
    h_flex()
        .id(id)
        .flex_none()
        .gap_1()
        .text_xs()
        .text_color(tone)
        .aria_label(label)
        .tooltip(move |window, cx| Tooltip::new(hint.clone()).build(window, cx))
        .child(Icon::new(icon).size(px(12.)).text_color(tone))
        .child(div().max_w(px(64.)).truncate().child(text))
}

impl SidebarView {
    /// The mark of running terminals; it opens the thread with its terminal drawer.
    pub(super) fn terminal_mark(
        &self,
        thread: &ThreadRow,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let count = self
            .extras
            .running(&self.environment_of(&thread.id), &thread.id);
        let label = match count {
            0 => return None,
            1 => strings::TERMINAL_ONE.to_owned(),
            _ => strings::TERMINALS.replace("{count}", &count.to_string()),
        };
        let hint = SharedString::from(label.clone());
        let id = thread.id.clone();
        let mark = div()
            .id("row-terminal")
            .flex_none()
            .aria_label(label)
            .tooltip(move |window, cx| Tooltip::new(hint.clone()).build(window, cx))
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                Layout::set_drawer(&id, true, cx);
                this.open(&id, cx);
            }))
            .child(
                Icon::new(IconName::Terminal)
                    .size(px(14.))
                    .text_color(self.theme.colors.info_foreground),
            );
        Some(mark.into_any_element())
    }

    pub(super) fn issue_badge(
        &self,
        thread: &ThreadRow,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let first = thread.issues.first()?;
        let field = |name: &str| first[name].as_str().unwrap_or_default();
        let environment = self.environment_of(&thread.id);
        let state = self.extras.issue_state(&environment, &thread.issues);
        let muted = self.theme.colors.muted_foreground;
        let (icon, tone) = match state {
            None => (IconName::CircleDot, muted),
            Some(state) if state["category"] == "open" => {
                (IconName::CircleDot, self.theme.colors.success_foreground)
            }
            Some(state) if state["closeReason"].as_str().unwrap_or("completed") != "completed" => {
                (IconName::CircleSlash, muted)
            }
            Some(_) => (
                IconName::CircleCheck,
                theme::github_alert_colors(&self.theme, "important").1,
            ),
        };
        let count = thread.issues.len();
        let (text, label) = if count == 1 {
            let key = field("displayKey");
            (
                key.strip_prefix('#').unwrap_or(key).to_owned(),
                format!("Issue {key}: {}", field("title")),
            )
        } else {
            (count.to_string(), format!("{count} linked issues"))
        };
        let id = thread.id.clone();
        let badge = link_badge("row-issue", icon, tone, text, label).on_click(cx.listener(
            move |this, _, _, cx| {
                cx.stop_propagation();
                this.open(&id, cx);
            },
        ));
        Some(badge.into_any_element())
    }

    fn pr_badge(&self, thread: &ThreadRow, cx: &mut Context<Self>) -> Option<AnyElement> {
        let badge = pull_request_badge(&thread.pull_requests)?;
        let (icon, tone) = pr_icon(&badge, &self.theme);
        let id = thread.id.clone();
        let url = badge.url;
        let badge = link_badge("row-pull-request", icon, tone, badge.text, badge.label).on_click(
            cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                match &url {
                    Some(url) => cx.open_url(url),
                    None => this.open(&id, cx),
                }
            }),
        );
        Some(badge.into_any_element())
    }

    pub(super) fn profile_chip(&self, thread: &ThreadRow) -> Option<AnyElement> {
        let environment = self.environment_of(&thread.id);
        let profile = self
            .extras
            .profile(&environment, thread.profile.as_deref()?)?;
        let colors = &self.theme.colors;
        let chip = h_flex()
            .id("row-profile")
            .flex_none()
            .gap_1()
            .text_xs()
            .text_color(colors.sidebar_secondary_label)
            .when(profile.is_missing, |chip| chip.opacity(0.6))
            .map(|chip| match profile.icon {
                Some(icon) => chip.child(div().flex_none().child(icon)),
                None => chip.child(
                    div()
                        .opacity(0.6)
                        .child(Icon::new(IconName::Bot).size(px(12.))),
                ),
            })
            .child(div().max_w(px(96.)).truncate().child(profile.name));
        Some(chip.into_any_element())
    }

    /// Whether a row has anything for its second line besides the provider.
    pub(super) fn has_meta(&self, thread: &ThreadRow) -> bool {
        self.sources.machine_of(&thread.id).is_some()
            || !thread.issues.is_empty()
            || pull_request_badge(&thread.pull_requests).is_some()
            || self
                .extras
                .running(&self.environment_of(&thread.id), &thread.id)
                > 0
    }

    /// The second line: where the thread runs, its marks and its provider.
    pub(super) fn meta_line(&self, thread: &ThreadRow, cx: &mut Context<Self>) -> Div {
        let muted = self.theme.colors.sidebar_secondary_label;
        let machine = self.sources.machine_of(&thread.id).map(str::to_owned);
        let place = match machine {
            Some(name) => h_flex()
                .flex_1()
                .min_w_0()
                .gap_1p5()
                .child(Icon::new(IconName::Server).size(px(14.)).text_color(muted))
                .child(div().min_w_0().truncate().child(name)),
            None => div().flex_1(),
        };
        let shows_provider = thread.pinned || self.list.shows_card_providers;
        h_flex()
            .w_full()
            .min_w_0()
            .h(px(16.))
            .gap_1p5()
            .text_xs()
            .text_color(muted)
            .child(place)
            .children(self.terminal_mark(thread, cx))
            .children(self.pr_badge(thread, cx))
            .children(self.issue_badge(thread, cx))
            .children(
                self.render_provider(thread)
                    .filter(|_| shows_provider || self.list.shows_card_providers),
            )
    }

    /// The status with its duration, or how old the thread is, as a card says it.
    fn card_status(&self, thread: &ThreadRow) -> Div {
        let (mut label, tone) = trailing_label(thread, self.now_ms);
        let icon = status_icon(thread).filter(|_| thread.wake_ms.is_none());
        if let Some(since) = thread.since_ms
            && matches!(
                thread.status,
                Status::Preparing | Status::Working | Status::Waiting
            )
        {
            label = format!("{label} {}", working_duration(self.now_ms - since));
        }
        h_flex()
            .flex_none()
            .gap_1()
            .text_xs()
            .text_color(tone.color(&self.theme))
            .when(tone != Tone::Age, |row| row.font_weight(FontWeight::MEDIUM))
            .children(icon.map(|icon| Icon::new(icon).size(px(16.))))
            .child(label)
    }

    /// The top line's end of a card: the status, under its buttons while the row is pointed at,
    /// and the menu.
    pub(super) fn card_slot(
        &self,
        thread: &ThreadRow,
        ground: Hsla,
        menu_button: AnyElement,
        on_pick: &OnPick,
        cx: &mut Context<Self>,
    ) -> Div {
        let id = thread.id.clone();
        let actions_allowed = self.settings.loaded;
        let can_snooze = actions_allowed
            && thread.can_snooze
            && matches!(thread.section, Section::Pinned | Section::Active);
        let presets = snooze::presets(
            self.config_of(&thread.id),
            self.now_ms,
            twelve_hour(&self.preferences),
        );
        let entries = snooze_entries(&presets);
        let on_pick = on_pick.clone();
        let is_woke = thread.woke && thread.status == Status::Ready;
        let discard = self.unsent.contains(&id) && self.open_thread.as_deref() != Some(id.as_str());
        let buttons = h_flex()
            .h_full()
            .gap_1()
            .bg(ground)
            .when(!is_woke, |row| row.absolute().right_0().top_0().bottom_0())
            .invisible()
            .group_hover("sidebar-row", |row| row.visible())
            .when(discard, |row| {
                let id = id.clone();
                row.child(
                    KitButton::new("row-discard-draft")
                        .icon(IconName::X)
                        .ghost()
                        .xsmall()
                        .tab_stop(false)
                        .accessibility_label(strings::DISCARD_DRAFT)
                        .tooltip(strings::DISCARD_DRAFT)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            let environment = this.environment_of(&id);
                            crate::screens::thread::composer::state::discard(
                                &environment,
                                &id,
                                window,
                                cx,
                            );
                            cx.notify();
                        })),
                )
            })
            .when(can_snooze, |row| {
                row.child(
                    KitButton::new("row-snooze")
                        .icon(IconName::Clock)
                        .ghost()
                        .xsmall()
                        .tab_stop(false)
                        .accessibility_label(strings::SNOOZE_THREAD)
                        .tooltip(strings::SNOOZE_THREAD)
                        .dropdown_menu(move |menu, window, cx| {
                            fill(menu, &entries, &on_pick, window, cx)
                        }),
                )
            })
            .when(actions_allowed, |row| {
                let id = id.clone();
                row.child(
                    InlineButton::new("row-settle", strings::SETTLE_SHORT).on_click(cx.listener(
                        move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.pick(&id, Pick::Settle, window, cx);
                        },
                    )),
                )
            });
        let status = if is_woke {
            self.render_status(thread, strings::WOKE.to_owned(), Tone::Warning, cx)
        } else {
            self.card_status(thread)
                .group_hover("sidebar-row", |status| status.invisible())
                .into_any_element()
        };
        h_flex()
            .h_full()
            .flex_none()
            .gap_1()
            .child(
                h_flex()
                    .relative()
                    .h_full()
                    .justify_end()
                    .min_w(px(32.))
                    .child(status)
                    .child(buttons),
            )
            .child(menu_button)
    }

    /// The mark left of a card's title, and beside a slim row's.
    pub(super) fn row_project_icon(
        &mut self,
        thread: &ThreadRow,
        kind: Kind,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if kind == Kind::Plain {
            return None;
        }
        let environment = self.environment_of(&thread.id);
        let icon = self.project_icon(environment, &thread.project_icon, cx);
        // Rows that need nothing keep their project's mark back.
        let is_open = self.open_thread.as_deref() == Some(thread.id.as_str());
        let faded = kind == Kind::Slim && (!is_open || thread.section == Section::Settled);
        Some(
            div()
                .flex_none()
                .when(faded, |mark| {
                    mark.opacity(0.4)
                        .group_hover("sidebar-row", |mark| mark.opacity(1.))
                })
                .child(icon),
        )
    }
}
