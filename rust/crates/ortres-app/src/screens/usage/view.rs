//! The page of `UsagePage.tsx`: header, summary and chart, totals, shares and breakdown.

use std::collections::BTreeSet;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button as KitButton, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::popover::{Popover, PopoverState};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Map, Value, json};

use super::limits::{self, LimitsScreen};
use super::*;
use crate::data::PermissionStatus;
use crate::live::commands::now_ms;
use crate::live::{self, Live};
use crate::screens::thread::timeline::clock::Clock;
use crate::shell::Kept;
use crate::ui::BrandIcon;
use crate::ui::Control as _;
use crate::ui::{
    Button, ButtonSize, ButtonVariant, Dialog, IconButton, SegmentedTab, SegmentedTabs, Skeleton,
    SkeletonShape, ToastPosition, ToastStack,
};

/// What the page reads from the servers.
#[derive(Default)]
struct Server {
    /// The period of the summaries held or asked for.
    window_days: u32,
    /// Every environment, the app's own first.
    sources: Vec<Source>,
    /// What the environments that are counted said, as one.
    summary: Option<Value>,
    /// Counts requests, so a late answer for another period is dropped.
    asked: u64,
    /// The first and last instant of the past day that was asked for.
    times: Option<(String, String)>,
}

#[derive(Default)]
struct Source {
    id: String,
    config: Option<Arc<Value>>,
    summary: Option<Value>,
    error: Option<String>,
    /// The request that is on its way.
    asked: Option<u64>,
}

impl Source {
    fn label(&self) -> &str {
        let config = self.config.as_deref();
        config
            .and_then(|config| config["environment"]["label"].as_str())
            .unwrap_or("Environment")
    }
}

/// Whether the session with this environment may read what usage is made of.
fn may_read(environment_id: &str, cx: &App) -> bool {
    let data = Live::get(cx).and_then(Live::data);
    let environment = data.and_then(|data| data.environment(Some(environment_id)).ok());
    match environment.map(|environment| environment.permission_status()) {
        Some(PermissionStatus::Granted(held)) => held.iter().any(|held| held == "diagnostics:read"),
        Some(PermissionStatus::Unknown) => true,
        None => false,
    }
}

/// The window width from which the header has room for the dates (the web's `@7xl`).
const WIDE: f32 = 1336.;

pub struct UsageScreen {
    theme: Theme,
    model: UsageModel,
    on_command: OnUsageCommand,
    pub(super) scroll_top: f32,
    viewport_height: f32,
    viewport_width: f32,
    server: Option<(Server, Subscription)>,
    /// Made when the tab or the price dialog is first shown: it asks the providers for limits.
    limits: Option<(Entity<LimitsScreen>, Subscription)>,
    /// The chart under the pointer and the period of it.
    hovered: Option<(&'static str, usize)>,
    /// Where the pointer is over that chart; the card beside it follows.
    pointer: Point<Pixels>,
}

impl UsageScreen {
    pub fn new(theme: Theme, model: UsageModel, on_command: OnUsageCommand) -> Self {
        Self {
            theme,
            model,
            on_command,
            scroll_top: 0.0,
            viewport_height: 720.0,
            viewport_width: 0.0,
            server: None,
            limits: None,
            hovered: None,
            pointer: Point::default(),
        }
    }

    /// The page of the running app, fed by the server.
    pub(super) fn connected(cx: &mut Context<Self>) -> Self {
        let live = cx.observe_global::<Live>(|this, cx| this.sync(cx));
        let mut this = Self::new(
            Theme::installed(cx).clone(),
            UsageModel::from_fixture(&json!({ "environments": [], "hasLimits": false })),
            Arc::new(|_| ActionOutcome::Success),
        );
        this.server = Some((Server::default(), live));
        this.sync(cx);
        this
    }

    pub fn model(&self) -> &UsageModel {
        &self.model
    }

    pub fn scroll_to(&mut self, scroll_top: f32) {
        self.scroll_top = scroll_top.max(0.0);
    }

    pub fn scroll_by(&mut self, delta: f32) {
        self.scroll_top = (self.scroll_top + delta).max(0.0);
    }

    /// Asks for the summaries that are not there for this period, and rebuilds the model.
    fn sync(&mut self, cx: &mut Context<Self>) {
        let Some((server, _)) = &mut self.server else {
            return;
        };
        let live = Live::get(cx);
        let stored = live
            .map(|live| live.preferences().values()[server::PREFERENCES].clone())
            .unwrap_or_default();
        let window_days = stored["windowDays"]
            .as_u64()
            .and_then(|days| u32::try_from(days).ok())
            .filter(|days| WINDOW_OPTIONS.contains(days))
            .unwrap_or(30);
        let other_period = server.window_days != window_days;
        server.window_days = window_days;
        let mut held = std::mem::take(&mut server.sources);
        let environments = live.map(Live::environments).unwrap_or_default();
        server.sources = environments
            .into_iter()
            .map(|environment| {
                let place = held.iter().position(|source| source.id == environment.id);
                let mut source = place
                    .map(|place| held.swap_remove(place))
                    .unwrap_or_default();
                source.id = environment.id;
                if environment.config.is_some() {
                    source.config = environment.config;
                }
                if other_period {
                    (source.summary, source.error, source.asked) = (None, None, None);
                }
                source
            })
            .collect();
        let wanted: Vec<String> = server
            .sources
            .iter()
            .filter(|source| source.config.is_some() && source.asked.is_none())
            .filter(|source| source.summary.is_none() && source.error.is_none())
            .map(|source| source.id.clone())
            .collect();
        for id in wanted {
            self.fetch(id, false, cx);
        }
        self.rebuild(cx);
    }

    fn fetch(&mut self, id: String, refresh: bool, cx: &mut Context<Self>) {
        let Some((server, _)) = &mut self.server else {
            return;
        };
        server.asked += 1;
        let asked = server.asked;
        let Some(source) = server.sources.iter_mut().find(|source| source.id == id) else {
            return;
        };
        source.asked = Some(asked);
        source.error = None;
        let resolution = if server.window_days == 1 {
            "hour"
        } else {
            "day"
        };
        let window = ortres_shared::usage_format::make_window(
            i64::from(server.window_days),
            now_ms(),
            resolution,
            &ortres_shared::usage_format::local_time_zone(),
        );
        let mut payload = json!({
            "sinceDay": window.since_day,
            "untilDay": window.until_day,
            "timeZone": window.time_zone,
            "resolution": window.resolution,
        });
        server.times = window.since_time.clone().zip(window.until_time.clone());
        if let (Some(since), Some(until)) = (window.since_time, window.until_time) {
            payload["sinceTime"] = json!(since);
            payload["untilTime"] = json!(until);
        }
        if refresh {
            payload["awaitRefresh"] = json!(true);
        }
        live::call_in(
            cx,
            Some(id.clone()),
            "server.getUsageSummary",
            payload,
            move |this, result, cx| {
                let Some((server, _)) = &mut this.server else {
                    return;
                };
                let source = server.sources.iter_mut().find(|source| source.id == id);
                let Some(source) = source.filter(|source| source.asked == Some(asked)) else {
                    return;
                };
                source.asked = None;
                match result {
                    Ok(summary) => source.summary = Some(summary),
                    Err(_) => source.error = Some(copy::COULD_NOT_REPORT_USAGE.to_owned()),
                }
                this.rebuild(cx);
            },
        );
    }

