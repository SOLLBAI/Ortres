//! Port of `packages/provider-cursor/src/server/accountUsage.ts`: an account's billed usage from
//! Cursor's own HTTPS API, with a key the person gave Ortres.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures::StreamExt;
use futures::stream::FuturesOrdered;
use ortres_shared::{js_json, relay_jwt};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::Semaphore;

use super::server_account_cache::CursorCredentialSource;
use super::server_api_key::{DEFAULT_CURSOR_API_ENDPOINT, exchange_with_client};
use super::server_cursor_account_reader::{
    CursorAccountReadFuture, CursorAccountReader, CursorAccountUsageReadResult,
};
use super::server_cursor_usage_accounts::CURSOR_ACCOUNT_READ_ERROR;
use crate::cursor_models::cursor_rate_model;
use crate::usage_record::{UsageProviderKind, UsageRecord, UsageSpeed, UsageTokenTotals};

const SIGN_IN_AGAIN: &str = "Sign in to Cursor again to read account usage.";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const READ_TIMEOUT: Duration = Duration::from_secs(60);
const SESSION_CAPACITY: usize = 16;
const SESSION_TTL_MS: f64 = 5.0 * 60_000.0;
const PAGE_SIZE: usize = 1000;
const PAGE_SLOTS: usize = 6;
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

/// Node says no more than this about a failed read either, so nothing Cursor sent can leak.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Failure {
    Invalid,
    SignedOut,
}

impl From<reqwest::Error> for Failure {
    fn from(_: reqwest::Error) -> Self {
        Self::Invalid
    }
}

struct Session {
    access_token: String,
    account_key: String,
    team_ids: Vec<u64>,
    user_id: u64,
}

struct KeptSession {
    api_key: String,
    until: Instant,
    session: Arc<Session>,
}

/// `makeCursorAccountUsageReader`.
pub struct CursorAccountUsageReader {
    endpoint: String,
    sessions: Mutex<Vec<KeptSession>>,
}

impl Default for CursorAccountUsageReader {
    fn default() -> Self {
        Self::at(DEFAULT_CURSOR_API_ENDPOINT.to_owned())
    }
}

impl CursorAccountReader for CursorAccountUsageReader {
    fn read<'a>(
        &'a self,
        credential_source: &'a CursorCredentialSource,
        since_ms: f64,
        until_ms: f64,
    ) -> CursorAccountReadFuture<'a> {
        Box::pin(async move {
            let account_key = OnceLock::new();
            let window = Window { since_ms, until_ms };
            let read = self.read_account(credential_source.api_key(), window, &account_key);
            let outcome = tokio::time::timeout(READ_TIMEOUT, read)
                .await
                .unwrap_or(Err(Failure::Invalid));
            let (records, error) = match outcome {
                Ok(records) => (records, None),
                Err(Failure::SignedOut) => (Vec::new(), Some(SIGN_IN_AGAIN)),
                Err(Failure::Invalid) => (Vec::new(), Some(CURSOR_ACCOUNT_READ_ERROR)),
            };
            CursorAccountUsageReadResult {
                account_key: account_key.into_inner(),
                records,
                missing: false,
                error: error.map(str::to_owned),
            }
        })
    }
}

impl CursorAccountUsageReader {
    pub(crate) fn at(endpoint: String) -> Self {
        Self {
            endpoint,
            sessions: Mutex::new(Vec::new()),
        }
    }

