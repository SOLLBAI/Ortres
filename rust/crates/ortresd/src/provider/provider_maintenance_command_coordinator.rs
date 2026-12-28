#![allow(dead_code)]
//! Port of `apps/server/src/provider/providerMaintenanceCommandCoordinator.ts`.
//!
//! The lock between processes is the one npm's `proper-lockfile` 4.1.2 takes, because the Node
//! server locks the same paths: a `<file>.lock` folder whose modification time its owner keeps
//! fresh.

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::future::Future;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures::future::BoxFuture;
use ortres_shared::keyed_lock::{self, KeyedLock};
use sha2::{Digest, Sha256};

const STALE_MS: i64 = 60_000;
const UPDATE: Duration = Duration::from_secs(10);
/// proper-lockfile's delay after a refresh that failed but may still work.
const UPDATE_RETRY: Duration = Duration::from_secs(1);
/// `Schedule.spaced("1 second")`.
const HELD_RETRY: Duration = Duration::from_secs(1);

/// `MachineLockError`.
#[derive(Debug)]
struct MachineLockError {
    held: bool,
    cause: io::Error,
}

impl From<io::Error> for MachineLockError {
    fn from(cause: io::Error) -> Self {
        Self { held: false, cause }
    }
}

/// Node's `os.tmpdir()`. `std::env::temp_dir()` reads other variables, and both servers must agree.
pub fn node_tmpdir(windows: bool, variable: impl Fn(&str) -> Option<String>) -> String {
    let first = |names: &[&str]| {
        names
            .iter()
            .find_map(|name| variable(name).filter(|value| !value.is_empty()))
    };
    if windows {
        let path = first(&["TEMP", "TMP"]).unwrap_or_else(|| {
            let root = first(&["SystemRoot", "windir"]).unwrap_or_default();
            format!("{root}\\temp")
        });
        match path.strip_suffix('\\') {
            Some(trimmed) if !trimmed.is_empty() && !trimmed.ends_with(':') => trimmed.to_owned(),
            _ => path,
        }
    } else {
        let path = first(&["TMPDIR", "TMP", "TEMP"]).unwrap_or_else(|| "/tmp".to_owned());
        match path.strip_suffix('/') {
            Some(trimmed) if !trimmed.is_empty() => trimmed.to_owned(),
            _ => path,
        }
    }
}

/// `lockDirectory`.
fn lock_directory() -> PathBuf {
    let variable = |name: &str| Some(std::env::var_os(name)?.to_string_lossy().into_owned());
    Path::new(&node_tmpdir(cfg!(windows), variable)).join("t3code-provider-updates")
}

/// `machineLockFile`.
pub fn machine_lock_file(lock_key: &str) -> PathBuf {
    let digest = hex::encode(Sha256::digest(lock_key.as_bytes()));
    lock_directory().join(&digest[..32])
}

/// JavaScript's `Date.getTime()`.
fn epoch_ms(time: SystemTime) -> i64 {
    let ms = |duration: Duration| i64::try_from(duration.as_millis()).unwrap_or(i64::MAX);
    match time.duration_since(UNIX_EPOCH) {
        Ok(after) => ms(after),
        Err(before) => -ms(before.duration()),
    }
}

fn now_ms() -> i64 {
    epoch_ms(SystemTime::now())
}

fn mtime_ms(path: &Path) -> io::Result<i64> {
    Ok(epoch_ms(fs::metadata(path)?.modified()?))
}

fn open_folder(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_WRITE_ATTRIBUTES: u32 = 0x100;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        options
            .access_mode(FILE_WRITE_ATTRIBUTES)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS);
    }
    #[cfg(not(windows))]
    options.read(true);
    options.open(path)
}

/// `fs.utimes(path, mtime, mtime)`.
fn set_mtime(path: &Path, ms: i64) -> io::Result<()> {
    let time = UNIX_EPOCH + Duration::from_millis(u64::try_from(ms).unwrap_or(0));
    let times = fs::FileTimes::new().set_accessed(time).set_modified(time);
    open_folder(path)?.set_times(times)
}

fn ceil_to_second(ms: i64) -> i64 {
    ms.saturating_add(999).div_euclid(1_000) * 1_000
}

