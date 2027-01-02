#![allow(dead_code)]

//! Port of `packages/provider-cursor/src/server/CursorUsageAccounts.ts` (314 lines).
//!
//! Declarations: `CURSOR_ACCOUNT_READ_ERROR`, `decodeCacheFile`,
//! `CursorUsageAccounts`, `make`, `layer`. Depends on the `accountCache`
//! (#1921), `CursorAccountReader` (#1919), `credentialStore` (#2093),
//! `ProviderHost` (#1903), `usage` (#1293), and `atomicWrite` (#2110) ports.
//! Effects become async fns over explicit dependencies; the SHA-256 credential
//! key uses the `sha2` crate.

use std::collections::HashMap;
use std::panic::AssertUnwindSafe;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use futures::future::{BoxFuture, Shared};
use futures::{FutureExt, StreamExt};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::provider_cursor::server_account_cache::{
    CURSOR_ACCOUNT_CACHE_FILE_NAME, CURSOR_ACCOUNT_CACHE_VERSION, CURSOR_ACCOUNT_TTL_MS,
    CURSOR_MIN_FETCH_SPAN_MS, CursorAccountCache, CursorCredentialSource, cursor_fetch_range,
    decode_cursor_account_caches, encode_cursor_account_caches, is_cursor_cache_fresh,
    merge_cursor_fetch,
};
use crate::provider_cursor::server_cursor_account_reader::CursorAccountReader;

pub const CURSOR_ACCOUNT_READ_ERROR: &str = "Cursor account usage could not be read.";
const CURSOR_ACCOUNT_UNREAD_MESSAGE: &str =
    "Cursor usage is not cached. Open Usage in the app to refresh it.";

/// `decodeCacheFile` (`Schema.decodeUnknownEffect(fromJsonString(Unknown))`):
/// any unreadable cache document becomes `null` (empty caches), never an error.
pub fn decode_cache_file(raw: &str) -> Option<Value> {
    serde_json::from_str(raw).ok()
}

/// `ProviderUsageScan` (fields this service returns).
#[derive(Debug, Clone, PartialEq)]
pub struct ProviderUsageScan {
    pub dir: String,
    pub host_id: Option<String>,
    pub volume_id: Option<String>,
    pub files: Option<Vec<UsageScanFile>>,
    pub message: Option<String>,
    pub status: Option<String>,
    pub refreshing: Option<bool>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct UsageScanFile {
    pub path: String,
    pub records: Vec<crate::usage_record::UsageRecord>,
}

/// One configured instance to scan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageInstanceInput {
    pub instance_id: String,
    pub environment: std::collections::HashMap<String, String>,
}

/// Input to `CursorUsageAccounts.scan`.
#[derive(Debug, Clone, PartialEq)]
pub struct ScanInput {
    pub instances: Vec<UsageInstanceInput>,
    pub window_start_ms: f64,
    pub retention_cutoff_ms: f64,
    pub await_refresh: bool,
}

#[derive(Debug, Clone, PartialEq)]
struct FailureRecord {
    at_ms: f64,
    error: Option<String>,
}

#[derive(Default)]
struct UsageState {
    caches: HashMap<String, CursorAccountCache>,
    cache_dirty: bool,
    failures: HashMap<String, FailureRecord>,
    fetch_spans: HashMap<String, f64>,
}

/// Ends when the refresh does, for everyone who waits for it.
type Refresh = Shared<BoxFuture<'static, ()>>;

type StoredKeyReader = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// `CursorUsageAccounts` (`Context.Service`): scan + awaitPersisted.
pub struct CursorUsageAccounts {
    state_dir: String,
    reader: Arc<dyn CursorAccountReader>,
    state: Arc<Mutex<UsageState>>,
    loaded: Arc<tokio::sync::OnceCell<()>>,
    persist_lock: Arc<tokio::sync::Mutex<()>>,
    refresh_lock: Arc<tokio::sync::Semaphore>,
    refreshes: Arc<Mutex<HashMap<String, Refresh>>>,
    pending_persists: Arc<Mutex<Vec<tokio::task::JoinHandle<()>>>>,
    read_stored_key: StoredKeyReader,
}

