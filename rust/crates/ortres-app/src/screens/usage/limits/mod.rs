//! Usage → Limits and own prices (U2, #4229): `UsageLimits.tsx`, `UsageLimitsPooled.tsx` and
//! `UsagePriceOverrides.tsx`. The model window of `UsageModelDialog.tsx` is part of the usage
//! page, which has the numbers it shows.

mod dialog;
mod pools;
mod prices;
mod strings;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::button::{Button as KitButton, ButtonVariants as _};
use gpui_kit::component::popover::{Popover, PopoverState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use ortres_client::connection::ConnectionStatus;
use serde_json::{Value, json};

use crate::data::{PROVIDERS_MANAGE, PermissionStatus, SETTINGS_WRITE};
use crate::live::{self, Live};
use crate::screens::settings::connected::Notice;
use crate::screens::settings::providers::driver_label;
use crate::theme::{Theme, account_colors, usage_color};
use crate::ui::{
    Alert, AlertDialog, AlertVariant, BrandIcon, Button, ButtonSize, ButtonVariant, IconButton,
    InlineButton,
};

use dialog::PriceDialog;
use pools::{
    Account, CreditChoice, Kind, LimitWindow, Pace, Place, Pool, PoolWindow, credit_choices,
    even_pace_percent, remaining_percent, reset_at,
};
use strings::{self as copy, Resets};

/// Opening the page asks for new numbers only when the last ones are older than this.
const FRESH_FOR_MS: i64 = 5 * 60_000;

/// When the limits were last asked for, for the whole app.
struct Refreshed(i64);

impl Global for Refreshed {}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as i64)
}

/// A server of this app as this page sees it.
struct Server {
    id: String,
    label: String,
    config: Option<Arc<Value>>,
    /// Why its settings cannot be changed.
    read_only: Option<&'static str>,
    can_redeem: bool,
}

impl Server {
    fn is_connected(&self) -> bool {
        self.read_only != Some(copy::OFFLINE)
    }
}

fn environments(cx: &App) -> Vec<Server> {
    let Some(data) = Live::get(cx).and_then(Live::data) else {
        return Vec::new();
    };
    let read = |it: Arc<crate::data::Environment>| {
        let config = it.server_config();
        let label = config
            .as_ref()
            .and_then(|config| config["environment"]["label"].as_str())
            .unwrap_or(it.id())
            .to_owned();
        let permission = it.permission_status();
        let holds = |scope: &str| match &permission {
            PermissionStatus::Unknown => true,
            PermissionStatus::Granted(scopes) => scopes.iter().any(|held| held == scope),
        };
        let read_only = if it.status() != ConnectionStatus::Connected {
            Some(copy::OFFLINE)
        } else {
            (!holds(SETTINGS_WRITE)).then_some(copy::READ_ONLY)
        };
        Server {
            id: it.id().to_owned(),
            label,
            config,
            read_only,
            can_redeem: holds(PROVIDERS_MANAGE),
        }
    };
    data.environments().into_iter().map(read).collect()
}

enum Redemption {
    Busy,
    Said(String),
}

pub struct LimitsScreen {
    /// Drawn as a tab of the usage page, which has the header and places the price dialog.
    embedded: bool,
    recorded: Option<Vec<Place>>,
    /// The page counts from the last refresh, so it does not draw again with every second.
    now: i64,
    waiting: usize,
    notice: Option<Notice>,
    revealed: bool,
    /// The credit a person is asked about, and the account it belongs to.
    asked: Option<(String, CreditChoice)>,
    redemptions: HashMap<String, Redemption>,
    prices: Option<(Entity<PriceDialog>, Subscription)>,
    _live: Subscription,
}

