//! `UsageService`'s scan cache (`fileCache`, `sourceCache`, `coveredSince`) as `ortresd` holds it.
//!
//! Node keeps writing `usage-scan-cache-v17.json` for the requests handed back to it, so this is a
//! file of its own, `ortresd-usage-scan-cache-v17.json`. Each side only reads the other's, to
//! take over the history it saved (transcripts deleted since are only known there).

use crate::usage_scan_cache::{
    CachedFile, LEGACY_SCAN_CACHE_FILE_NAMES, SCAN_CACHE_FILE_NAME, ScanCacheFormats,
    decode_scan_cache, make_scan_cache_writer,
};
use ortres_provider::provider_cursor::server_cursor_usage_accounts::CursorUsageAccounts;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

/// The name must not start like Node's, whose cleanup removes folders by prefix.
pub const OWN_CACHE_FILE_NAME: &str = "ortresd-usage-scan-cache-v17.json";

/// `ScanCache`, `sourceCache` and `coveredSince`.
#[derive(Default)]
pub struct Saved {
    loaded: bool,
    order: Vec<String>,
    files: HashMap<String, Arc<CachedFile>>,
    /// `provider\0directory` to `{ dir, volumeId }`.
    pub sources: Map<String, Value>,
    /// `provider\0dir` to the earliest window start a complete scan read it from.
    pub covered: HashMap<String, f64>,
    pub dirty: bool,
}

impl Saved {
    pub fn get(&self, path: &str) -> Option<&Arc<CachedFile>> {
        self.files.get(path)
    }

    /// The entries in the order Node's `Map` yields them.
    pub fn entries(&self) -> impl Iterator<Item = (&str, &Arc<CachedFile>)> {
        self.order
            .iter()
            .filter_map(|path| Some((path.as_str(), self.files.get(path)?)))
    }

    /// `fileCache.set`: a known path keeps its place.
    pub fn set(&mut self, path: &str, entry: Arc<CachedFile>) {
        if self.files.insert(path.to_string(), entry).is_none() {
            self.order.push(path.to_string());
        }
        self.dirty = true;
    }

    /// Puts `members` in the order of `target`, in the places they hold now.
    pub fn reorder(&mut self, target: &[String]) {
        let members: std::collections::HashSet<&str> = target.iter().map(String::as_str).collect();
        let mut next = target.iter();
        for slot in &mut self.order {
            if members.contains(slot.as_str())
                && let Some(path) = next.next()
                && slot != path
            {
                slot.clone_from(path);
                self.dirty = true;
            }
        }
    }

    /// `cover`.
    pub fn cover(&mut self, key: &str, window_start_ms: f64) {
        if self
            .covered
            .get(key)
            .is_some_and(|since| *since <= window_start_ms)
        {
            return;
        }
        self.covered.insert(key.to_string(), window_start_ms);
        self.dirty = true;
    }

    /// `pruneScanCache` and the coverage it takes back.
    pub fn prune(&mut self, retention_cutoff_ms: f64) {
        let before = self.files.len();
        self.files
            .retain(|_, entry| entry.mtime_ms >= retention_cutoff_ms);
        if self.files.len() == before {
            return;
        }
        let files = &self.files;
        self.order.retain(|path| files.contains_key(path));
        for since in self.covered.values_mut() {
            *since = since.max(retention_cutoff_ms);
        }
        self.dirty = true;
    }
}

fn codex_state_valid(value: &Value) -> bool {
    matches!(
        crate::usage_codex::CodexScanState::decode(value),
        Some(Some(_))
    )
}

fn pi_state_valid(value: &Value) -> bool {
    value.get("sessionId").is_some_and(Value::is_string)
}

fn formats() -> ScanCacheFormats {
    [
        ("claude", None),
        ("codex", Some(codex_state_valid as fn(&Value) -> bool)),
        ("grok", None),
        ("muse", None),
        ("pi", Some(pi_state_valid as fn(&Value) -> bool)),
        ("omp", Some(pi_state_valid as fn(&Value) -> bool)),
    ]
    .into_iter()
    .map(|(provider, validate)| (provider.to_string(), validate))
    .collect()
}