fn remove_lock(path: &Path) -> io::Result<()> {
    match fs::remove_dir(path) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// A lock folder this process owns. Dropping it releases the lock.
#[derive(Debug)]
struct HeldLock {
    path: PathBuf,
    mtime: i64,
    /// The file system keeps whole seconds only.
    whole_seconds: bool,
    last_update: i64,
    /// How long the owner may go without refreshing before another process takes the lock.
    stale_ms: i64,
    /// Released, or lost to another process: the folder is no longer ours to touch.
    released: bool,
}

impl HeldLock {
    /// proper-lockfile's `acquireLock`.
    fn acquire(path: &Path, now: i64) -> Result<Self, MachineLockError> {
        Self::acquire_with_stale(path, now, STALE_MS)
    }

    fn acquire_with_stale(path: &Path, now: i64, stale_ms: i64) -> Result<Self, MachineLockError> {
        match fs::create_dir(path) {
            Ok(()) => return Self::created(path, now, stale_ms),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                let mtime = match mtime_ms(path) {
                    Ok(mtime) => Some(mtime),
                    Err(error) if error.kind() == ErrorKind::NotFound => None,
                    Err(error) => return Err(error.into()),
                };
                if mtime.is_some_and(|mtime| mtime >= now - stale_ms) {
                    return Err(MachineLockError {
                        held: true,
                        cause: error,
                    });
                }
                if mtime.is_some() {
                    remove_lock(path)?;
                }
            }
            Err(error) => return Err(error.into()),
        }
        // The folder was stale or has just gone. Whoever makes it now has the lock.
        match fs::create_dir(path) {
            Ok(()) => Self::created(path, now, stale_ms),
            Err(cause) => Err(MachineLockError {
                held: cause.kind() == ErrorKind::AlreadyExists,
                cause,
            }),
        }
    }

    /// proper-lockfile's `probe`: a time that is not on the second shows the file system's precision.
    fn created(path: &Path, now: i64, stale_ms: i64) -> Result<Self, MachineLockError> {
        let probed = set_mtime(path, ceil_to_second(now) + 5).and_then(|()| mtime_ms(path));
        match probed {
            Ok(mtime) => Ok(Self {
                path: path.to_owned(),
                mtime,
                whole_seconds: mtime % 1_000 == 0,
                last_update: now,
                stale_ms,
                released: false,
            }),
            Err(error) => {
                // The folder is empty and stays behind only if it cannot be removed either; it
                // goes stale then.
                let _ = fs::remove_dir(path);
                Err(error.into())
            }
        }
    }

    /// One round of proper-lockfile's `updateLock`: the delay before the next one, or `None` once the
    /// lock is lost.
    fn refresh(&mut self, now: i64) -> Option<Duration> {
        if self.released {
            return None;
        }
        let mtime = if self.whole_seconds {
            ceil_to_second(now)
        } else {
            now
        };
        let refreshed = mtime_ms(&self.path).and_then(|found| {
            if found != self.mtime {
                return Ok(false);
            }
            set_mtime(&self.path, mtime).map(|()| true)
        });
        match refreshed {
            Ok(true) => {
                self.mtime = mtime;
                self.last_update = now;
                Some(UPDATE)
            }
            Err(error)
                if error.kind() != ErrorKind::NotFound
                    && self.last_update + self.stale_ms >= now =>
            {
                Some(UPDATE_RETRY)
            }
            // Another process took the lock over, or removed it. `onCompromised` does nothing.
            Ok(false) | Err(_) => {
                self.released = true;
                None
            }
        }
    }
}

impl Drop for HeldLock {
    fn drop(&mut self) {
        if !self.released {
            // As in TypeScript, a failed release is ignored; the folder goes stale.
            let _ = remove_lock(&self.path);
        }
    }
}

/// The scope of `withMachineLock`: keeps the lock fresh until it is dropped.
struct MachineLock {
    lock: Arc<Mutex<Option<HeldLock>>>,
    refresh: tokio::task::JoinHandle<()>,
}

fn guard<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl MachineLock {
    fn keep_fresh(lock: HeldLock) -> Self {
        let lock = Arc::new(Mutex::new(Some(lock)));
        let refreshed = Arc::clone(&lock);
        let refresh = tokio::spawn(async move {
            let mut delay = UPDATE;
            loop {
                tokio::time::sleep(delay).await;
                let lock = Arc::clone(&refreshed);
                let round = tokio::task::spawn_blocking(move || {
                    guard(&lock)
                        .as_mut()
                        .and_then(|lock| lock.refresh(now_ms()))
                });
                match round.await {
                    Ok(Some(next)) => delay = next,
                    _ => return,
                }
            }
        });
        Self { lock, refresh }
    }
}