impl LimitsScreen {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            embedded: false,
            recorded: None,
            now: now(),
            waiting: 0,
            notice: None,
            revealed: false,
            asked: None,
            redemptions: HashMap::new(),
            prices: None,
            _live: cx.observe_global::<Live>(|this: &mut Self, cx| {
                this.refresh(true, cx);
                cx.notify();
            }),
        };
        this.refresh(true, cx);
        this
    }

    pub fn recorded(cx: &mut Context<Self>) -> Self {
        let (places, now) = recorded_places();
        Self {
            recorded: Some(places),
            now,
            ..Self::new(cx)
        }
    }

    pub fn embedded(mut self) -> Self {
        self.embedded = true;
        self
    }

    pub fn is_refreshing(&self) -> bool {
        self.waiting > 0
    }

    /// The header's refresh button.
    pub fn refresh_now(&mut self, cx: &mut Context<Self>) {
        self.refresh(false, cx);
    }

    pub fn open_prices(&mut self, cx: &mut Context<Self>) {
        let dialog = cx.new(PriceDialog::new);
        self.show_prices(dialog, cx);
    }

    pub fn prices_overlay(&self) -> Option<Div> {
        self.prices
            .as_ref()
            .map(|(dialog, _)| div().absolute().inset_0().occlude().child(dialog.clone()))
    }

    pub fn with_prices(mut self, cx: &mut Context<Self>) -> Self {
        let targets = recorded_configs()
            .iter()
            .map(|(id, label, config)| prices::Target::read(id, label, Some(config), None))
            .collect();
        let dialog = cx.new(|cx| PriceDialog::recorded(targets, cx));
        self.show_prices(dialog, cx);
        self
    }

    fn show_prices(&mut self, dialog: Entity<PriceDialog>, cx: &mut Context<Self>) {
        let closed = cx.subscribe(&dialog, |this, _, _: &DismissEvent, cx| {
            this.prices = None;
            cx.notify();
        });
        self.prices = Some((dialog, closed));
        cx.notify();
    }

    fn places(&self, servers: &[Server]) -> Vec<Place> {
        self.recorded.clone().unwrap_or_else(|| {
            let read = |it: &Server| Some(Place::read(&it.id, &it.label, it.config.as_deref()?));
            servers.iter().filter_map(read).collect()
        })
    }

    /// `server.refreshProviders` reads the limits of every account again.
    fn refresh(&mut self, is_automatic: bool, cx: &mut Context<Self>) {
        let servers: Vec<String> = environments(cx)
            .into_iter()
            .filter(|server| server.is_connected() && server.config.is_some())
            .map(|server| server.id)
            .collect();
        let last = cx.try_global::<Refreshed>().map_or(0, |it| it.0);
        if self.waiting > 0 || servers.is_empty() || (is_automatic && now() < last + FRESH_FOR_MS) {
            return;
        }
        cx.set_global(Refreshed(now()));
        self.waiting = servers.len();
        if !is_automatic {
            self.notice = None;
        }
        for id in servers {
            live::run(
                cx,
                move |data| async move {
                    data.call(Some(&id), "server.refreshProviders", json!({}))
                        .await
                },
                move |this, result, cx| {
                    this.waiting = this.waiting.saturating_sub(1);
                    this.now = now();
                    if let Err(error) = result
                        && !is_automatic
                    {
                        this.notice = Some(Notice::error(copy::REFRESH_FAILED, error));
                    }
                    cx.notify();
                },
            );
        }
        cx.notify();
    }

    fn redeem(&mut self, cx: &mut Context<Self>) {
        let Some((account, choice)) = self.asked.take() else {
            return;
        };
        self.redemptions.insert(account.clone(), Redemption::Busy);
        let redeem = choice.redeem;
        live::run(
            cx,
            move |data| async move {
                data.call(
                    Some(&redeem.place),
                    "provider.consumeResetCredit",
                    redeem.input,
                )
                .await
            },
            move |this, result, cx| {
                let said = match result {
                    Ok(answer) => answer["warning"]
                        .as_str()
                        .or_else(|| copy::outcome(answer["outcome"].as_str()?))
                        .unwrap_or(copy::REDEEM_FAILED)
                        .to_owned(),
                    Err(error) => error.to_string(),
                };
                this.redemptions.insert(account, Redemption::Said(said));
                cx.notify();
            },
        );
        cx.notify();
    }

    fn header(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let web = Live::get(cx)
            .and_then(Live::web_base_url)
            .map(|base| format!("{}/usage", base.trim_end_matches('/')));
        let is_refreshing = self.waiting > 0;
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .min_h_12()
            .pl_5()
            .pr_2()
            .border_b_1()
            .border_color(theme.colors.border)
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .child(copy::USAGE),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(theme.colors.muted_foreground)
                    .child("/"),
            )
            .child(div().text_sm().child(copy::LIMITS))
            .child(div().flex_1())
            .children(web.map(|url| {
                Button::new("usage-open-web")
                    .label(copy::OPEN)
                    .tooltip(copy::OPEN_WEB)
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::Sm)
                    .on_click(move |_, _, cx| cx.open_url(&url))
            }))
            .child(
                Button::new("usage-model-prices")
                    .icon(IconName::SlidersHorizontal)
                    .label(copy::MODEL_PRICES)
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::Sm)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.open_prices(cx))),
            )
            .child(
                IconButton::new("usage-refresh", IconName::RefreshCw)
                    .label(copy::REFRESH_LIMITS)
                    .tooltip(copy::REFRESH_LIMITS)
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::IconSm)
                    .loading(is_refreshing)
                    .disabled(is_refreshing)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.refresh(false, cx))),
            )
            .child(
                IconButton::new("usage-close", IconName::X)
                    .label(copy::CLOSE)
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::IconSm)
                    .on_click(|_, _, cx| crate::shell::close_modal(cx)),
            )
    }

    fn section(&self, pool: &Pool, look: &Look, cx: &mut Context<Self>) -> Div {
        let color = usage_color(&look.theme, &pool.driver);
        let label = driver_label(&pool.driver);
        let windows = pool.shown_windows();
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .child(mark(&pool.driver, label, None, &look.theme))
                    .child(label.to_owned()),
            )
            .children(
                windows
                    .into_iter()
                    .map(|window| self.card(pool, window, color, look, cx)),
            )
    }

    fn card(
        &self,
        pool: &Pool,
        window: &PoolWindow,
        color: Hsla,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = &look.theme;
        let muted = theme.colors.muted_foreground;
        let (label, note) = pool.words(window);
        let refill = window
            .resets
            .iter()
            .find(|reset| reset.at > self.now && reset.restores_percent > 0)
            .filter(|_| pool.accounts.len() > 1);
        let summary = div()
            .flex()
            .flex_none()
            .flex_col()
            .gap_1()
            .when(!look.is_narrow, |it| it.w(px(176.)))
            .children(
                label.map(|label| div().text_sm().font_weight(FontWeight::MEDIUM).child(label)),
            )
            .child(
                div()
                    .flex()
                    .items_end()
                    .gap_2()
                    .child(
                        div()
                            .text_3xl()
                            .line_height(relative(1.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(format!("{}%", window.remaining_percent)),
                    )
                    // The engine lines boxes up by their bottoms, so the small text is lifted.
                    .child(
                        div()
                            .mb(px(3.))
                            .text_sm()
                            .line_height(relative(1.))
                            .text_color(muted)
                            .child(copy::LEFT),
                    )
                    .children(
                        window
                            .pace
                            .map(|pace| pace_icon(&pool.driver, &window.id, pace, muted)),
                    ),
            )
            .children(refill.map(|reset| {
                div()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .child(format!("↻ +{}%", reset.restores_percent))
            }));
        div()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .rounded(theme.sizes.radius_lg)
            .border_1()
            .border_color(theme.colors.border.opacity(0.6))
            .child(
                div()
                    .flex()
                    .gap_x_6()
                    .gap_y_3()
                    .map(|it| {
                        if look.is_narrow {
                            it.flex_col()
                        } else {
                            it.items_center()
                        }
                    })
                    .child(summary)
                    .child(self.bar(pool, window, color, look, cx)),
            )
            .children(note.map(|note| div().text_xs().text_color(muted).child(note)))
    }

    /// One part for each account; where there is no room for names they stand below.
    fn bar(
        &self,
        pool: &Pool,
        window: &PoolWindow,
        color: Hsla,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut parts = div().flex().w_full().gap_1();
        let mut legend = div().flex().flex_col().gap_1();
        let mut said = Vec::new();
        for (at, account) in pool.accounts.iter().enumerate() {
            let slot = div().flex_1().min_w_0();
            let member = window.members.iter().find(|member| member.account == at);
            let Some(member) = member else {
                let has_cap = window.kind == Kind::Monthly && account.limits.zero_spend_cap;
                parts = parts.child(if has_cap {
                    slot.child(no_cap(account, look))
                } else {
                    slot
                });
                continue;
            };
            let accent = account
                .accent_color
                .as_deref()
                .and_then(accent_color)
                .unwrap_or(color);
            let segment = Segment {
                id: format!("{}-{}-{at}", pool.driver, window.id),
                account: account.clone(),
                window: member.window.clone(),
                restores: window
                    .resets
                    .iter()
                    .find(|reset| reset.account == at)
                    .map(|reset| reset.restores_percent),
                refill: member.refill_percent,
                color: accent,
                index: at + 1,
                is_named: pool.accounts.len() > 1,
                now: self.now,
            };
            if look.is_narrow {
                let row = segment.legend(&look.theme);
                legend = legend.child(self.popover("legend", segment.clone(), row, cx));
            }
            let face = segment.face(look);
            parts = parts.child(slot.child(self.popover("bar", segment, face, cx)));
            if let Some(redemption) = self.redemptions.get(&account.key) {
                let text = match redemption {
                    Redemption::Busy => copy::USING_CREDIT,
                    Redemption::Said(said) => said.as_str(),
                };
                said.push(
                    div()
                        .flex()
                        .gap_1()
                        .text_xs()
                        .text_color(look.theme.colors.muted_foreground)
                        .child(account_name(account, &look.theme))
                        .child(text.to_owned()),
                );
            }
        }
        let bar = div()
            .flex()
            .flex_col()
            .gap_1()
            .min_w_0()
            .map(|it| {
                if look.is_narrow {
                    it.w_full()
                } else {
                    it.flex_1()
                }
            })
            .child(parts);
        let bar = if look.is_narrow {
            bar.child(legend)
        } else {
            bar
        };
        bar.children(said)
    }

    /// A button that shows everything known about the account.
    fn popover(
        &self,
        kind: &'static str,
        segment: Segment,
        face: Div,
        cx: &mut Context<Self>,
    ) -> Popover {
        let (entity, is_revealed) = (cx.entity(), self.revealed);
        let is_busy = matches!(
            self.redemptions.get(&segment.account.key),
            Some(Redemption::Busy)
        );
        let can_redeem = segment.account.redeem.as_ref().is_some_and(|redeem| {
            environments(cx)
                .iter()
                .any(|server| server.id == redeem.place && server.can_redeem)
        });
        let height = if kind == "legend" { px(28.) } else { px(32.) };
        let trigger = KitButton::new(SharedString::from(format!("{kind}-{}", segment.id)))
            .ghost()
            .w_full()
            .h(height)
            .p_0()
            .accessibility_label(segment.label())
            .child(face);
        Popover::new(SharedString::from(format!("{kind}-{}-details", segment.id)))
            .trigger_style(StyleRefinement::default().w_full())
            .trigger(trigger)
            .content(move |_, _, cx| {
                let theme = Theme::installed(cx).clone();
                segment.details(&theme, is_revealed, is_busy, can_redeem, &entity, cx)
            })
    }

    fn quota(&self, label: &str, accounts: &[pools::QuotaAccount], theme: &Theme) -> Div {
        let row = |window: &LimitWindow| {
            let left = copy::percent_left(remaining_percent(window));
            let right = match reset_at(window) {
                Some(at) => format!("{left} · {}", copy::resets_in(at, self.now, Resets::Full)),
                None => left,
            };
            div()
                .flex()
                .justify_between()
                .gap_3()
                .text_sm()
                .text_color(theme.colors.muted_foreground)
                .child(window.label.clone())
                .child(right)
        };
        let title = |text: &str| {
            div()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .child(text.to_owned())
        };
        boxed(theme)
            .flex()
            .flex_col()
            .gap_3()
            .child(title(label))
            .children(accounts.iter().map(|account| {
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(title(&account.label))
                    .children(account.windows.iter().map(row))
            }))
    }

    fn link(link: &pools::Link, theme: &Theme) -> Div {
        let muted = theme.colors.muted_foreground;
        let message = if link.url == copy::CHATGPT_USAGE_URL {
            Some(copy::CHATGPT_USAGE.to_owned())
        } else {
            link.message.clone()
        };
        let url = link.url.clone();
        boxed(theme)
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .min_w_0()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .child(link.label.clone()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(link.accounts.join(", ")),
                    )
                    .children(
                        message
                            .map(|it| div().max_w(px(576.)).text_xs().text_color(muted).child(it)),
                    ),
            )
            .child(
                Button::new(format!("usage-link-{url}"))
                    .label(copy::MANAGE_USAGE)
                    .icon(IconName::ExternalLink)
                    .variant(ButtonVariant::GhostMuted)
                    .size(ButtonSize::Xs)
                    .on_click(move |_, _, cx| cx.open_url(&url)),
            )
    }

    fn body(&self, look: &Look, cx: &mut Context<Self>) -> Div {
        let theme = &look.theme;
        let places = self.places(&environments(cx));
        let line = |text: &'static str| {
            div()
                .text_sm()
                .text_color(theme.colors.muted_foreground)
                .child(text)
        };
        let page = div().flex().flex_col().gap_8();
        if places.is_empty() {
            return page.child(line(copy::CONNECT_FOR_LIMITS));
        }
        let pools = pools::pools(pools::accounts(&places), self.now);
        let quota = pools::quota_sources(&places);
        let links = pools::links(&places);
        let notices = pools::notices(&places);
        if pools.is_empty() && quota.is_empty() && links.is_empty() && notices.is_empty() {
            return page.child(line(copy::NO_LIMITS));
        }
        page.children(pools.iter().map(|pool| self.section(pool, look, cx)))
            .children(
                quota
                    .iter()
                    .map(|(label, accounts)| self.quota(label, accounts, theme)),
            )
            .children(links.iter().map(|link| Self::link(link, theme)))
            .when(!notices.is_empty(), |it| {
                it.child(
                    Alert::new("usage-limit-notices")
                        .variant(AlertVariant::Warning)
                        .title(notices.join("\n")),
                )
            })
    }

    fn question(&self, cx: &mut Context<Self>) -> Option<AlertDialog> {
        let (_, choice) = self.asked.as_ref()?;
        Some(
            AlertDialog::new("usage-redeem")
                .open(true)
                .title(copy::REDEEM_TITLE)
                .description(choice.question.clone())
                .cancel_label(copy::CANCEL)
                .confirm_label(copy::USE_CREDIT)
                .on_open_change({
                    let screen = cx.entity();
                    move |is_open, _, cx| {
                        screen.update(cx, |this, cx| {
                            if !is_open {
                                this.asked = None;
                                cx.notify();
                            }
                        });
                    }
                })
                .on_confirm(cx.listener(|this, _: &ClickEvent, _, cx| this.redeem(cx))),
        )
    }
}