    /// The model of what the servers last said, keeping what is open on the page.
    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let Some((server, _)) = &self.server else {
            return;
        };
        let live = Live::get(cx);
        let stored = live
            .map(|live| live.preferences().values()[server::PREFERENCES].clone())
            .unwrap_or_default();
        let hidden: Vec<String> = stored["hiddenProviders"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|it| it.as_str().map(str::to_owned))
            .collect();
        let chosen = self.model.selected_environment_ids.clone();
        let selected: Vec<&Source> = server
            .sources
            .iter()
            .filter(|source| chosen.as_ref().is_none_or(|ids| ids.contains(&source.id)))
            .collect();
        let reported: Vec<server::Reported> = selected
            .iter()
            .filter_map(|source| {
                let summary = source.summary.as_ref()?;
                let version = summary["contractVersion"].as_u64()?;
                is_compatible_usage_contract_version(version, USAGE_CONTRACT_VERSION).then(|| {
                    server::Reported {
                        id: &source.id,
                        label: source.label(),
                        summary,
                    }
                })
            })
            .collect();
        let answered = !reported.is_empty();
        let (summary, duplicates) = server::combined(reported);
        let mut data = if answered {
            server::merged(&summary, &hidden)
        } else {
            Map::new()
        };
        let environments: Vec<Value> = server
            .sources
            .iter()
            .map(|source| {
                json!({
                    "environmentId": source.id,
                    "label": source.label(),
                    "isPending": source.asked.is_some(),
                    "isConnected": source.config.is_some(),
                    "canReadDiagnostics": may_read(&source.id, cx),
                    "error": source.error,
                    "summary": source.summary.as_ref().map(|summary| {
                        json!({ "contractVersion": summary["contractVersion"] })
                    }),
                })
            })
            .collect();
        data.insert("environments".to_owned(), Value::Array(environments));
        if answered {
            data.insert("duplicateSources".to_owned(), json!(duplicates));
            data.insert(
                "sourceMessages".to_owned(),
                json!(server::source_messages(&summary, &hidden)),
            );
            data.insert(
                "window".to_owned(),
                json!({
                    "sinceDay": summary["sinceDay"],
                    "untilDay": summary["untilDay"],
                    "timeZone": summary["timeZone"],
                    "resolution": if server.window_days == 1 { "hour" } else { "day" },
                }),
            );
        }
        if let Some((since, until)) = &server.times
            && let Some(window) = data.get_mut("window")
        {
            window["sinceTime"] = json!(since);
            window["untilTime"] = json!(until);
        }
        data.insert("savedPreferences".to_owned(), stored);
        let has_limits = selected.iter().any(|source| {
            source
                .config
                .as_deref()
                .is_some_and(|config| limits::has_limits(&source.id, source.label(), config))
        });
        data.insert("hasLimits".to_owned(), json!(has_limits));
        let pending = selected.iter().any(|source| source.asked.is_some()) && answered;
        let mut model = UsageModel::from_fixture(&Value::Object(data));
        model.selected_environment_ids = chosen;
        model.breakdown.clone_from(&self.model.breakdown);
        model
            .selected_model_key
            .clone_from(&self.model.selected_model_key);
        model.refresh_pending = pending;
        let format = live.and_then(|live| live.preferences().values()["timestampFormat"].as_str());
        model.twelve_hour = Clock::new(format.unwrap_or_default()).is_twelve_hour();
        self.model = model;
        if let Some((server, _)) = &mut self.server {
            server.summary = answered.then_some(summary);
        }
        cx.notify();
    }

    /// Counts the environments chosen in the menu.
    fn select_environment(&mut self, id: Option<&str>, selected: bool, cx: &mut Context<Self>) {
        match id {
            Some(id) => self.model.select_environment(id, selected),
            None => self.model.select_all_environments(selected),
        }
        self.rebuild(cx);
        cx.notify();
    }

    /// Saves a changed choice; the observer of the preferences reads it back.
    fn choose(
        &mut self,
        change: impl FnOnce(&mut UsageModel, &OnUsageCommand) -> ActionOutcome,
        cx: &mut Context<Self>,
    ) {
        let outcome = change(&mut self.model, &self.on_command);
        if self.server.is_some() && outcome == ActionOutcome::Success {
            let stored = server::stored_preferences(&self.model.preferences());
            // The choice still applies when the file cannot be written.
            let _ = live::save_preferences(cx, &[(server::PREFERENCES, stored)]);
        }
        cx.notify();
    }

    /// The page's shortcuts: what is counted, and over how long.
    pub(crate) fn run_command(&mut self, command: &str, cx: &mut Context<Self>) {
        if let Some(name) = command.strip_prefix("usage.period.") {
            let days = match name {
                "day" => 1,
                "week" => 7,
                "month" => 30,
                "quarter" => 90,
                _ => return,
            };
            if self.model.metric() != UsageMetric::Limits {
                self.choose(|model, run| model.select_window(days, run), cx);
            }
        } else if let Some(metric) = command.strip_prefix("usage.").and_then(UsageMetric::parse) {
            self.choose(|model, run| model.select_metric(metric, run), cx);
        }
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.server.is_some() {
            let ids: Vec<String> = self
                .model
                .selected_environments()
                .iter()
                .filter(|environment| environment.can_read_diagnostics)
                .map(|environment| environment.environment_id.clone())
                .collect();
            for id in ids {
                self.fetch(id, true, cx);
            }
            self.rebuild(cx);
        } else {
            let _ = self.model.refresh_usage(&self.on_command);
            cx.notify();
        }
    }

    fn quiet(&self) -> Hsla {
        self.theme.colors.muted_foreground
    }

    fn small(&self, text: impl Into<SharedString>) -> Div {
        div().text_xs().text_color(self.quiet()).child(text.into())
    }

    fn heading(&self, text: impl Into<SharedString>) -> Div {
        div()
            .text_sm()
            .font_weight(FontWeight::MEDIUM)
            .child(text.into())
    }

    fn message(&self, text: impl Into<SharedString>) -> Div {
        div()
            .py_12()
            .text_center()
            .text_sm()
            .text_color(self.quiet())
            .child(text.into())
    }

    fn provider_filter(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let hidden = self.model.hidden_providers();
        let view = cx.weak_entity();
        KitButton::new("usage-provider-filter")
            .ghost()
            .small()
            .px_0()
            .font_weight(FontWeight::MEDIUM)
            .dropdown_caret(true)
            .label(self.model.provider_filter_label())
            .dropdown_menu(move |mut menu, _, _| {
                let all = view.clone();
                menu = menu.item(
                    PopupMenuItem::new(copy::ALL_PROVIDERS)
                        .checked(hidden.is_empty())
                        .on_click(move |_, _, cx| {
                            let _ = all.update(cx, |this, cx| {
                                this.choose(|model, run| model.set_all_providers(true, run), cx);
                            });
                        }),
                );
                for provider in PROVIDER_ORDER {
                    let visible = !hidden.contains(&provider);
                    let view = view.clone();
                    menu = menu.item(
                        PopupMenuItem::new(provider.label())
                            .checked(visible)
                            .on_click(move |_, _, cx| {
                                let _ = view.update(cx, |this, cx| {
                                    this.choose(
                                        |model, run| model.toggle_provider(provider, !visible, run),
                                        cx,
                                    );
                                });
                            }),
                    );
                }
                menu
            })
    }

