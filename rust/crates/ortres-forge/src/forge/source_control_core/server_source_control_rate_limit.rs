#![allow(dead_code)]

//! Port of `packages/source-control-core/src/server/SourceControlRateLimit.ts`.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ortres_shared::js_text::js_trim;

pub const FALLBACK_COOLDOWN: Duration = Duration::from_secs(30);
pub const MAX_FALLBACK_COOLDOWN: Duration = Duration::from_secs(15 * 60);

/// The UTC instant a paused request may start again, or a hint when the time cannot be shown.
pub fn retry_hint(retry_at: i64) -> String {
    match jiff::Timestamp::from_millisecond(retry_at) {
        Ok(at) => format!("Retry at {}.", at.strftime("%Y-%m-%dT%H:%M:%S%.3fZ")),
        Err(_) => "Retry later.".to_owned(),
    }
}

/// `CredentialScope` Context.Reference<string>; the default is `""`.
pub type CredentialScope = str;

/// `Interactive` Context.Reference<boolean>; the default is `false`.
pub type Interactive = bool;

tokio::task_local! {
    static INTERACTIVE: Interactive;
}

/// The `Interactive` reference of the running task.
pub fn is_interactive() -> Interactive {
    INTERACTIVE.try_with(|value| *value).unwrap_or(false)
}