impl Drop for MachineLock {
    fn drop(&mut self) {
        self.refresh.abort();
        // Waits for a refresh that is under way, so it cannot touch the folder of the next owner.
        drop(guard(&self.lock).take());
    }
}

async fn acquire_machine_lock(lock_key: &str) -> Result<MachineLock, MachineLockError> {
    let file = machine_lock_file(lock_key);
    let mut path = file.clone().into_os_string();
    path.push(".lock");
    let path = PathBuf::from(path);
    loop {
        let path = path.clone();
        // If this future is dropped meanwhile, the unclaimed result releases the lock.
        let attempt = tokio::task::spawn_blocking(move || {
            fs::create_dir_all(lock_directory())?;
            HeldLock::acquire(&path, now_ms())
        });
        match attempt.await {
            Ok(Ok(lock)) => return Ok(MachineLock::keep_fresh(lock)),
            Ok(Err(error)) if error.held => tokio::time::sleep(HELD_RETRY).await,
            Ok(Err(error)) => return Err(error),
            Err(error) => return Err(io::Error::other(error).into()),
        }
    }
}

/// A proper-lockfile lock on a folder the caller names, kept fresh until dropped.
pub struct FolderLock {
    _lock: MachineLock,
}

/// Why [`lock_folder`] failed: `held` when another owner has it (`ELOCKED`).
#[derive(Debug)]
pub struct FolderLockError {
    pub held: bool,
    pub cause: io::Error,
}

/// proper-lockfile's `lock` with `realpath: false`: `folder` is the `<file>.lock` folder, and every
/// failed attempt is retried after the next of `delays`.
pub async fn lock_folder(
    folder: &Path,
    stale_ms: i64,
    delays: &[Duration],
) -> Result<FolderLock, FolderLockError> {
    let mut delays = delays.iter();
    loop {
        let path = folder.to_owned();
        // If this future is dropped meanwhile, the unclaimed result releases the lock.
        let attempt = tokio::task::spawn_blocking(move || {
            HeldLock::acquire_with_stale(&path, now_ms(), stale_ms)
        });
        let error = match attempt.await {
            Ok(Ok(lock)) => {
                return Ok(FolderLock {
                    _lock: MachineLock::keep_fresh(lock),
                });
            }
            Ok(Err(error)) => error,
            Err(error) => io::Error::other(error).into(),
        };
        let Some(delay) = delays.next() else {
            return Err(FolderLockError {
                held: error.held,
                cause: error.cause,
            });
        };
        tokio::time::sleep(*delay).await;
    }
}

/// `withMachineLock`. Other Ortres servers on this machine can run the same installation's updater;
/// one replacing its own files makes the other's spawn or capability check fail. Without a usable
/// lock directory, run anyway.
async fn with_machine_lock<T>(lock_key: &str, run: impl Future<Output = T>) -> T {
    let _lock = acquire_machine_lock(lock_key)
        .await
        .inspect_err(|error| {
            tracing::warn!(
                lock_key,
                cause = %error.cause,
                "Could not lock provider update across servers"
            );
        })
        .ok();
    run.await
}

type AlreadyRunningError<E> = Box<dyn Fn(&str) -> E + Send + Sync>;

/// `ProviderMaintenanceCommandCoordinatorShape`.
pub struct ProviderMaintenanceCommandCoordinator<E> {
    make_already_running_error: AlreadyRunningError<E>,
    running_targets: Mutex<HashSet<String>>,
    locks: KeyedLock<String>,
}

/// Runs `releaseTarget` when the command ends, fails or is cancelled.
struct RunningTarget<'a> {
    running_targets: &'a Mutex<HashSet<String>>,
    target_key: &'a str,
}

impl Drop for RunningTarget<'_> {
    fn drop(&mut self) {
        guard(self.running_targets).remove(self.target_key);
    }
}

/// `makeProviderMaintenanceCommandCoordinator`.
pub fn make_provider_maintenance_command_coordinator<E>(
    make_already_running_error: impl Fn(&str) -> E + Send + Sync + 'static,
) -> ProviderMaintenanceCommandCoordinator<E> {
    ProviderMaintenanceCommandCoordinator {
        make_already_running_error: Box::new(make_already_running_error),
        running_targets: Mutex::new(HashSet::new()),
        locks: keyed_lock::make(),
    }
}