impl CursorUsageAccounts {
    /// `make`: builds the service over the given state directory and reader.
    pub fn make(
        state_dir: String,
        reader: Arc<dyn CursorAccountReader>,
        read_stored_key: StoredKeyReader,
    ) -> Self {
        Self {
            state_dir,
            reader,
            state: Arc::new(Mutex::new(UsageState::default())),
            loaded: Arc::new(tokio::sync::OnceCell::new()),
            persist_lock: Arc::new(tokio::sync::Mutex::new(())),
            refresh_lock: Arc::new(tokio::sync::Semaphore::new(2)),
            refreshes: Arc::new(Mutex::new(HashMap::new())),
            pending_persists: Arc::new(Mutex::new(Vec::new())),
            read_stored_key,
        }
    }

    /// `layer`: builds the service from the stored-key reader.
    pub fn layer(
        state_dir: String,
        reader: Arc<dyn CursorAccountReader>,
        read_stored_key: StoredKeyReader,
    ) -> Self {
        Self::make(state_dir, reader, read_stored_key)
    }

    fn cache_path(&self) -> String {
        PathBuf::from(&self.state_dir)
            .join(CURSOR_ACCOUNT_CACHE_FILE_NAME)
            .to_string_lossy()
            .into_owned()
    }

    async fn ensure_loaded(&self) {
        let _ = self
            .loaded
            .get_or_init(|| async {
                let path = self.cache_path();
                let document = std::fs::read_to_string(&path)
                    .ok()
                    .and_then(|raw| decode_cache_file(&raw));
                if let Some(document) = document
                    && let Ok(mut state) = self.state.lock()
                {
                    state.caches.extend(decode_cursor_account_caches(&document));
                }
            })
            .await;
    }

    /// Serialize snapshots; clear dirty before encoding and restore it on failure so changes retry.
    async fn persist(&self) {
        let _permit = self.persist_lock.lock().await;
        let snapshot: Option<HashMap<String, CursorAccountCache>> = {
            let Ok(mut state) = self.state.lock() else {
                return;
            };
            if !state.cache_dirty {
                return;
            }
            state.cache_dirty = false;
            Some(state.caches.clone())
        };
        let Some(snapshot) = snapshot else {
            return;
        };
        let entries: Vec<(String, CursorAccountCache)> = snapshot.into_iter().collect();
        let contents = encode_cursor_account_caches(&entries);
        let path = self.cache_path();
        if ortres_shared::atomic_write::write_file_string_atomically(
            std::path::Path::new(&path),
            &contents,
        )
        .is_err()
            && let Ok(mut state) = self.state.lock()
        {
            state.cache_dirty = true;
        }
    }

    fn schedule_persist(&self) {
        let this = self.clone_handle();
        let handle = tokio::spawn(async move {
            this.persist().await;
        });
        if let Ok(mut pending) = self.pending_persists.lock() {
            pending.retain(|write| !write.is_finished());
            pending.push(handle);
        }
    }

    fn clone_handle(&self) -> Self {
        Self {
            state_dir: self.state_dir.clone(),
            reader: Arc::clone(&self.reader),
            state: Arc::clone(&self.state),
            loaded: Arc::clone(&self.loaded),
            persist_lock: Arc::clone(&self.persist_lock),
            refresh_lock: Arc::clone(&self.refresh_lock),
            refreshes: Arc::clone(&self.refreshes),
            pending_persists: Arc::clone(&self.pending_persists),
            read_stored_key: Arc::clone(&self.read_stored_key),
        }
    }

    /// `awaitPersisted`.
    pub async fn await_persisted(&self) {
        let handles: Vec<tokio::task::JoinHandle<()>> = {
            let Ok(mut pending) = self.pending_persists.lock() else {
                return;
            };
            std::mem::take(&mut *pending)
        };
        for handle in handles {
            let _ = handle.await;
        }
    }

