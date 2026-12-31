//! The page of `UsagePage.tsx`: header, summary and chart, totals, shares and breakdown.

use std::collections::BTreeSet;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button as KitButton, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use super::limits::{self, LimitsScreen};
use super::*;
use crate::live::commands::{holds, now_ms};
use crate::live::{self, Live};
use crate::shell::Kept;
use crate::ui::BrandIcon;
use crate::ui::Control as _;
use crate::ui::{
    Button, ButtonSize, ButtonVariant, Dialog, IconButton, SegmentedTab, SegmentedTabs, Skeleton,
    SkeletonShape, ToastPosition, ToastStack,
};

/// What the page reads from the server.
#[derive(Default)]
struct Server {
    /// The period of the summary held or asked for.
    window_days: u32,
    summary: Option<Value>,
    error: Option<String>,
    loading: bool,
    /// Counts requests, so a late answer for another period is dropped.
    asked: u64,
    environment: String,
}

pub struct UsageScreen {
    theme: Theme,
    model: UsageModel,
    on_command: OnUsageCommand,
    pub(super) scroll_top: f32,
    viewport_height: f32,
    server: Option<(Server, Subscription)>,
    /// Made when the tab or the price dialog is first shown: it asks the providers for limits.
    limits: Option<(Entity<LimitsScreen>, Subscription)>,
    /// The chart under the pointer and the period of it.
    hovered: Option<(&'static str, usize)>,
}

impl UsageScreen {
    pub fn new(theme: Theme, model: UsageModel, on_command: OnUsageCommand) -> Self {
        Self {
            theme,
            model,
            on_command,
            scroll_top: 0.0,
            viewport_height: 720.0,
            server: None,
            limits: None,
            hovered: None,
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

    /// Asks for the summary when the server or the period changed, and rebuilds the model.
    fn sync(&mut self, cx: &mut Context<Self>) {
        let Some((server, _)) = &mut self.server else {
            return;
        };
        let live = Live::get(cx);
        let config = live.and_then(Live::server_config);
        let environment = config
            .as_ref()
            .and_then(|config| config["environment"]["environmentId"].as_str())
            .unwrap_or_default()
            .to_owned();
        let stored = live
            .map(|live| live.preferences().values()[server::PREFERENCES].clone())
            .unwrap_or_default();
        let window_days = stored["windowDays"]
            .as_u64()
            .and_then(|days| u32::try_from(days).ok())
            .filter(|days| WINDOW_OPTIONS.contains(days))
            .unwrap_or(30);
        let changed = server.environment != environment || server.window_days != window_days;
        if changed {
            server.environment = environment;
            server.window_days = window_days;
            server.summary = None;
        }
        if changed && config.is_some() {
            self.fetch(false, cx);
        }
        self.rebuild(cx);
    }

    fn fetch(&mut self, refresh: bool, cx: &mut Context<Self>) {
        let Some((server, _)) = &mut self.server else {
            return;
        };
        server.loading = true;
        server.error = None;
        server.asked += 1;
        let asked = server.asked;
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
        if let (Some(since), Some(until)) = (window.since_time, window.until_time) {
            payload["sinceTime"] = json!(since);
            payload["untilTime"] = json!(until);
        }
        if refresh {
            payload["awaitRefresh"] = json!(true);
        }
        live::call(
            cx,
            "server.getUsageSummary",
            payload,
            move |this, result, cx| {
                let Some((server, _)) = &mut this.server else {
                    return;
                };
                if server.asked != asked {
                    return;
                }
                server.loading = false;
                match result {
                    Ok(summary) => server.summary = Some(summary),
                    Err(_) => server.error = Some(copy::COULD_NOT_REPORT_USAGE.to_owned()),
                }
                this.rebuild(cx);
            },
        );
    }

    /// The model of what the server last said, keeping what is open on the page.
    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let Some((server, _)) = &self.server else {
            return;
        };
        let live = Live::get(cx);
        let config = live.and_then(Live::server_config);
        let stored = live
            .map(|live| live.preferences().values()[server::PREFERENCES].clone())
            .unwrap_or_default();
        let hidden: Vec<String> = stored["hiddenProviders"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|it| it.as_str().map(str::to_owned))
            .collect();
        let summary = server.summary.as_ref();
        let mut data = summary
            .map(|summary| server::merged(summary, &hidden))
            .unwrap_or_default();
        if let Some(config) = &config {
            let label = &config["environment"]["label"];
            data.insert(
                "environments".to_owned(),
                json!([{
                    "environmentId": server.environment,
                    "label": label,
                    "isPending": server.loading,
                    "canReadDiagnostics": holds(cx, "diagnostics:read"),
                    "error": server.error,
                    "summary": summary.map(|summary| {
                        json!({ "contractVersion": summary["contractVersion"] })
                    }),
                }]),
            );
        }
        if let Some(summary) = summary {
            data.insert(
                "sourceMessages".to_owned(),
                json!(server::source_messages(summary, &hidden)),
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
        data.insert("savedPreferences".to_owned(), stored);
        let has_limits = config.as_ref().is_some_and(|config| {
            let label = config["environment"]["label"].as_str().unwrap_or_default();
            limits::has_limits(&server.environment, label, config)
        });
        data.insert("hasLimits".to_owned(), json!(has_limits));
        let mut model = UsageModel::from_fixture(&Value::Object(data));
        model.breakdown.clone_from(&self.model.breakdown);
        model
            .selected_model_key
            .clone_from(&self.model.selected_model_key);
        model.refresh_pending = server.loading && server.summary.is_some();
        self.model = model;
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

    fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.server.is_some() {
            self.fetch(true, cx);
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

    /// The web app's environment filter. There is one environment, so it holds what it says
    /// about a failed request and the model prices.
    fn environment_menu(&self, label: String, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.weak_entity();
        let failure = self
            .model
            .environment_statuses
            .first()
            .and_then(|environment| environment.error.clone())
            .map(|error| format!("{label}: {error}"));
        let warning = failure.is_some().then(|| {
            Icon::new(IconName::CircleAlert)
                .size(px(14.))
                .text_color(self.theme.colors.warning)
        });
        let trigger = KitButton::new("usage-environment")
            .ghost()
            .small()
            .label(label)
            .dropdown_menu(move |mut menu, _, _| {
                if let Some(failure) = &failure {
                    menu = menu.label(failure.clone()).separator();
                }
                let view = view.clone();
                menu.item(
                    PopupMenuItem::new(copy::MODEL_PRICES).on_click(move |_, _, cx| {
                        let _ = view.update(cx, |this, cx| {
                            let screen = this.limits_screen(cx);
                            screen.update(cx, LimitsScreen::open_prices);
                        });
                    }),
                )
            });
        h_flex().gap_1().child(trigger).children(warning)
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
        let environment = self
            .model
            .environment_statuses
            .first()
            .map(|environment| environment.label.clone());
        let breadcrumb = h_flex()
            .gap_2()
            .min_w_0()
            .text_sm()
            .child(div().font_weight(FontWeight::MEDIUM).child(copy::USAGE))
            .children(environment.map(|label| {
                h_flex()
                    .gap_2()
                    .child(slash())
                    .child(self.environment_menu(label, cx))
            }))
            .child(slash())
            .child(self.provider_filter(cx));
        h_flex()
            .min_h_12()
            .flex_shrink_0()
            .flex_wrap()
            .justify_between()
            .gap_2()
            .pl_5()
            .pr_2()
            .when(narrow, |header| header.py_2())
            .border_b_1()
            .border_color(self.theme.colors.border)
            .child(breadcrumb)
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .children(periods)
                    .child(metric)
                    .child(refresh),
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
                                .child(self.small(sessions(provider.sessions))),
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
                    .child(self.small(line))
                    .when(!tokens && totals.unpriced_share > 0.0, |figures| {
                        figures.child(
                            self.small(
                                copy::API_ESTIMATE_EXCLUDES.replace(
                                    "{percent}",
                                    &format_percent(totals.unpriced_share, 1),
                                ),
                            ),
                        )
                    }),
            )
            .children(providers)
    }

    /// One filled line per provider, over the days or hours of the period.
    fn chart(&self, id: &'static str, model: &UsageModel, cx: &mut Context<Self>) -> Div {
        let tokens = model.metric() == UsageMetric::Tokens;
        let columns = model.chart_columns();
        let peak = chart_peak(&columns);
        let peak = if peak > 0.0 { peak } else { 1.0 };
        let series: Vec<(Hsla, Vec<f32>)> = model
            .active_providers()
            .into_iter()
            .map(|provider| {
                let values = columns.iter().map(|column| {
                    let band = column.bands.iter().find(|band| band.provider == provider);
                    band.map_or(0.0, |band| (band.value / peak) as f32)
                });
                (provider.color(&self.theme), values.collect())
            })
            .collect();
        let grid = self.theme.colors.border;
        let plot = canvas(
            |_, _, _| {},
            move |bounds, (), window, _| {
                let height = bounds.size.height - px(8.);
                let top = bounds.origin.y + px(8.);
                for tick in 0..=4u8 {
                    let y = top + height * (f32::from(tick) / 4.0);
                    let line = Bounds::new(
                        point(bounds.origin.x, y - px(1.)),
                        size(bounds.size.width, px(1.)),
                    );
                    window.paint_quad(fill(line, grid));
                }
                for (color, values) in &series {
                    let step = bounds.size.width / values.len().saturating_sub(1).max(1) as f32;
                    let at = |index: usize, value: f32| {
                        point(
                            bounds.origin.x + step * index as f32,
                            top + height * (1.0 - value),
                        )
                    };
                    let mut area = PathBuilder::fill();
                    let mut line = PathBuilder::stroke(px(2.));
                    for (index, value) in values.iter().enumerate() {
                        if index == 0 {
                            area.move_to(at(0, 0.0));
                            line.move_to(at(0, *value));
                        } else {
                            line.line_to(at(index, *value));
                        }
                        area.line_to(at(index, *value));
                    }
                    area.line_to(at(values.len().saturating_sub(1), 0.0));
                    area.close();
                    if let Ok(path) = area.build() {
                        window.paint_path(path, color.opacity(0.12));
                    }
                    if let Ok(path) = line.build() {
                        window.paint_path(path, *color);
                    }
                }
            },
        )
        .size_full();
        let ticks = (0..=4u8).rev().map(|tick| {
            let value = peak * f64::from(tick) / 4.0;
            let text = if tokens {
                format_tokens(value)
            } else {
                format_usd(value)
            };
            self.small(text).text_right()
        });
        let periods = model.chart_periods();
        let hourly = model.window.hourly();
        let named = |period: &String| {
            if hourly {
                format_hour_short(period, &model.window.time_zone)
            } else {
                format_day_short(period)
            }
        };
        let label = |period: Option<&String>| self.small(period.map(named).unwrap_or_default());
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
            let line = |label: &'static str, value: String| {
                h_flex()
                    .justify_between()
                    .gap_4()
                    .child(self.small(label))
                    .child(div().text_xs().child(value))
            };
            let providers = model.active_providers();
            let total = (providers.len() > 1)
                .then(|| line(copy::TOTAL, format(column.map_or(0.0, |it| it.total))));
            let rows = providers.into_iter().map(|provider| {
                let band = column
                    .and_then(|column| column.bands.iter().find(|band| band.provider == provider));
                line(
                    provider.label(),
                    format(band.map_or(0.0, |band| band.value)),
                )
                .justify_start()
                .items_center()
                .gap_2()
            });
            let card = v_flex()
                .absolute()
                .top_2()
                .min_w(px(144.))
                .gap_1()
                .px_2()
                .py_1p5()
                .rounded(self.theme.sizes.radius_md)
                .border_1()
                .border_color(self.theme.colors.border)
                .bg(self.theme.colors.card)
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .child(periods.get(at).map(named).unwrap_or_default()),
                )
                .children(rows)
                .children(total);
            // The card stays inside the plot: left of the line in its right half.
            let card = if share > 0.5 {
                card.right(relative(1.0 - share)).mr_2()
            } else {
                card.left(relative(share)).ml_2()
            };
            let rule = div()
                .absolute()
                .top_2()
                .bottom_0()
                .left(relative(share))
                .w(px(1.))
                .bg(self.quiet().opacity(0.5));
            [rule, card]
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
                h_flex()
                    .h(px(224.))
                    .items_start()
                    .gap_2()
                    .child(
                        v_flex()
                            .w(px(56.))
                            .h_full()
                            .flex_shrink_0()
                            .justify_between()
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
            )
    }

    fn totals(&self) -> Div {
        let totals = &self.model.totals;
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
            (copy::CACHE_SAVINGS, format_usd(totals.cache_savings_usd)),
        ]
        .into_iter()
        .map(|(label, value)| {
            v_flex()
                .flex_1()
                .min_w(px(128.))
                .gap_0p5()
                .child(self.small(label))
                .child(
                    div()
                        .text_base()
                        .font_weight(FontWeight::MEDIUM)
                        .child(value),
                )
        });
        v_flex()
            .gap_2()
            .child(self.heading(copy::TOTALS))
            .child(h_flex().flex_wrap().gap_x_6().gap_y_4().children(metrics))
    }

    /// `UsageShareBar`: one bar cut by share, and its legend.
    fn share_bar(&self, title: &'static str, segments: &[ShareSegment], tokens: bool) -> Div {
        let total: f64 = segments.iter().map(|segment| segment.value).sum();
        let colors = [1.0, 0.7, 0.45, 0.25, 0.15];
        let shade = |at: usize| {
            let opacity = colors[at % colors.len()];
            self.theme.colors.foreground.opacity(opacity)
        };
        let bar = segments
            .iter()
            .enumerate()
            .filter(|(_, segment)| segment.value > 0.0 && total > 0.0)
            .map(|(at, segment)| {
                let mut part = div().h_full().min_w_1().rounded_sm().bg(shade(at));
                part.style().flex_grow = Some((segment.value / total) as f32);
                part.style().flex_basis = Some(relative(0.).into());
                part
            });
        let legend = segments.iter().enumerate().map(|(at, segment)| {
            let value = if tokens {
                format_tokens(segment.value)
            } else {
                format_usd(segment.value)
            };
            h_flex()
                .gap_1p5()
                .child(div().size_2().rounded_sm().bg(shade(at)))
                .child(self.small(segment.label))
                .child(div().text_xs().child(value))
        });
        v_flex()
            .flex_1()
            .min_w(px(320.))
            .gap_2p5()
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
            return row.child(self.share_bar(copy::TOKENS_BY_TYPE, &segments, true));
        }
        let speed = self.model.speed_cost;
        let cost = cost_type_segments(self.model.category_cost);
        row.child(self.share_bar(copy::COST_BY_TYPE, &cost, false))
            .when(speed.fast + speed.ultrafast > 0.0, |row| {
                let segments = speed_cost_segments(speed);
                row.child(self.share_bar(copy::COST_BY_SPEED, &segments, false))
            })
    }