impl Render for LimitsScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let look = Look {
            theme: Theme::installed(cx).clone(),
            // `@2xl/pool`: below this width names do not fit in the bar.
            is_narrow: window.viewport_size().width < px(1000.),
        };
        let notice = self.notice.as_ref().map(|notice| {
            notice.alert(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.notice = None;
                cx.notify();
            }))
        });
        div()
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .bg(look.theme.colors.background)
            .text_color(look.theme.colors.foreground)
            .when(!self.embedded, |page| {
                page.child(self.header(&look.theme, cx))
            })
            .child(
                div()
                    .id("usage-limits")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_6()
                            .w_full()
                            .max_w(px(1024.))
                            .mx_auto()
                            .px_6()
                            .pt_6()
                            .pb_12()
                            .children(notice)
                            .child(self.body(&look, cx)),
                    ),
            )
            .children(self.prices_overlay().filter(|_| !self.embedded))
            .children(self.question(cx))
    }
}

struct Look {
    theme: Theme,
    is_narrow: bool,
}

fn boxed(theme: &Theme) -> Div {
    div()
        .p_4()
        .rounded(theme.sizes.radius_xl)
        .border_1()
        .border_color(theme.colors.border)
}

/// `normalizeProviderAccentColor`: six hex digits.
fn accent_color(value: &str) -> Option<Hsla> {
    let value = value.trim();
    let is_known = value.len() == 7 && value.starts_with('#');
    Rgba::try_from(value)
        .ok()
        .filter(|_| is_known)
        .map(Hsla::from)
}

