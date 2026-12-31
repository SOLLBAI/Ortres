//! What the banners look like.

use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, IconName as AlertIcon};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use ortres_client::provider_skills::text;
use ortres_shared::date_parse::date_parse;
use ortres_shared::date_time::local_wall_ms;
use ortres_shared::orchestration_timing::{format_duration, parse_time_ms};
use serde_json::Value;

use super::state::{ProviderStatus, ThreadError, upcoming};
use super::strings as copy;
use crate::screens::thread::composer::banner::{Banner, NoticeCard, Tone};
use crate::screens::thread::composer::draft::Notice;
use crate::screens::thread::composer::model::catalog::find_model;
use crate::screens::thread::composer::state::{Composer, now_ms, preference};
use crate::screens::thread::page::{PanelTab, ThreadEvent};
use crate::theme::Theme;
use crate::ui::{
    Alert, AlertSurface, AlertVariant, Button, ButtonSize, ButtonVariant, IconButton, InlineButton,
    InlineButtonTone, Spinner, SpinnerSize,
};

fn elapsed(from: Option<i64>, to: i64) -> Option<String> {
    let since = from.map(|from| (to - from).max(1000))?;
    Some(format_duration(since as f64))
}

fn stage_label(id: &str) -> &'static str {
    match id {
        "fetch" => "Fetch base branch",
        "checkout" => "Check out files",
        "submodules" => "Init submodules",
        "setup-script" => "Run setup script",
        _ => "Start agent",
    }
}

fn goal_title(status: Option<&str>, is_working: bool) -> &'static str {
    match status {
        Some("paused") => "Goal paused",
        Some("blocked") => "Goal blocked",
        Some("usage_limited") => "Goal hit a usage limit",
        Some("budget_limited") => "Goal reached its token budget",
        Some("complete") => "Goal complete",
        _ if is_working => "Pursuing goal",
        _ => copy::GOAL_SET,
    }
}

/// `formatGoalTokens`
fn tokens(count: u64) -> String {
    let thousands = (count + 500) / 1000;
    if count < 1000 {
        count.to_string()
    } else if thousands < 1000 {
        format!("{thousands}k")
    } else {
        let millions = format!("{:.1}", count as f64 / 1_000_000.0);
        format!("{}m", millions.trim_end_matches(".0"))
    }
}

/// The usage part of `presentProviderGoal`.
pub(super) fn goal_usage(goal: &Value) -> Option<String> {
    let number = |key| goal.get(key).and_then(Value::as_u64);
    let mut usage = Vec::new();
    if let Some(used) = number("tokensUsed").filter(|used| *used > 0) {
        usage.push(match number("tokenBudget") {
            Some(budget) => format!("{} / {} tokens", tokens(used), tokens(budget)),
            None => format!("{} tokens", tokens(used)),
        });
    }
    if let Some(seconds) = number("timeUsedSeconds").filter(|seconds| *seconds >= 60) {
        usage.push(format_duration(seconds as f64 * 1000.0));
    }
    match number("checks") {
        None | Some(0) => {}
        Some(1) => usage.push("1 check".to_owned()),
        Some(checks) => usage.push(format!("{checks} checks")),
    }
    (!usage.is_empty()).then(|| usage.join(" · "))
}

impl Composer {
    /// The banners above the timeline.
    pub fn draw_banners(&mut self, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::installed(cx);
        let (width, gutter) = (
            theme.sizes.chat_content_max_width,
            theme.sizes.workspace_gutter,
        );
        let provider = self.provider_status(cx);
        let provider = provider.filter(|status| !self.is_dismissed(&status.key, cx));
        let provider = provider.map(|status| self.provider_banner(status, cx));
        // The banner above the box tells about a limit, with what to do about it.
        let error = self.banners.error.clone().filter(|error| {
            self.limit_recovery(cx).is_none() && !self.is_dismissed(&self.error_key(error), cx)
        });
        let error = error.map(|error| self.error_banner(&error, cx));
        let setup = self.setup().map(|setup| self.setup_card(&setup, cx));
        if provider.is_none() && error.is_none() && setup.is_none() {
            return Empty.into_any_element();
        }
        div()
            .w_full()
            .px(gutter)
            .pt_3()
            .flex()
            .justify_center()
            .child(
                div()
                    .w_full()
                    .max_w(width)
                    .flex()
                    .flex_col()
                    .gap_2()
                    .children(provider)
                    .children(error)
                    .children(setup),
            )
            .into_any_element()
    }

