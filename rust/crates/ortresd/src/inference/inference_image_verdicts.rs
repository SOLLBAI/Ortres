#![allow(dead_code)]

//! `apps/server/src/inference/InferenceImageVerdicts.ts`: what image checks found, by server
//! address and model, kept across restarts in `inference-image-checks.json`.

use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use ortres_shared::atomic_write::write_file_string_atomically;
use serde_json::{Map, Value};

pub const MAX_REMEMBERED: usize = 500;

const CACHE_FILE_NAME: &str = "inference-image-checks.json";

type PersistFn = Arc<dyn Fn(&[(String, Verdict)]) + Send + Sync>;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Verdict {
    supported: bool,
    checked_at: String,
}

/// `InferenceImageVerdicts` service. `for_address` snapshots the verdicts when called, like
/// `Ref.get` in the TypeScript service.
#[derive(Clone)]
pub struct InferenceImageVerdicts {
    verdicts: Arc<Mutex<Vec<(String, Verdict)>>>,
    writes: Arc<Mutex<()>>,
    persist: PersistFn,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// `JSON.stringify([address, model])`.
fn key_of(address: &str, model: &str) -> String {
    Value::Array(vec![
        Value::String(address.to_owned()),
        Value::String(model.to_owned()),
    ])
    .to_string()
}

/// `decodeFile`: a JSON object whose values are `{ supported, checkedAt }`.
fn decode_file(contents: &str) -> Option<Vec<(String, Verdict)>> {
    let value: Value = serde_json::from_str(contents).ok()?;
    let object = value.as_object()?;
    let mut verdicts = Vec::with_capacity(object.len());
    for (key, entry) in object {
        let entry = entry.as_object()?;
        let supported = entry.get("supported")?.as_bool()?;
        let checked_at = entry.get("checkedAt")?.as_str()?.to_owned();
        verdicts.push((
            key.clone(),
            Verdict {
                supported,
                checked_at,
            },
        ));
    }
    Some(verdicts)
}

fn encode_verdicts(all: &[(String, Verdict)]) -> String {
    let mut object = Map::new();
    for (key, verdict) in all {
        let mut entry = Map::new();
        entry.insert("supported".to_owned(), Value::Bool(verdict.supported));
        entry.insert(
            "checkedAt".to_owned(),
            Value::String(verdict.checked_at.clone()),
        );
        object.insert(key.clone(), Value::Object(entry));
    }
    format!("{}\n", Value::Object(object))
}

fn now_iso() -> String {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| crate::iso::format(duration.as_millis() as f64))
        .unwrap_or_default()
}

fn make_with(initial: Vec<(String, Verdict)>, persist: PersistFn) -> InferenceImageVerdicts {
    InferenceImageVerdicts {
        verdicts: Arc::new(Mutex::new(initial)),
        writes: Arc::new(Mutex::new(())),
        persist,
    }
}

impl InferenceImageVerdicts {
    /// Verdicts for the models at `address`, read at the time of the call.
    pub fn for_address(
        &self,
        address: &str,
    ) -> impl Fn(&str) -> Option<Value> + Send + Sync + 'static {
        let all = lock(&self.verdicts).clone();
        let address = address.to_owned();
        move |model: &str| {
            let key = key_of(&address, model);
            let (_, verdict) = all.iter().find(|(candidate, _)| *candidate == key)?;
            let mut support = Map::new();
            support.insert("supported".to_owned(), Value::Bool(verdict.supported));
            support.insert("source".to_owned(), Value::String("checked".to_owned()));
            support.insert(
                "checkedAt".to_owned(),
                Value::String(verdict.checked_at.clone()),
            );
            Some(Value::Object(support))
        }
    }

    pub fn record(&self, address: &str, model: &str, supported: bool) {
        let _writing = lock(&self.writes);
        let key = key_of(address, model);
        let snapshot = {
            let mut verdicts = lock(&self.verdicts);
            if let Some(position) = verdicts.iter().position(|(candidate, _)| *candidate == key) {
                verdicts.remove(position);
            }
            verdicts.push((
                key,
                Verdict {
                    supported,
                    checked_at: now_iso(),
                },
            ));
            while verdicts.len() > MAX_REMEMBERED {
                verdicts.remove(0);
            }
            verdicts.clone()
        };
        (self.persist)(&snapshot);
    }
}

/// The verdict cache at `provider_status_cache_dir`; reads `inference-image-checks.json` when it
/// decodes, and writes the whole map through `writeFileStringAtomically` after each record.
/// A lost write only means the model is checked again after a restart.
pub fn layer(provider_status_cache_dir: &Path) -> InferenceImageVerdicts {
    let file_path = provider_status_cache_dir.join(CACHE_FILE_NAME);
    let initial = std::fs::read_to_string(&file_path)
        .ok()
        .and_then(|contents| decode_file(&contents))
        .unwrap_or_default();
    let persist_path = file_path;
    let persist = Arc::new(move |all: &[(String, Verdict)]| {
        let contents = encode_verdicts(all);
        let _ = write_file_string_atomically(&persist_path, &contents);
    });
    make_with(initial, persist)
}