    /// The web app's environment filter: which environments are counted, what each one says,
    /// and the model prices.
    /// The environments to count. A popover, so that it stays open while they are picked.
    fn environment_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.weak_entity();
        let limits = self.model.metric() == UsageMetric::Limits;
        let selected = self.model.selected_environments();
        let failed = !limits && selected.iter().any(|it| it.error.is_some());
        let warning = failed.then(|| {
            Icon::new(IconName::CircleAlert)
                .size(px(14.))
                .text_color(self.theme.colors.warning)
        });
        let trigger = KitButton::new("usage-environment")
            .ghost()
            .small()
            .px_0()
            .font_weight(FontWeight::MEDIUM)
            .dropdown_caret(true)
            .label(self.model.environment_filter_label());
        let picker =
            Popover::new("usage-environments")
                .trigger(trigger)
                .content(move |_, _, cx| {
                    let popover = cx.entity().downgrade();
                    view.update(cx, |this, cx| this.environment_list(popover, cx))
                        .unwrap_or_else(|_| Empty.into_any_element())
                });
        h_flex().gap_1().child(picker).children(warning)
    }

    fn environment_list(
        &self,
        popover: WeakEntity<PopoverState>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let limits = self.model.metric() == UsageMetric::Limits;
        let chosen = self.model.selected_environment_ids.as_ref();
        let everything = chosen.is_none();
        let (quiet, red) = (self.quiet(), self.theme.colors.destructive);
        let hover = self.theme.colors.accent;
        let row = |id: SharedString, checked: bool| {
            h_flex()
                .id(id)
                .gap_2()
                .px_2()
                .py_1()
                .rounded_md()
                .cursor_pointer()
                .role(Role::MenuItemCheckBox)
                .tab_index(0)
                .hover(move |row| row.bg(hover))
                .child(
                    div()
                        .w_4()
                        .flex_none()
                        .when(checked, |mark| mark.child(Icon::new(IconName::Check))),
                )
        };
        let all = row("usage-environment-all".into(), everything)
            .aria_label(copy::ALL_ENVIRONMENTS)
            .child(copy::ALL_ENVIRONMENTS)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.select_environment(None, !everything, cx);
            }));
        let environments = self.model.environment_statuses.iter().map(|environment| {
            let id = environment.environment_id.clone();
            let checked = chosen.is_none_or(|ids| ids.contains(&id));
            let status = self.model.provider_status(environment);
            let color = if environment.error.is_some() {
                red
            } else {
                quiet
            };
            row(format!("usage-environment-{id}").into(), checked)
                .aria_label(environment.label.clone())
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(environment.label.clone()),
                )
                .when(!limits, |row| {
                    row.child(div().text_xs().text_color(color).child(status))
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.select_environment(Some(&id), !checked, cx);
                }))
        });
        let environments: Vec<_> = environments.collect();
        let selected = self.model.selected_environments();
        let mut notes = Vec::new();
        if !limits {
            let waiting = |it: &&EnvironmentUsageStatus| !it.has_summary && it.error.is_none();
            if selected.iter().any(|it| it.has_summary) && selected.iter().any(waiting) {
                notes.push(copy::TOTALS_PARTIAL.to_owned());
            }
            for environment in &selected {
                if let Some(error) = &environment.error {
                    notes.push(
                        copy::ENVIRONMENT_ERROR
                            .replace("{environment}", &environment.label)
                            .replace("{error}", error),
                    );
                }
            }
            if !self.model.duplicate_sources.is_empty() {
                notes.push(
                    copy::COVERAGE_DUPLICATES
                        .replace("{sources}", &self.model.duplicate_sources.join(", ")),
                );
            }
        }
        let prices = h_flex()
            .id("usage-model-prices")
            .px_2()
            .py_1()
            .pl_8()
            .rounded_md()
            .cursor_pointer()
            .role(Role::MenuItem)
            .tab_index(0)
            .hover(move |row| row.bg(hover))
            .child(copy::MODEL_PRICES)
            .on_click(cx.listener(move |this, _, window, cx| {
                let _ = popover.update(cx, |popover, cx| popover.dismiss(window, cx));
                let screen = this.limits_screen(cx);
                screen.update(cx, LimitsScreen::open_prices);
            }));
        let line = || div().h(px(1.)).my_1().bg(self.theme.colors.border);
        v_flex()
            .min_w(px(220.))
            .max_w(px(320.))
            .text_sm()
            .child(all)
            .child(line())
            .children(environments)
            .children(
                notes
                    .into_iter()
                    .map(|note| div().px_2().py_1().child(self.small(note))),
            )
            .child(line())
            .child(prices)
            .into_any_element()
    }

    fn header(&self, narrow: bool, cx: &mut Context<Self>) -> Div {
        let limits = self.model.metric() == UsageMetric::Limits;
        let slash = || div().text_color(self.quiet().opacity(0.5)).child("/");
        let view = cx.weak_entity();
        let periods = (!limits).then(|| {
            let view = view.clone();
            let tabs = WINDOW_OPTIONS
                .iter()
                .map(|days| SegmentedTab::new(days.to_string(), window_label(*days)))
                .collect();
            SegmentedTabs::new("usage-period", tabs, self.model.window_days().to_string())
                .fit(true)
                .aria_label(copy::USAGE_PERIOD)
                .on_change(move |id, _, cx| {
                    if let Ok(days) = id.parse() {
                        let _ = view.update(cx, |this, cx| {
                            this.choose(|model, run| model.select_window(days, run), cx);
                        });
                    }
                })
        });
        let metrics = [UsageMetric::Cost, UsageMetric::Tokens, UsageMetric::Limits]
            .iter()
            .map(|metric| SegmentedTab::new(metric.as_str(), metric.label()))
            .collect();
        let metric = SegmentedTabs::new("usage-metric", metrics, self.model.metric().as_str())
            .fit(true)
            .aria_label(copy::USAGE_METRIC)
            .on_change(move |id, _, cx| {
                if let Some(metric) = UsageMetric::parse(id) {
                    let _ = view.update(cx, |this, cx| {
                        this.choose(|model, run| model.select_metric(metric, run), cx);
                    });
                }
            });
        let refreshing = if limits {
            self.limits
                .as_ref()
                .is_some_and(|(screen, _)| screen.read(cx).is_refreshing())
        } else {
            self.model.refresh_pending
        };
        let refresh = IconButton::new("usage-refresh", IconName::RefreshCw)
            .label(if limits {
                copy::REFRESH_LIMITS
            } else {
                copy::REFRESH_USAGE
            })
            .variant(ButtonVariant::Ghost)
            .size(ButtonSize::IconSm)
            .disabled(refreshing || (!limits && !self.model.can_read_diagnostics()))
            .on_click(cx.listener(move |this, _, _, cx| {
                if limits {
                    let screen = this.limits_screen(cx);
                    screen.update(cx, LimitsScreen::refresh_now);
                } else {
                    this.refresh(cx);
                }
            }));
        let environments = !self.model.environment_statuses.is_empty();
        let breadcrumb = h_flex()
            .gap_3()
            .min_w_0()
            .text_sm()
            .child(
                div()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(self.quiet())
                    .child(copy::USAGE),
            )
            .when(environments, |crumbs| {
                crumbs.child(
                    h_flex()
                        .gap_3()
                        .child(slash())
                        .child(self.environment_menu(cx)),
                )
            })
            .child(slash())
            .child(self.provider_filter(cx));
        h_flex()
            .min_h_12()
            .flex_shrink_0()
            .flex_wrap()
            .justify_between()
            .gap_2()
            .pl_5()
            .pr_3()
            .when(narrow, |header| header.py_2())
            .border_b_1()
            .border_color(self.theme.colors.border)
            .child(breadcrumb)
            // As the web app, only where there is room for it beside the controls.
            .when(!limits && self.viewport_width >= WIDE, |header| {
                let text = self.model.window_text(self.model.twelve_hour);
                header.child(
                    div()
                        .id("usage-window-label")
                        .test_support()
                        .child(self.small(text)),
                )
            })
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .children(periods)
                    .child(metric)
                    .child(refresh)
                    .child(crate::shell::modal::close_button()),
            )
    }

    fn skeleton(&self) -> Div {
        let block = |id: &'static str, width: f32, height: f32| {
            Skeleton::new(id)
                .shape(SkeletonShape::Block)
                .size(px(width), px(height))
        };
        v_flex()
            .gap_6()
            .child(
                h_flex()
                    .items_start()
                    .flex_wrap()
                    .gap_6()
                    .child(
                        v_flex()
                            .w(px(288.))
                            .gap_3()
                            .child(block("usage-figure", 160., 40.))
                            .child(block("usage-row-1", 288., 36.))
                            .child(block("usage-row-2", 288., 36.)),
                    )
                    .child(block("usage-chart", 480., 224.)),
            )
            .child(block("usage-totals", 480., 40.))
    }

    fn summary(&self) -> Div {
        let tokens = self.model.metric() == UsageMetric::Tokens;
        let totals = &self.model.totals;
        let sessions = |count: u64| {
            let text = if count == 1 {
                copy::SESSIONS_ONE
            } else {
                copy::SESSIONS_OTHER
            };
            text.replace("{formatted}", &format_count(count as f64))
        };
        let cost = |cost, estimated| format_usage_cost(cost, estimated);
        let figure = if tokens {
            format_tokens(totals.total_tokens)
        } else {
            cost(totals.cost_usd, totals.estimated_cost_usd)
        };
        let mut line = sessions(totals.sessions);
        if !tokens {
            line = format!("{line} · {}", copy::API_ESTIMATE);
        }
        let providers = self.model.ranked_providers().into_iter().map(|provider| {
            let share = if tokens {
                provider.token_share
            } else {
                provider.cost_share
            };
            let spent = cost(provider.cost_usd, provider.estimated_cost_usd);
            let used = format_tokens(provider.total_tokens);
            let (value, detail) = if tokens {
                let detail = copy::SHARE_OF_TOKENS
                    .replace("{share}", &format_percent(share, 1))
                    .replace("{cost}", &spent);
                (used, detail)
            } else {
                let detail = copy::SHARE_OF_COST
                    .replace("{share}", &format_percent(share, 1))
                    .replace("{tokens}", &used);
                (spent, detail)
            };
            v_flex()
                .gap_1()
                .child(
                    h_flex()
                        .h_5()
                        .justify_between()
                        .gap_4()
                        .child(
                            h_flex()
                                .gap_2()
                                .min_w_0()
                                .child(
                                    div()
                                        .size_2()
                                        .rounded_full()
                                        .bg(provider.provider.color(&self.theme)),
                                )
                                .child(provider_mark(provider.provider, px(16.)))
                                .child(div().text_sm().child(provider.provider.label()))
                                .child(
                                    self.small(sessions(provider.sessions))
                                        .text_size(px(11.))
                                        .ml(px(-2.)),
                                ),
                        )
                        .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(value)),
                )
                .child(self.small(detail))
        });
        v_flex()
            .gap_5()
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_size(px(36.))
                            .line_height(px(40.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(figure),
                    )
                    .child(h_flex().gap_1().child(self.small(line)).when(
                        !tokens && totals.unpriced_share > 0.0,
                        |line| {
                            let percent = format_percent(totals.unpriced_share, 1);
                            let note = copy::API_ESTIMATE_EXCLUDES.replace("{percent}", &percent);
                            line.child(
                                div()
                                    .id("usage-unpriced")
                                    .child(
                                        Icon::new(IconName::Info)
                                            .size(px(12.))
                                            .text_color(self.quiet()),
                                    )
                                    .tooltip(move |window, cx| {
                                        Tooltip::new(note.clone()).build(window, cx)
                                    }),
                            )
                        },
                    )),
            )
            .children(providers)
    }

    /// One filled line per provider, over the days or hours of the period.
    fn chart(&self, id: &'static str, model: &UsageModel, cx: &mut Context<Self>) -> Div {
        let tokens = model.metric() == UsageMetric::Tokens;
        let columns = model.chart_columns();
        let scale = nice_scale(chart_peak(&columns));
        let max = if scale.0 > 0.0 { scale.0 } else { 1.0 };
        let mut series: Vec<(f64, Hsla, Vec<f32>)> = model
            .active_providers()
            .into_iter()
            .map(|provider| {
                let values: Vec<f64> = columns
                    .iter()
                    .map(|column| {
                        let band = column.bands.iter().find(|band| band.provider == provider);
                        band.map_or(0.0, |band| band.value)
                    })
                    .collect();
                let total = values.iter().sum();
                let heights = values.iter().map(|value| (value / max) as f32).collect();
                (total, provider.color(&self.theme), heights)
            })
            .collect();
        // The largest lies lowest, so the small ones stay in sight.
        series.sort_by(|left, right| right.0.total_cmp(&left.0));
        let grid = self.theme.colors.border;
        let levels: Vec<f32> = scale.1.iter().map(|tick| (tick / max) as f32).collect();
        let plot = canvas(
            |_, _, _| {},
            move |bounds, (), window, _| {
                let height = bounds.size.height - px(PLOT_TOP);
                let top = bounds.origin.y + px(PLOT_TOP);
                for level in &levels {
                    let y = top + height * (1.0 - level);
                    let line = Bounds::new(
                        point(bounds.origin.x, y - px(1.)),
                        size(bounds.size.width, px(1.)),
                    );
                    window.paint_quad(fill(line, grid));
                }
                let step = |values: &[f32]| {
                    bounds.size.width / values.len().saturating_sub(1).max(1) as f32
                };
                let curve = |path: &mut PathBuilder, values: &[f32]| {
                    let step = step(values);
                    let at = |x: f32, value: f32| {
                        point(bounds.origin.x + step * x, top + height * (1.0 - value))
                    };
                    for (index, [first, second]) in control_values(values).iter().enumerate() {
                        let x = index as f32;
                        path.cubic_bezier_to(
                            at(x + 1.0, values[index + 1]),
                            at(x + 1.0 / 3.0, *first),
                            at(x + 2.0 / 3.0, *second),
                        );
                    }
                };
                let floor = top + height;
                for (_, color, values) in series.iter().filter(|it| it.2.len() > 1) {
                    let start = point(bounds.origin.x, top + height * (1.0 - values[0]));
                    let mut area = PathBuilder::fill();
                    area.move_to(point(bounds.origin.x, floor));
                    area.line_to(start);
                    curve(&mut area, values);
                    area.line_to(point(bounds.origin.x + bounds.size.width, floor));
                    area.close();
                    if let Ok(path) = area.build() {
                        window.paint_path(path, color.opacity(0.12));
                    }
                }
                for (_, color, values) in series.iter().filter(|it| it.2.len() > 1) {
                    let mut line = PathBuilder::stroke(px(2.));
                    line.move_to(point(bounds.origin.x, top + height * (1.0 - values[0])));
                    curve(&mut line, values);
                    if let Ok(path) = line.build() {
                        window.paint_path(path, *color);
                    }
                }
            },
        )
        .size_full();
        let ticks = scale.1.iter().map(|tick| {
            let text = if *tick == 0.0 {
                "0".to_owned()
            } else if tokens {
                format_tokens(*tick)
            } else {
                format_usd(*tick)
            };
            let above = (1.0 - (tick / max) as f32) * (PLOT_HEIGHT - PLOT_TOP) + PLOT_TOP;
            self.small(text)
                .absolute()
                .right_0()
                .top(px(above - 7.))
                .text_size(px(10.))
                .line_height(px(14.))
        });
        let periods = model.chart_periods();
        let hourly = model.window.hourly();
        let named = |period: &String| {
            if hourly {
                format_hour_short(period, &model.window.time_zone, model.twelve_hour)
            } else {
                format_day_short(period)
            }
        };
        let label = |period: Option<&String>| {
            let text = period.map(named).unwrap_or_default().to_uppercase();
            self.small(text).text_size(px(10.)).line_height(px(14.))
        };
        let hovered = self
            .hovered
            .filter(|(chart, at)| *chart == id && *at < periods.len())
            .map(|(_, at)| at);
        let last = periods.len().saturating_sub(1);
        // One strip for each period, centred on its point; the first and last are half as wide.
        let strips = (0..periods.len()).map(|at| {
            let mut strip = div().h_full();
            strip.style().flex_grow = Some(if at == 0 || at == last { 0.5 } else { 1.0 });
            strip.style().flex_basis = Some(relative(0.).into());
            strip
                .id((id, at))
                .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                    this.pointer = event.position;
                    cx.notify();
                }))
                .on_hover(cx.listener(move |this, over: &bool, _, cx| {
                    if *over {
                        this.hovered = Some((id, at));
                    } else if this.hovered == Some((id, at)) {
                        this.hovered = None;
                    }
                    cx.notify();
                }))
        });
        let tip = hovered.map(|at| {
            let share = at as f32 / last.max(1) as f32;
            let format = |value: f64| {
                if tokens {
                    format_tokens(value)
                } else {
                    format_usd(value)
                }
            };
            let column = columns.get(at);
            let row = |name: Div, value: String| {
                h_flex()
                    .justify_between()
                    .gap_3()
                    .child(name)
                    .child(div().text_xs().child(value))
            };
            let providers = model.active_providers();
            let total = (providers.len() > 1).then(|| {
                let value = format(column.map_or(0.0, |it| it.total));
                row(self.small(copy::TOTAL), value)
                    .mt_1()
                    .pt_1()
                    .border_t_1()
                    .border_color(self.theme.colors.border)
            });
            let rows = providers.into_iter().map(|provider| {
                let band = column
                    .and_then(|column| column.bands.iter().find(|band| band.provider == provider));
                let name = h_flex()
                    .gap_1p5()
                    .child(provider_mark(provider, px(12.)))
                    .child(self.small(provider.label()));
                row(name, format(band.map_or(0.0, |band| band.value)))
            });
            let card = v_flex()
                .min_w(px(144.))
                .px_2p5()
                .py_2()
                .rounded(px(12.))
                .border_1()
                .border_color(self.theme.colors.border)
                .bg(self.theme.colors.popover)
                .shadow_lg()
                .child(
                    self.small(periods.get(at).map(named).unwrap_or_default())
                        .mb_1(),
                )
                .children(rows)
                .children(total);
            // Beside the pointer, on its other side at the edge of the window.
            let card = deferred(
                anchored()
                    .position(self.pointer)
                    .offset(point(px(12.), px(12.)))
                    .child(card),
            )
            .with_priority(10);
            let rule = div()
                .absolute()
                .top(px(PLOT_TOP))
                .bottom_0()
                .left(relative(share))
                .w(px(1.))
                .bg(self.quiet().opacity(0.5));
            [rule.into_any_element(), card.into_any_element()]
        });
        let plot = div()
            .relative()
            .h_full()
            .flex_1()
            .child(plot)
            .child(h_flex().absolute().inset_0().children(strips))
            .children(tip.into_iter().flatten());
        v_flex()
            .gap_3()
            .min_w_0()
            .child(self.heading(model.chart_title()))
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        h_flex()
                            .h(px(PLOT_HEIGHT))
                            .gap_2()
                            .child(
                                div()
                                    .relative()
                                    .w(px(56.))
                                    .h_full()
                                    .flex_shrink_0()
                                    .children(ticks),
                            )
                            .child(plot),
                    )
                    .child(
                        h_flex()
                            .pl_16()
                            .justify_between()
                            .child(label(periods.first()))
                            .child(label(periods.get(periods.len() / 2)))
                            .child(label(periods.last())),
                    ),
            )
    }

    fn totals(&self) -> Div {
        let totals = &self.model.totals;
        let cache_savings = match totals.cache_savings_status.as_str() {
            "unavailable" => copy::UNAVAILABLE.to_owned(),
            "partial" => copy::CACHE_SAVINGS_PARTIAL
                .replace("{amount}", &format_usd(totals.cache_savings_usd)),
            _ => format_usd(totals.cache_savings_usd),
        };
        let metrics = [
            (copy::PROCESSED_TOKENS, format_tokens(totals.total_tokens)),
            (
                copy::CACHED_INPUT,
                format_tokens(totals.cached_input_tokens),
            ),
            (
                copy::UNCACHED_INPUT,
                format_tokens(totals.uncached_input_tokens),
            ),
            (copy::OUTPUT, format_tokens(totals.output_tokens)),
            (copy::CACHE_SAVINGS, cache_savings),
        ]
        .into_iter()
        .map(|(label, value)| {
            let mut metric = v_flex().min_w(px(128.)).gap_0p5();
            metric.style().flex_grow = Some(1.0);
            metric.style().flex_basis = Some(relative(0.).into());
            metric.child(self.small(label)).child(
                div()
                    .text_base()
                    .font_weight(FontWeight::MEDIUM)
                    .child(value),
            )
        });
        v_flex().gap_2().child(self.heading(copy::TOTALS)).child(
            h_flex()
                .flex_wrap()
                .gap_x_6()
                .gap_y_4()
                .py_1()
                .children(metrics),
        )
    }

    /// `UsageShareBar`: one bar cut by share, and its legend.
    fn share_bar(&self, title: &'static str, segments: &[ShareSegment], tokens: bool) -> Div {
        let visible: Vec<&ShareSegment> = segments
            .iter()
            .filter(|segment| segment.value > 0.0)
            .collect();
        let total: f64 = visible.iter().map(|segment| segment.value).sum();
        let shade = |label: &str| {
            let ink = match label {
                copy::INPUT => 0.6,
                copy::CACHE_READ => 0.3,
                copy::CACHE_WRITE => 0.72,
                copy::STANDARD => 0.34,
                copy::FAST => 0.66,
                copy::OUTPUT | copy::ULTRAFAST => 1.0,
                _ => 0.44,
            };
            self.theme.colors.foreground.opacity(ink)
        };
        let last = visible.len().saturating_sub(1);
        let bar = visible.iter().enumerate().map(|(at, segment)| {
            let mut part = div()
                .h_full()
                .min_w_1()
                .rounded(px(2.))
                .when(at == 0, |part| part.rounded_l(px(4.)))
                .when(at == last, |part| part.rounded_r(px(4.)))
                .bg(shade(segment.label));
            part.style().flex_grow = Some((segment.value / total) as f32);
            part.style().flex_basis = Some(relative(0.).into());
            part
        });
        let legend = visible.iter().map(|segment| {
            let value = if tokens {
                format_tokens(segment.value)
            } else {
                format_usd(segment.value)
            };
            h_flex()
                .gap_1p5()
                .child(div().size_2().rounded(px(2.)).bg(shade(segment.label)))
                .child(self.small(segment.label))
                .child(div().text_xs().child(value))
        });
        let mut column = v_flex().min_w(px(320.)).gap_2p5();
        column.style().flex_grow = Some(1.0);
        column.style().flex_basis = Some(relative(0.).into());
        column
            .child(self.heading(title))
            .child(h_flex().h_2().gap_0p5().children(bar))
            .child(h_flex().flex_wrap().gap_x_4().gap_y_1().children(legend))
    }

    fn shares(&self) -> Div {
        let totals = &self.model.totals;
        let row = h_flex().items_start().flex_wrap().gap_x_12().gap_y_8();
        if self.model.metric() == UsageMetric::Tokens {
            let segments = [
                ShareSegment {
                    label: copy::INPUT,
                    value: totals.uncached_input_tokens,
                },
                ShareSegment {
                    label: copy::CACHE_READ,
                    value: totals.cached_input_tokens,
                },
                ShareSegment {
                    label: copy::OUTPUT,
                    value: totals.output_tokens,
                },
            ];
            return row
                .child(self.share_bar(copy::TOKENS_BY_TYPE, &segments, true))
                .child(Self::half());
        }
        let speed = self.model.speed_cost;
        let cost = cost_type_segments(self.model.category_cost);
        let row = row.child(self.share_bar(copy::COST_BY_TYPE, &cost, false));
        if speed.fast + speed.ultrafast > 0.0 {
            let segments = speed_cost_segments(speed);
            row.child(self.share_bar(copy::COST_BY_SPEED, &segments, false))
        } else {
            row.child(Self::half())
        }
    }

    /// The empty second column beside a single share bar.
    fn half() -> Div {
        let mut column = div().min_w(px(320.));
        column.style().flex_grow = Some(1.0);
        column.style().flex_basis = Some(relative(0.).into());
        column
    }

    /// A table line: the first cell takes the room left, the others are right-aligned.
    fn line(&self, first: AnyElement, cells: Vec<(f32, Div)>) -> Div {
        h_flex()
            .gap_6()
            .pl_2()
            .pr_2()
            .border_b_1()
            .border_color(self.theme.colors.border.opacity(0.5))
            .text_sm()
            .child(div().flex_1().min_w_0().child(first))
            .children(
                cells
                    .into_iter()
                    .map(|(width, cell)| cell.w(px(width)).flex_shrink_0().text_right()),
            )
    }

    fn model_table(&self, cx: &mut Context<Self>) -> Div {
        let tokens = self.model.metric() == UsageMetric::Tokens;
        let models = self.model.breakdown_models();
        let value = |model: &ModelTotals| {
            if tokens {
                model.total_tokens
            } else {
                model.cost_usd
            }
        };
        let peak = models.iter().map(value).fold(0.0, f64::max);
        let cell = |text: String| div().child(text);
        let head = self
            .line(
                h_flex()
                    .gap_3()
                    .child(div().w(px(8.)).child("#"))
                    .child(copy::MODEL)
                    .into_any_element(),
                vec![
                    (64., cell(copy::COST.to_owned())),
                    (44., cell(copy::SHARE.to_owned())),
                    (48., cell(copy::TOKENS.to_owned())),
                ],
            )
            .py_2()
            .text_xs()
            .border_color(self.theme.colors.border)
            .text_color(self.quiet());
        let range = self
            .model
            .visible_model_range(self.scroll_top, self.viewport_height);
        let rows: Vec<AnyElement> = models
            .iter()
            .enumerate()
            .filter(|(index, _)| range.contains(index))
            .map(|(index, model)| {
                let key = model.key();
                let cost = if model.is_cost_unknown {
                    copy::UNPRICED.to_owned()
                } else {
                    format_usd(model.cost_usd)
                };
                let share = model_share(model, self.model.metric());
                let width = if peak > 0.0 {
                    (value(model) / peak) as f32 * 192.0
                } else {
                    0.0
                };
                let color = model.provider.color(&self.theme);
                let name = h_flex()
                    .gap_3()
                    .child(self.small((index + 1).to_string()).w(px(8.)))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1p5()
                            .child(
                                h_flex()
                                    .gap_2()
                                    .h_5()
                                    .child(provider_mark(model.provider, px(14.)))
                                    .child(div().truncate().child(model.model.clone())),
                            )
                            .when(width > 0.0, |name| {
                                name.child(
                                    div().h_0p5().w(px(width.max(8.))).rounded_full().bg(color),
                                )
                            }),
                    );
                let hover = self.theme.colors.muted.opacity(0.5);
                let chosen = key.clone();
                self.line(
                    name.into_any_element(),
                    vec![
                        (64., cell(cost)),
                        (
                            44.,
                            cell(share.map(|it| format_percent(it, 1)).unwrap_or_default())
                                .text_color(self.quiet()),
                        ),
                        (
                            48.,
                            cell(format_tokens(model.total_tokens)).text_color(self.quiet()),
                        ),
                    ],
                )
                .py_2p5()
                .id(("usage-model", index))
                .control(Role::Button, model.model.clone(), cx)
                .hover(move |row| row.bg(hover))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.model.select_model(Some(chosen.clone()));
                    cx.notify();
                }))
                .into_any_element()
            })
            .collect();
        v_flex()
            .child(head)
            .when(models.is_empty(), |table| {
                table.child(self.message(copy::NO_ACTIVITY).py_6())
            })
            .children(rows)
    }

    fn period_table(&self) -> Div {
        let hourly = self.model.window.hourly();
        let periods = if hourly {
            &self.model.hourly
        } else {
            &self.model.daily
        };
        let active = self.model.active_providers();
        let row = |first: String, costs: Vec<String>, total: String, tokens: String| {
            let mut cells: Vec<(f32, Div)> = costs
                .into_iter()
                .map(|cost| (80., div().text_color(self.quiet()).child(cost)))
                .collect();
            cells.push((90., div().child(total)));
            cells.push((80., div().text_color(self.quiet()).child(tokens)));
            self.line(div().child(first).into_any_element(), cells)
                .py_2()
        };
        let head = row(
            if hourly { copy::HOUR } else { copy::DAY }.to_owned(),
            active
                .iter()
                .map(|provider| provider.label().to_owned())
                .collect(),
            copy::TOTAL.to_owned(),
            copy::TOKENS.to_owned(),
        )
        .text_xs()
        .border_color(self.theme.colors.border)
        .text_color(self.quiet());
        let rows = periods.iter().rev().map(|period| {
            let costs = active.iter().map(|provider| {
                let entry = period.by_provider.get(provider);
                format_usage_cost(
                    entry.map_or(0.0, |entry| entry.cost_usd),
                    entry.and_then(|entry| entry.estimated_cost_usd),
                )
            });
            let name = match &period.hour_start {
                Some(hour) => {
                    format_hour_short(hour, &self.model.window.time_zone, self.model.twelve_hour)
                }
                None => format_day_short(period.day.as_deref().unwrap_or_default()),
            };
            row(
                name,
                costs.collect(),
                format_usage_cost(period.cost_usd, period.estimated_cost_usd),
                format_tokens(period.total_tokens),
            )
        });
        v_flex()
            .child(head)
            .when(periods.is_empty(), |table| {
                table.child(self.message(copy::NO_ACTIVITY).py_6())
            })
            .children(rows)
    }

    /// The page's model narrowed to one model of one provider, for its dialog.
    fn narrowed(&self, chosen: &ModelTotals) -> UsageModel {
        let Some(summary) = self
            .server
            .as_ref()
            .and_then(|(server, _)| server.summary.as_ref())
        else {
            return self.model.clone();
        };
        let of_chosen =
            |name: &Value| name.as_str().and_then(UsageProvider::parse) == Some(chosen.provider);
        let mut narrowed = summary.clone();
        if let Some(buckets) = narrowed["buckets"].as_array_mut() {
            buckets.retain(|bucket| {
                of_chosen(&bucket["provider"]) && bucket["model"] == chosen.model.as_str()
            });
        }
        if let Some(sources) = narrowed["sources"].as_array_mut() {
            sources.retain(|source| of_chosen(&source["fingerprint"]["provider"]));
        }
        let metric = if chosen.is_cost_unknown {
            UsageMetric::Tokens
        } else {
            self.model.metric()
        };
        let mut data = server::merged(&narrowed, &[]);
        data.insert(
            "window".to_owned(),
            json!({
                "sinceDay": self.model.window.since_day,
                "untilDay": self.model.window.until_day,
                "timeZone": self.model.window.time_zone,
                "resolution": self.model.window.resolution,
            }),
        );
        data.insert(
            "savedPreferences".to_owned(),
            json!({ "metric": metric.as_str(), "windowDays": self.model.window_days() }),
        );
        UsageModel::from_fixture(&Value::Object(data))
    }

    /// `UsageModelDialog`
    fn model_dialog(&self, cx: &mut Context<Self>) -> Option<Dialog> {
        let model = self.model.selected_model()?;
        let narrowed = self.narrowed(model);
        let unknown = model.is_cost_unknown;
        let figure = |label: &'static str, value: String| {
            v_flex()
                .flex_1()
                .min_w(px(128.))
                .gap_0p5()
                .child(self.small(label))
                .child(
                    div()
                        .text_size(px(24.))
                        .line_height(px(32.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(value),
                )
        };
        let cost = if unknown {
            copy::UNPRICED.to_owned()
        } else {
            format_usd(model.cost_usd)
        };
        let figures = h_flex()
            .flex_wrap()
            .items_start()
            .gap_x_6()
            .gap_y_4()
            .child(figure(copy::COST, cost))
            .child(figure(copy::TOKENS, format_tokens(model.total_tokens)))
            .children(
                cost_per_million_tokens(model)
                    .map(|rate| figure(copy::PER_MILLION_TOKENS, format_usd(rate))),
            )
            .children(
                cache_hit_rate(model).map(|rate| figure(copy::CACHE_HIT, format_percent(rate, 1))),
            );
        let by_cost = (!unknown).then(|| {
            let segments = cost_type_segments(narrowed.category_cost);
            self.share_bar(copy::COST_BY_TYPE, &segments, false)
        });
        let by_tokens = [
            ShareSegment {
                label: copy::INPUT,
                value: model.uncached_input_tokens,
            },
            ShareSegment {
                label: copy::CACHE_READ,
                value: model.cached_input_tokens,
            },
            ShareSegment {
                label: copy::OUTPUT,
                value: model.output_tokens,
            },
        ];
        let speed = narrowed.speed_cost;
        let by_speed = (speed.fast + speed.ultrafast > 0.0).then(|| {
            let segments = speed_cost_segments(speed);
            let premium = copy::PREMIUM.replace("{amount}", &format_usd(speed.premium));
            self.share_bar(copy::COST_BY_SPEED, &segments, false)
                .child(self.small(premium))
        });
        let body = v_flex()
            .gap_8()
            .px_6()
            .pb_6()
            .child(figures)
            .child(self.chart("usage-model-chart", &narrowed, cx))
            .child(
                h_flex()
                    .items_start()
                    .flex_wrap()
                    .gap_x_10()
                    .gap_y_8()
                    .children(by_cost)
                    .child(self.share_bar(copy::TOKENS_BY_TYPE, &by_tokens, true))
                    .children(by_speed),
            );
        let share = if unknown {
            String::new()
        } else {
            let share = format_percent(model.cost_share, 1);
            format!(
                " · {}",
                copy::SHARE_OF_COST_DIALOG.replace("{share}", &share)
            )
        };
        let view = cx.weak_entity();
        let mut dialog = Dialog::new("usage-model-dialog")
            .open(true)
            .max_width(px(768.))
            .title(model.model.clone())
            .description(format!("{}{share}", model.provider.label()))
            .child(
                div()
                    .id("usage-model-body")
                    .max_h(px((self.viewport_height - 240.).max(200.)))
                    .overflow_y_scroll()
                    .child(body),
            )
            .on_open_change(move |open, _, cx| {
                if !open {
                    let _ = view.update(cx, |this, cx| {
                        this.model.select_model(None);
                        cx.notify();
                    });
                }
            });
        if model.unpriced_tokens > 0.0 {
            let tokens = format_tokens(model.unpriced_tokens);
            dialog = dialog.footer(
                h_flex()
                    .flex_1()
                    .justify_between()
                    .gap_4()
                    .child(self.small(copy::TOKENS_UNPRICED.replace("{tokens}", &tokens)))
                    .child(
                        Button::new("usage-set-price")
                            .label(copy::SET_PRICE)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.model.select_model(None);
                                let screen = this.limits_screen(cx);
                                screen.update(cx, LimitsScreen::open_prices);
                                cx.notify();
                            })),
                    ),
            );
        }
        Some(dialog)
    }

    fn breakdown(&self, cx: &mut Context<Self>) -> Div {
        let time = if self.model.window.hourly() {
            copy::HOUR
        } else {
            copy::DAY
        };
        let tabs = vec![
            SegmentedTab::new("model", copy::MODEL),
            SegmentedTab::new("time", time),
        ];
        let view = cx.weak_entity();
        let toggle = SegmentedTabs::new("usage-breakdown", tabs, self.model.breakdown.clone())
            .fit(true)
            .aria_label(copy::USAGE_BREAKDOWN)
            .on_change(move |id, _, cx| {
                let _ = view.update(cx, |this, cx| {
                    this.model.set_breakdown(id);
                    cx.notify();
                });
            });
        let table = if self.model.breakdown == "model" {
            self.model_table(cx)
        } else {
            self.period_table()
        };
        v_flex()
            .gap_3()
            .child(
                h_flex()
                    .justify_between()
                    .gap_3()
                    .child(self.heading(copy::BREAKDOWN))
                    .child(toggle),
            )
            .child(table)
    }

    /// The tab's own screen, which lives as long as the page.
    fn limits_screen(&mut self, cx: &mut Context<Self>) -> Entity<LimitsScreen> {
        let recorded = self.server.is_none();
        let (screen, _) = self.limits.get_or_insert_with(|| {
            let screen = cx.new(|cx| {
                if recorded {
                    LimitsScreen::recorded(cx).embedded()
                } else {
                    LimitsScreen::new(cx).embedded()
                }
            });
            // The header shows its refresh, and the price dialog lies over the page.
            let watch = cx.observe(&screen, |_, _, cx| cx.notify());
            (screen, watch)
        });
        screen.clone()
    }

    fn body(&self, narrow: bool, cx: &mut Context<Self>) -> Div {
        let page = v_flex().w_full().max_w(px(1024.)).p_6().gap_6();
        match self.model.view_state() {
            UsageViewState::NoEnvironments => page.child(self.message(copy::CONNECT_ENV_USAGE)),
            UsageViewState::NothingSelected => page.child(self.message(copy::SELECT_ENV_USAGE)),
            UsageViewState::Loading => page.child(self.skeleton()),
            // A request that failed leaves the page empty; the environment menu says why.
            state @ (UsageViewState::NoPermission | UsageViewState::Failed)
                if state == UsageViewState::NoPermission || !self.model.can_read_diagnostics() =>
            {
                let errors = self
                    .model
                    .selected_environments()
                    .into_iter()
                    .map(|environment| {
                        environment
                            .error
                            .clone()
                            .unwrap_or_else(|| copy::COULD_NOT_REPORT_USAGE.to_owned())
                    })
                    .collect::<BTreeSet<_>>();
                page.children(errors.into_iter().map(|error| self.message(error)))
            }
            UsageViewState::Ready | UsageViewState::Failed | UsageViewState::NoPermission => {
                let messages = self.model.source_messages.iter().map(|message| {
                    div()
                        .text_sm()
                        .text_color(self.quiet())
                        .child(message.clone())
                });
                let left = self
                    .summary()
                    .when(narrow, |left| left.w_full())
                    .when(!narrow, |left| left.w(px(288.)).flex_shrink_0());
                let chart = self.chart("usage-chart", &self.model, cx);
                let top = div()
                    .flex()
                    .gap_6()
                    .when(narrow, |row| row.flex_col())
                    .child(left)
                    .child(chart.when(!narrow, |chart| chart.flex_1()));
                page.children(messages)
                    .child(top)
                    .child(self.totals())
                    .when(self.model.totals.total_tokens > 0.0, |page| {
                        page.child(self.shares())
                    })
                    .child(self.breakdown(cx))
            }
        }
    }
}

