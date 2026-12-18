#![allow(dead_code)]
//! ChatGPT session lock, ported from
//! `apps/server/src/provider/CodexChatGptSessionLock.ts`.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// `ProviderSetupError` from `packages/contracts/src/providerSetup.ts`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderSetupError {
    pub instance_id: String,
    pub operation: String,
    pub detail: String,
}

impl ProviderSetupError {
    pub fn message(&self) -> String {
        self.detail.clone()
    }
}

/// The error channel of `withChatGptSessionLock`: the task's error or a setup error.
#[derive(Debug, Clone, PartialEq)]
pub enum WithChatGptSessionLockError<E> {
    Task(E),
    ProviderSetup(ProviderSetupError),
}

fn setup_failure(instance_id: &str) -> ProviderSetupError {
    ProviderSetupError {
        instance_id: instance_id.to_owned(),
        operation: "credential-lock".to_owned(),
        detail: "Could not lock the ChatGPT connection for an update. Try again.".to_owned(),
    }
}

struct LockGuard {
    path: PathBuf,
}

impl Drop for LockGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir(&self.path);
    }
}

fn is_stale(lock_path: &Path) -> bool {
    std::fs::metadata(lock_path)
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|modified| modified.elapsed().ok())
        .is_some_and(|age| age.as_millis() >= 120_000)
}

fn touch_lock(lock_path: &Path) -> std::io::Result<()> {
    let marker = lock_path.join("update");
    std::fs::write(&marker, b"")?;
    std::fs::remove_file(marker)
}

async fn acquire(lock_path: &Path, instance_id: &str) -> Result<LockGuard, ProviderSetupError> {
    let mut retries: u32 = 0;
    loop {
        match std::fs::create_dir(lock_path) {
            Ok(()) => {
                return Ok(LockGuard {
                    path: lock_path.to_owned(),
                });
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                if is_stale(lock_path) && std::fs::remove_dir(lock_path).is_ok() {
                    continue;
                }
                if retries >= 80 {
                    return Err(setup_failure(instance_id));
                }
                retries += 1;
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            Err(_) => return Err(setup_failure(instance_id)),
        }
    }
}

/// `withChatGptSessionLock`: keeps rotating tokens and their active profile atomic across
/// servers sharing a secret store. `directory` `None` or empty runs `task` unlocked.
pub async fn with_chat_gpt_session_lock<A, E, F>(
    directory: Option<&str>,
    key: &str,
    instance_id: &str,
    task: F,
) -> Result<A, WithChatGptSessionLockError<E>>
where
    F: Future<Output = Result<A, E>>,
{
    let Some(directory) = directory.filter(|directory| !directory.is_empty()) else {
        return task.await.map_err(WithChatGptSessionLockError::Task);
    };
    let file = Path::new(directory).join(format!("{key}.bin"));
    let mut lock_os = file.as_os_str().to_os_string();
    lock_os.push(".lock");
    let lock_path = PathBuf::from(lock_os);
    let guard = acquire(&lock_path, instance_id)
        .await
        .map_err(WithChatGptSessionLockError::ProviderSetup)?;

    let mut task = std::pin::pin!(task);
    let mut update = tokio::time::interval(Duration::from_millis(10_000));
    update.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    update.tick().await;

    let result = loop {
        tokio::select! {
            result = &mut task => {
                break result.map_err(WithChatGptSessionLockError::Task);
            }
            _ = update.tick() => {
                if !lock_path.exists() || touch_lock(&lock_path).is_err() {
                    break Err(WithChatGptSessionLockError::ProviderSetup(
                        setup_failure(instance_id),
                    ));
                }
            }
        }
    };
    drop(guard);
    result
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn probe(directory: &str) -> &'static str {
        let lock_path = Path::new(directory).join("session.bin.lock");
        match std::fs::create_dir(&lock_path) {
            Ok(()) => {
                let _ = std::fs::remove_dir(&lock_path);
                "acquired"
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => "blocked",
            Err(_) => "error",
        }
    }

    #[tokio::test]
    async fn excludes_another_process_and_releases_after_the_credential_update() {
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().to_string_lossy().into_owned();
        let for_task = path.clone();
        let blocked =
            with_chat_gpt_session_lock(Some(&path), "session", "cross-process-test", async move {
                Ok::<_, ()>(probe(&for_task))
            })
            .await
            .expect("lock");
        assert_eq!(blocked, "blocked");
        assert_eq!(probe(&path), "acquired");
    }

    #[tokio::test]
    async fn releases_the_cross_process_lease_when_the_operation_is_interrupted() {
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().to_string_lossy().into_owned();
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel::<()>();
        let for_probe = path.clone();
        let operation = tokio::spawn(async move {
            with_chat_gpt_session_lock(Some(&path), "session", "cross-process-test", async move {
                let _ = entered_tx.send(());
                std::future::pending::<Result<(), ()>>().await
            })
            .await
        });
        entered_rx.await.expect("entered");
        assert_eq!(probe(&for_probe), "blocked");
        operation.abort();
        let _ = operation.await;
        assert_eq!(probe(&for_probe), "acquired");
    }
}
