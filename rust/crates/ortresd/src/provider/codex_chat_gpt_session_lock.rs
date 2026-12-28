#![allow(dead_code)]
//! ChatGPT session lock, ported from
//! `apps/server/src/provider/CodexChatGptSessionLock.ts`.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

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
    /// The time this process gave the lock. Another one means that another process took the lock,
    /// as it may once this process stood still for longer than a lock lives.
    given: Option<SystemTime>,
}

impl LockGuard {
    fn of(path: &Path) -> Self {
        Self {
            path: path.to_owned(),
            given: modified(path),
        }
    }

    fn is_held(&self) -> bool {
        self.given.is_some() && modified(&self.path) == self.given
    }

    /// Whether the lock is still held, and then for another while.
    fn renew(&mut self) -> bool {
        if !self.is_held() || set_lock_time(&self.path, SystemTime::now()).is_err() {
            return false;
        }
        self.given = modified(&self.path);
        true
    }
}

impl Drop for LockGuard {
    fn drop(&mut self) {
        if self.is_held() {
            let _ = std::fs::remove_dir(&self.path);
        }
    }
}

fn modified(lock_path: &Path) -> Option<SystemTime> {
    std::fs::metadata(lock_path).ok()?.modified().ok()
}

fn is_stale(lock_path: &Path) -> bool {
    modified(lock_path)
        .and_then(|modified| modified.elapsed().ok())
        .is_some_and(|age| age.as_millis() >= 120_000)
}

/// `utimes`. A file written into the lock and removed again would also give it a new time, but one
/// that a crash leaves there keeps every process from ever removing the lock.
pub(crate) fn set_lock_time(lock_path: &Path, time: SystemTime) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    #[cfg(not(windows))]
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        const FILE_WRITE_ATTRIBUTES: u32 = 0x100;
        /// Without it Windows opens no directory.
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        options
            .access_mode(FILE_WRITE_ATTRIBUTES)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS);
    }
    options.open(lock_path)?.set_modified(time)
}

async fn acquire(lock_path: &Path, instance_id: &str) -> Result<LockGuard, ProviderSetupError> {
    let mut retries: u32 = 0;
    loop {
        match std::fs::create_dir(lock_path) {
            Ok(()) => {
                return Ok(LockGuard::of(lock_path));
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
    let mut guard = acquire(&lock_path, instance_id)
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
                if !guard.renew() {
                    // To its end first, as in Node: it may hold a refresh token that replaced the
                    // saved one.
                    let _ = task.as_mut().await;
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

    #[test]
    fn a_renewed_lock_stays_empty_so_that_others_can_remove_it() {
        let directory = tempfile::tempdir().expect("tempdir");
        let lock_path = directory.path().join("session.bin.lock");
        std::fs::create_dir(&lock_path).expect("lock");
        let mut guard = LockGuard::of(&lock_path);
        let made = modified(&lock_path).expect("time");
        // Longer apart than any file system's clock.
        std::thread::sleep(Duration::from_millis(50));
        assert!(guard.renew());
        assert!(modified(&lock_path).expect("time") > made);
        assert_eq!(std::fs::read_dir(&lock_path).expect("read").count(), 0);
        drop(guard);
        assert!(!lock_path.exists());
    }

    #[test]
    fn a_lock_that_another_process_took_is_left_to_it() {
        let directory = tempfile::tempdir().expect("tempdir");
        let lock_path = directory.path().join("session.bin.lock");
        std::fs::create_dir(&lock_path).expect("lock");
        let mut guard = LockGuard::of(&lock_path);
        std::thread::sleep(Duration::from_millis(50));
        std::fs::remove_dir(&lock_path).expect("taken");
        std::fs::create_dir(&lock_path).expect("lock");
        assert!(!guard.renew());
        drop(guard);
        assert!(lock_path.exists());
    }

    #[tokio::test(start_paused = true)]
    async fn an_update_that_lost_its_lock_still_ends() {
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().to_string_lossy().into_owned();
        let lock_path = directory.path().join("session.bin.lock");
        let mut saved = false;
        let update = async {
            std::fs::remove_dir(&lock_path).expect("taken");
            tokio::time::sleep(Duration::from_secs(15)).await;
            saved = true;
            Ok::<_, ()>(())
        };
        let result = with_chat_gpt_session_lock(Some(&path), "session", "lost", update).await;
        assert!(matches!(
            result,
            Err(WithChatGptSessionLockError::ProviderSetup(error))
                if error.operation == "credential-lock"
        ));
        assert!(saved);
    }
}