impl Kept for UsageScreen {
    fn revisit(&mut self, cx: &mut Context<Self>) {
        // The numbers held stay on screen until the new ones are there.
        let Some((server, _)) = &self.server else {
            return;
        };
        let held: Vec<String> = server
            .sources
            .iter()
            .filter(|source| source.summary.is_some())
            .map(|source| source.id.clone())
            .collect();
        for id in held {
            self.fetch(id, false, cx);
        }
        self.rebuild(cx);
    }
}

impl Render for UsageScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.server.is_some() {
            self.theme = Theme::installed(cx).clone();
        }
        let size = window.viewport_size();
        self.viewport_height = f32::from(size.height);
        self.viewport_width = f32::from(size.width);
        let narrow = size.width < px(900.);
        let limits = (self.model.metric() == UsageMetric::Limits).then(|| self.limits_screen(cx));
        let body = match limits {
            Some(screen) => div().flex_1().min_h_0().child(screen).into_any_element(),
            None => div()
                .id("usage-body")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .child(
                    h_flex()
                        .w_full()
                        .justify_center()
                        .child(self.body(narrow, cx)),
                )
                .into_any_element(),
        };
        let dialog = self.model_dialog(cx);
        let prices = self
            .limits
            .as_ref()
            .and_then(|(screen, _)| screen.read(cx).prices_overlay());
        let mut root = v_flex()
            .id("usage-screen")
            .relative()
            .size_full()
            .bg(self.theme.colors.background)
            .text_color(self.theme.colors.foreground)
            .text_size(rems(1.))
            .child(self.header(narrow, cx))
            .child(body)
            .children(dialog)
            .children(prices);
        if !self.model.toasts.is_empty() {
            let mut stack = ToastStack::new("usage-toasts", ToastPosition::BottomRight);
            for toast in &self.model.toasts {
                stack = stack.toast(toast.clone());
            }
            root = root.child(stack);
        }
        root
    }
}

