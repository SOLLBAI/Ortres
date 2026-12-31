//! Which accounts report limits and how they add up: the display half of
//! `packages/shared/src/usageLimits.ts`.

use std::collections::{BTreeSet, HashMap};

use ortres_shared::date_parse::date_parse;
use ortres_shared::host_classification::{is_local_loopback_host, is_wildcard_host};
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};

use super::strings as copy;

const MINUTE: f64 = 60_000.;

/// Entries a newer server adds in another shape are left out.
fn known<'de, D: Deserializer<'de>, T: serde::de::DeserializeOwned>(
    from: D,
) -> Result<Vec<T>, D::Error> {
    let values = Vec::<Value>::deserialize(from)?;
    Ok(values
        .into_iter()
        .filter_map(|value| serde_json::from_value(value).ok())
        .collect())
}

/// In the order the page lists them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Kind {
    Session,
    Weekly,
    Monthly,
    Other,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LimitWindow {
    pub id: String,
    pub kind: Kind,
    pub label: String,
    pub used_percent: f64,
    pub resets_at: Option<String>,
    pub window_duration_mins: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreditOption {
    credit_id: String,
    label: String,
    description: String,
    available_count: u64,
    expires_at: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResetCredits {
    pub available_count: u64,
    next_expires_at: Option<String>,
    next_credit_id: Option<String>,
    #[serde(default, deserialize_with = "known")]
    options: Vec<CreditOption>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
struct ExternalUsage {
    label: String,
    url: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Reason {
    Unsupported,
    ProbeFailed,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
struct Unavailable {
    reason: Reason,
    message: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Limits {
    checked_at: String,
    #[serde(deserialize_with = "known")]
    pub windows: Vec<LimitWindow>,
    #[serde(default)]
    pub zero_spend_cap: bool,
    credential_fingerprint: Option<String>,
    pub reset_credits: Option<ResetCredits>,
    external_usage: Option<ExternalUsage>,
    unavailable: Option<Unavailable>,
}

impl Limits {
    fn fresher_than(&self, other: &Self) -> bool {
        match (date_parse(&self.checked_at), date_parse(&other.checked_at)) {
            (Some(own), Some(other)) => own > other,
            _ => false,
        }
    }

    fn message(&self) -> Option<String> {
        self.unavailable.as_ref()?.message.clone()
    }

    fn reason(&self) -> Option<Reason> {
        self.unavailable.as_ref().map(|it| it.reason)
    }

    /// Why an account has no bars; `None` when it has some.
    fn notice(&self) -> Option<String> {
        let fallback = match self.reason() {
            Some(Reason::Unsupported) => copy::NO_SUBSCRIPTION_LIMITS,
            Some(Reason::ProbeFailed) => copy::READ_FAILED,
            None if self.windows.is_empty() => return Some(copy::NOTHING_REPORTED.to_owned()),
            None => return None,
        };
        Some(self.message().unwrap_or_else(|| fallback.to_owned()))
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Auth {
    status: String,
    email: Option<String>,
    label: Option<String>,
    workspace_id: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Provider {
    instance_id: String,
    driver: String,
    display_name: Option<String>,
    accent_color: Option<String>,
    enabled: bool,
    installed: bool,
    availability: Option<String>,
    #[serde(default)]
    auth: Auth,
    usage_limits: Option<Limits>,
}

impl Provider {
    /// `providersWithLimits`
    fn limits(&self) -> Option<&Limits> {
        let usable =
            self.enabled && self.installed && self.availability.as_deref() != Some("unavailable");
        self.usage_limits.as_ref().filter(|_| usable)
    }

    fn name(&self) -> Option<&str> {
        self.display_name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HubAccount {
    id: String,
    driver: String,
    email: Option<String>,
    plan: Option<String>,
    workspace_id: Option<String>,
    usage_limits: Limits,
}

impl HubAccount {
    fn file_name(&self) -> &str {
        let cut = self.id.len().saturating_sub(5);
        match self.id.get(cut..) {
            Some(end) if end.eq_ignore_ascii_case(".json") => &self.id[..cut],
            _ => &self.id,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct QuotaAccount {
    pub label: String,
    #[serde(deserialize_with = "known")]
    pub windows: Vec<LimitWindow>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Source {
    id: String,
    kind: String,
    label: String,
    endpoint: Option<String>,
    #[serde(deserialize_with = "known")]
    accounts: Vec<HubAccount>,
    #[serde(default, deserialize_with = "known")]
    quota_accounts: Vec<QuotaAccount>,
    error: Option<String>,
}

/// One server and what it reports.
#[derive(Clone, Debug, Default)]
pub struct Place {
    id: String,
    label: String,
    providers: Vec<Provider>,
    sources: Vec<Source>,
}

impl Place {
    pub fn read(id: &str, label: &str, config: &Value) -> Self {
        Self {
            id: id.to_owned(),
            label: label.to_owned(),
            providers: known(&config["providers"]).unwrap_or_default(),
            sources: known(&config["usageLimitSources"]).unwrap_or_default(),
        }
    }
}

/// The server and the input of `provider.consumeResetCredit`.
#[derive(Clone, Debug, PartialEq)]
pub struct Redeem {
    pub place: String,
    pub input: Value,
}

impl Redeem {
    fn through_hub(&self) -> bool {
        self.input.get("sourceId").is_some()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Account {
    pub key: String,
    pub driver: String,
    pub display_name: Option<String>,
    pub email: Option<String>,
    pub plan: Option<String>,
    pub accent_color: Option<String>,
    /// Id and name of each server the account is signed in on; empty for a hub account.
    pub places: Vec<(String, String)>,
    pub source: Option<String>,
    pub redeem: Option<Redeem>,
    pub limits: Limits,
}

/// Accounts by who is signed in, so that one account read twice is one row.
struct Keys(HashMap<String, BTreeSet<String>>);

impl Keys {
    fn new(places: &[Place]) -> Self {
        let mut keys = Self(HashMap::new());
        for place in places {
            // An enabled login counts even when its limits could not be read.
            for provider in place.providers.iter().filter(|it| it.enabled) {
                keys.note(
                    Self::of_provider(provider),
                    provider.auth.workspace_id.as_ref(),
                );
            }
            for account in place.sources.iter().flat_map(|source| &source.accounts) {
                keys.note(Self::of_hub(account), account.workspace_id.as_ref());
            }
        }
        keys
    }

    fn note(&mut self, key: Option<String>, workspace: Option<&String>) {
        if let (Some(key), Some(workspace)) = (key, workspace) {
            self.0.entry(key).or_default().insert(workspace.clone());
        }
    }

    fn plain(driver: &str, email: Option<&String>, limits: Option<&Limits>) -> Option<String> {
        let email = email.map(|email| email.trim().to_lowercase());
        if let Some(email) = email.filter(|email| !email.is_empty()) {
            return Some(format!("{driver}:{email}"));
        }
        let print = limits?.credential_fingerprint.as_ref()?;
        Some(format!("{driver}:credential:{print}"))
    }

    fn of_provider(it: &Provider) -> Option<String> {
        Self::plain(&it.driver, it.auth.email.as_ref(), it.usage_limits.as_ref())
    }

    fn of_hub(it: &HubAccount) -> Option<String> {
        Self::plain(&it.driver, it.email.as_ref(), Some(&it.usage_limits))
    }

    fn resolve(&self, key: Option<String>, workspace: Option<&String>) -> Option<String> {
        let key = key?;
        if let Some(workspace) = workspace {
            return Some(format!("{key}:{workspace}"));
        }
        match self.0.get(&key) {
            None => Some(key),
            Some(known) if known.len() == 1 => {
                known.first().map(|workspace| format!("{key}:{workspace}"))
            }
            Some(_) => None,
        }
    }

    fn provider(&self, place: &Place, provider: &Provider) -> String {
        self.resolve(
            Self::of_provider(provider),
            provider.auth.workspace_id.as_ref(),
        )
        .unwrap_or_else(|| format!("{}:{}", place.id, provider.instance_id))
    }

    fn known_hub(&self, account: &HubAccount) -> Option<String> {
        self.resolve(Self::of_hub(account), account.workspace_id.as_ref())
    }

    fn hub(&self, place: &Place, source: &Source, account: &HubAccount) -> String {
        self.known_hub(account)
            .unwrap_or_else(|| in_hub(&hub_identity(place, source), account))
    }
}

fn in_hub(hub: &str, account: &HubAccount) -> String {
    match &account.workspace_id {
        Some(workspace) => format!("{hub}:{}:{workspace}", account.id),
        None => format!("{hub}:{}", account.id),
    }
}

/// Ids of sources belong to one server, so only a remote address names the same hub on two.
fn hub_identity(place: &Place, source: &Source) -> String {
    let host = |endpoint: &str| {
        let rest = endpoint
            .strip_prefix("https://")
            .or_else(|| endpoint.strip_prefix("http://"))?;
        let authority = rest.split('/').next().unwrap_or(rest);
        let end = match authority.find(']') {
            Some(at) => at + 1,
            None => authority.find(':').unwrap_or(authority.len()),
        };
        Some(authority[..end].to_ascii_lowercase()).filter(|host| !host.is_empty())
    };
    let is_remote = |host: &str| {
        let is_mapped = host
            .strip_prefix("[::ffff:")
            .is_some_and(|rest| rest.starts_with("127.") || rest.starts_with("7f"));
        !(is_local_loopback_host(host)
            || is_wildcard_host(Some(host))
            || host.trim_end_matches('.').ends_with(".localhost")
            || is_mapped)
    };
    source
        .endpoint
        .as_ref()
        .filter(|endpoint| host(endpoint).is_some_and(|host| is_remote(&host)))
        .cloned()
        .unwrap_or_else(|| format!("{}:{}", place.id, source.id))
}

/// The reports of one account, in the order they came.
struct Row {
    key: String,
    shown: Account,
    hub: Option<Account>,
    credit: Option<Account>,
    plan: Option<Account>,
}

fn keep_fresher(slot: &mut Option<Account>, next: &Account) {
    if slot
        .as_ref()
        .is_none_or(|kept| next.limits.fresher_than(&kept.limits))
    {
        *slot = Some(next.clone());
    }
}

impl Row {
    fn note(&mut self, next: &Account) {
        // Redeeming through the hub also ends its own waiting time for the account.
        if next.redeem.as_ref().is_some_and(Redeem::through_hub) {
            keep_fresher(&mut self.hub, next);
        }
        if next.limits.reset_credits.is_some() {
            keep_fresher(&mut self.credit, next);
        }
        if next.plan.is_some() {
            keep_fresher(&mut self.plan, next);
        }
    }

    fn merge(&mut self, next: Account) {
        self.note(&next);
        let previous = self.shown.clone();
        let mut places = previous.places.clone();
        for place in &next.places {
            if !places.iter().any(|(id, _)| *id == place.0) {
                places.push(place.clone());
            }
        }
        let by_hub = |account: &Account| account.places.is_empty() && account.email.is_some();
        let has_hub_email = by_hub(&previous) || by_hub(&next);
        let display_name = previous
            .display_name
            .clone()
            .or_else(|| next.display_name.clone())
            // A hub's e-mail says more than the name every instance of a harness starts with.
            .filter(|name| {
                !(has_hub_email
                    && default_name(&previous.driver)
                        .is_some_and(|default| default.eq_ignore_ascii_case(name)))
            });
        let winner = if next.limits.fresher_than(&previous.limits) {
            &next
        } else {
            &previous
        };
        let redeem = match (&self.hub, &self.credit) {
            (Some(hub), _) => hub.redeem.clone(),
            (None, Some(credit)) => credit.redeem.clone(),
            (None, None) => winner
                .redeem
                .clone()
                .or_else(|| previous.redeem.clone())
                .or_else(|| next.redeem.clone()),
        };
        let mut limits = winner.limits.clone();
        limits.reset_credits = self
            .credit
            .as_ref()
            .and_then(|credit| credit.limits.reset_credits.clone());
        let source = previous.source.or(next.source);
        self.shown = Account {
            key: previous.key,
            driver: previous.driver,
            display_name,
            email: previous.email,
            plan: self
                .plan
                .as_ref()
                .and_then(|it| it.plan.clone())
                .or(previous.plan)
                .or(next.plan),
            accent_color: previous.accent_color.or(next.accent_color),
            source: source.filter(|_| places.is_empty()),
            places,
            redeem,
            limits,
        };
    }
}

/// `PROVIDER_DISPLAY_NAMES`
fn default_name(driver: &str) -> Option<&'static str> {
    Some(match driver {
        "antigravity" => "Antigravity",
        "codex" => "Codex",
        "claudeAgent" => "Claude",
        "cursor" => "Cursor",
        "grok" => "Grok",
        "fx" => "fx",
        "kiro" => "Kiro",
        "muse" => "Muse Code",
        "acpRegistry" => "ACP Registry",
        "pi" => "Pi",
        "omp" => "OMP",
        "opencode" => "OpenCode",
        _ => return None,
    })
}

fn native_account(place: &Place, provider: &Provider, limits: &Limits) -> Account {
    Account {
        key: format!("{}:{}", place.id, provider.instance_id),
        driver: provider.driver.clone(),
        display_name: provider.name().map(str::to_owned),
        email: provider.auth.email.clone(),
        plan: provider.auth.label.clone(),
        accent_color: provider.accent_color.clone(),
        places: vec![(place.id.clone(), place.label.clone())],
        source: None,
        redeem: Some(Redeem {
            place: place.id.clone(),
            input: json!({ "instanceId": provider.instance_id }),
        }),
        limits: limits.clone(),
    }
}

fn hub_account(place: &Place, source: &Source, account: &HubAccount, key: String) -> Account {
    let credits = account.usage_limits.reset_credits.as_ref();
    Account {
        key,
        driver: account.driver.clone(),
        display_name: account
            .email
            .is_none()
            .then(|| account.file_name().to_owned()),
        email: account.email.clone(),
        plan: account.plan.clone(),
        accent_color: None,
        places: Vec::new(),
        source: Some(source.label.clone()),
        redeem: credits
            .and_then(|credits| credits.next_credit_id.as_ref())
            .map(|credit| Redeem {
                place: place.id.clone(),
                input: json!({
                    "sourceId": source.id,
                    "accountId": account.id,
                    "creditId": credit,
                }),
            }),
        limits: account.usage_limits.clone(),
    }
}

/// `collectLimitAccounts`: each account once, with its freshest numbers.
pub fn accounts(places: &[Place]) -> Vec<Account> {
    let keys = Keys::new(places);
    let mut rows: Vec<Row> = Vec::new();
    let mut add = |key: String, next: Account| {
        if let Some(row) = rows.iter_mut().find(|row| row.key == key) {
            row.merge(next);
            return;
        }
        let mut row = Row {
            key,
            shown: next.clone(),
            hub: None,
            credit: None,
            plan: None,
        };
        row.note(&next);
        rows.push(row);
    };
    for place in places {
        for provider in &place.providers {
            if let Some(limits) = provider.limits().filter(|it| it.notice().is_none()) {
                add(
                    keys.provider(place, provider),
                    native_account(place, provider, limits),
                );
            }
        }
    }
    for place in places {
        for source in &place.sources {
            for account in &source.accounts {
                if account.usage_limits.notice().is_some() {
                    continue;
                }
                // Two logins in one file of a hub share an id, so their keys must not meet.
                let hub = match keys.known_hub(account) {
                    Some(_) => format!("{}:{}", place.id, source.id),
                    None => hub_identity(place, source),
                };
                let mut row = hub_account(place, source, account, in_hub(&hub, account));
                row.source = Some(of_place(places, place, &source.label));
                add(keys.hub(place, source, account), row);
            }
        }
    }
    rows.into_iter().map(|row| row.shown).collect()
}

/// The name of the server comes first when there are several.
fn of_place(places: &[Place], place: &Place, subject: &str) -> String {
    if places.len() > 1 {
        format!("{} · {subject}", place.label)
    } else {
        subject.to_owned()
    }
}

/// `collectHttpQuotaSources`
pub fn quota_sources(places: &[Place]) -> Vec<(String, &[QuotaAccount])> {
    places
        .iter()
        .flat_map(|place| place.sources.iter().map(move |source| (place, source)))
        .filter(|(_, source)| source.kind == "http" && !source.quota_accounts.is_empty())
        .map(|(place, source)| {
            (
                of_place(places, place, &source.label),
                source.quota_accounts.as_slice(),
            )
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq)]
pub struct Link {
    pub label: String,
    pub url: String,
    pub message: Option<String>,
    pub accounts: Vec<String>,
}

/// `collectExternalUsageLinks`
pub fn links(places: &[Place]) -> Vec<Link> {
    let mut links: Vec<Link> = Vec::new();
    for place in places {
        for provider in &place.providers {
            let Some(limits) = provider.limits() else {
                continue;
            };
            let Some(external) = &limits.external_usage else {
                continue;
            };
            if provider.auth.status != "authenticated" {
                continue;
            }
            let name = provider.display_name.as_ref();
            let account = copy::on_environment(name.unwrap_or(&provider.instance_id), &place.label);
            let mut link = Link {
                label: external.label.clone(),
                url: external.url.clone(),
                message: limits.message(),
                accounts: vec![account],
            };
            match links.iter_mut().find(|it| it.url == link.url) {
                Some(found) => {
                    let mut accounts = std::mem::take(&mut found.accounts);
                    link.accounts.retain(|account| !accounts.contains(account));
                    accounts.append(&mut link.accounts);
                    *found = Link { accounts, ..link };
                }
                None => links.push(link),
            }
        }
    }
    links
}

/// `collectLimitNotices`: what could not be read.
pub fn notices(places: &[Place]) -> Vec<String> {
    let keys = Keys::new(places);
    let mut shown = BTreeSet::new();
    for place in places {
        for provider in &place.providers {
            if provider.limits().is_some_and(|it| it.notice().is_none()) {
                shown.insert(keys.provider(place, provider));
            }
        }
        for source in &place.sources {
            for account in &source.accounts {
                if account.usage_limits.notice().is_none() {
                    shown.insert(keys.hub(place, source, account));
                }
            }
        }
    }
    let mut notices: Vec<String> = Vec::new();
    let mut add = |line: String| {
        if !notices.contains(&line) {
            notices.push(line);
        }
    };
    for place in places {
        for provider in &place.providers {
            let Some(limits) = provider.limits() else {
                continue;
            };
            let is_silent = limits.reason() == Some(Reason::Unsupported)
                && (limits.message().is_none() || limits.external_usage.is_some());
            if let Some(notice) = limits.notice().filter(|_| !is_silent) {
                let name = provider.name().unwrap_or(&provider.driver);
                add(format!("{}: {notice}", of_place(places, place, name)));
            }
        }
        for source in &place.sources {
            let label = of_place(places, place, &source.label);
            let is_empty = if source.kind == "http" {
                source.quota_accounts.is_empty()
            } else {
                source.accounts.is_empty()
            };
            if let Some(error) = &source.error {
                add(format!("{label}: {error}"));
            } else if is_empty {
                add(copy::no_accounts(&label));
            }
            for account in &source.accounts {
                let has_failed = account.usage_limits.reason() == Some(Reason::ProbeFailed);
                // No notice when another report already shows the account.
                if !has_failed || shown.contains(&keys.hub(place, source, account)) {
                    continue;
                }
                if let Some(notice) = account.usage_limits.notice() {
                    let name = account.email.as_deref().unwrap_or(account.file_name());
                    add(format!("{label} · {name}: {notice}"));
                }
            }
        }
    }
    notices
}

/// `Math.round`
fn round(value: f64) -> i64 {
    (value + 0.5).floor() as i64
}

pub fn remaining_percent(window: &LimitWindow) -> i64 {
    round(100. - window.used_percent.clamp(0., 100.))
}

pub fn reset_at(window: &LimitWindow) -> Option<i64> {
    date_parse(window.resets_at.as_deref()?)
}

fn elapsed_share(window: &LimitWindow, now: i64) -> Option<f64> {
    let length = window.window_duration_mins? * MINUTE;
    let left = (reset_at(window)? - now) as f64;
    (length > 0.).then(|| ((length - left) / length).clamp(0., 1.))
}

/// Bars show what is left, so an even pace is the time left.
pub fn even_pace_percent(window: &LimitWindow, now: i64) -> Option<i64> {
    elapsed_share(window, now).map(|elapsed| round((1. - elapsed) * 100.))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pace {
    Ahead,
    On,
    Under,
}

fn pace_of(used_percent: f64, elapsed: f64) -> Pace {
    let gap = used_percent - elapsed * 100.;
    if gap > 5. {
        Pace::Ahead
    } else if gap < -5. {
        Pace::Under
    } else {
        Pace::On
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Member {
    /// The place of its account in the pool.
    pub account: usize,
    pub window: LimitWindow,
    pub refill_percent: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Reset {
    pub account: usize,
    pub at: i64,
    pub restores_percent: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PoolWindow {
    pub id: String,
    pub kind: Kind,
    pub label: String,
    pub members: Vec<Member>,
    pub remaining_percent: i64,
    pub pace: Option<Pace>,
    /// The nearest first.
    pub resets: Vec<Reset>,
}

/// The accounts of one harness.
#[derive(Clone, Debug, PartialEq)]
pub struct Pool {
    pub driver: String,
    pub accounts: Vec<Account>,
    pub windows: Vec<PoolWindow>,
}

/// Codex names slots, so its windows meet by kind; elsewhere an id is an allowance of its own.
fn pool_key(driver: &str, window: &LimitWindow) -> String {
    if driver == "codex" {
        format!("{:?}", window.kind)
    } else {
        format!("{:?}:{}", window.kind, window.id)
    }
}

/// A session is of no use while the week is spent, so it counts as spent too.
fn member(account: &Account, at: usize, reported: &LimitWindow, now: i64) -> Member {
    let spent_week = account.limits.windows.iter().find(|window| {
        reported.kind == Kind::Session
            && window.used_percent >= 100.
            && match account.driver.as_str() {
                "claudeAgent" => window.id == "seven_day",
                "codex" => window.kind == Kind::Weekly,
                _ => false,
            }
    });
    let Some(week) = spent_week else {
        return Member {
            account: at,
            window: reported.clone(),
            refill_percent: reported.used_percent,
        };
    };
    let cutoff = date_parse(&account.limits.checked_at).map(|checked| checked.max(now));
    let clocks = match (reset_at(week), reset_at(reported), cutoff) {
        (Some(week), Some(session), Some(cutoff)) if week > cutoff && session > cutoff => {
            Some((week, session))
        }
        _ => None,
    };
    let (resets_at, refill_percent) = match clocks {
        // Without two clocks that still run nobody knows when the session is of use again.
        None => (None, 0.),
        Some((week_at, session_at)) if session_at <= week_at => (week.resets_at.clone(), 100.),
        Some(_) if reported.used_percent >= 100. => (reported.resets_at.clone(), 100.),
        Some(_) => (
            week.resets_at.clone(),
            100. - reported.used_percent.clamp(0., 100.),
        ),
    };
    Member {
        account: at,
        window: LimitWindow {
            used_percent: 100.,
            resets_at,
            window_duration_mins: None,
            ..reported.clone()
        },
        refill_percent,
    }
}

/// How much more a plan holds than the smallest one, where the provider says so.
fn capacity(account: &Account, kind: Kind) -> Option<f64> {
    match (account.driver.as_str(), kind, account.plan.as_deref()?) {
        ("codex", Kind::Session | Kind::Weekly, "ChatGPT Plus Subscription") => Some(1.),
        ("codex", Kind::Session | Kind::Weekly, "ChatGPT Pro 100 Subscription") => Some(5.),
        ("codex", Kind::Session | Kind::Weekly, "ChatGPT Pro 200 Subscription") => Some(20.),
        ("claudeAgent", Kind::Session, "Pro") => Some(1.),
        ("claudeAgent", Kind::Session, "Max") => Some(5.),
        ("claudeAgent", Kind::Session, "Ultra") => Some(20.),
        _ => None,
    }
}

/// `collectLimitPools`
pub fn pools(accounts: Vec<Account>, now: i64) -> Vec<Pool> {
    let mut by_driver: Vec<(String, Vec<Account>)> = Vec::new();
    for account in accounts {
        match by_driver
            .iter_mut()
            .find(|(driver, _)| *driver == account.driver)
        {
            Some((_, list)) => list.push(account),
            None => by_driver.push((account.driver.clone(), vec![account])),
        }
    }
    by_driver
        .into_iter()
        .map(|(driver, mut accounts)| {
            let first = accounts
                .iter()
                .flat_map(|account| &account.limits.windows)
                .min_by_key(|window| window.kind)
                .map(|window| pool_key(&driver, window));
            accounts.sort_by_cached_key(|account| {
                let reset = account
                    .limits
                    .windows
                    .iter()
                    .find(|window| Some(pool_key(&driver, window)) == first)
                    .and_then(|window| reset_at(&member(account, 0, window, now).window));
                let name = account
                    .display_name
                    .as_ref()
                    .or(account.email.as_ref())
                    .unwrap_or(&account.key)
                    .to_lowercase();
                (reset.unwrap_or(i64::MAX), name, account.key.clone())
            });
            let windows = windows(&accounts, now);
            Pool {
                driver,
                accounts,
                windows,
            }
        })
        .collect()
}

fn windows(accounts: &[Account], now: i64) -> Vec<PoolWindow> {
    let mut by_key: Vec<(String, Vec<Member>)> = Vec::new();
    for (at, account) in accounts.iter().enumerate() {
        for reported in &account.limits.windows {
            let member = member(account, at, reported, now);
            let mut key = pool_key(&account.driver, reported);
            let is_taken = by_key.iter().any(|(own, members)| {
                *own == key && members.iter().any(|member| member.account == at)
            });
            if is_taken {
                key = format!("{:?}:{}", reported.kind, reported.id);
            }
            match by_key.iter_mut().find(|(own, _)| *own == key) {
                Some((_, members)) => members.push(member),
                None => by_key.push((key, vec![member])),
            }
        }
    }
    let mut windows: Vec<PoolWindow> = by_key
        .into_iter()
        .map(|(key, members)| pool_window(accounts, key, members, now))
        .collect();
    windows.sort_by_key(|window| window.kind);
    windows
}

fn pool_window(accounts: &[Account], key: String, members: Vec<Member>, now: i64) -> PoolWindow {
    let first = members[0].window.clone();
    let is_codex = accounts[members[0].account].driver == "codex";
    // One unknown plan makes plans of no use as a measure, so every account then counts once.
    let weights: Vec<f64> = members
        .iter()
        .map(|member| capacity(&accounts[member.account], first.kind))
        .collect::<Option<_>>()
        .unwrap_or_else(|| vec![1.; members.len()]);
    let total: f64 = weights.iter().sum();
    let mut shares: Vec<f64> = members
        .iter()
        .zip(&weights)
        .map(|(member, weight)| member.window.used_percent * weight)
        .collect();
    // In order of size, so that the order of resets cannot change the rounded sum.
    shares.sort_by(f64::total_cmp);
    let used = shares.iter().sum::<f64>() / total;
    // Only windows with a clock have a pace.
    let timed: Vec<(f64, f64, f64)> = members
        .iter()
        .zip(&weights)
        .filter_map(|(member, weight)| {
            let elapsed = elapsed_share(&member.window, now)?;
            Some((member.window.used_percent, elapsed, *weight))
        })
        .collect();
    let pace = (!timed.is_empty()).then(|| {
        let total: f64 = timed.iter().map(|(_, _, weight)| weight).sum();
        let used: f64 = timed.iter().map(|(used, _, weight)| used * weight).sum();
        let elapsed: f64 = timed.iter().map(|(_, share, weight)| share * weight).sum();
        pace_of(used / total, elapsed / total)
    });
    let mut resets: Vec<Reset> = members
        .iter()
        .zip(&weights)
        .filter_map(|(member, weight)| {
            Some(Reset {
                account: member.account,
                at: reset_at(&member.window)?,
                restores_percent: round(member.refill_percent * weight / total),
            })
        })
        .collect();
    resets.sort_by_key(|reset| reset.at);
    PoolWindow {
        id: if is_codex { key } else { first.id },
        kind: first.kind,
        label: first.label,
        members,
        remaining_percent: round(100. - used),
        pace,
        resets,
    }
}

const CURSOR_TOTAL: &str = "totalPercentUsed";
const CURSOR_OWN: &str = "autoPercentUsed";
const CURSOR_OTHER: &str = "apiPercentUsed";

impl Pool {
    fn window(&self, id: &str) -> Option<&PoolWindow> {
        self.windows.iter().find(|window| window.id == id)
    }

    /// Plans without an allowance of their own for other models report one number twice.
    fn repeats_cursor_total(&self) -> bool {
        let (Some(total), Some(own)) = (self.window(CURSOR_TOTAL), self.window(CURSOR_OWN)) else {
            return false;
        };
        let has_twin = |member: &Member| {
            let windows = &self.accounts[member.account].limits.windows;
            windows.iter().any(|candidate| {
                candidate.id == own.id
                    && candidate.kind == own.kind
                    && candidate.used_percent == member.window.used_percent
                    && candidate.resets_at == member.window.resets_at
            })
        };
        self.windows.len() == 2
            && total.members.len() == own.members.len()
            && total.members.iter().all(has_twin)
    }

    /// `displayLimitWindows`
    pub fn shown_windows(&self) -> Vec<&PoolWindow> {
        let mut windows: Vec<&PoolWindow> = self.windows.iter().collect();
        match self.driver.as_str() {
            "antigravity" => {
                fn place(window: &PoolWindow) -> (bool, &str, Kind) {
                    let id = window.id.as_str();
                    let family = ["-5h", "-weekly", "-quota"]
                        .iter()
                        .find_map(|end| id.strip_suffix(end))
                        .unwrap_or(id);
                    (!id.starts_with("gemini-"), family, window.kind)
                }
                windows.sort_by(|left, right| place(left).cmp(&place(right)));
            }
            "cursor" => {
                let has_both =
                    self.window(CURSOR_OWN).is_some() && self.window(CURSOR_OTHER).is_some();
                if has_both || self.repeats_cursor_total() {
                    windows.retain(|window| window.id != CURSOR_TOTAL);
                }
                windows.sort_by_key(|window| {
                    [CURSOR_TOTAL, CURSOR_OWN, CURSOR_OTHER]
                        .iter()
                        .position(|id| *id == window.id)
                        .unwrap_or(3)
                });
            }
            _ => {}
        }
        windows
    }

    /// The heading of a window and the line below it.
    pub fn words(&self, window: &PoolWindow) -> (Option<String>, Option<&'static str>) {
        let known = match window.id.as_str() {
            _ if self.driver != "cursor" => None,
            CURSOR_TOTAL => Some((copy::CURSOR_OVERALL, copy::CURSOR_OVERALL_NOTE)),
            CURSOR_OWN => Some((copy::CURSOR_MODELS, copy::CURSOR_MODELS_NOTE)),
            CURSOR_OTHER => Some((copy::OTHER_MODELS, copy::OTHER_MODELS_NOTE)),
            _ => None,
        };
        let Some((label, note)) = known else {
            return (Some(window.label.clone()), None);
        };
        let is_alone = self.windows.len() == 1 && window.id == CURSOR_TOTAL;
        if is_alone || self.repeats_cursor_total() {
            (None, None)
        } else {
            (Some(label.to_owned()), Some(note))
        }
    }
}

/// A reset a person can use.
#[derive(Clone, Debug, PartialEq)]
pub struct CreditChoice {
    pub key: String,
    pub summary: String,
    pub action: &'static str,
    pub question: String,
    pub available: u64,
    pub redeem: Redeem,
}

/// `resetCreditChoices`, in its short form.
pub fn credit_choices(credits: &ResetCredits, redeem: &Redeem, now: i64) -> Vec<CreditChoice> {
    let expires =
        |at: &Option<String>| date_parse(at.as_deref()?).map(|at| copy::duration(at - now));
    if credits.options.is_empty() || redeem.through_hub() {
        return vec![CreditChoice {
            key: "next".to_owned(),
            summary: copy::banked(credits.available_count, expires(&credits.next_expires_at)),
            action: copy::USE_RESET,
            question: copy::REDEEM_QUESTION.to_owned(),
            available: credits.available_count,
            redeem: redeem.clone(),
        }];
    }
    let choice = |option: &CreditOption| {
        let mut redeem = redeem.clone();
        redeem.input["creditId"] = json!(option.credit_id);
        CreditChoice {
            key: option.credit_id.clone(),
            summary: copy::option_left(
                &option.label,
                option.available_count,
                expires(&option.expires_at),
            ),
            action: copy::USE,
            question: copy::option_question(&option.label, &option.description),
            available: option.available_count,
            redeem,
        }
    };
    credits.options.iter().map(choice).collect()
}