    async fn read_account(
        &self,
        api_key: &str,
        window: Window,
        account_key: &OnceLock<String>,
    ) -> Result<Vec<UsageRecord>, Failure> {
        let is_window = window.since_ms >= 0.0
            && window.until_ms.is_finite()
            && window.since_ms <= window.until_ms;
        if !is_window {
            return Err(Failure::Invalid);
        }
        // Never forward the access token through a redirect.
        let client = crate::outbound_client::client_builder()
            .timeout(REQUEST_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        let session = self.session(&client, api_key).await?;
        let _ = account_key.set(session.account_key.clone());
        let pages = PageReader {
            reader: self,
            client: &client,
            session: &session,
            api_key,
            window,
            slots: Semaphore::new(PAGE_SLOTS),
        };
        // Omitting the team returns personal history; team history also needs the user filter.
        let scopes = std::iter::once(None).chain(session.team_ids.iter().copied().map(Some));
        let mut reads =
            futures::stream::iter(scopes.map(|team| pages.read_scope(team))).buffered(2);
        let mut records = Vec::new();
        let mut signed_out = false;
        while let Some(read) = reads.next().await {
            match read {
                Ok(read) => records.extend(read),
                Err(Failure::SignedOut) => signed_out = true,
                Err(Failure::Invalid) => return Err(Failure::Invalid),
            }
        }
        if signed_out {
            return Err(Failure::SignedOut);
        }
        Ok(records)
    }

    async fn session(
        &self,
        client: &reqwest::Client,
        api_key: &str,
    ) -> Result<Arc<Session>, Failure> {
        let kept = self
            .kept_sessions()
            .iter()
            .find(|kept| kept.api_key == api_key && kept.until > Instant::now())
            .map(|kept| Arc::clone(&kept.session));
        if let Some(session) = kept {
            return Ok(session);
        }
        let (session, ttl) = self.read_session(client, api_key).await?;
        let session = Arc::new(session);
        let now = Instant::now();
        let mut sessions = self.kept_sessions();
        sessions.retain(|kept| kept.api_key != api_key && kept.until > now);
        if sessions.len() >= SESSION_CAPACITY {
            sessions.remove(0);
        }
        sessions.push(KeptSession {
            api_key: api_key.to_owned(),
            until: now + ttl,
            session: Arc::clone(&session),
        });
        Ok(session)
    }

    fn kept_sessions(&self) -> std::sync::MutexGuard<'_, Vec<KeptSession>> {
        self.sessions.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn read_session(
        &self,
        client: &reqwest::Client,
        api_key: &str,
    ) -> Result<(Session, Duration), Failure> {
        let exchange = crate::outbound_client::client_builder()
            .timeout(REQUEST_TIMEOUT)
            .build()?;
        let access_token = exchange_with_client(&exchange, api_key, &self.endpoint)
            .await
            .map_err(|_| Failure::Invalid)?;
        let authentication = token_payload(&access_token).ok_or(Failure::Invalid)?;
        let subject = authentication
            .get("sub")
            .and_then(Value::as_str)
            .filter(|subject| !subject.is_empty())
            .ok_or(Failure::Invalid)?;
        let (teams, me) = tokio::try_join!(
            self.membership(client, &access_token, "GetTeams"),
            self.membership(client, &access_token, "GetMe"),
        )?;
        let team_ids = team_ids(&teams).ok_or(Failure::Invalid)?;
        let user_id = me
            .get("userId")
            .and_then(safe_integer)
            .filter(|id| *id > 0)
            .ok_or(Failure::Invalid)?;
        let ttl_ms = match authentication.get("exp").and_then(Value::as_f64) {
            Some(expires) => (expires * 1000.0 - now_ms() - 30_000.0).clamp(0.0, SESSION_TTL_MS),
            None => SESSION_TTL_MS,
        };
        let session = Session {
            account_key: sha256_hex(subject),
            access_token,
            team_ids,
            user_id,
        };
        Ok((session, Duration::from_secs_f64(ttl_ms / 1000.0)))
    }

    async fn membership(
        &self,
        client: &reqwest::Client,
        access_token: &str,
        method: &str,
    ) -> Result<Value, Failure> {
        let response = self
            .dashboard(client, access_token, method, "{}".to_owned())
            .await?;
        if !response.status().is_success() {
            return Err(Failure::Invalid);
        }
        let body = parse(&response.bytes().await?).ok_or(Failure::Invalid)?;
        if !body.is_object() || is_error(&body) {
            return Err(Failure::Invalid);
        }
        Ok(body)
    }

    async fn dashboard(
        &self,
        client: &reqwest::Client,
        access_token: &str,
        method: &str,
        body: String,
    ) -> Result<reqwest::Response, reqwest::Error> {
        client
            .post(format!(
                "{}/aiserver.v1.DashboardService/{method}",
                self.endpoint
            ))
            .bearer_auth(access_token)
            .header("connect-protocol-version", "1")
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body)
            .send()
            .await
    }
}