    fn provider_banner(&self, status: ProviderStatus, cx: &mut Context<Self>) -> AnyElement {
        let is_refreshing = self.banners.refreshing;
        let (key, instance_id) = (status.key, status.instance_id);
        let setup = status.has_setup.then(|| {
            InlineButton::new("provider-setup", copy::OPEN_SETUP)
                .on_click(|_, _, cx| crate::shell::navigate(copy::SETUP_PATH, cx))
        });
        let refresh = Button::new("provider-refresh")
            .label(if is_refreshing {
                copy::REFRESHING
            } else {
                copy::REFRESH
            })
            .aria_label(format!("Refresh {} provider status", status.name))
            .size(ButtonSize::Xs)
            .variant(ButtonVariant::Outline)
            .disabled(is_refreshing || !self.is_connected(cx))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.refresh_provider(instance_id.clone(), cx);
            }));
        let level = if status.is_warning {
            "warning"
        } else {
            "error"
        };
        let dismiss = IconButton::new("provider-dismiss", IconName::X)
            .label(format!("Dismiss {} provider {level}", status.name))
            .size(ButtonSize::IconXs)
            .variant(ButtonVariant::GhostMuted)
            .on_click(cx.listener(move |this, _, _, cx| this.dismiss_banner(key.clone(), cx)));
        Alert::new("provider-status")
            .icon(AlertIcon::Info)
            .variant(if status.is_warning {
                AlertVariant::Warning
            } else {
                AlertVariant::Error
            })
            .surface(AlertSurface::Glass)
            .title(status.title)
            .description(status.message)
            .below(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_end()
                    .gap_3()
                    .children(setup)
                    .child(refresh),
            )
            .action(dismiss)
            .into_any_element()
    }

    fn switch_button(&self, cx: &mut Context<Self>) -> Option<InlineButton> {
        (self.banners.can_switch && self.can_operate(cx)).then(|| {
            InlineButton::new("switch-harness", copy::SWITCH_HARNESS)
                .on_click(cx.listener(|this, _, window, cx| this.open_models(window, cx)))
        })
    }

    fn copy_request(&self, cx: &mut Context<Self>) -> Button {
        Button::new("copy-admin-request")
            .label(copy::COPY_REQUEST)
            .size(ButtonSize::Xs)
            .variant(ButtonVariant::Ghost)
            .on_click(cx.listener(|this, _, window, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(copy::ADMIN_REQUEST.to_owned()));
                let notice = Notice::info(copy::REQUEST_COPIED).detail(copy::REQUEST_COPIED_DETAIL);
                this.report(notice, window, cx);
            }))
    }

    fn error_banner(&self, error: &ThreadError, cx: &mut Context<Self>) -> AnyElement {
        let key = self.error_key(error);
        let is_chatgpt = error.is_chatgpt_limit();
        let offers_switch =
            error.is_usage_limit() || error.class.as_deref() == Some("provider_error");
        let offers_switch = offers_switch && self.banners.can_switch && self.can_operate(cx);
        let switch = offers_switch.then(|| {
            Button::new("error-switch-harness")
                .label(copy::SWITCH_HARNESS)
                .size(ButtonSize::Sm)
                .variant(ButtonVariant::Outline)
                .on_click(cx.listener(|this, _, window, cx| this.open_models(window, cx)))
        });
        let request = error.is_workspace_limit().then(|| {
            let button = self.copy_request(cx).size(ButtonSize::Sm);
            button.variant(ButtonVariant::Default)
        });
        let dismiss = IconButton::new("error-dismiss", IconName::X)
            .label(copy::DISMISS_ERROR)
            .size(ButtonSize::IconXs)
            .variant(ButtonVariant::Ghost)
            .on_click(cx.listener(move |this, _, _, cx| this.dismiss_banner(key.clone(), cx)));
        let words = if error.is_workspace_limit() {
            copy::WORKSPACE_LIMIT.to_owned()
        } else {
            error.words()
        };
        Alert::new("thread-error")
            .icon(AlertIcon::CircleAlert)
            .variant(if error.is_usage_limit() || is_chatgpt {
                AlertVariant::Warning
            } else {
                AlertVariant::Error
            })
            .surface(AlertSurface::Glass)
            .when(is_chatgpt, |alert| alert.title(copy::CHATGPT_LIMIT))
            .description(words)
            .action(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .children(request)
                    .children(switch)
                    .child(dismiss),
            )
            .into_any_element()
    }

    /// The banners that hang on the message box.
    pub fn draw_banner_stack(&mut self, cx: &mut Context<Self>) -> Vec<Banner> {
        let mut rows = Vec::new();
        rows.extend(self.away_row(cx));
        if let Some(row) = self.limit_row(cx) {
            rows.push(row);
        }
        if !self.banners.extensions.is_empty() {
            rows.push(NoticeCard {
                id: "extension-status",
                icon: IconName::ChevronRight,
                tone: Tone::Neutral,
                title: format!("Pi · {}", self.banners.extensions.join(" · ")).into(),
                description: None,
                actions: Vec::new(),
            });
        }
        rows.extend(self.fallback_row(cx));
        rows.extend(self.goal_row(cx));
        rows.extend(self.child_row(cx));
        rows.extend(self.background_row(cx));
        rows.extend(self.stop_row(cx));
        rows.extend(self.branch_row(cx));
        rows.into_iter().map(|row| row.banner(cx)).collect()
    }

    fn limit_row(&self, cx: &mut Context<Self>) -> Option<NoticeCard> {
        let (error, recovery) = self.limit_recovery(cx)?;
        let is_saving = self.banners.changing_recovery;
        let mut actions = Vec::new();
        if recovery.can_schedule {
            let (resumes, is_snoozed) = (recovery.resumes, recovery.is_snoozed);
            let resume = match (is_saving, resumes, recovery.reset_passed) {
                (true, ..) => copy::SAVING,
                (_, true, _) => copy::CANCEL_RESUME,
                (_, _, true) => copy::RESUME_NOW,
                _ => copy::RESUME_AT_RESET,
            };
            let snooze = match (is_saving, is_snoozed) {
                (true, _) => copy::SAVING,
                (_, true) => copy::WAKE,
                _ => copy::SNOOZE,
            };
            let resume = InlineButton::new("limit-resume", resume)
                .disabled(is_saving)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.change_recovery("autoResume", !resumes, window, cx);
                }));
            let snooze = InlineButton::new("limit-snooze", snooze)
                .disabled(is_saving || (!is_snoozed && recovery.reset_passed))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.change_recovery("snooze", !is_snoozed, window, cx);
                }));
            actions.push(resume.into_any_element());
            actions.push(snooze.into_any_element());
        }
        actions.extend(self.switch_button(cx).map(IntoElement::into_any_element));
        if error.is_workspace_limit() {
            actions.push(self.copy_request(cx).into_any_element());
        }
        Some(NoticeCard {
            id: "usage-limit",
            icon: IconName::Gauge,
            tone: Tone::Warning,
            title: if error.is_chatgpt_limit() {
                copy::CHATGPT_LIMIT.into()
            } else {
                copy::LIMIT.into()
            },
            description: Some(if error.is_workspace_limit() {
                copy::WORKSPACE_LIMIT.into()
            } else {
                recovery.description.into()
            }),
            actions,
        })
    }

    /// "Using {model}": a new thread starts with the fallback model, the default being out of
    /// usage (`modelFallbackBannerItem`).
    fn fallback_row(&self, cx: &mut Context<Self>) -> Option<NoticeCard> {
        let is_picked = self.picks.model.is_some() || self.picks.fanout.is_some();
        if self.thread_id().is_some() || is_picked {
            return None;
        }
        let (selection, fallback) = self.new_thread_model(cx)?;
        let fallback = fallback?;
        let provider = &fallback.provider;
        let key = format!(
            "fallback:{}:{}",
            text(provider, "instanceId").unwrap_or_default(),
            fallback.resets_at.as_deref().unwrap_or_default()
        );
        if self.is_dismissed(&key, cx) {
            return None;
        }
        let config = self.config(cx);
        let name = |selection: &Value| {
            let slug = text(selection, "model").unwrap_or_default();
            let id = text(selection, "instanceId").unwrap_or_default();
            let model = config
                .as_deref()
                .and_then(|config| find_model(config, id, slug));
            let name = model.and_then(|model| text(model, "name"));
            name.unwrap_or(slug).to_owned()
        };
        let who = text(provider, "displayName")
            .or_else(|| text(provider, "driver"))
            .unwrap_or_default();
        let is_24_hour =
            preference(cx, "timestampFormat").and_then(Value::as_str) == Some("24-hour");
        let wall = |ms| local_wall_ms(ms).unwrap_or(ms);
        let resets = fallback.resets_at.as_deref().and_then(date_parse);
        let description = match resets {
            Some(at) => {
                let when = upcoming(wall(at), wall(now_ms()), is_24_hour);
                format!("{who} is out of usage · resets {when}")
            }
            None => format!("{who} is out of usage"),
        };
        let default = fallback.default.clone();
        let use_default = InlineButton::new("fallback-use", format!("Use {}", name(&default)))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.picks.model = Some(default.clone());
                cx.notify();
            }));
        let dismiss = IconButton::new("fallback-dismiss", IconName::X)
            .label(copy::DISMISS_FALLBACK)
            .tooltip(copy::DISMISS_FALLBACK)
            .variant(ButtonVariant::GhostMuted)
            .size(ButtonSize::IconXs)
            .on_click(cx.listener(move |this, _, _, cx| this.dismiss_banner(key.clone(), cx)));
        Some(NoticeCard {
            id: "fallback-model",
            icon: IconName::Gauge,
            tone: Tone::Neutral,
            title: format!("Using {}", name(&selection)).into(),
            description: Some(description.into()),
            actions: vec![use_default.into_any_element(), dismiss.into_any_element()],
        })
    }

    fn goal_row(&self, cx: &mut Context<Self>) -> Option<NoticeCard> {
        let goal = self.banners.goal.as_ref()?;
        let status = text(goal, "status");
        let title = goal_title(status, self.info.running);
        let mut actions = Vec::new();
        let can_resume = !matches!(status, Some("active" | "complete")) && !self.info.running;
        if can_resume {
            let resume = InlineButton::new("goal-resume", copy::RESUME_GOAL).on_click(cx.listener(
                |this, _, window, cx| {
                    this.send_command("/goal resume", window, cx);
                },
            ));
            actions.push(resume.into_any_element());
        }
        let clear = InlineButton::new("goal-clear", copy::CLEAR_GOAL)
            .tone(InlineButtonTone::Muted)
            .on_click(cx.listener(|this, _, window, cx| {
                this.send_command("/goal clear", window, cx);
            }));
        actions.push(clear.into_any_element());
        Some(NoticeCard {
            id: "goal",
            icon: IconName::Target,
            tone: Tone::Neutral,
            title: match goal_usage(goal) {
                Some(usage) => format!("{title} · {usage}").into(),
                None => title.into(),
            },
            description: text(goal, "objective").map(|words| words.to_owned().into()),
            actions,
        })
    }

    fn stop_row(&self, cx: &mut Context<Self>) -> Option<NoticeCard> {
        let stop = self.banners.stop.as_ref()?;
        let colors = Theme::installed(cx).colors;
        let mut actions = Vec::new();
        if let Some(elapsed) = elapsed(stop.requested_at, now_ms()) {
            let elapsed = div().text_color(colors.muted_foreground).child(elapsed);
            actions.push(elapsed.into_any_element());
        }
        if stop.is_unresponsive && self.can_force_stop(cx) {
            let is_stopping = self.banners.force_stopping;
            let label = if is_stopping {
                copy::FORCE_STOPPING
            } else {
                copy::FORCE_STOP
            };
            let force = InlineButton::new("force-stop", label)
                .disabled(is_stopping)
                .on_click(cx.listener(|this, _, window, cx| this.force_stop(window, cx)));
            actions.push(force.into_any_element());
        }
        Some(NoticeCard {
            id: "run-stop",
            icon: if stop.is_unresponsive {
                IconName::TriangleAlert
            } else {
                IconName::CircleStop
            },
            tone: if stop.is_unresponsive {
                Tone::Warning
            } else {
                Tone::Neutral
            },
            title: if stop.is_unresponsive {
                copy::UNRESPONSIVE.into()
            } else {
                copy::STOPPING.into()
            },
            description: stop
                .is_unresponsive
                .then(|| copy::UNRESPONSIVE_DETAIL.into()),
            actions,
        })
    }

    pub fn setup_card(&self, setup: &Value, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::installed(cx);
        let (colors, sizes) = (theme.colors, theme.sizes);
        let code = theme.typography.code_font_family.clone();
        let at = |value: &Value, key: &str| text(value, key).and_then(parse_time_ms);
        let ended = at(setup, "endedAt");
        let until = ended.unwrap_or_else(now_ms);
        let is_running = text(setup, "phase") == Some("running");
        let stages = setup.get("stages").and_then(Value::as_array);
        let stages: Vec<&Value> = stages.into_iter().flatten().collect();
        // While it runs, and once it is done, the stages speak for themselves.
        let header = match text(setup, "phase") {
            Some("failed") => Some((copy::SETUP_FAILED, colors.destructive_foreground)),
            Some("cancelled") => Some((copy::SETUP_CANCELLED, colors.muted_foreground)),
            _ => None,
        };
        let script = setup.get("setupScript").filter(|script| script.is_object());
        let mut lines: Vec<AnyElement> = Vec::new();
        for (index, stage) in stages.iter().enumerate() {
            let id = text(stage, "id").unwrap_or_default();
            let status = text(stage, "status").unwrap_or_default();
            let name = script.filter(|_| id == "setup-script");
            let name = name.and_then(|script| text(script, "name"));
            let (icon, tone) = match status {
                "done" => (IconName::Check, colors.secondary_label),
                "failed" => (IconName::X, colors.destructive_foreground),
                "warning" => (IconName::CircleAlert, colors.warning_foreground),
                "skipped" => (IconName::Minus, colors.secondary_label),
                _ => (IconName::Circle, colors.secondary_label),
            };
            let icon = if status == "running" {
                Spinner::new(format!("setup-stage-{index}"))
                    .size(SpinnerSize::Sm)
                    .into_any_element()
            } else {
                Icon::new(icon)
                    .size(px(16.))
                    .text_color(colors.icon_muted)
                    .into_any_element()
            };
            let percent = stage.get("percent").and_then(Value::as_u64);
            let detail = match percent {
                Some(percent) if id == "checkout" && status == "running" => {
                    Some(format!("{percent}%"))
                }
                _ => text(stage, "detail").map(str::to_owned),
            };
            let detail = detail.or_else(|| (status == "skipped").then(|| copy::SKIPPED.to_owned()));
            let ended = at(stage, "endedAt").unwrap_or(until);
            let duration = elapsed(at(stage, "startedAt"), ended);
            let duration = duration.filter(|_| !matches!(status, "pending" | "skipped"));
            lines.push(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .min_h(px(28.))
                    .px_1()
                    .text_color(tone)
                    .child(
                        div()
                            .flex_none()
                            .when(status == "pending", |icon| icon.opacity(0.4))
                            .child(icon),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .child(name.unwrap_or(stage_label(id)).to_owned()),
                    )
                    .child(div().flex_1())
                    .children(detail.filter(|_| status != "pending").map(|detail| {
                        div()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(colors.muted_foreground)
                            .child(detail)
                    }))
                    .children(duration.map(|duration| {
                        div()
                            .flex_none()
                            .text_xs()
                            .text_color(colors.muted_foreground)
                            .child(duration)
                    }))
                    .into_any_element(),
            );
            let tail = stage.get("tail").and_then(Value::as_array);
            let tail: Vec<&str> = tail
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            if matches!(status, "failed" | "running") && !tail.is_empty() {
                // `OUTPUT_TAIL_LINES`
                let shown = &tail[tail.len().saturating_sub(4)..];
                let has_failed = status == "failed";
                lines.push(
                    div()
                        .ml_8()
                        .mb_1()
                        .px_2p5()
                        .py(px(6.))
                        .overflow_hidden()
                        .rounded(sizes.radius_md)
                        .border_1()
                        .border_color(if has_failed {
                            colors.destructive.opacity(0.2)
                        } else {
                            colors.border
                        })
                        .bg(if has_failed {
                            colors.error_surface
                        } else {
                            colors.code_background
                        })
                        .text_color(if has_failed {
                            colors.destructive_foreground
                        } else {
                            colors.muted_foreground
                        })
                        .font_family(code.clone())
                        .text_size(theme.typography.text_2xs)
                        .line_height(relative(1.625))
                        .children(
                            shown
                                .iter()
                                .map(|line| div().truncate().child(line.to_string())),
                        )
                        .into_any_element(),
                );
            }
        }
        let error = text(setup, "error").filter(|_| text(setup, "phase") == Some("failed"));
        let error = error.map(|error| {
            div()
                .mt_1()
                .ml_8()
                .text_xs()
                .text_color(colors.muted_foreground)
                .child(error.to_owned())
        });
        let shows_details = self.banners.shows_details;
        let details = [
            ("Branch", text(setup, "branch")),
            ("Base", text(setup, "baseRef")),
            ("Path", text(setup, "worktreePath")),
            ("Setup", script.and_then(|script| text(script, "command"))),
        ];
        let details = details.into_iter().filter_map(|(label, value)| {
            Some(
                div()
                    .flex()
                    .gap_3()
                    .text_xs()
                    .text_color(colors.muted_foreground)
                    .child(
                        div()
                            .w(px(40.))
                            .flex_none()
                            .text_color(colors.foreground.opacity(0.8))
                            .child(label),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_family(code.clone())
                            .child(value?.to_owned()),
                    ),
            )
        });
        let details: Vec<Div> = details.collect();
        let small = |id: &'static str, icon: IconName, label: &'static str| {
            Button::new(id)
                .icon(icon)
                .label(label)
                .size(ButtonSize::Xs)
                .variant(ButtonVariant::GhostMuted)
        };
        let toggle = if shows_details {
            IconName::ChevronDown
        } else {
            IconName::ChevronRight
        };
        let has_script_output = stages.iter().any(|stage| {
            text(stage, "id") == Some("setup-script") && text(stage, "status") != Some("pending")
        });
        let buttons = div()
            .mt(px(2.))
            .ml(px(17.))
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(2.))
            .child(
                small("setup-details", toggle, copy::DETAILS).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.banners.shows_details = !this.banners.shows_details;
                        cx.notify();
                    },
                )),
            )
            .when(has_script_output, |row| {
                let open = small("setup-terminal", IconName::Terminal, copy::OPEN_TERMINAL);
                row.child(open.on_click(cx.listener(|this, _, _, cx| {
                    if let Some(context) = this.context() {
                        context.update(cx, |_, cx| {
                            cx.emit(ThreadEvent::OpenPanel(PanelTab::Terminal));
                        });
                    }
                })))
            })
            .when(is_running, |row| {
                let cancel = small("setup-cancel", IconName::X, copy::CANCEL);
                row.child(cancel.on_click(cx.listener(|this, _, _, cx| this.cancel_setup(cx))))
            });
        div()
            .id("worktree-setup")
            .role(Role::Group)
            .aria_label(copy::SETUP)
            .text_sm()
            .children(header.map(|(title, tone)| {
                let duration = elapsed(at(setup, "startedAt"), until);
                div()
                    .mb(px(6.))
                    .pt_1()
                    .pb_2()
                    .border_b_1()
                    .border_color(colors.border.opacity(0.6))
                    .child(
                        div()
                            .h(px(24.))
                            .px_1()
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_color(tone)
                            .child(div().min_w_0().truncate().child(title))
                            .child(
                                div()
                                    .ml_auto()
                                    .flex_none()
                                    .text_xs()
                                    .text_color(colors.muted_foreground)
                                    .children(duration),
                            ),
                    )
            }))
            .children(lines)
            .children(error)
            .child(buttons)
            .when(shows_details, |card| {
                let details = div()
                    .mt_1()
                    .mb(px(6.))
                    .ml_8()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .children(details);
                card.child(details)
            })
            .into_any_element()
    }
}