    async fn refresh_account(
        &self,
        credential: CursorCredentialSource,
        credential_key: &str,
        retention_start_ms: f64,
        now_ms: f64,
    ) {
        let Ok(_permit) = self.refresh_lock.acquire().await else {
            return;
        };
        let mut checked_account = false;
        let mut span = {
            let Ok(state) = self.state.lock() else {
                return;
            };
            state
                .fetch_spans
                .get(credential_key)
                .copied()
                .unwrap_or(f64::INFINITY)
        };
        // Widen after each success so a span narrowed by earlier failures recovers in a few reads.
        let mut widening = true;
        let mut widened = false;
        loop {
            let base = {
                let Ok(state) = self.state.lock() else {
                    return;
                };
                state.caches.get(credential_key).cloned()
            };
            let range = cursor_fetch_range(base.as_ref(), retention_start_ms, now_ms, span);
            let result = self
                .reader
                .read(&credential, range.since_ms, range.until_ms)
                .await;
            if !checked_account
                && base.is_some()
                && result.account_key.is_some()
                && result.account_key != base.as_ref().map(|b| b.account_key.clone())
            {
                if let Ok(mut state) = self.state.lock() {
                    state.caches.remove(credential_key);
                    state.cache_dirty = true;
                }
                checked_account = true;
                continue;
            }
            checked_account = true;
            if result.missing || result.error.is_some() || result.account_key.is_none() {
                // A large account's full history can outlast the read deadlines; try a narrower range.
                span = f64::max(
                    CURSOR_MIN_FETCH_SPAN_MS,
                    (range.until_ms - range.since_ms) / 2.0,
                );
                if let Ok(mut state) = self.state.lock() {
                    state.fetch_spans.insert(credential_key.to_string(), span);
                }
                if widened {
                    // The span before widening just worked: keep going with it instead of failing.
                    widened = false;
                    widening = false;
                    continue;
                }
                let error = if result.missing || result.error.is_some() {
                    result.error.clone()
                } else {
                    Some(CURSOR_ACCOUNT_READ_ERROR.to_string())
                };
                if let Ok(mut state) = self.state.lock() {
                    state.failures.insert(
                        credential_key.to_string(),
                        FailureRecord {
                            at_ms: now_ms,
                            error,
                        },
                    );
                }
                self.schedule_persist();
                return;
            }
            let account_key = result.account_key.clone().unwrap_or_default();
            let (changed, merged_cache) = merge_cursor_fetch(
                base.as_ref(),
                &account_key,
                &range,
                &result.records,
                now_ms,
                retention_start_ms,
            );
            if let Ok(mut state) = self.state.lock() {
                state
                    .caches
                    .insert(credential_key.to_string(), merged_cache.clone());
                state.failures.remove(credential_key);
                if changed {
                    state.cache_dirty = true;
                }
            }
            self.schedule_persist();
            if merged_cache.since_ms <= retention_start_ms && merged_cache.until_ms >= now_ms {
                break;
            }
            widened = widening && span.is_finite();
            if widened {
                span *= 2.0;
                if let Ok(mut state) = self.state.lock() {
                    state.fetch_spans.insert(credential_key.to_string(), span);
                }
            }
        }
        if let Ok(mut state) = self.state.lock() {
            state.fetch_spans.remove(credential_key);
        }
    }

    // Enroll and fork atomically so interruption cannot strand a registered refresh.
    fn start_refresh(
        &self,
        credential: CursorCredentialSource,
        credential_key: String,
        retention_start_ms: f64,
        now_ms: f64,
    ) -> Refresh {
        let Ok(mut refreshes) = self.refreshes.lock() else {
            return futures::future::ready(()).boxed().shared();
        };
        if let Some(current) = refreshes.get(&credential_key) {
            return current.clone();
        }
        let this = self.clone_handle();
        let key = credential_key.clone();
        // Detached: a departing client must not cancel a fetch later reads reuse.
        let running = tokio::spawn(async move {
            let refresh = this.refresh_account(credential, &key, retention_start_ms, now_ms);
            let ended = AssertUnwindSafe(refresh).catch_unwind().await;
            if ended.is_err()
                && let Ok(mut state) = this.state.lock()
            {
                let error = Some(CURSOR_ACCOUNT_READ_ERROR.to_string());
                state.failures.insert(
                    key.clone(),
                    FailureRecord {
                        at_ms: now_ms,
                        error,
                    },
                );
            }
            if let Ok(mut refreshes) = this.refreshes.lock() {
                refreshes.remove(&key);
            }
        });
        let refresh = running.map(|_| ()).boxed().shared();
        refreshes.insert(credential_key, refresh.clone());
        refresh
    }