#[derive(Clone, Copy)]
struct Window {
    since_ms: f64,
    until_ms: f64,
}

struct Page {
    count: Option<u64>,
    events: Vec<Value>,
}

/// Where one page's rows are, and how many of them repeat the end of the page before.
struct PageRows {
    start: usize,
    end: usize,
    overlap: usize,
}

struct PageReader<'a> {
    reader: &'a CursorAccountUsageReader,
    client: &'a reqwest::Client,
    session: &'a Session,
    api_key: &'a str,
    window: Window,
    slots: Semaphore,
}

impl PageReader<'_> {
    async fn read_page(&self, team: Option<u64>, page: usize) -> Result<Page, Failure> {
        let _slot = self.slots.acquire().await.map_err(|_| Failure::Invalid)?;
        let mut body = json!({
            "page": page,
            "pageSize": PAGE_SIZE,
            "startDate": js_json::number_text(self.window.since_ms),
            "endDate": js_json::number_text(self.window.until_ms),
        });
        if let Some(team) = team {
            body["teamId"] = team.into();
            body["userId"] = self.session.user_id.into();
        }
        let response = self
            .reader
            .dashboard(
                self.client,
                &self.session.access_token,
                "GetFilteredUsageEvents",
                body.to_string(),
            )
            .await?;
        if matches!(response.status().as_u16(), 401 | 403) {
            self.reader
                .kept_sessions()
                .retain(|kept| kept.api_key != self.api_key);
            return Err(Failure::SignedOut);
        }
        if !response.status().is_success() {
            return Err(Failure::Invalid);
        }
        let body = parse(&response.bytes().await?).ok_or(Failure::Invalid)?;
        decode_page(body).ok_or(Failure::Invalid)
    }

    async fn read_scope(&self, team: Option<u64>) -> Result<Vec<UsageRecord>, Failure> {
        let mut total: Option<u64> = None;
        let mut rows: Vec<Option<UsageRecord>> = Vec::new();
        let mut pages: Vec<PageRows> = Vec::new();
        let mut previous: Vec<Value> = Vec::new();
        // Cursor takes about a second to answer a page, so the pages the first one's count implies
        // are requested up to six ahead and consumed in page order.
        let mut ahead = FuturesOrdered::new();
        for page in 1usize.. {
            let implied = page_count(total.unwrap_or(0));
            while ahead.len() < PAGE_SLOTS.min((implied + 1).saturating_sub(page)) {
                ahead.push_back(self.read_page(team, page + ahead.len()));
            }
            let read = match ahead.next().await {
                Some(read) => read?,
                None => {
                    // A count can include overlapping page boundaries, so leave room for them.
                    if page > total.map_or(1000, |total| page_count(total) * 2 + 1) {
                        return Err(Failure::Invalid);
                    }
                    self.read_page(team, page).await?
                }
            };
            if let Some(count) = read.count {
                if total.is_some_and(|total| total != count) {
                    return Err(Failure::Invalid);
                }
                total = Some(count);
            }
            let events = read.events;
            let overlap = if may_overlap(&previous, &events) {
                boundary_overlap(&previous, &events)
            } else {
                0
            };
            let start = rows.len();
            for event in &events {
                rows.push(self.record(event, team)?);
            }
            pages.push(PageRows {
                start,
                end: rows.len(),
                overlap,
            });
            if events.len() < PAGE_SIZE {
                break;
            }
            previous = events;
            tokio::task::yield_now().await;
        }

        // The final count proves which boundary copies to remove, including events without tokens.
        let mut surplus = match total {
            None => 0,
            Some(total) => usize::try_from(total)
                .ok()
                .and_then(|total| rows.len().checked_sub(total))
                .ok_or(Failure::Invalid)?,
        };
        let mut occurrences: HashMap<String, u64> = HashMap::new();
        let mut records = Vec::new();
        for page in pages {
            let removed = surplus.min(page.overlap);
            surplus -= removed;
            for row in &mut rows[page.start + removed..page.end] {
                let Some(mut record) = row.take() else {
                    continue;
                };
                let key = record.dedupe_key.take().unwrap_or_default();
                let occurrence = occurrences.entry(key.clone()).or_insert(0);
                record.dedupe_key = Some(format!(
                    "cursor-account:{}:{key}:{occurrence}",
                    self.session.account_key
                ));
                *occurrence += 1;
                records.push(record);
            }
        }
        if surplus != 0 {
            return Err(Failure::Invalid);
        }
        Ok(records)
    }

    /// The record of one event, keyed by what was billed; `None` for one that used no tokens or
    /// lies outside the window.
    fn record(&self, event: &Value, team: Option<u64>) -> Result<Option<UsageRecord>, Failure> {
        let Some(usage) = event.get("tokenUsage").filter(|usage| !usage.is_null()) else {
            return Ok(None);
        };
        let figure = |key: &str| match usage.get(key) {
            None => Ok(None),
            Some(value) => value
                .as_f64()
                .filter(|figure| figure.is_finite() && *figure >= 0.0)
                .map(Some)
                .ok_or(Failure::Invalid),
        };
        let tokens = |key: &str| figure(key).map(|figure| figure.unwrap_or(0.0) as u64);
        let totals = UsageTokenTotals {
            uncached_input_tokens: tokens("inputTokens")?,
            cached_input_tokens: tokens("cacheReadTokens")?,
            cache_creation_tokens: tokens("cacheWriteTokens")?,
            output_tokens: tokens("outputTokens")?,
            reasoning_tokens: 0,
        };
        let reported_cost_usd = figure("totalCents")?.map(|cents| cents / 100.0);
        let timestamp_ms = match event.get("timestamp") {
            Some(Value::String(text)) => js_number(text),
            Some(value) => value.as_f64(),
            None => None,
        }
        .ok_or(Failure::Invalid)?;
        let model = event
            .get("model")
            .and_then(Value::as_str)
            .filter(|model| !model.is_empty())
            .ok_or(Failure::Invalid)?;
        if timestamp_ms < self.window.since_ms || timestamp_ms > self.window.until_ms {
            return Ok(None);
        }
        let session_id = event
            .get("conversationId")
            .and_then(Value::as_str)
            .unwrap_or_default();
        // No event ID is provided. Identical billed rows are kept apart by an occurrence index.
        let mut identity: Vec<Value> = team.map(Value::from).into_iter().collect();
        identity.extend([
            timestamp_ms.into(),
            model.into(),
            session_id.into(),
            json!({
                "uncachedInputTokens": totals.uncached_input_tokens,
                "cachedInputTokens": totals.cached_input_tokens,
                "cacheCreationTokens": totals.cache_creation_tokens,
                "outputTokens": totals.output_tokens,
                "reasoningTokens": totals.reasoning_tokens,
            }),
            reported_cost_usd.into(),
        ]);
        let identity = js_json::stringify(&Value::Array(identity)).map_err(|_| Failure::Invalid)?;
        Ok(Some(UsageRecord {
            provider: UsageProviderKind::Cursor,
            timestamp_ms,
            model: model.to_owned(),
            rate_model: Some(cursor_rate_model(model)),
            session_id: session_id.to_owned(),
            totals,
            cache_creation_1h_tokens: None,
            reported_cost_usd,
            speed: UsageSpeed::Standard,
            unresolved_service_tier_turn_id: None,
            dedupe_key: Some(sha256_hex(&identity)),
        }))
    }
}