impl<E> ProviderMaintenanceCommandCoordinator<E> {
    /// `withCommandLock`: `on_queued` runs before the wait for `lock_key`.
    pub async fn with_command_lock<A>(
        &self,
        target_key: &str,
        lock_key: &str,
        on_queued: Option<BoxFuture<'_, Result<(), E>>>,
        run: impl Future<Output = Result<A, E>>,
    ) -> Result<A, E> {
        if !guard(&self.running_targets).insert(target_key.to_owned()) {
            return Err((self.make_already_running_error)(target_key));
        }
        let _target = RunningTarget {
            running_targets: &self.running_targets,
            target_key,
        };
        if let Some(on_queued) = on_queued {
            on_queued.await?;
        }
        self.locks
            .with_lock(lock_key.to_owned(), with_machine_lock(lock_key, run))
            .await
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::process::Command;
    use std::sync::atomic::{AtomicBool, Ordering};

    use futures::FutureExt;
    use pretty_assertions::assert_eq;

    use super::*;

    const PROBE_ENV: &str = "ORTRES_TEST_PROVIDER_LOCK_PROBE";

    fn lock_path(lock_key: &str) -> PathBuf {
        let file = machine_lock_file(lock_key);
        file.with_extension("lock")
    }

    fn test_key() -> String {
        format!("test:{}", uuid::Uuid::new_v4())
    }

    /// Stands in for another server: `probe` runs this test alone in a second process.
    #[test]
    fn probe_child() {
        let Some(path) = std::env::var_os(PROBE_ENV) else {
            return;
        };
        match HeldLock::acquire(Path::new(&path), now_ms()) {
            Ok(_) => println!("<acquired>"),
            Err(error) if error.held => println!("<blocked>"),
            Err(error) => panic!("{error:?}"),
        }
    }

    fn probe(path: &Path) -> String {
        let module = module_path!().split_once("::").unwrap().1;
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "--nocapture", &format!("{module}::probe_child")])
            .env(PROBE_ENV, path)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        assert!(output.status.success(), "{stdout}");
        let (_, rest) = stdout.split_once('<').expect("a probe result");
        rest.split_once('>').unwrap().0.to_owned()
    }

    #[tokio::test]
    async fn holds_the_updates_lock_key_against_other_server_processes_while_it_runs() {
        let lock_key = test_key();
        let path = lock_path(&lock_key);
        let coordinator =
            make_provider_maintenance_command_coordinator(|_| "already running".to_owned());
        let run = async { Ok(probe(&path)) };
        let during_update = coordinator
            .with_command_lock("instance:test", &lock_key, None, run)
            .await;
        assert_eq!(during_update, Ok("blocked".to_owned()));
        assert_eq!(probe(&path), "acquired");
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn waits_for_the_other_servers_update() {
        let lock_key = test_key();
        fs::create_dir_all(lock_directory()).unwrap();
        let other = HeldLock::acquire(&lock_path(&lock_key), now_ms()).unwrap();
        let other_runs = AtomicBool::new(true);
        let update = with_machine_lock(&lock_key, async { other_runs.load(Ordering::SeqCst) });
        let finish = async {
            other_runs.store(false, Ordering::SeqCst);
            drop(other);
        };
        let (overlapped, ()) = tokio::join!(update, finish);
        assert!(!overlapped);
    }

    #[tokio::test]
    async fn refuses_a_second_command_for_a_running_target_and_frees_it_afterwards() {
        let coordinator = make_provider_maintenance_command_coordinator(|target: &str| {
            format!("{target} is already running")
        });
        let (key, other_key) = (test_key(), test_key());
        let again = || {
            let run = async { Ok("ran") };
            coordinator.with_command_lock("instance:test", &other_key, None, run)
        };
        let refused = coordinator
            .with_command_lock("instance:test", &key, None, async { Ok(again().await) })
            .await
            .unwrap();
        assert_eq!(refused, Err("instance:test is already running".to_owned()));
        assert_eq!(again().await, Ok("ran"));

        let failed: Result<(), String> = coordinator
            .with_command_lock("instance:test", &key, None, async {
                Err("update failed".to_owned())
            })
            .await;
        assert_eq!(failed, Err("update failed".to_owned()));
        assert_eq!(again().await, Ok("ran"));
    }

    #[tokio::test]
    async fn a_failed_on_queued_stops_the_command_and_frees_its_target() {
        let coordinator = make_provider_maintenance_command_coordinator(|_| "already running");
        let ran = AtomicBool::new(false);
        let result = coordinator
            .with_command_lock(
                "instance:test",
                &test_key(),
                Some(async { Err("not queued") }.boxed()),
                async {
                    ran.store(true, Ordering::SeqCst);
                    Ok(())
                },
            )
            .await;
        assert_eq!(result, Err("not queued"));
        assert!(!ran.load(Ordering::SeqCst));
        assert!(guard(&coordinator.running_targets).is_empty());
    }

    #[tokio::test]
    async fn a_cancelled_command_releases_the_machine_lock() {
        let lock_key = test_key();
        let path = lock_path(&lock_key);
        let (started, running) = tokio::sync::oneshot::channel::<()>();
        let update = with_machine_lock(&lock_key, async {
            started.send(()).unwrap();
            std::future::pending::<()>().await;
        });
        tokio::select! {
            () = update => panic!("the update never ends"),
            result = running => result.unwrap(),
        }
        assert!(!path.exists());
    }

    #[test]
    fn takes_over_only_a_stale_lock() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("update.lock");
        fs::create_dir(&path).unwrap();
        let now = 1_800_000_000_123;
        set_mtime(&path, now - STALE_MS).unwrap();
        assert!(HeldLock::acquire(&path, now).unwrap_err().held);
        set_mtime(&path, now - STALE_MS - 2_000).unwrap();
        let lock = HeldLock::acquire(&path, now).unwrap();
        // proper-lockfile's first time: the next full second and 5 ms, where the disk keeps ms.
        assert_eq!(mtime_ms(&path).unwrap(), lock.mtime);
        assert!([1_800_000_001_005, 1_800_000_001_000].contains(&lock.mtime));
        drop(lock);
        assert!(!path.exists());
    }

    #[test]
    fn a_refresh_moves_the_time_and_a_lost_lock_is_left_alone() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("update.lock");
        let now = 1_800_000_000_123;
        let mut lock = HeldLock::acquire(&path, now).unwrap();
        assert_eq!(lock.refresh(now + 10_000), Some(UPDATE));
        assert_eq!(mtime_ms(&path).unwrap(), lock.mtime);
        assert!(lock.mtime >= now + 10_000);

        // Another process took the folder over.
        set_mtime(&path, now + 90_000).unwrap();
        assert_eq!(lock.refresh(now + 20_000), None);
        drop(lock);
        assert!(path.exists());

        fs::remove_dir(&path).unwrap();
        let mut removed = HeldLock::acquire(&path, now).unwrap();
        fs::remove_dir(&path).unwrap();
        assert_eq!(removed.refresh(now + 10_000), None);
    }

    #[test]
    fn an_unusable_lock_folder_is_not_a_held_lock() {
        let folder = tempfile::tempdir().unwrap();
        let missing = folder.path().join("missing").join("update.lock");
        assert!(!HeldLock::acquire(&missing, now_ms()).unwrap_err().held);
    }

    #[test]
    fn names_the_lock_as_the_node_server_does() {
        // `createHash("sha256").update("abc").digest("hex").slice(0, 32)`
        let file = machine_lock_file("abc");
        assert_eq!(
            file.file_name().unwrap().to_str(),
            Some("ba7816bf8f01cfea414140de5dae2223")
        );
        assert!(file.parent().unwrap().ends_with("t3code-provider-updates"));
        assert_eq!(
            lock_path("abc").file_name().unwrap().to_str(),
            Some("ba7816bf8f01cfea414140de5dae2223.lock")
        );
    }

    #[test]
    fn finds_the_temporary_folder_as_node_does() {
        let tmpdir = |windows: bool, variables: &[(&str, &str)]| {
            node_tmpdir(windows, |name| {
                let found = variables.iter().find(|(key, _)| *key == name);
                found.map(|(_, value)| (*value).to_owned())
            })
        };
        assert_eq!(tmpdir(false, &[]), "/tmp");
        assert_eq!(tmpdir(false, &[("TEMP", "/c"), ("TMP", "/b/")]), "/b");
        assert_eq!(tmpdir(false, &[("TMPDIR", "/"), ("TMP", "/b")]), "/");
        assert_eq!(
            tmpdir(true, &[("TMP", "D:\\b"), ("TEMP", "D:\\a\\")]),
            "D:\\a"
        );
        assert_eq!(tmpdir(true, &[("TEMP", ""), ("TMP", "D:\\")]), "D:\\");
        assert_eq!(
            tmpdir(true, &[("windir", "C:\\Windows")]),
            "C:\\Windows\\temp"
        );
    }
}