/// Runs `work` with `Interactive` set, as a user waiting on a read or write does.
pub async fn interactively<F: std::future::Future>(work: F) -> F::Output {
    INTERACTIVE.scope(true, work).await
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RateLimitKey {
    pub provider: String,
    pub host: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RateLimitLease {
    pub provider: String,
    pub host: String,
    pub lease: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RateLimitEntry {
    pub attempt: u64,
    pub generation: u64,
    pub retry_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceControlRateLimitPausedError {
    pub provider: String,
    pub host: String,
    pub retry_at: i64,
}

impl SourceControlRateLimitPausedError {
    pub fn tag(&self) -> &'static str {
        "SourceControlRateLimitPausedError"
    }

    pub fn detail(&self) -> String {
        format!(
            "{} requests to {} are paused due to a rate limit. {}",
            self.provider,
            self.host,
            retry_hint(self.retry_at)
        )
    }

    pub fn message(&self) -> String {
        self.detail()
    }
}

impl fmt::Display for SourceControlRateLimitPausedError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for SourceControlRateLimitPausedError {}

pub struct SourceControlRateLimit {
    entries: Mutex<HashMap<String, RateLimitEntry>>,
    now_ms: Box<dyn Fn() -> i64 + Send + Sync>,
}

impl SourceControlRateLimit {
    fn lock_entries(&self) -> MutexGuard<'_, HashMap<String, RateLimitEntry>> {
        match self.entries.lock() {
            Ok(entries) => entries,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    pub fn check(
        &self,
        input: &RateLimitKey,
        allow_paused: Interactive,
        credential_scope: &CredentialScope,
    ) -> Result<u64, SourceControlRateLimitPausedError> {
        let now = (self.now_ms)();
        let key = normalized_key(input, credential_scope);
        let entries = self.lock_entries();
        let entry = entries.get(&key);
        if let Some(entry) = entry
            && entry.retry_at > now
            && !allow_paused
        {
            return Err(SourceControlRateLimitPausedError {
                provider: input.provider.clone(),
                host: js_trim(&input.host).to_lowercase(),
                retry_at: entry.retry_at,
            });
        }
        Ok(entry.map_or(0, |entry| entry.generation))
    }

    pub fn record_rate_limit(
        &self,
        input: &RateLimitLease,
        retry_at: Option<i64>,
        credential_scope: &CredentialScope,
    ) {
        let _ = self.record_rate_limit_with_cooldown(input, retry_at, None, credential_scope);
    }

    /// Records a limit and returns the pause end, if any. `initial_cooldown` is the first cooldown
    /// when `retry_at` is unknown; each further limit doubles it up to `MAX_FALLBACK_COOLDOWN`.
    pub fn record_rate_limit_with_cooldown(
        &self,
        input: &RateLimitLease,
        retry_at: Option<i64>,
        initial_cooldown: Option<Duration>,
        credential_scope: &CredentialScope,
    ) -> Option<i64> {
        let now = (self.now_ms)();
        let key = normalized_key(
            &RateLimitKey {
                provider: input.provider.clone(),
                host: input.host.clone(),
            },
            credential_scope,
        );
        let mut entries = self.lock_entries();
        let previous = entries.get(&key).cloned();
        if let Some(previous) = previous.as_ref()
            && previous.generation > input.lease
        {
            let mut retry_at = retry_at;
            if retry_at.is_none()
                && previous.retry_at <= now
                && let Some(initial) = initial_cooldown
            {
                // Concurrent refusals share an attempt, even if the first pause has expired.
                retry_at =
                    Some(now.saturating_add(fallback_cooldown_ms_with_initial(
                        previous.attempt,
                        initial,
                    )));
            }
            if retry_at.is_none_or(|value| value <= now || value <= previous.retry_at) {
                return (previous.retry_at > now).then_some(previous.retry_at);
            }
            let retry_at = retry_at.unwrap_or_default();
            entries.insert(
                key,
                RateLimitEntry {
                    retry_at,
                    ..previous.clone()
                },
            );
            return (retry_at > now).then_some(retry_at);
        }

        let attempt = previous.as_ref().map_or(0, |entry| entry.attempt) + 1;
        let proposed_retry_at = match retry_at {
            Some(value) if value > now => value,
            _ => now.saturating_add(fallback_cooldown_ms_with_initial(
                attempt,
                initial_cooldown.unwrap_or(FALLBACK_COOLDOWN),
            )),
        };
        let retry_at = match previous.as_ref() {
            Some(previous) if previous.retry_at > now => previous.retry_at.max(proposed_retry_at),
            _ => proposed_retry_at,
        };
        let generation = previous
            .as_ref()
            .map_or(0, |entry| entry.generation)
            .max(input.lease)
            + 1;
        entries.insert(
            key,
            RateLimitEntry {
                attempt,
                generation,
                retry_at,
            },
        );
        (retry_at > now).then_some(retry_at)
    }

    pub fn record_success(&self, input: &RateLimitLease, credential_scope: &CredentialScope) {
        let now = (self.now_ms)();
        let key = normalized_key(
            &RateLimitKey {
                provider: input.provider.clone(),
                host: input.host.clone(),
            },
            credential_scope,
        );
        let mut entries = self.lock_entries();
        let Some(previous) = entries.get(&key).cloned() else {
            return;
        };
        if previous.generation != input.lease || previous.retry_at > now {
            return;
        }
        entries.insert(
            key,
            RateLimitEntry {
                attempt: 0,
                generation: previous.generation,
                retry_at: 0,
            },
        );
    }
}

fn normalized_key(key: &RateLimitKey, scope: &CredentialScope) -> String {
    format!(
        "{}\0{}\0{}",
        key.provider,
        js_trim(&key.host).to_lowercase(),
        scope
    )
}

fn fallback_cooldown_ms(attempt: u64) -> i64 {
    fallback_cooldown_ms_with_initial(attempt, FALLBACK_COOLDOWN)
}

fn fallback_cooldown_ms_with_initial(attempt: u64, initial: Duration) -> i64 {
    let exponent = attempt.saturating_sub(1);
    let multiplier = if exponent >= 63 {
        u64::MAX
    } else {
        1u64 << exponent
    };
    let base = initial.as_millis() as u64;
    let maximum = MAX_FALLBACK_COOLDOWN.as_millis() as u64;
    base.saturating_mul(multiplier).min(maximum) as i64
}

const MAX_SAFE_INTEGER: i128 = 9_007_199_254_740_991;

pub fn retry_at_from_header(value: Option<&str>, now: i64) -> Option<i64> {
    let value = value?;
    let normalized = js_trim(value);
    if !normalized.is_empty() && normalized.bytes().all(|byte| byte.is_ascii_digit()) {
        let seconds = normalized.parse::<i128>().ok()?;
        let seconds_ms = seconds.checked_mul(1_000)?;
        let retry_at = seconds_ms.checked_add(i128::from(now))?;
        if (-MAX_SAFE_INTEGER..=MAX_SAFE_INTEGER).contains(&retry_at) {
            return i64::try_from(retry_at).ok();
        }
        return None;
    }
    let retry_at = jiff::fmt::rfc2822::parse(normalized)
        .ok()
        .map(|zoned| zoned.timestamp().as_millisecond())?;
    (retry_at > now).then_some(retry_at)
}

pub fn make_with_clock(now_ms: Box<dyn Fn() -> i64 + Send + Sync>) -> SourceControlRateLimit {
    SourceControlRateLimit {
        entries: Mutex::new(HashMap::new()),
        now_ms,
    }
}

pub fn make() -> SourceControlRateLimit {
    make_with_clock(Box::new(|| {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_millis() as i64)
    }))
}

pub fn layer() -> SourceControlRateLimit {
    make()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicI64, Ordering};

    use pretty_assertions::assert_eq;

    use super::*;

    fn limits_with_time(time: &Arc<AtomicI64>) -> SourceControlRateLimit {
        let time = Arc::clone(time);
        make_with_clock(Box::new(move || time.load(Ordering::SeqCst)))
    }

    fn github() -> RateLimitKey {
        RateLimitKey {
            provider: "github".to_owned(),
            host: "github.com".to_owned(),
        }
    }

    fn github_lease(lease: u64) -> RateLimitLease {
        RateLimitLease {
            provider: "github".to_owned(),
            host: "github.com".to_owned(),
            lease,
        }
    }

    #[test]
    fn isolates_cooldowns_for_verified_credentials_on_the_same_host() {
        let time = Arc::new(AtomicI64::new(0));
        let limits = limits_with_time(&time);
        let github = github();
        limits.record_rate_limit(&github_lease(0), None, "first");
        assert_eq!(limits.check(&github, false, "second"), Ok(0));
        let error = limits.check(&github, false, "first").unwrap_err();
        assert_eq!(error.tag(), "SourceControlRateLimitPausedError");
    }

    #[test]
    fn parses_retry_after_seconds_and_http_dates() {
        assert_eq!(retry_at_from_header(Some("120"), 1_000), Some(121_000));
        assert_eq!(
            retry_at_from_header(Some("Thu, 01 Jan 1970 00:02:01 GMT"), 1_000),
            Some(121_000)
        );
        assert_eq!(retry_at_from_header(Some("later"), 1_000), None);
    }

    #[test]
    fn lets_an_interactive_request_through_without_clearing_an_active_pause() {
        let time = Arc::new(AtomicI64::new(1_000));
        let limits = limits_with_time(&time);
        let github = github();
        let lease = limits.check(&github, false, "").unwrap();
        limits.record_rate_limit(&github_lease(lease), Some(121_000), "");

        let interactive_lease = limits.check(&github, true, "").unwrap();
        limits.record_success(&github_lease(interactive_lease), "");

        assert_eq!(interactive_lease, 1);
        let paused = limits.check(&github, false, "").unwrap_err();
        assert_eq!(paused.retry_at, 121_000);
        assert_eq!(
            paused.detail(),
            "github requests to github.com are paused due to a rate limit. Retry at 1970-01-01T00:02:01.000Z."
        );
        assert_eq!(retry_hint(i64::MAX), "Retry later.");

        limits.record_rate_limit(&github_lease(interactive_lease), Some(61_000), "");
        assert_eq!(
            limits.check(&github, false, "").unwrap_err().retry_at,
            121_000
        );
    }

    #[test]
    fn keeps_providers_and_hosts_isolated() {
        let time = Arc::new(AtomicI64::new(0));
        let limits = limits_with_time(&time);
        let github = github();
        let lease = limits.check(&github, false, "").unwrap();
        limits.record_rate_limit(&github_lease(lease), None, "");

        assert_eq!(
            limits.check(
                &RateLimitKey {
                    provider: "gitlab".to_owned(),
                    host: "github.com".to_owned(),
                },
                false,
                "",
            ),
            Ok(0)
        );
        assert_eq!(
            limits.check(
                &RateLimitKey {
                    provider: "github".to_owned(),
                    host: "github.example.com".to_owned(),
                },
                false,
                "",
            ),
            Ok(0)
        );
    }

    #[test]
    fn does_not_let_an_older_success_clear_a_concurrent_pause() {
        let time = Arc::new(AtomicI64::new(0));
        let limits = limits_with_time(&time);
        let github = github();
        let first_lease = limits.check(&github, false, "").unwrap();
        let concurrent_lease = limits.check(&github, false, "").unwrap();

        limits.record_rate_limit(&github_lease(first_lease), None, "");
        limits.record_success(&github_lease(concurrent_lease), "");

        assert_eq!(
            limits.check(&github, false, "").unwrap_err().retry_at,
            30_000
        );
    }

    #[test]
    fn starts_a_fresh_cooldown_when_a_concurrent_refusal_arrives_after_the_pause_expires() {
        let time = Arc::new(AtomicI64::new(0));
        let limits = limits_with_time(&time);
        let github = github();
        let lease = limits.check(&github, false, "").unwrap();
        limits.record_rate_limit_with_cooldown(&github_lease(lease), Some(10_000), None, "");
        time.store(11_000, Ordering::SeqCst);

        let retry_at = limits.record_rate_limit_with_cooldown(
            &github_lease(lease),
            None,
            Some(Duration::from_secs(60)),
            "",
        );
        assert_eq!(retry_at, Some(71_000));
        assert_eq!(
            limits.check(&github, false, "").unwrap_err().retry_at,
            71_000
        );
    }

    #[test]
    fn keeps_a_fresh_provider_reset_from_an_older_request() {
        let time = Arc::new(AtomicI64::new(0));
        let limits = limits_with_time(&time);
        let github = github();
        let stale_lease = limits.check(&github, false, "").unwrap();
        limits.record_rate_limit(&github_lease(stale_lease), None, "");

        time.store(31_000, Ordering::SeqCst);
        limits.record_rate_limit(&github_lease(stale_lease), Some(61_000), "");

        assert_eq!(
            limits.check(&github, false, "").unwrap_err().retry_at,
            61_000
        );
    }
}
