//! The public star counts of the catalog's repositories, which
//! `.github/workflows/marketplace-stats.yml` writes once a day. The request names nothing of this
//! server or its user.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use futures::StreamExt;
use futures::future::BoxFuture;
use serde_json::{Map, Value, json};

const URL: &str = "https://raw.githubusercontent.com/SOLLBAI/Ortres/marketplace-stats/stats.json";
const MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);
const RETRY_AFTER: Duration = Duration::from_secs(60 * 60);
const TIMEOUT: Duration = Duration::from_secs(20);
const MAX_BYTES: usize = 1024 * 1024;

/// Downloads the file; `None` for anything but a complete successful response.
pub type FetchStats = Arc<dyn Fn() -> BoxFuture<'static, Option<Vec<u8>>> + Send + Sync>;

pub fn fetch() -> FetchStats {
    Arc::new(|| {
        Box::pin(async {
            tokio::time::timeout(TIMEOUT, download())
                .await
                .ok()
                .flatten()
        })
    })
}

async fn download() -> Option<Vec<u8>> {
    let client = crate::acp_registry_catalog::client()?;
    let response = client.get(URL).send().await.ok()?;
    if !response.status().is_success() {
        return None;
    }
    let mut chunks = response.bytes_stream();
    let mut body = Vec::new();
    while let Some(chunk) = chunks.next().await {
        body.extend_from_slice(&chunk.ok()?);
        if body.len() > MAX_BYTES {
            return None;
        }
    }
    Some(body)
}

/// The counts of each item, or `None` for a file of another shape.
fn decode(bytes: &[u8]) -> Option<Map<String, Value>> {
    let file: Value = serde_json::from_slice(bytes).ok()?;
    if file["version"] != 1 {
        return None;
    }
    let items = (file["items"].as_object()?.iter())
        .map(|(id, item)| {
            let counts = json!({
                "stars": item["stars"].as_u64(),
                "newStars": item["newStars"].as_u64(),
                "addedAt": item["addedAt"].as_str(),
            });
            (id.clone(), counts)
        })
        .collect();
    Some(items)
}

pub fn file_in(data_directory: &str) -> PathBuf {
    Path::new(data_directory).join("caches/marketplace-stats.json")
}

/// Puts the last downloaded counts into `items`. Without a file they stay as they are.
pub fn add_to(items: &mut [Value], file: &Path) {
    let Some(stats) = std::fs::read(file).ok().and_then(|bytes| decode(&bytes)) else {
        return;
    };
    for item in items {
        if let Some(counts) = item["id"].as_str().and_then(|id| stats.get(id)) {
            item["stats"] = counts.clone();
        }
    }
}

/// When the next download may start.
#[derive(Default)]
pub struct Refresh {
    tried: tokio::sync::Mutex<Option<SystemTime>>,
}

impl Refresh {
    /// Downloads the file when the last one is a day old. Answers whether there is a new one.
    pub async fn run(&self, file: PathBuf, fetch: FetchStats, now: SystemTime) -> bool {
        let Ok(mut tried) = self.tried.try_lock() else {
            return false;
        };
        let within = |at: Option<SystemTime>, span: Duration| {
            at.and_then(|at| now.duration_since(at).ok())
                .is_some_and(|age| age < span)
        };
        let kept = file.clone();
        let written = tokio::task::spawn_blocking(move || std::fs::metadata(kept)?.modified());
        let written = written.await.ok().and_then(Result::ok);
        if within(written, MAX_AGE) || within(*tried, RETRY_AFTER) {
            return false;
        }
        *tried = Some(now);
        let Some(bytes) = fetch().await.filter(|bytes| decode(bytes).is_some()) else {
            return false;
        };
        let saved = tokio::task::spawn_blocking(move || {
            if let Some(directory) = file.parent() {
                std::fs::create_dir_all(directory)?;
            }
            let temporary = file.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
            let saved =
                std::fs::write(&temporary, bytes).and_then(|()| std::fs::rename(&temporary, &file));
            if saved.is_err() {
                let _ = std::fs::remove_file(&temporary);
            }
            saved
        });
        matches!(saved.await, Ok(Ok(())))
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use pretty_assertions::assert_eq;

    use super::*;

    const FILE: &str = r#"{"version":1,"updatedAt":"2027-01-01","items":{"mcp:a":{"stars":12,"newStars":null,"addedAt":"2027-01-01","more":1}}}"#;

    fn counting(answer: Option<&'static str>) -> (FetchStats, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&calls);
        let fetch: FetchStats = Arc::new(move || {
            counted.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move { answer.map(|text| text.as_bytes().to_vec()) })
        });
        (fetch, calls)
    }

    #[tokio::test]
    async fn downloads_once_a_day_and_keeps_the_last_file() {
        let directory = tempfile::tempdir().unwrap();
        let file = file_in(directory.path().to_str().unwrap());
        let mut items = [json!({ "id": "mcp:a" }), json!({ "id": "mcp:b" })];
        add_to(&mut items, &file);
        assert_eq!(items[0], json!({ "id": "mcp:a" }));

        let refresh = Refresh::default();
        let (fetch, calls) = counting(Some(FILE));
        let now = SystemTime::now();
        assert!(refresh.run(file.clone(), fetch.clone(), now).await);
        let later = now + RETRY_AFTER * 2;
        assert!(!refresh.run(file.clone(), fetch, later).await);
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Offline a day later: the last file stays.
        let (offline, calls) = counting(None);
        let tomorrow = now + MAX_AGE * 2;
        assert!(!refresh.run(file.clone(), offline.clone(), tomorrow).await);
        assert!(!refresh.run(file.clone(), offline, tomorrow).await);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        add_to(&mut items, &file);
        let counts = json!({ "stars": 12, "newStars": null, "addedAt": "2027-01-01" });
        assert_eq!(items[0], json!({ "id": "mcp:a", "stats": counts }));
        assert_eq!(items[1], json!({ "id": "mcp:b" }));
    }

    #[tokio::test]
    async fn refuses_a_file_it_cannot_read() {
        let directory = tempfile::tempdir().unwrap();
        let file = file_in(directory.path().to_str().unwrap());
        let (fetch, _) = counting(Some("<html>"));
        let refresh = Refresh::default();
        assert!(!refresh.run(file.clone(), fetch, SystemTime::now()).await);
        assert!(!file.exists());
    }
}
