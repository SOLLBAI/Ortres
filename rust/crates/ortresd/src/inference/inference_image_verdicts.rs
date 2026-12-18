#![allow(dead_code)]
#![allow(clippy::type_complexity)]

//! Ported from `apps/server/src/inference/InferenceImageVerdicts.ts`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, Semaphore};

pub const MAX_REMEMBERED: usize = 500;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Verdict {
    pub supported: bool,
    #[serde(rename = "checkedAt")]
    pub checked_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InferenceModelImageSupport {
    pub supported: bool,
    pub source: String,
    pub checked_at: String,
}

pub fn decode_file(json: &str) -> Option<HashMap<String, Verdict>> {
    if json.trim().is_empty() {
        return None;
    }
    let parsed: Result<HashMap<String, Verdict>, _> = serde_json::from_str(json);
    parsed.ok()
}

pub fn key_of(address: &str, model: &str) -> String {
    serde_json::to_string(&(address, model))
        .unwrap_or_else(|_| format!("[\"{}\",\"{}\"]", address, model))
}

struct Inner {
    verdicts: IndexMap<String, Verdict>,
}

pub struct InferenceImageVerdicts {
    inner: Mutex<Inner>,
    writes: Arc<Semaphore>,
    persist: Arc<
        dyn Fn(
                IndexMap<String, Verdict>,
            ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>
            + Send
            + Sync,
    >,
}

impl InferenceImageVerdicts {
    pub fn new_with<F, Fut>(initial: IndexMap<String, Verdict>, persist: F) -> Self
    where
        F: Fn(IndexMap<String, Verdict>) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = ()> + Send + 'static,
    {
        let arc_persist = Arc::new(move |map: IndexMap<String, Verdict>| {
            let fut = persist(map);
            Box::pin(fut) as std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>
        });
        Self {
            inner: Mutex::new(Inner { verdicts: initial }),
            writes: Arc::new(Semaphore::new(1)),
            persist: arc_persist,
        }
    }

    pub async fn for_address(
        &self,
        address: &str,
    ) -> impl Fn(&str) -> Option<InferenceModelImageSupport> + '_ {
        let all = {
            let inner = self.inner.lock().await;
            inner.verdicts.clone()
        };
        let address_owned = address.to_string();
        move |model: &str| {
            let key = key_of(&address_owned, model);
            all.get(&key).map(|verdict| InferenceModelImageSupport {
                supported: verdict.supported,
                source: "checked".to_string(),
                checked_at: verdict.checked_at.clone(),
            })
        }
    }

    pub async fn record(&self, address: &str, model: &str, supported: bool) {
        let checked_at = jiff::Timestamp::now().to_string();
        let key = key_of(address, model);
        let permit = match self.writes.acquire().await {
            Ok(p) => p,
            Err(_) => return,
        };
        let _guard = permit;
        let next_map = {
            let mut inner = self.inner.lock().await;
            let mut updated = inner.verdicts.clone();
            updated.shift_remove(&key);
            updated.insert(
                key,
                Verdict {
                    supported,
                    checked_at,
                },
            );
            while updated.len() > MAX_REMEMBERED {
                if let Some(first_key) = updated.get_index(0).map(|(k, _)| k.clone()) {
                    updated.shift_remove(&first_key);
                } else {
                    break;
                }
            }
            inner.verdicts = updated.clone();
            updated
        };
        let persist = self.persist.clone();
        persist(next_map).await;
    }
}

pub fn make_with<F, Fut>(initial: IndexMap<String, Verdict>, persist: F) -> InferenceImageVerdicts
where
    F: Fn(IndexMap<String, Verdict>) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    InferenceImageVerdicts::new_with(initial, persist)
}

pub fn layer_memory() -> InferenceImageVerdicts {
    InferenceImageVerdicts::new_with(IndexMap::new(), |_| async {})
}