fn page_count(events: u64) -> usize {
    usize::try_from(events)
        .unwrap_or(usize::MAX / 4)
        .div_ceil(PAGE_SIZE)
}

fn now_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |since| since.as_millis() as f64)
}

fn sha256_hex(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn parse(bytes: &[u8]) -> Option<Value> {
    let text = String::from_utf8_lossy(bytes);
    js_json::parse(text.strip_prefix('\u{feff}').unwrap_or(&text))
}

fn is_error(body: &Value) -> bool {
    ["error", "message", "code"]
        .iter()
        .any(|key| body.get(key).is_some())
}

/// The claims of an access token this server was just handed; they are not verified.
fn token_payload(token: &str) -> Option<Value> {
    parse(&relay_jwt::base64url_decode(token.split('.').nth(1)?)?)
}

/// `Number.isSafeInteger` for a count or an id, none of which is negative.
fn safe_integer(value: &Value) -> Option<u64> {
    value
        .as_f64()
        .filter(|number| number.fract() == 0.0 && (0.0..=MAX_SAFE_INTEGER).contains(number))
        .map(|number| number as u64)
}

fn team_ids(body: &Value) -> Option<Vec<u64>> {
    let Some(teams) = body.get("teams") else {
        return Some(Vec::new());
    };
    let mut ids = Vec::new();
    for team in teams.as_array()? {
        let id = team.get("id").and_then(safe_integer).filter(|id| *id > 0)?;
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    Some(ids)
}

/// `Number(text)` of a decimal number; an empty text is none.
fn js_number(text: &str) -> Option<f64> {
    let text = text.trim();
    // Rust also reads "inf" and "nan".
    if text.contains(|letter: char| letter.is_ascii_alphabetic() && !matches!(letter, 'e' | 'E')) {
        return None;
    }
    text.parse::<f64>().ok().filter(|number| number.is_finite())
}

fn decode_page(body: Value) -> Option<Page> {
    if is_error(&body) {
        return None;
    }
    let Value::Object(mut body) = body else {
        return None;
    };
    if body.is_empty() {
        return Some(Page {
            count: Some(0),
            events: Vec::new(),
        });
    }
    let count = match body.get("totalUsageEventsCount") {
        None => None,
        Some(count) => Some(safe_integer(count)?),
    };
    let events = match body.remove("usageEventsDisplay") {
        Some(Value::Array(events)) if events.len() <= PAGE_SIZE => events,
        None if count.is_some() && body.len() == 1 => Vec::new(),
        _ => return None,
    };
    Some(Page { count, events })
}

/// Equal events have equal timestamps, which spares comparing pages that do not touch.
fn may_overlap(previous: &[Value], events: &[Value]) -> bool {
    match events.first().and_then(|event| event.get("timestamp")) {
        Some(first @ (Value::String(_) | Value::Number(_))) => previous.iter().any(|event| {
            event
                .get("timestamp")
                .is_some_and(|other| same_json(first, other))
        }),
        _ => true,
    }
}

/// Equality of `canonicalJson`: neither the order of keys nor how a number is spelled counts.
fn same_json(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Number(left), Value::Number(right)) => left.as_f64() == right.as_f64(),
        (Value::Array(left), Value::Array(right)) => {
            left.len() == right.len()
                && left
                    .iter()
                    .zip(right)
                    .all(|(left, right)| same_json(left, right))
        }
        (Value::Object(left), Value::Object(right)) => {
            left.len() == right.len()
                && left
                    .iter()
                    .all(|(key, left)| right.get(key).is_some_and(|right| same_json(left, right)))
        }
        _ => left == right,
    }
}

/// How many events at the start of `current` are the last ones of `previous`, by the prefix
/// function of both around a separator that equals nothing.
fn boundary_overlap(previous: &[Value], current: &[Value]) -> usize {
    let at = |index: usize| {
        if index < current.len() {
            current.get(index)
        } else {
            index
                .checked_sub(current.len() + 1)
                .and_then(|index| previous.get(index))
        }
    };
    let same = |left: usize, right: usize| matches!((at(left), at(right)), (Some(left), Some(right)) if same_json(left, right));
    let mut lengths = vec![0usize; current.len() + 1 + previous.len()];
    for index in 1..lengths.len() {
        let mut length = lengths[index - 1];
        while length > 0 && !same(index, length) {
            length = lengths[length - 1];
        }
        if same(index, length) {
            length += 1;
        }
        lengths[index] = length;
    }
    lengths.last().copied().unwrap_or(0)
}

#[cfg(test)]
#[path = "server_account_usage_tests.rs"]
mod tests;
