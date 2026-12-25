#![allow(dead_code)]

//! Port of `packages/source-control-github/src/server/GitHubQuota.ts`.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use ortres_shared::js_text::js_trim;

use crate::forge::source_control_core::server_source_control_rate_limit::{
    CredentialScope, SourceControlRateLimitPausedError,
};

pub const RESERVE_RATIO: f64 = 0.1;

/// `GitHubQuotaResource`: TS `type GitHubQuotaResource = string`.
pub type GitHubQuotaResource = str;

#[derive(Debug, Clone, PartialEq)]
pub struct QuotaSnapshot {
    pub limit: f64,
    pub remaining: f64,
    pub reset_at_ms: f64,
}

pub(super) fn header_number(headers: &HashMap<String, String>, name: &str) -> f64 {
    let Some(value) = headers.get(name) else {
        return f64::NAN;
    };
    let trimmed = js_trim(value);
    if trimmed.is_empty() {
        return 0.0;
    }
    trimmed.parse::<f64>().unwrap_or(f64::NAN)
}

/// `quotaFromHeaders`: returns the validated snapshot and its resource name.
pub fn quota_from_headers(headers: &HashMap<String, String>) -> Option<(String, QuotaSnapshot)> {
    let resource = headers
        .get("x-ratelimit-resource")
        .map(|value| js_trim(value).to_owned())
        .filter(|value| !value.is_empty())?;
    let limit = header_number(headers, "x-ratelimit-limit");
    let remaining = header_number(headers, "x-ratelimit-remaining");
    let reset = header_number(headers, "x-ratelimit-reset");
    if !limit.is_finite()
        || limit <= 0.0
        || !remaining.is_finite()
        || remaining < 0.0
        || !reset.is_finite()
    {
        return None;
    }
    Some((
        resource,
        QuotaSnapshot {
            limit,
            remaining,
            reset_at_ms: reset * 1_000.0,
        },
    ))
}

fn key_of(host: &str, resource: &str, scope: &CredentialScope) -> String {
    format!("{}\0{}\0{}", js_trim(host).to_lowercase(), resource, scope)
}

/// `GitHubQuota`: admits requests against observed GitHub quota headers.
pub struct GitHubQuota {
    snapshots: Mutex<HashMap<String, QuotaSnapshot>>,
    now_ms: Box<dyn Fn() -> f64 + Send + Sync>,
}

impl GitHubQuota {
    fn lock_snapshots(&self) -> MutexGuard<'_, HashMap<String, QuotaSnapshot>> {
        match self.snapshots.lock() {
            Ok(snapshots) => snapshots,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    /// `admit`: the `options.allowReserve` flag is passed as `allow_reserve`.
    pub fn admit(
        &self,
        host: &str,
        resource: &GitHubQuotaResource,
        allow_reserve: bool,
        credential_scope: &CredentialScope,
    ) -> Result<(), SourceControlRateLimitPausedError> {
        let now = (self.now_ms)();
        let key = key_of(host, resource, credential_scope);
        let snapshots = self.lock_snapshots();
        let Some(snapshot) = snapshots.get(&key) else {
            return Ok(());
        };
        if snapshot.reset_at_ms <= now {
            return Ok(());
        }
        let floor = if allow_reserve {
            1.0
        } else {
            snapshot.limit * RESERVE_RATIO
        };
        if snapshot.remaining >= floor {
            return Ok(());
        }
        Err(SourceControlRateLimitPausedError {
            provider: "github".to_owned(),
            host: js_trim(host).to_lowercase(),
            retry_at: snapshot.reset_at_ms as i64,
        })
    }

    /// `observe`: stores newer windows and ignores an older window for the same key.
    pub fn observe(
        &self,
        host: &str,
        headers: &HashMap<String, String>,
        credential_scope: &CredentialScope,
    ) {
        let Some((resource, quota)) = quota_from_headers(headers) else {
            return;
        };
        let key = key_of(host, &resource, credential_scope);
        let mut snapshots = self.lock_snapshots();
        if let Some(previous) = snapshots.get(&key)
            && quota.reset_at_ms < previous.reset_at_ms
        {
            return;
        }
        snapshots.insert(key, quota);
    }
}

/// `make`: creates the service with the system clock.
pub fn make() -> GitHubQuota {
    GitHubQuota {
        snapshots: Mutex::new(HashMap::new()),
        now_ms: Box::new(|| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0.0, |duration| duration.as_millis() as f64)
        }),
    }
}