pub fn open_screen(
    cx: &mut App,
    theme: Theme,
    model: UsageModel,
    on_command: OnUsageCommand,
) -> Task<Result<(AnyWindowHandle, Entity<UsageScreen>)>> {
    gpui_kit::open_window(WindowOptions::default(), cx, move |_, cx| {
        let theme = theme.clone();
        crate::theme::apply_to_gpui_kit(&theme, cx);
        let model = model.clone();
        let on_command = Arc::clone(&on_command);
        cx.new(move |_| UsageScreen::new(theme, model, on_command))
    })
}

/// The mark of the harness that used the tokens.
fn provider_mark(provider: UsageProvider, size: Pixels) -> AnyElement {
    let driver = match provider {
        UsageProvider::Codex => "codex",
        UsageProvider::Claude => "claudeAgent",
        UsageProvider::Grok => "grok",
        UsageProvider::Cursor => "cursor",
        UsageProvider::OpenCode => "opencode",
        UsageProvider::Antigravity => "antigravity",
        UsageProvider::Pi => "pi",
        UsageProvider::Omp => "omp",
        UsageProvider::Muse => "muse",
        UsageProvider::Kilo => "kilo",
    };
    match BrandIcon::of(driver) {
        Some(brand) => brand.size(size).into_any_element(),
        None => Icon::new(IconName::Bot).size(size).into_any_element(),
    }
}