/// The harness's mark, else its first letter.
fn mark(driver: &str, label: &str, accent: Option<Hsla>, theme: &Theme) -> Div {
    let face = div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size_5()
        .rounded(theme.sizes.radius_sm)
        .text_xs()
        .when_some(accent, |it, accent| {
            it.border_1().border_color(accent).text_color(accent)
        });
    match BrandIcon::of(driver) {
        Some(brand) => face.child(brand.size(px(16.))),
        None => face
            .bg(theme.colors.muted)
            .child(label.chars().take(1).collect::<String>()),
    }
}

fn pace_icon(driver: &str, window: &str, pace: Pace, color: Hsla) -> Stateful<Div> {
    let (icon, label) = match pace {
        Pace::Ahead => (IconName::TrendingUp, copy::AHEAD),
        Pace::On => (IconName::Gauge, copy::ON_PACE),
        Pace::Under => (IconName::TrendingDown, copy::UNDER),
    };
    div()
        .id(SharedString::from(format!("pace-{driver}-{window}")))
        .aria_label(label)
        .mb(px(3.))
        .tooltip(move |window, cx| crate::ui::Tooltip::new(label).build(window, cx))
        .child(Icon::new(icon).size(px(14.)).text_color(color))
}

/// `accountInitials`
fn initials(email: &str) -> String {
    let (local, domain) = email.split_once('@').unwrap_or((email, ""));
    let first = |text: &str| text.chars().next();
    let initials: String = first(local).into_iter().chain(first(domain)).collect();
    if initials.is_empty() {
        "?".to_owned()
    } else {
        initials.to_uppercase()
    }
}