/// Keeps verdicts in memory only.
pub fn layer_memory() -> InferenceImageVerdicts {
    make_with(Vec::new(), Arc::new(|_| {}))
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error + Send + Sync>>;

    #[test]
    fn keys_like_json_stringify_and_decodes_stored_verdicts() -> TestResult {
        assert_eq!(MAX_REMEMBERED, 500);
        assert_eq!(
            key_of("http://127.0.0.1:8080", "llava"),
            r#"["http://127.0.0.1:8080","llava"]"#
        );
        assert_eq!(
            decode_file(r#"{"k":{"supported":true,"checkedAt":"2026-01-01T00:00:00.000Z"}}"#),
            Some(vec![(
                "k".to_owned(),
                Verdict {
                    supported: true,
                    checked_at: "2026-01-01T00:00:00.000Z".to_owned()
                }
            )])
        );
        assert_eq!(decode_file("not json"), None);
        assert_eq!(decode_file("[]"), None);
        assert_eq!(
            decode_file(r#"{"k":{"supported":"yes","checkedAt":"t"}}"#),
            None
        );
        assert_eq!(decode_file(r#"{"k":{"supported":true}}"#), None);
        Ok(())
    }

    #[test]
    fn memory_layer_records_and_looks_up_verdicts() {
        let store = layer_memory();
        store.record("http://a", "vision", true);
        let lookup = store.for_address("http://a");
        let Some(support) = lookup("vision") else {
            assert!(store.for_address("http://a")("vision").is_some());
            return;
        };
        assert_eq!(support["supported"], json!(true));
        assert_eq!(support["source"], json!("checked"));
        assert!(
            support
                .get("checkedAt")
                .and_then(Value::as_str)
                .is_some_and(|text| !text.is_empty())
        );
        assert!(lookup("other").is_none());
        assert!(store.for_address("http://b")("vision").is_none());
    }

    #[test]
    fn for_address_uses_the_verdicts_at_call_time() {
        let store = layer_memory();
        store.record("http://a", "vision", false);
        let before = store.for_address("http://a");
        store.record("http://a", "vision", true);
        let after = store.for_address("http://a");
        assert_eq!(
            before("vision").map(|value| value["supported"].clone()),
            Some(json!(false))
        );
        assert_eq!(
            after("vision").map(|value| value["supported"].clone()),
            Some(json!(true))
        );
    }

    #[test]
    fn evicts_the_oldest_key_and_moves_a_rewritten_key_to_the_end() {
        let persisted: Arc<Mutex<Vec<Vec<String>>>> = Arc::new(Mutex::new(Vec::new()));
        let persisted_for_persist = Arc::clone(&persisted);
        let store = make_with(
            Vec::new(),
            Arc::new(move |all| {
                let keys = all.iter().map(|(key, _)| key.clone()).collect::<Vec<_>>();
                let mut recorded = match persisted_for_persist.lock() {
                    Ok(recorded) => recorded,
                    Err(poisoned) => poisoned.into_inner(),
                };
                recorded.push(keys);
            }),
        );
        for index in 0..=MAX_REMEMBERED {
            store.record("addr", &format!("model-{index}"), true);
        }
        let last_keys = {
            let recorded = match persisted.lock() {
                Ok(recorded) => recorded,
                Err(poisoned) => poisoned.into_inner(),
            };
            recorded.last().cloned().unwrap_or_default()
        };
        assert_eq!(last_keys.len(), MAX_REMEMBERED);
        assert_eq!(
            last_keys.first().map(String::as_str),
            Some(r#"["addr","model-1"]"#)
        );
        assert_eq!(
            last_keys.last().map(String::as_str),
            Some(r#"["addr","model-500"]"#)
        );
        store.record("addr", "model-1", true);
        let reordered = {
            let recorded = match persisted.lock() {
                Ok(recorded) => recorded,
                Err(poisoned) => poisoned.into_inner(),
            };
            recorded.last().cloned().unwrap_or_default()
        };
        assert_eq!(
            reordered.last().map(String::as_str),
            Some(r#"["addr","model-1"]"#)
        );
        assert_eq!(reordered.len(), MAX_REMEMBERED);
    }

    #[test]
    fn layer_persists_and_reloads_verdicts() -> TestResult {
        let directory = tempfile::tempdir()?;
        let store = layer(directory.path());
        store.record("http://a", "vision", true);
        store.record("http://a", "text", false);
        let file_path = directory.path().join(CACHE_FILE_NAME);
        let contents = std::fs::read_to_string(&file_path)?;
        assert!(contents.ends_with('\n'));
        let decoded: Value = serde_json::from_str(&contents)?;
        assert_eq!(
            decoded,
            json!({
                r#"["http://a","vision"]"#: {
                    "supported": true,
                    "checkedAt": decoded[r#"["http://a","vision"]"#]["checkedAt"].clone()
                },
                r#"["http://a","text"]"#: {
                    "supported": false,
                    "checkedAt": decoded[r#"["http://a","text"]"#]["checkedAt"].clone()
                }
            })
        );
        let reloaded = layer(directory.path());
        assert_eq!(
            reloaded.for_address("http://a")("vision").map(|value| value["supported"].clone()),
            Some(json!(true))
        );
        assert_eq!(
            reloaded.for_address("http://a")("text").map(|value| value["supported"].clone()),
            Some(json!(false))
        );

        std::fs::write(&file_path, "not a verdict map")?;
        let invalid = layer(directory.path());
        assert!(invalid.for_address("http://a")("vision").is_none());
        Ok(())
    }

    #[test]
    fn a_failed_persist_keeps_the_memory_verdict() -> TestResult {
        let directory = tempfile::tempdir()?;
        let blocking_file = directory.path().join("not-a-directory");
        std::fs::write(&blocking_file, "x")?;
        let store = layer(&blocking_file);
        store.record("http://a", "vision", true);
        assert_eq!(
            store.for_address("http://a")("vision").map(|value| value["supported"].clone()),
            Some(json!(true))
        );
        Ok(())
    }
}