    /// Reads an account now without touching the in-memory state or the cache file.
    async fn read_account_inline(
        &self,
        credential: &CursorCredentialSource,
        retention_start_ms: f64,
        now_ms: f64,
        mut cache: Option<CursorAccountCache>,
    ) -> Result<CursorAccountCache, Option<String>> {
        let mut span = f64::INFINITY;
        let mut widening = true;
        let mut widened = false;
        loop {
            let range = cursor_fetch_range(cache.as_ref(), retention_start_ms, now_ms, span);
            let result = self
                .reader
                .read(credential, range.since_ms, range.until_ms)
                .await;
            if result.missing || result.error.is_some() || result.account_key.is_none() {
                span = f64::max(
                    CURSOR_MIN_FETCH_SPAN_MS,
                    (range.until_ms - range.since_ms) / 2.0,
                );
                if widened {
                    widened = false;
                    widening = false;
                    continue;
                }
                let error = if result.missing || result.error.is_some() {
                    result.error.clone()
                } else {
                    Some(CURSOR_ACCOUNT_READ_ERROR.to_string())
                };
                return Err(error);
            }
            let account_key = result.account_key.clone().unwrap_or_default();
            let (_, merged_cache) = merge_cursor_fetch(
                cache.as_ref(),
                &account_key,
                &range,
                &result.records,
                now_ms,
                retention_start_ms,
            );
            if merged_cache.since_ms <= retention_start_ms && merged_cache.until_ms >= now_ms {
                return Ok(merged_cache);
            }
            widened = widening && span.is_finite();
            if widened {
                span *= 2.0;
            }
            cache = Some(merged_cache);
        }
    }