/// `accountHue`: always the same colour for the same account.
fn hue(email: &str) -> f32 {
    let hash = email.encode_utf16().fold(0_i32, |hash, unit| {
        hash.wrapping_mul(31).wrapping_add(i32::from(unit))
    });
    (hash.unsigned_abs() % 360) as f32
}

fn chip(email: &str, theme: &Theme) -> Div {
    let (background, text) = account_colors(hue(email));
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size_4()
        .rounded_full()
        .bg(background)
        .text_color(text)
        .text_size(theme.typography.text_3xs)
        .font_weight(FontWeight::SEMIBOLD)
        .child(initials(email))
}

/// Hub accounts show their initials only, as the page may be seen by others.
fn account_name(account: &Account, theme: &Theme) -> Div {
    let name = div()
        .min_w_0()
        .truncate()
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme.colors.foreground);
    match (&account.display_name, &account.email) {
        (Some(display_name), _) => name.child(display_name.clone()),
        (None, Some(email)) => name.child(chip(email, theme)),
        (None, None) => name.child(driver_label(&account.driver).to_owned()),
    }
}

/// A spending limit of nothing has no share to draw.
fn no_cap(account: &Account, look: &Look) -> Div {
    let theme = &look.theme;
    div()
        .flex()
        .items_center()
        .gap_1p5()
        .h(px(if look.is_narrow { 20. } else { 32. }))
        .px_2()
        .overflow_hidden()
        .rounded(theme.sizes.radius_md)
        .border_1()
        .border_dashed()
        .border_color(theme.colors.border)
        .text_xs()
        .text_color(theme.colors.muted_foreground)
        .when(!look.is_narrow, |it| it.child(account_name(account, theme)))
        .child(copy::ZERO_CAP)
}