fn read_document(path: &Path) -> Option<Value> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// Adds a saved document to what is held. Of two reads of one path, the later file wins
/// (`isLaterRead`). `current` is a document in this version's format.
fn take_over(saved: &mut Saved, document: &Value, current: bool) {
    let decoded = decode_scan_cache(document, &formats());
    let complete = document
        .get("files")
        .and_then(Value::as_object)
        .is_some_and(|files| files.len() == decoded.len());
    let has_files = !decoded.is_empty();
    for (path, entry) in decoded {
        // An archive replaces its original's records.
        if saved.files.contains_key(&format!("{path}.zst")) {
            continue;
        }
        let later = saved.get(&path).is_none_or(|held| {
            entry.mtime_ms > held.mtime_ms
                || (entry.mtime_ms == held.mtime_ms && entry.size > held.size)
        });
        if later {
            saved.set(&path, Arc::new(entry));
        }
    }
    let Some(sources) = document.get("sources").and_then(Value::as_object) else {
        return;
    };
    let valid = sources.values().all(|source| {
        ["dir", "volumeId"]
            .iter()
            .all(|key| source.get(key).is_some_and(Value::is_string))
    });
    let covered = match document.get("coveredSince") {
        None => Some(Vec::new()),
        Some(covered) => covered.as_object().and_then(|covered| {
            covered
                .iter()
                .map(|(key, since)| Some((key, since.as_f64()?)))
                .collect()
        }),
    };
    let (true, Some(covered)) = (valid, covered) else {
        return;
    };
    for (key, source) in sources {
        saved
            .sources
            .entry(key.clone())
            .or_insert_with(|| source.clone());
    }
    // Coverage describes the saved files, so it needs every one, in this version's format.
    if current && complete && has_files {
        for (key, since) in covered {
            saved.cover(key, since);
        }
    }
}

fn load(state_dir: &Path, saved: &mut Saved) {
    if let Some(document) = read_document(&state_dir.join(OWN_CACHE_FILE_NAME)) {
        take_over(saved, &document, true);
    }
    saved.dirty = false;
    let node =
        read_document(&state_dir.join(SCAN_CACHE_FILE_NAME)).map(|document| (document, true));
    let node = node.or_else(|| {
        LEGACY_SCAN_CACHE_FILE_NAMES
            .iter()
            .find_map(|name| read_document(&state_dir.join(name)))
            .map(|document| (document, false))
    });
    if let Some((document, current)) = node {
        take_over(saved, &document, current);
    }
}

/// One server's scan state.
#[derive(Default)]
pub struct UsageState {
    saved: Mutex<Saved>,
    /// Held by a scan that reads transcripts, so no source is read twice at once.
    pub scan: Mutex<()>,
    persisting: Mutex<()>,
    /// What a server without Node has read of Cursor's accounts.
    pub cursor: OnceLock<CursorUsageAccounts>,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl UsageState {
    /// The cache, loaded from `state_dir` the first time. Hold it only briefly.
    pub fn saved(&self, state_dir: &Path) -> MutexGuard<'_, Saved> {
        let mut saved = locked(&self.saved);
        if !saved.loaded {
            load(state_dir, &mut saved);
            saved.loaded = true;
        }
        saved
    }

    pub fn scanning(&self) -> MutexGuard<'_, ()> {
        locked(&self.scan)
    }

    /// `persistCaches`: a failed write stays due.
    pub fn persist(&self, state_dir: &Path) {
        let _writing = locked(&self.persisting);
        let (entries, tail) = {
            let mut saved = self.saved(state_dir);
            if !saved.dirty {
                return;
            }
            saved.dirty = false;
            let entries: Vec<(String, Arc<CachedFile>)> = saved
                .entries()
                .map(|(path, entry)| (path.to_string(), entry.clone()))
                .collect();
            let mut tail = Map::new();
            tail.insert("sources".into(), Value::Object(saved.sources.clone()));
            tail.insert("coveredSince".into(), json!(saved.covered));
            (entries, tail)
        };
        let contents = make_scan_cache_writer().encode_entries(
            entries
                .iter()
                .map(|(path, entry)| (path.as_str(), entry.as_ref())),
            &tail,
        );
        if ortres_shared::atomic_write::write_file_string_atomically(
            state_dir.join(OWN_CACHE_FILE_NAME),
            &contents,
        )
        .is_err()
        {
            locked(&self.saved).dirty = true;
        }
    }
}