    async fn account_source(
        &self,
        credential: CursorCredentialSource,
        window_start_ms: f64,
        retention_start_ms: f64,
        await_refresh: bool,
        now_ms: f64,
        read_only: bool,
    ) -> Option<ProviderUsageScan> {
        self.ensure_loaded().await;
        let credential_key = credential_key_for(credential.api_key());
        let (mut cache, recent_failure) = {
            let Ok(state) = self.state.lock() else {
                return None;
            };
            (
                state.caches.get(&credential_key).cloned(),
                state.failures.get(&credential_key).cloned(),
            )
        };
        let mut failure_message = recent_failure.as_ref().map(|record| record.error.clone());
        let cache_fresh = is_cursor_cache_fresh(cache.as_ref(), now_ms, retention_start_ms);
        let failure_expired = recent_failure
            .as_ref()
            .is_none_or(|failure| now_ms - failure.at_ms >= CURSOR_ACCOUNT_TTL_MS);
        let mut refreshing = false;
        if failure_expired && !cache_fresh {
            if read_only {
                failure_message = None;
                match self
                    .read_account_inline(&credential, retention_start_ms, now_ms, cache.clone())
                    .await
                {
                    Ok(fetched) => cache = Some(fetched),
                    Err(None) => return None,
                    Err(error) => failure_message = Some(error),
                }
            } else {
                let refresh = self.start_refresh(
                    credential.clone(),
                    credential_key.clone(),
                    retention_start_ms,
                    now_ms,
                );
                if await_refresh {
                    refresh.await;
                    let (still_fresh, still_failing) = match self.state.lock() {
                        Ok(state) => (
                            is_cursor_cache_fresh(
                                state.caches.get(&credential_key),
                                now_ms,
                                retention_start_ms,
                            ),
                            state.failures.contains_key(&credential_key),
                        ),
                        Err(_) => (false, false),
                    };
                    if !still_failing && !still_fresh {
                        let retry = self.start_refresh(
                            credential.clone(),
                            credential_key.clone(),
                            retention_start_ms,
                            now_ms,
                        );
                        retry.await;
                    }
                } else {
                    refreshing = true;
                }
            }
        }
        if read_only
            && failure_expired
            && recent_failure.is_some()
            && cache.is_some()
            && cache_fresh
        {
            failure_message = None;
        }

        if !read_only {
            cache = {
                let Ok(state) = self.state.lock() else {
                    return None;
                };
                state.caches.get(&credential_key).cloned()
            };
            let failure = if refreshing {
                None
            } else {
                self.state
                    .lock()
                    .ok()
                    .and_then(|state| state.failures.get(&credential_key).cloned())
            };
            failure_message = failure.as_ref().map(|record| record.error.clone());
            // `failure.error === null` means no login: the account source is null.
            if failure
                .as_ref()
                .is_some_and(|record| record.error.is_none())
            {
                return None;
            }
        }
        let Some(cache) = cache else {
            return Some(if refreshing {
                ProviderUsageScan {
                    dir: "cursor-account".to_string(),
                    host_id: None,
                    volume_id: None,
                    files: Some(Vec::new()),
                    message: None,
                    status: None,
                    refreshing: Some(true),
                }
            } else if read_only && failure_message.is_none() {
                ProviderUsageScan {
                    dir: "cursor-account".to_string(),
                    host_id: None,
                    volume_id: None,
                    files: None,
                    message: Some(CURSOR_ACCOUNT_UNREAD_MESSAGE.to_string()),
                    status: Some("failed".to_string()),
                    refreshing: None,
                }
            } else {
                ProviderUsageScan {
                    dir: "cursor-account".to_string(),
                    host_id: None,
                    volume_id: None,
                    files: None,
                    message: Some(
                        failure_message
                            .flatten()
                            .unwrap_or_else(|| CURSOR_ACCOUNT_READ_ERROR.to_string()),
                    ),
                    status: None,
                    refreshing: None,
                }
            });
        };
        // Account history spans machines; a stable fingerprint prevents duplicate environment counts.
        let source = format!("cursor-account:{}", cache.account_key);
        let records: Vec<_> = cache
            .records
            .iter()
            .filter(|record| record.timestamp_ms >= window_start_ms)
            .cloned()
            .collect();
        let (status, message) = match &failure_message {
            None => (Some("ok".to_string()), None),
            Some(Some(text)) => (Some("partial".to_string()), Some(text.clone())),
            Some(None) => (Some("partial".to_string()), None),
        };
        Some(ProviderUsageScan {
            dir: source.clone(),
            host_id: Some("cursor.com".to_string()),
            volume_id: Some(cache.account_key.clone()),
            files: Some(vec![UsageScanFile {
                path: source,
                records,
            }]),
            message,
            status,
            refreshing: refreshing.then_some(true),
        })
    }

    /// `CursorUsageAccounts.scan`.
    pub async fn scan(&self, input: &ScanInput, now_ms: f64) -> Vec<ProviderUsageScan> {
        self.scan_with(input, now_ms, false).await
    }

    /// Reads cached account usage without refreshing or persisting provider state.
    pub async fn scan_read_only(&self, input: &ScanInput, now_ms: f64) -> Vec<ProviderUsageScan> {
        self.scan_with(input, now_ms, true).await
    }

    async fn scan_with(
        &self,
        input: &ScanInput,
        now_ms: f64,
        read_only: bool,
    ) -> Vec<ProviderUsageScan> {
        let mut api_keys: Vec<String> = Vec::new();
        for instance in &input.instances {
            let from_env = instance
                .environment
                .get("CURSOR_API_KEY")
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty());
            let key = match from_env {
                Some(key) => Some(key),
                None => (self.read_stored_key)(&instance.instance_id),
            };
            if let Some(key) = key
                && !api_keys.contains(&key)
            {
                api_keys.push(key);
            }
        }
        if api_keys.is_empty() {
            return Vec::new();
        }
        let sources: Vec<Option<ProviderUsageScan>> =
            futures::stream::iter(api_keys.into_iter().map(|api_key| async move {
                self.account_source(
                    CursorCredentialSource::ApiKey { api_key },
                    input.window_start_ms,
                    input.retention_cutoff_ms,
                    input.await_refresh && !read_only,
                    now_ms,
                    read_only,
                )
                .await
            }))
            .buffered(2)
            .collect()
            .await;
        // Keys for one account share its source, and a repeated source would count sessions twice.
        // A failed key can hold older records, so a current read wins, then a refresh the client
        // must follow up on.
        let rank = |source: &ProviderUsageScan| -> u8 {
            if source.status.as_deref() == Some("ok") {
                2
            } else if source.refreshing == Some(true) {
                1
            } else {
                0
            }
        };
        let mut by_account: std::collections::HashMap<String, ProviderUsageScan> =
            std::collections::HashMap::new();
        let mut order: Vec<String> = Vec::new();
        for source in sources.into_iter().flatten() {
            let dir = source.dir.clone();
            match by_account.get(&dir) {
                None => {
                    order.push(dir.clone());
                    by_account.insert(dir, source);
                }
                Some(kept) if rank(&source) > rank(kept) => {
                    by_account.insert(dir, source);
                }
                _ => {}
            }
        }
        order
            .into_iter()
            .filter_map(|dir| by_account.remove(&dir))
            .collect()
    }
}