/// One window of one account.
#[derive(Clone)]
struct Segment {
    id: String,
    account: Account,
    window: LimitWindow,
    restores: Option<i64>,
    refill: f64,
    color: Hsla,
    index: usize,
    is_named: bool,
    now: i64,
}

impl Segment {
    fn credits(&self) -> u64 {
        self.account
            .limits
            .reset_credits
            .as_ref()
            .map_or(0, |credits| credits.available_count)
    }

    fn resets(&self, style: Resets) -> Option<String> {
        reset_at(&self.window).map(|at| copy::resets_in(at, self.now, style))
    }

    /// What a screen reader says.
    fn label(&self) -> String {
        let name = match (&self.account.display_name, &self.account.email) {
            (Some(name), _) => name.clone(),
            (None, Some(email)) => initials(email),
            (None, None) => self.account.driver.clone(),
        };
        let mut parts = vec![copy::segment(&name, remaining_percent(&self.window))];
        parts.extend(self.resets(Resets::Full));
        parts.extend(even_pace_percent(&self.window, self.now).map(copy::window_left));
        if self.credits() > 0 {
            parts.push(copy::credits_banked(self.credits()));
        }
        parts.join(", ")
    }

    fn tickets(&self, theme: &Theme) -> Option<Div> {
        let credits = self.credits();
        (credits > 0).then(|| {
            div()
                .flex()
                .items_center()
                .gap_0p5()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.colors.foreground)
                .child(Icon::new(IconName::Ticket).size(px(12.)))
                .child(credits.to_string())
        })
    }

    /// The refill time and the saved resets.
    fn clock(&self, theme: &Theme) -> Option<Div> {
        let refill = self.resets(Resets::Refill);
        let tickets = self.tickets(theme);
        if refill.is_none() && tickets.is_none() {
            return None;
        }
        let has_both = refill.is_some() && tickets.is_some();
        Some(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap_1p5()
                .text_size(theme.typography.text_2xs)
                .children(refill)
                .when(has_both, |it| {
                    it.child(div().text_color(theme.colors.muted_foreground).child("·"))
                })
                .children(tickets),
        )
    }

    fn face(&self, look: &Look) -> Div {
        let theme = &look.theme;
        let remaining = remaining_percent(&self.window);
        let share = remaining as f32 / 100.;
        let radius = theme.sizes.radius_md;
        let refill = (self.refill.min((100 - remaining) as f64) / 100.) as f32;
        let bar = div()
            .relative()
            .w_full()
            .h(px(if look.is_narrow { 20. } else { 32. }))
            .rounded(radius)
            .bg(theme.colors.muted)
            .overflow_hidden()
            .child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left_0()
                    .w(relative(share))
                    .rounded(radius)
                    .bg(self.color.opacity(0.35)),
            )
            .when(self.restores.is_some() && refill > 0., |it| {
                it.child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .right_0()
                        .w(relative(refill))
                        .rounded(radius)
                        .bg(pattern_slash(self.color.opacity(0.2), 1., 4.)),
                )
            })
            .children(even_pace_percent(&self.window, self.now).map(|left| pace_tick(left, theme)));
        if look.is_narrow {
            return bar.child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(theme.typography.text_3xs)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.colors.foreground.opacity(0.8))
                    .child(self.index.to_string()),
            );
        }
        bar.child(
            div()
                .relative()
                .flex()
                .items_center()
                .h_full()
                .min_w_0()
                .gap_1p5()
                .px_2()
                .text_xs()
                .text_color(theme.colors.foreground)
                // The percentage of a single account stands beside the bar already.
                .when(self.is_named, |it| {
                    it.child(account_name(&self.account, theme)).child(
                        div()
                            .flex_none()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(format!("{remaining}%")),
                    )
                })
                .child(div().flex_1())
                .children(self.clock(theme).map(|clock| {
                    clock
                        .px_1p5()
                        .py_0p5()
                        .rounded(theme.sizes.radius_sm)
                        .bg(theme.colors.background.opacity(0.85))
                })),
        )
    }

    fn legend(&self, theme: &Theme) -> Div {
        div()
            .flex()
            .items_center()
            .w_full()
            .h_full()
            .gap_1p5()
            .px_2()
            .text_xs()
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size_4()
                    .rounded(theme.sizes.radius_sm)
                    .bg(self.color.opacity(0.35))
                    .text_size(theme.typography.text_3xs)
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(self.index.to_string()),
            )
            .child(account_name(&self.account, theme))
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(format!("{}%", remaining_percent(&self.window))),
            )
            .child(div().flex_1())
            .children(
                self.clock(theme)
                    .map(|clock| clock.text_color(theme.colors.muted_foreground)),
            )
    }

    fn details(
        &self,
        theme: &Theme,
        is_revealed: bool,
        is_busy: bool,
        can_redeem: bool,
        screen: &Entity<LimitsScreen>,
        cx: &mut Context<PopoverState>,
    ) -> Div {
        let account = &self.account;
        let muted = theme.colors.muted_foreground;
        let row = |label: &'static str, value: String| {
            div()
                .flex()
                .gap_3()
                .child(div().flex_none().w(px(72.)).text_color(muted).child(label))
                .child(div().flex_1().min_w_0().child(value))
        };
        let part = || {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .pt_2p5()
                .border_t_1()
                .border_color(theme.colors.border.opacity(0.6))
        };
        let harness = driver_label(&account.driver);
        let face = match (&account.redeem, &account.email) {
            (Some(_), _) | (None, None) => mark(
                &account.driver,
                harness,
                account.accent_color.as_deref().and_then(accent_color),
                theme,
            ),
            (None, Some(email)) => chip(email, theme),
        };
        let heading = div()
            .flex()
            .flex_col()
            .items_start()
            .gap_0p5()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .child(face)
                    .child(
                        account
                            .display_name
                            .clone()
                            .unwrap_or_else(|| harness.to_owned()),
                    ),
            )
            .children(account.email.as_ref().map(|email| {
                let screen = screen.clone();
                let label = if is_revealed {
                    email.clone()
                } else {
                    "••••••••".to_owned()
                };
                div()
                    .id("usage-email")
                    .tooltip(move |window, cx| {
                        let text = if is_revealed {
                            copy::HIDE_EMAIL
                        } else {
                            copy::REVEAL_EMAIL
                        };
                        crate::ui::Tooltip::new(text).build(window, cx)
                    })
                    .aria_label(copy::TOGGLE_EMAIL)
                    .child(InlineButton::new("usage-email-toggle", label).on_click(
                        move |_, _, cx| {
                            screen.update(cx, |this, cx| {
                                this.revealed = !this.revealed;
                                cx.notify();
                            });
                        },
                    ))
            }));
        let place = if account.places.is_empty() {
            account.source.clone().map(|source| row(copy::VIA, source))
        } else {
            let names: Vec<&str> = account.places.iter().map(|it| it.1.as_str()).collect();
            Some(row(copy::SIGNED_IN, names.join(", ")))
        };
        let restores = self.restores.filter(|percent| *percent > 0);
        let numbers = part()
            .child(row(
                copy::LEFT_ROW,
                format!("{}%", remaining_percent(&self.window)),
            ))
            .children(self.resets(Resets::In).map(|text| row(copy::RESETS, text)))
            .children(
                even_pace_percent(&self.window, self.now)
                    .map(|left| row(copy::EVEN_PACE, copy::left_by_now(left))),
            )
            .children(restores.map(|percent| row(copy::RESTORES, copy::of_pool(percent))));
        let choices = match (&account.redeem, &account.limits.reset_credits) {
            (Some(redeem), Some(credits)) if credits.available_count > 0 => {
                credit_choices(credits, redeem, self.now)
            }
            _ => Vec::new(),
        };
        let choice_row = |choice: CreditChoice| {
            let (screen, account) = (screen.clone(), account.key.clone());
            let label = if is_busy { copy::USING } else { choice.action };
            let line = div()
                .flex()
                .items_center()
                .justify_between()
                .gap_3()
                .text_color(muted)
                .child(choice.summary.clone());
            if choice.available == 0 {
                return line;
            }
            line.child(
                Button::new(format!("usage-credit-{}", choice.key))
                    .label(label)
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Xs)
                    .disabled(is_busy || !can_redeem)
                    .on_click(cx.listener(
                        move |popover: &mut PopoverState, _: &ClickEvent, window, cx| {
                            popover.dismiss(window, cx);
                            let asked = (account.clone(), choice.clone());
                            screen.update(cx, |this, cx| {
                                this.asked = Some(asked);
                                cx.notify();
                            });
                        },
                    )),
            )
        };
        let choices: Vec<Div> = choices.into_iter().map(choice_row).collect();
        div()
            .flex()
            .flex_col()
            .gap_2p5()
            .w(px(288.))
            .text_xs()
            .child(heading)
            .child(
                part()
                    .children(account.plan.clone().map(|plan| row(copy::PLAN, plan)))
                    .children(place),
            )
            .child(numbers)
            .when(!choices.is_empty(), |it| it.child(part().children(choices)))
    }
}