/// `layer`: the same service constructor as `make`.
pub fn layer() -> GitHubQuota {
    make()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    const RESET: i64 = 4_090_312_800_000;

    fn headers(remaining: f64, resource: &str, reset_ms: i64) -> HashMap<String, String> {
        HashMap::from([
            ("x-ratelimit-resource".to_owned(), resource.to_owned()),
            ("x-ratelimit-limit".to_owned(), "5000".to_owned()),
            ("x-ratelimit-remaining".to_owned(), format!("{remaining}")),
            (
                "x-ratelimit-reset".to_owned(),
                format!("{}", reset_ms as f64 / 1000.0),
            ),
        ])
    }

    #[test]
    fn refuses_a_background_request_below_the_reserve_per_quota_and_account() {
        let quota = layer();
        quota.observe("github.com", &headers(499.0, "graphql", RESET), "");
        let refused = quota
            .admit("github.com", "graphql", false, "")
            .expect_err("refused");
        assert_eq!(refused.retry_at, RESET);
        assert!(quota.admit("github.com", "core", false, "").is_ok());
        assert!(quota.admit("ghe.example", "graphql", false, "").is_ok());
        assert!(quota.admit("github.com", "graphql", false, "b").is_ok());
        assert!(quota.admit("github.com", "graphql", true, "").is_ok());
    }

    #[test]
    fn takes_the_latest_balance_in_a_window_and_ignores_an_older_window() {
        let quota = make();
        quota.observe("github.com", &headers(400.0, "graphql", RESET), "");
        assert!(quota.admit("github.com", "graphql", false, "").is_err());
        // GitHub can report more left later in the same window, from another region.
        quota.observe("github.com", &headers(900.0, "graphql", RESET), "");
        assert!(quota.admit("github.com", "graphql", false, "").is_ok());
        quota.observe("github.com", &headers(400.0, "graphql", RESET), "");
        assert!(quota.admit("github.com", "graphql", false, "").is_err());
        quota.observe(
            "github.com",
            &headers(4000.0, "graphql", RESET - 3_600_000),
            "",
        );
        assert!(quota.admit("github.com", "graphql", false, "").is_err());
        quota.observe(
            "github.com",
            &headers(4000.0, "graphql", RESET + 3_600_000),
            "",
        );
        assert!(quota.admit("github.com", "graphql", false, "").is_ok());
    }

    #[test]
    fn lets_interactive_requests_spend_the_reserve_but_not_an_empty_quota() {
        let quota = make();
        quota.observe("github.com", &headers(1.0, "graphql", RESET), "");
        assert!(quota.admit("github.com", "graphql", true, "").is_ok());
        quota.observe("github.com", &headers(0.0, "graphql", RESET), "");
        let refused = quota
            .admit("github.com", "graphql", true, "")
            .expect_err("refused");
        assert_eq!(refused.retry_at, RESET);
    }

    #[test]
    fn spends_nothing_locally_so_a_free_304_cannot_run_the_balance_down() {
        let quota = make();
        quota.observe("github.com", &headers(501.0, "core", RESET), "");
        for _ in 0..5 {
            assert!(quota.admit("github.com", "core", false, "").is_ok());
            quota.observe("github.com", &headers(501.0, "core", RESET), "");
        }
        assert!(quota.admit("github.com", "core", false, "").is_ok());
    }

    #[test]
    fn rejects_missing_or_malformed_headers_and_trims_resource() {
        let mut missing = headers(10.0, "core", RESET);
        missing.remove("x-ratelimit-reset");
        assert!(quota_from_headers(&missing).is_none());
        let mut bad_limit = headers(10.0, "core", RESET);
        bad_limit.insert("x-ratelimit-limit".to_owned(), "0".to_owned());
        assert!(quota_from_headers(&bad_limit).is_none());
        let mut spaced = headers(10.0, "  core  ", RESET);
        spaced.insert("x-ratelimit-remaining".to_owned(), " 10 ".to_owned());
        let (resource, snapshot) = quota_from_headers(&spaced).expect("valid");
        assert_eq!(resource, "core");
        assert_eq!(snapshot.limit, 5000.0);
        assert_eq!(snapshot.remaining, 10.0);
        assert_eq!(snapshot.reset_at_ms, RESET as f64);
    }
}