// Full layer reading from file using atomic write
pub fn layer_from_file(path: PathBuf) -> InferenceImageVerdicts {
    // Read existing file synchronously for initial
    let initial_map: IndexMap<String, Verdict> = {
        if let Ok(content) = std::fs::read_to_string(&path) {
            if let Some(map) = decode_file(&content) {
                let mut idx = IndexMap::new();
                for (k, v) in map {
                    idx.insert(k, v);
                }
                idx
            } else {
                IndexMap::new()
            }
        } else {
            IndexMap::new()
        }
    };

    let path_clone = path.clone();
    InferenceImageVerdicts::new_with(initial_map, move |all: IndexMap<String, Verdict>| {
        let p = path_clone.clone();
        async move {
            let obj: HashMap<String, Verdict> = all.into_iter().collect();
            if let Ok(json) = serde_json::to_string(&obj) {
                let content = format!("{}\n", json);
                let _ = ortres_shared::atomic_write::write_file_string_atomically(&p, &content);
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn max_remembered_constant() {
        assert_eq!(MAX_REMEMBERED, 500);
    }

    #[test]
    fn key_of_uses_json_stringify() {
        let key = key_of("https://example.com", "model-a");
        assert_eq!(key, r#"["https://example.com","model-a"]"#);
    }

    #[test]
    fn decode_file_valid() {
        let json = r#"{"[\"a\",\"b\"]": {"supported": true, "checkedAt": "2026-01-01T00:00:00Z"}}"#;
        let map = decode_file(json).unwrap();
        assert_eq!(map.len(), 1);
        let verdict = map.values().next().unwrap();
        assert_eq!(verdict.supported, true);
    }

    #[test]
    fn decode_file_invalid_returns_none() {
        assert!(decode_file("not json").is_none());
        assert!(decode_file("").is_none());
    }

    #[tokio::test]
    async fn for_address_returns_support() {
        let mut initial = IndexMap::new();
        initial.insert(
            key_of("https://example.com", "model-a"),
            Verdict {
                supported: true,
                checked_at: "2026-01-01T00:00:00Z".to_string(),
            },
        );
        let svc = make_with(initial, |_| async {});
        let getter = svc.for_address("https://example.com").await;
        let support = getter("model-a").unwrap();
        assert_eq!(support.supported, true);
        assert_eq!(support.source, "checked");
        assert!(getter("unknown").is_none());
    }

    #[tokio::test]
    async fn record_evicts_oldest_when_over_limit() {
        let initial = IndexMap::new();
        let svc = make_with(initial, |_| async {});
        // Insert MAX_REMEMBERED + 1
        for i in 0..=MAX_REMEMBERED {
            svc.record(&format!("https://example.com/{}", i), "model", true)
                .await;
        }
        let inner = svc.inner.lock().await;
        assert_eq!(inner.verdicts.len(), MAX_REMEMBERED);
        // Oldest (0) should be evicted
        assert!(
            !inner
                .verdicts
                .contains_key(&key_of("https://example.com/0", "model"))
        );
        assert!(inner.verdicts.contains_key(&key_of(
            &format!("https://example.com/{}", MAX_REMEMBERED),
            "model"
        )));
    }

    #[tokio::test]
    async fn record_moves_existing_to_end() {
        let mut initial = IndexMap::new();
        initial.insert(
            key_of("a", "m"),
            Verdict {
                supported: true,
                checked_at: "old".to_string(),
            },
        );
        initial.insert(
            key_of("b", "m"),
            Verdict {
                supported: true,
                checked_at: "old".to_string(),
            },
        );
        let svc = make_with(initial, |_| async {});
        svc.record("a", "m", false).await;
        let inner = svc.inner.lock().await;
        let keys: Vec<&String> = inner.verdicts.keys().collect();
        // After delete and set, "a" should be last
        assert_eq!(keys.last().unwrap().as_str(), &key_of("a", "m"));
    }
}