/// Where even spending would be, in a gap of the bar. It stays inside at both ends.
fn pace_tick(left: i64, theme: &Theme) -> Div {
    div()
        .absolute()
        .top_0()
        .bottom_0()
        .left_0()
        .right_1p5()
        .child(
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left(relative(left as f32 / 100.))
                .w_1p5()
                .flex()
                .justify_center()
                .bg(theme.colors.background)
                .child(
                    div()
                        .h_full()
                        .w_0p5()
                        .rounded_full()
                        .bg(theme.colors.foreground),
                ),
        )
}

/// The servers of `fixture.json`.
fn recorded_configs() -> Vec<(String, String, Value)> {
    let value: Value = serde_json::from_str(include_str!("fixture.json")).unwrap_or_default();
    let read = |it: &Value| {
        let text = |key: &str| it[key].as_str().unwrap_or_default().to_owned();
        (text("id"), text("label"), it["config"].clone())
    };
    value["servers"]
        .as_array()
        .map(|servers| servers.iter().map(read).collect())
        .unwrap_or_default()
}

fn recorded_places() -> (Vec<Place>, i64) {
    let places = recorded_configs()
        .iter()
        .map(|(id, label, config)| Place::read(id, label, config))
        .collect();
    let now = ortres_shared::date_parse::date_parse("2026-09-03T12:00:00.000Z").unwrap_or(0);
    (places, now)
}

/// Whether a server's settings hold any limit worth a tab (`hasUsageLimitsToShow`).
pub fn has_limits(id: &str, label: &str, config: &Value) -> bool {
    let places = [Place::read(id, label, config)];
    !pools::pools(pools::accounts(&places), now()).is_empty()
        || !pools::quota_sources(&places).is_empty()
        || !pools::links(&places).is_empty()
}

pub const SCREEN_ID: &str = "U2";
pub const IMPLEMENTED: bool = true;

pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut Window,
    cx: &mut Context<crate::shell::Shell>,
) -> AnyElement {
    shell.view("main", SCREEN_ID, window, cx, |_, cx| LimitsScreen::new(cx))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "tests.rs"]
mod tests;