const PLOT_HEIGHT: f32 = 224.;
const PLOT_TOP: f32 = 7.;

/// `niceScale`: the top of the axis and its ticks, on round numbers.
fn nice_scale(peak: f64) -> (f64, Vec<f64>) {
    if peak <= 0.0 {
        return (0.0, vec![0.0]);
    }
    let raw = peak / 4.0;
    let magnitude = 10f64.powf(raw.log10().floor());
    let normal = raw / magnitude;
    let step = magnitude
        * if normal > 5.0 {
            10.0
        } else if normal > 2.0 {
            5.0
        } else if normal > 1.0 {
            2.0
        } else {
            1.0
        };
    let count = (peak / step).ceil() as u32;
    let ticks = (0..=count).map(|at| step * f64::from(at)).collect();
    (step * f64::from(count), ticks)
}

/// The two control heights of each segment of the web's monotone curve.
fn control_values(values: &[f32]) -> Vec<[f32; 2]> {
    let slopes: Vec<f32> = values.windows(2).map(|pair| pair[1] - pair[0]).collect();
    let mut tangents = vec![0.0; values.len()];
    for (at, tangent) in tangents.iter_mut().enumerate() {
        let before = at.checked_sub(1).and_then(|at| slopes.get(at)).copied();
        *tangent = match (before, slopes.get(at).copied()) {
            (Some(before), Some(after)) if before * after > 0.0 => (before + after) / 2.0,
            (Some(only), None) | (None, Some(only)) => only,
            _ => 0.0,
        };
    }
    for (at, slope) in slopes.iter().copied().enumerate() {
        if slope == 0.0 {
            tangents[at] = 0.0;
            tangents[at + 1] = 0.0;
            continue;
        }
        let (a, b) = (tangents[at] / slope, tangents[at + 1] / slope);
        let magnitude = a * a + b * b;
        if magnitude > 9.0 {
            let scale = 3.0 / magnitude.sqrt();
            tangents[at] = scale * a * slope;
            tangents[at + 1] = scale * b * slope;
        }
    }
    (0..slopes.len())
        .map(|at| {
            [
                values[at] + tangents[at] / 3.0,
                values[at + 1] - tangents[at + 1] / 3.0,
            ]
        })
        .collect()
}