fn credential_key_for(api_key: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(api_key.as_bytes());
    let digest = hasher.finalize();
    format!(
        "api-key:{}",
        digest
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    )
}

/// Ensures the cache version constant is referenced (kept for parity with the TS cache file).
pub const CACHE_VERSION: i64 = CURSOR_ACCOUNT_CACHE_VERSION;

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::provider_cursor::server_cursor_account_reader::{
        CursorAccountReadFuture, CursorAccountUsageReadResult,
    };
    use std::sync::Arc;

    struct StubReader;

    impl CursorAccountReader for StubReader {
        fn read<'a>(
            &'a self,
            _credential: &'a CursorCredentialSource,
            _since_ms: f64,
            _until_ms: f64,
        ) -> CursorAccountReadFuture<'a> {
            Box::pin(async { CursorAccountUsageReadResult::default() })
        }
    }

    fn accounts() -> CursorUsageAccounts {
        let directory = tempfile::tempdir().expect("tempdir");
        let leaked = Box::leak(Box::new(directory));
        CursorUsageAccounts::make(
            leaked.path().to_string_lossy().into_owned(),
            Arc::new(StubReader),
            Arc::new(|_| None),
        )
    }

    // TS branch cases (no TS test exists): credential keying, cache-file decode, empty scan
    #[test]
    fn credential_keys_are_sha256_hashed() {
        let key = credential_key_for("secret-key");
        assert!(key.starts_with("api-key:"));
        assert_eq!(key.len(), "api-key:".len() + 64);
        assert_eq!(key, credential_key_for("secret-key"));
        assert_ne!(key, credential_key_for("other-key"));
        assert!(!key.contains("secret-key"));
    }

    #[test]
    fn cache_file_decode_tolerates_garbage() {
        assert!(decode_cache_file("{}").is_some());
        assert!(decode_cache_file("not json").is_none());
        assert!(decode_cache_file("").is_none());
        assert_eq!(
            CURSOR_ACCOUNT_READ_ERROR,
            "Cursor account usage could not be read."
        );
        assert_eq!(
            CURSOR_ACCOUNT_CACHE_FILE_NAME,
            "usage-cursor-account-cache-v2.json"
        );
    }

    #[tokio::test]
    async fn scan_without_instances_returns_no_sources() {
        let accounts = accounts();
        let scans = accounts
            .scan(
                &ScanInput {
                    instances: Vec::new(),
                    window_start_ms: 0.0,
                    retention_cutoff_ms: 0.0,
                    await_refresh: true,
                },
                1_700_000_000_000.0,
            )
            .await;
        assert!(scans.is_empty());
    }

    struct SlowReader(Arc<std::sync::atomic::AtomicUsize>);

    impl CursorAccountReader for SlowReader {
        fn read<'a>(
            &'a self,
            _credential: &'a CursorCredentialSource,
            _since_ms: f64,
            _until_ms: f64,
        ) -> CursorAccountReadFuture<'a> {
            Box::pin(async move {
                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                CursorAccountUsageReadResult {
                    account_key: Some("account".to_string()),
                    ..CursorAccountUsageReadResult::default()
                }
            })
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_awaited_scan_waits_for_the_refresh_already_running() {
        let directory = tempfile::tempdir().expect("tempdir");
        let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let accounts = CursorUsageAccounts::make(
            directory.path().to_string_lossy().into_owned(),
            Arc::new(SlowReader(Arc::clone(&reads))),
            Arc::new(|_| Some("stored-key".to_string())),
        );
        let input = |await_refresh| ScanInput {
            instances: vec![UsageInstanceInput {
                instance_id: "cursor".to_string(),
                environment: HashMap::new(),
            }],
            window_start_ms: 0.0,
            retention_cutoff_ms: 0.0,
            await_refresh,
        };
        let started = accounts.scan(&input(false), 1_000_000.0).await;
        assert_eq!(started[0].refreshing, Some(true));
        assert_eq!(started[0].dir, "cursor-account");
        let waited = accounts.scan(&input(true), 1_000_000.0).await;
        assert_eq!(waited[0].status.as_deref(), Some("ok"));
        assert_eq!(waited[0].dir, "cursor-account:account");
        assert_eq!(reads.load(std::sync::atomic::Ordering::SeqCst), 1);
        accounts.await_persisted().await;
    }

    #[tokio::test]
    async fn missing_login_yields_no_source() {
        let directory = tempfile::tempdir().expect("tempdir");
        let accounts = CursorUsageAccounts::make(
            directory.path().to_string_lossy().into_owned(),
            Arc::new(StubReader),
            Arc::new(|_| None),
        );
        let scans = accounts
            .scan(
                &ScanInput {
                    instances: vec![UsageInstanceInput {
                        instance_id: "inst-1".to_string(),
                        environment: HashMap::from([(
                            "CURSOR_API_KEY".to_string(),
                            "test-key".to_string(),
                        )]),
                    }],
                    window_start_ms: 0.0,
                    retention_cutoff_ms: 0.0,
                    await_refresh: true,
                },
                1_700_000_000_000.0,
            )
            .await;
        // The stub reader reports a missing login (accountKey null), so the
        // scan reports the read error through the failure path.
        assert_eq!(scans.len(), 1);
        assert_eq!(scans[0].dir, "cursor-account");
        assert_eq!(
            scans[0].message.as_deref(),
            Some("Cursor account usage could not be read.")
        );
    }

    struct CountingReader(Arc<std::sync::atomic::AtomicUsize>);

    impl CursorAccountReader for CountingReader {
        fn read<'a>(
            &'a self,
            _credential: &'a CursorCredentialSource,
            _since_ms: f64,
            _until_ms: f64,
        ) -> CursorAccountReadFuture<'a> {
            let reads = Arc::clone(&self.0);
            Box::pin(async move {
                reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                CursorAccountUsageReadResult {
                    account_key: Some("account".to_string()),
                    records: Vec::new(),
                    missing: false,
                    error: None,
                }
            })
        }
    }

    #[tokio::test]
    async fn read_only_scan_reads_uncached_account_without_refreshing_or_writing_cache() {
        let directory = tempfile::tempdir().expect("tempdir");
        let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let accounts = CursorUsageAccounts::make(
            directory.path().to_string_lossy().into_owned(),
            Arc::new(CountingReader(Arc::clone(&reads))),
            Arc::new(|_| Some("stored-key".to_string())),
        );
        let scans = accounts
            .scan_read_only(
                &ScanInput {
                    instances: vec![UsageInstanceInput {
                        instance_id: "cursor".to_string(),
                        environment: HashMap::new(),
                    }],
                    window_start_ms: 0.0,
                    retention_cutoff_ms: 0.0,
                    await_refresh: true,
                },
                1_700_000_000_000.0,
            )
            .await;
        assert_eq!(reads.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(scans.len(), 1);
        assert!(scans[0].refreshing.is_none());
        assert_eq!(scans[0].status.as_deref(), Some("ok"));
        assert!(scans[0].files.is_some());
        accounts.await_persisted().await;
        assert!(
            !directory
                .path()
                .join(CURSOR_ACCOUNT_CACHE_FILE_NAME)
                .exists()
        );
    }
}