    /// A table line: the first cell takes the room left, the others are right-aligned.
    fn line(&self, first: AnyElement, cells: Vec<(f32, Div)>) -> Div {
        h_flex()
            .gap_6()
            .px_2()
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
                div().child(copy::MODEL).into_any_element(),
                vec![
                    (90., cell(copy::COST.to_owned())),
                    (64., cell(copy::SHARE.to_owned())),
                    (80., cell(copy::TOKENS.to_owned())),
                ],
            )
            .py_2()
            .text_xs()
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
                let name = v_flex()
                    .gap_1p5()
                    .child(
                        h_flex()
                            .gap_2()
                            .child(self.small((index + 1).to_string()).w(px(20.)))
                            .child(provider_mark(model.provider, px(14.)))
                            .child(div().truncate().child(model.model.clone())),
                    )
                    .when(width > 0.0, |name| {
                        let color = self
                            .model
                            .models
                            .iter()
                            .find(|it| it.key() == key)
                            .map_or(self.quiet(), |it| it.provider.color(&self.theme));
                        name.child(div().h_0p5().w(px(width.max(8.))).rounded_full().bg(color))
                    });
                let hover = self.theme.colors.muted.opacity(0.5);
                let chosen = key.clone();
                self.line(
                    name.into_any_element(),
                    vec![
                        (90., cell(cost)),
                        (
                            64.,
                            cell(share.map(|it| format_percent(it, 1)).unwrap_or_default())
                                .text_color(self.quiet()),
                        ),
                        (80., cell(format_tokens(model.total_tokens))),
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
                Some(hour) => format_hour_short(hour, &self.model.window.time_zone),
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
        let page = v_flex().w_full().max_w(px(1152.)).p_6().gap_6();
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
                let top = div()
                    .flex()
                    .gap_6()
                    .when(narrow, |row| row.flex_col())
                    .child(left)
                    .child(
                        self.chart("usage-chart", &self.model, cx)
                            .when(!narrow, |chart| chart.flex_1()),
                    );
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
        if self
            .server
            .as_ref()
            .is_some_and(|(server, _)| server.summary.is_some())
        {
            self.fetch(false, cx);
            self.rebuild(cx);
        }
    }
}

impl Render for UsageScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.server.is_some() {
            self.theme = Theme::installed(cx).clone();
        }
        let size = window.viewport_size();
        self.viewport_height = f32::from(size.height);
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
            .text_size(self.theme.typography.interface_size)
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
