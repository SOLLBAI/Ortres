#![allow(dead_code)]

//! Port of `apps/server/src/watchDirectoryReplacements.ts` (192 lines).
//! Effect `Stream`/`Deferred`/`Queue` become `futures::Stream` plus tokio
//! channels: the sliding queue of capacity 1 is a `watch` counter (only the
//! latest count matters), deferred-ready is a `watch<bool>`, and a stream
//! that must restart is a factory closure stored in an `Arc<Mutex<..>>`,
//! because a consumed `BoxStream` cannot be re-run the way an Effect
//! `Stream` value can. The identity probe and the missing-observation effect
//! are injected closures, matching how the TS tests substitute
//! `FileSystem.stat` and `consumeMissingObservation`.

use futures::StreamExt;
use futures::stream::{self, BoxStream};
use notify::{RecursiveMode, Watcher};
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, watch};

/// `Stream.tick("1 second")` between identity probes for a linked path.
const PROBE_INTERVAL: Duration = Duration::from_secs(1);

/// `PlatformError.systemError({ _tag: "Unknown", module: "FileSystem",
/// method: "watch", pathOrDescriptor: directory, cause })`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchError {
    pub module: &'static str,
    pub method: &'static str,
    pub path: PathBuf,
    pub cause: String,
}

impl std::fmt::Display for WatchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} failed for {}: {}",
            self.method,
            self.path.display(),
            self.cause
        )
    }
}

impl std::error::Error for WatchError {}

/// `watchError` in `watchDirectoryEntry`.
fn watch_error(directory: &Path, cause: impl std::fmt::Display) -> WatchError {
    WatchError {
        module: "FileSystem",
        method: "watch",
        path: directory.to_path_buf(),
        cause: cause.to_string(),
    }
}

/// A child-stream factory that can be restarted and cloned into nested watches.
type Maker = Arc<Mutex<Box<dyn FnMut() -> BoxStream<'static, Result<(), WatchError>> + Send>>>;

/// A parent-stream factory: receives `ready`, returns replacement events.
type ParentMaker =
    Arc<dyn Fn(watch::Sender<bool>) -> BoxStream<'static, Result<(), WatchError>> + Send + Sync>;

/// A shared `() -> Option<String>` identity probe.
type SharedProbe = Arc<Mutex<Box<dyn FnMut() -> Option<String> + Send>>>;

fn maker<F>(factory: F) -> Maker
where
    F: FnMut() -> BoxStream<'static, Result<(), WatchError>> + Send + 'static,
{
    Arc::new(Mutex::new(Box::new(factory)))
}

fn call(factory: &Maker) -> BoxStream<'static, Result<(), WatchError>> {
    let mut factory = match factory.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    factory()
}

/// Buffer parent events before opening the child watch so a replacement
/// cannot strand it (`watchDirectoryReplacements`). Failed parent items are
/// ignored (`Stream.ignoreCause`), `ready` always fires when the parent
/// ends (`Stream.ensuring`), events wait in a sliding buffer of capacity 1,
/// the child opens only after the parent is ready, and every later event
/// restarts the child. A child that ends waits for the next replacement.
pub fn watch_directory_replacements<P, C>(
    watch_parent: P,
    watch_child: C,
) -> BoxStream<'static, Result<(), WatchError>>
where
    P: FnOnce(watch::Sender<bool>) -> BoxStream<'static, Result<(), WatchError>> + Send + 'static,
    C: FnMut() -> BoxStream<'static, Result<(), WatchError>> + Send + 'static,
{
    replacements(watch_parent, maker(watch_child))
}

/// Stops a task with the stream or service that owns it.
pub struct AbortOnDrop(pub tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn replacements<P>(
    watch_parent: P,
    watch_child: Maker,
) -> BoxStream<'static, Result<(), WatchError>>
where
    P: FnOnce(watch::Sender<bool>) -> BoxStream<'static, Result<(), WatchError>> + Send + 'static,
{
    let (ready_tx, ready_rx) = watch::channel(false);
    let (count_tx, count_rx) = watch::channel(0_u64);
    let parent = tokio::spawn(async move {
        let mut parent = watch_parent(ready_tx.clone());
        while let Some(item) = parent.next().await {
            if item.is_ok() {
                count_tx.send_modify(|c| *c = c.saturating_add(1));
            }
            // Stream.ignoreCause({ log: true }): failures dropped.
        }
        ready_tx.send_replace(true);
    });

    struct State {
        _parent: AbortOnDrop,
        ready_rx: watch::Receiver<bool>,
        count_rx: watch::Receiver<u64>,
        child: Option<BoxStream<'static, Result<(), WatchError>>>,
        maker: Maker,
        seen: u64,
        ready: bool,
        await_restart: bool,
        parent_done: bool,
    }

    let initial = State {
        _parent: AbortOnDrop(parent),
        ready_rx,
        count_rx,
        child: None,
        maker: watch_child,
        seen: 0,
        ready: false,
        await_restart: false,
        parent_done: false,
    };
    stream::unfold(initial, |mut state| async move {
        loop {
            if state.child.is_none() {
                if !state.ready {
                    match state.ready_rx.wait_for(|v| *v).await { Ok(_) => state.ready = true, Err(_) => return None }
                }
                if state.await_restart {
                    match state.count_rx.changed().await { Ok(()) => {}, Err(_) => return None }
                }
                state.seen = *state.count_rx.borrow();
                state.child = Some(call(&state.maker));
                state.await_restart = false;
            }
            let mut child = match state.child.take() { Some(c) => c, None => continue };
            tokio::select! {
                biased;
                changed = state.count_rx.changed(), if !state.parent_done => {
                    match changed {
                        Ok(()) => { drop(child); state.seen = *state.count_rx.borrow(); state.child = Some(call(&state.maker)); continue; }
                        Err(_) => { state.child = Some(child); state.parent_done = true; continue; }
                    }
                }
                item = child.next() => {
                    match item {
                        Some(v) => { state.child = Some(child); return Some((v, state)); }
                        None => {
                            if state.parent_done { return None; }
                            state.await_restart = true;
                            continue;
                        }
                    }
                }
            }
        }
    })
    .boxed()
}

fn replacements_from_parent(
    parent: ParentMaker,
    watch_child: Maker,
) -> BoxStream<'static, Result<(), WatchError>> {
    replacements(move |ready| parent(ready), watch_child)
}

/// A registered OS watch and the events it reports. Dropping it closes the watch.
struct OpenWatch {
    received: mpsc::Receiver<Result<(), notify::Error>>,
    _watcher: notify::RecommendedWatcher,
}

/// Watch `directory`, reporting only events that name `name` (or name nothing) when one is given.
fn open_watch(directory: &Path, name: Option<OsString>) -> Result<OpenWatch, notify::Error> {
    // A full queue already holds an event, so a further one adds nothing.
    let (events, received) = mpsc::channel(16);
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        let item = match event {
            // Node does not report opens and reads. Our own reads would otherwise retrigger us.
            Ok(event) if event.kind.is_access() => return,
            Ok(event) => {
                let matches = name.as_ref().is_none_or(|name| {
                    event.paths.is_empty()
                        || event
                            .paths
                            .iter()
                            .any(|path| path.file_name() == Some(name.as_os_str()))
                });
                if !matches {
                    return;
                }
                Ok(())
            }
            Err(error) => Err(error),
        };
        let _ = events.try_send(item);
    })?;
    watcher.watch(directory, RecursiveMode::NonRecursive)?;
    Ok(OpenWatch {
        received,
        _watcher: watcher,
    })
}

/// `watchDirectoryEntry`: watch the parent directory of `path`, emitting
/// `()` only when an event names the entry (or names nothing). `ready`
/// fires once the OS watch is registered; a watcher error becomes the
/// `watchError` system error and ends the stream.
pub fn watch_directory_entry(
    path: &Path,
    ready: watch::Sender<bool>,
) -> BoxStream<'static, Result<(), WatchError>> {
    let directory = path
        .parent()
        .map_or_else(|| path.to_path_buf(), Path::to_path_buf);
    let name = path.file_name().map(OsString::from);
    match open_watch(&directory, name) {
        Ok(open) => {
            ready.send_replace(true);
            stream::unfold(Some(open), move |open| {
                let directory = directory.clone();
                async move {
                    let mut open = open?;
                    match open.received.recv().await? {
                        Ok(()) => Some((Ok(()), Some(open))),
                        Err(error) => Some((Err(watch_error(&directory, error)), None)),
                    }
                }
            })
            .boxed()
        }
        Err(error) => {
            let error = watch_error(&directory, error);
            stream::once(async move { Err(error) }).boxed()
        }
    }
}

/// The `watchDirectory` child stream its callers build: `()` once the watch is registered, then
/// `()` per event. A watch that cannot be registered or fails ends the stream, quietly when the
/// directory is missing.
pub fn watch_directory_contents(directory: &Path) -> BoxStream<'static, Result<(), WatchError>> {
    let report = |directory: &Path, error: &notify::Error| {
        let missing = match &error.kind {
            notify::ErrorKind::PathNotFound => true,
            notify::ErrorKind::Io(error) => error.kind() == std::io::ErrorKind::NotFound,
            _ => false,
        };
        if !missing {
            tracing::warn!(path = %directory.display(), %error, "directory watch failed");
        }
    };
    let open = open_watch(directory, None)
        .inspect_err(|error| report(directory, error))
        .ok();
    let directory = directory.to_path_buf();
    let events = stream::unfold(open, move |open| {
        let directory = directory.clone();
        async move {
            let mut open = open?;
            match open.received.recv().await? {
                Ok(()) => Some((Ok(()), Some(open))),
                Err(error) => {
                    report(&directory, &error);
                    None
                }
            }
        }
    });
    stream::once(async { Ok(()) }).chain(events).boxed()
}

fn entry_parent(path: &Path) -> ParentMaker {
    let path = path.to_path_buf();
    Arc::new(move |ready| watch_directory_entry(&path, ready))
}

/// `realPath`: `NodeFS.realpath.native`; `None` where TS `Effect.option` is `None`.
fn real_path(entry: &Path) -> Option<PathBuf> {
    std::fs::canonicalize(entry).ok()
}

/// `resolveLinkedPath`: real path of `entry`, or for a dangling link the
/// target joined onto the real parent of where it should appear, falling
/// back to `entry` / the joined path on failure.
fn resolve_linked_path(entry: &Path, link: &Path) -> PathBuf {
    if let Some(r) = real_path(entry) {
        return r;
    }
    // A dangling link needs a watch on the directory where its target should appear.
    let raw_target = if link.is_absolute() {
        link.to_path_buf()
    } else {
        entry
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default()
            .join(link)
    };
    let Some(parent_dir) = raw_target.parent().map(Path::to_path_buf) else {
        return entry.to_path_buf();
    };
    let Some(parent) = real_path(&parent_dir) else {
        return entry.to_path_buf();
    };
    let Some(base) = raw_target.file_name() else {
        return entry.to_path_buf();
    };
    let unresolved = parent.join(base);
    ortres_shared::symlink::resolve_symlink_target(&unresolved).unwrap_or(unresolved)
}

/// `${dev}:${ino}:${birthtime}` identity, or `None` on stat failure.
pub fn identity_of(entry: &Path) -> Option<String> {
    let metadata = std::fs::metadata(entry).ok()?;
    metadata_identity(entry, &metadata)
}

#[cfg(unix)]
fn metadata_identity(_entry: &Path, metadata: &std::fs::Metadata) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    let birthtime = metadata.created().ok().and_then(|t| {
        t.duration_since(std::time::UNIX_EPOCH)
            .ok()
            .map(|d| d.as_millis().to_string())
    });
    Some(format!(
        "{}:{}:{}",
        metadata.dev(),
        metadata.ino(),
        birthtime.as_deref().unwrap_or("undefined")
    ))
}

#[cfg(windows)]
fn metadata_identity(entry: &Path, metadata: &std::fs::Metadata) -> Option<String> {
    let handle = winapi_util::Handle::from_path_any(entry).ok()?;
    let information = winapi_util::file::information(&handle).ok()?;
    let birthtime = metadata.created().ok().and_then(|t| {
        t.duration_since(std::time::UNIX_EPOCH)
            .ok()
            .map(|d| d.as_millis().to_string())
    });
    Some(format!(
        "{}:{}:{}",
        information.volume_serial_number(),
        information.file_index(),
        birthtime.as_deref().unwrap_or("undefined")
    ))
}

#[cfg(not(any(unix, windows)))]
fn metadata_identity(_entry: &Path, _metadata: &std::fs::Metadata) -> Option<String> {
    Some("undefined:undefined:undefined".to_owned())
}

/// `NodePath.resolve(directory)`: absolute, lexically normalised.
fn absolute_path(path: &Path) -> PathBuf {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };
    let mut parts: Vec<OsString> = Vec::new();
    let mut prefix = PathBuf::new();
    for c in joined.components() {
        match c {
            Component::Prefix(_) => prefix = PathBuf::from(c.as_os_str()),
            // Pushed, not assigned: on Windows the root keeps the drive before it.
            Component::RootDir => prefix.push(c.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                parts.pop();
            }
            Component::Normal(p) => parts.push(p.to_os_string()),
        }
    }
    let mut out = prefix;
    for p in parts {
        out.push(p);
    }
    out
}

/// `watchDirectoryPath`: watch replacements of a configured directory and,
/// when it is a link, of its target and the target's ancestors too. Probes
/// the entry identity once a second; a changed identity, a missing
/// observation, or an ended child rebuilds; a stable unwatcheable child
/// backs off (`retryDelay` doubling from 1 capped at 60).
pub fn watch_directory_path<C, F>(
    directory: &Path,
    watch_child: C,
    consume_missing_observation: Arc<dyn Fn() -> bool + Send + Sync>,
    probe: F,
) -> BoxStream<'static, Result<(), WatchError>>
where
    C: FnMut() -> BoxStream<'static, Result<(), WatchError>> + Send + 'static,
    F: FnMut(&Path) -> Option<String> + Send + 'static,
{
    watch_directory_path_with_interval(
        directory,
        watch_child,
        consume_missing_observation,
        probe,
        PROBE_INTERVAL,
    )
}

fn watch_directory_path_with_interval<C, F>(
    directory: &Path,
    watch_child: C,
    consume_missing_observation: Arc<dyn Fn() -> bool + Send + Sync>,
    probe: F,
    probe_interval: Duration,
) -> BoxStream<'static, Result<(), WatchError>>
where
    C: FnMut() -> BoxStream<'static, Result<(), WatchError>> + Send + 'static,
    F: FnMut(&Path) -> Option<String> + Send + 'static,
{
    let entry = absolute_path(directory);
    let watch_child = maker(watch_child);
    let probe: SharedProbe = {
        let entry = entry.clone();
        let mut probe = probe;
        Arc::new(Mutex::new(Box::new(move || probe(&entry))))
    };
    let parent = entry_parent(&entry);
    // The entry can become a link, or point elsewhere, each time it is replaced.
    let child = maker(move || match std::fs::read_link(&entry) {
        Ok(link) => watch_linked_path(
            entry.clone(),
            link,
            watch_child.clone(),
            consume_missing_observation.clone(),
            probe.clone(),
            probe_interval,
        ),
        Err(_) => call(&watch_child),
    });
    replacements_from_parent(parent, child)
}

fn lock<T: ?Sized>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn run_probe(probe: &SharedProbe) -> Option<String> {
    (*lock(probe))()
}

/// The identity of the tree the current watches were acquired on; the outer `None` is unset.
type Previous = Arc<Mutex<Option<Option<String>>>>;

fn watch_linked_path(
    entry: PathBuf,
    link: PathBuf,
    watch_child: Maker,
    consume_missing_observation: Arc<dyn Fn() -> bool + Send + Sync>,
    probe: SharedProbe,
    probe_interval: Duration,
) -> BoxStream<'static, Result<(), WatchError>> {
    let child_ended = Arc::new(AtomicBool::new(false));
    let previous: Previous = Arc::default();

    let contents = {
        let child_ended = child_ended.clone();
        maker(move || {
            child_ended.store(false, Ordering::SeqCst);
            let ended = child_ended.clone();
            call(&watch_child)
                .chain(
                    stream::once(async move { ended.store(true, Ordering::SeqCst) })
                        .filter_map(|()| async { None }),
                )
                .boxed()
        })
    };

    let linked_child = {
        let previous = previous.clone();
        let probe = probe.clone();
        maker(move || {
            // Probe before resolving so a tree swapped in between reads as a replacement.
            let acquired = run_probe(&probe);
            *lock(&previous) = Some(acquired);
            let target = resolve_linked_path(&entry, &link);
            let Some(target_parent) = target.parent().filter(|_| target != entry) else {
                return call(&contents);
            };
            let inner = {
                let parent = entry_parent(&target);
                let contents = contents.clone();
                maker(move || replacements_from_parent(parent.clone(), contents.clone()))
            };
            replacements_from_parent(entry_parent(target_parent), inner)
        })
    };

    let ticks = move |ready: watch::Sender<bool>| {
        let mut interval = tokio::time::interval(probe_interval);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut retry_delay: u64 = 1;
        let mut next_retry: u64 = 0;
        let mut tick: u64 = 0;
        stream::poll_fn(move |context| {
            loop {
                std::task::ready!(interval.poll_tick(context));
                let current = run_probe(&probe);
                let rebuild = {
                    // A catalog read can see the path missing even if both probes see the same inode.
                    let saw_missing = current.is_some() && consume_missing_observation();
                    let missing_now = current.is_none();
                    let before = lock(&previous).replace(current.clone());
                    let first_probe = before.is_none();
                    let replaced = before.is_some_and(|before| before != current);
                    let ended = child_ended.load(Ordering::SeqCst);
                    if replaced || saw_missing || !ended {
                        retry_delay = 1;
                        next_retry = tick + 1;
                    }
                    if first_probe {
                        false
                    } else if replaced || saw_missing {
                        true
                    } else if !ended || missing_now || tick < next_retry {
                        false
                    } else {
                        // A stable inode can stay unwatchable due to permissions or OS watch limits.
                        retry_delay = (retry_delay * 2).min(60);
                        next_retry = tick + retry_delay;
                        true
                    }
                };
                tick += 1;
                ready.send_replace(true);
                if rebuild {
                    return std::task::Poll::Ready(Some(Ok(())));
                }
            }
        })
        .boxed()
    };
    replacements(ticks, linked_child)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn real_path_none_for_missing() {
        assert!(real_path(&std::env::temp_dir().join("ortres-watch-missing-2071")).is_none());
    }

    #[test]
    fn resolve_linked_path_dangling_falls_back_to_entry() {
        let missing = std::env::temp_dir()
            .join("ortres-watch-missing-2071")
            .join("entry");
        assert_eq!(
            resolve_linked_path(&missing, Path::new("nowhere/target")),
            missing
        );
    }

    #[test]
    fn resolve_linked_path_existing_returns_real_path() {
        let dir = std::env::temp_dir();
        assert_eq!(
            resolve_linked_path(&dir, Path::new("ignored")),
            real_path(&dir).unwrap_or_else(|| dir.clone())
        );
    }

    #[test]
    fn absolute_path_keeps_the_drive() {
        let dir = std::env::temp_dir();
        assert!(dir.is_absolute());
        assert_eq!(absolute_path(&dir), dir);
        assert_eq!(absolute_path(&dir.join("gone").join("..")), dir);
    }

    #[test]
    fn identity_of_missing_is_none() {
        assert!(identity_of(&std::env::temp_dir().join("ortres-watch-missing-2071")).is_none());
    }

    fn temp_dir(tag: &str) -> PathBuf {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let id = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "ortres-watch-2071-{tag}-{}-{id}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[cfg(unix)]
    fn symlink_dir(target: &Path, link: &Path) -> std::io::Result<()> {
        std::os::unix::fs::symlink(target, link)
    }
    #[cfg(windows)]
    fn symlink_dir(target: &Path, link: &Path) -> std::io::Result<()> {
        std::os::windows::fs::symlink_dir(target, link)
    }

    /// `symlinksSupported` from `@ortres/shared/testing/symlinks`: probe once
    /// whether this machine can create a symlink (Windows needs Developer
    /// Mode or elevation); skip the linked fixtures when it cannot.
    fn symlinks_supported() -> bool {
        let dir = temp_dir("probe");
        let target = dir.join("target");
        let link = dir.join("link");
        let ok = symlink_dir(&target, &link).is_ok() && link.symlink_metadata().is_ok();
        let _ = std::fs::remove_dir_all(&dir);
        ok
    }

    /// TS case 1: "backs off stopped watches for an unchanged linked directory".
    #[cfg(any(unix, windows))]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn backs_off_stopped_watches_for_unchanged_linked_directory() {
        if !symlinks_supported() {
            return;
        }
        let base = temp_dir("backoff");
        let entry = base.join("linked");
        let first = base.join("first").join("themes");
        let second = base.join("second").join("themes");
        std::fs::create_dir_all(&first).expect("first");
        std::fs::create_dir_all(&second).expect("second");
        symlink_dir(&first, &entry).expect("symlink");
        let first_id = identity_of(&first);
        let second_id = identity_of(&second);

        let events: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(Vec::new()));
        let slot: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(first_id));
        let probe_events = events.clone();
        let probe_slot = slot.clone();
        let probe = move |path: &Path| -> Option<String> {
            if path.ends_with("linked") {
                lock(&probe_events).push("probe");
                lock(&probe_slot).clone()
            } else {
                identity_of(path)
            }
        };

        let stream_events = events.clone();
        let mut stream = watch_directory_path_with_interval(
            &entry,
            || stream::once(async { Ok(()) }).boxed(),
            Arc::new(|| false),
            probe,
            Duration::from_millis(40),
        );
        let consumer = tokio::spawn(async move {
            while let Some(item) = stream.next().await {
                if item.is_ok() {
                    lock(&stream_events).push("refresh");
                }
            }
        });

        let expected: Vec<&'static str> = vec![
            "probe", "probe", "refresh", "probe", "probe", "refresh", "probe", "probe", "probe",
            "refresh",
        ];
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        loop {
            if lock(&events).len() >= expected.len() {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "timeout, got {:?}",
                lock(&events)
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(&lock(&events)[..expected.len()], &expected[..]);

        *lock(&slot) = second_id;
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            let snap = lock(&events).clone();
            if snap.len() >= expected.len() + 3 {
                assert_eq!(
                    &snap[expected.len()..expected.len() + 3],
                    &["probe", "probe", "refresh"][..]
                );
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "timeout replaced, got {snap:?}"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        consumer.abort();
        let _ = std::fs::remove_dir_all(&base);
    }

    /// TS case 2: "rebuilds when a probe sees a tree other than the one the
    /// watches were acquired on" — identities [a, a, b, a, b, b], 3 refreshes.
    #[cfg(any(unix, windows))]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn rebuilds_when_probe_sees_other_tree() {
        if !symlinks_supported() {
            return;
        }
        let base = temp_dir("rebuild");
        let entry = base.join("linked");
        let first = base.join("first");
        let second = base.join("second");
        std::fs::create_dir_all(&first).expect("first");
        std::fs::create_dir_all(&second).expect("second");
        symlink_dir(&first, &entry).expect("symlink");
        let a = identity_of(&first);
        let b = identity_of(&second);

        let identities: Arc<Mutex<std::collections::VecDeque<Option<String>>>> =
            Arc::new(Mutex::new(
                [
                    a.clone(),
                    a.clone(),
                    b.clone(),
                    a.clone(),
                    b.clone(),
                    b.clone(),
                ]
                .into_iter()
                .collect(),
            ));
        let refreshes = Arc::new(AtomicUsize::new(0));
        let probe_ids = identities.clone();
        let probe_b = b.clone();
        let probe = move |path: &Path| -> Option<String> {
            if path.ends_with("linked") {
                lock(&probe_ids)
                    .pop_front()
                    .unwrap_or_else(|| probe_b.clone())
            } else {
                identity_of(path)
            }
        };

        let mut stream = watch_directory_path_with_interval(
            &entry,
            || {
                stream::once(async { Ok(()) })
                    .chain(stream::pending())
                    .boxed()
            },
            Arc::new(|| false),
            probe,
            Duration::from_millis(40),
        );
        let counter = refreshes.clone();
        let consumer = tokio::spawn(async move {
            while let Some(item) = stream.next().await {
                if item.is_ok() {
                    counter.fetch_add(1, Ordering::SeqCst);
                }
            }
        });

        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        loop {
            if refreshes.load(Ordering::SeqCst) >= 3 {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "timeout refreshes={}",
                refreshes.load(Ordering::SeqCst)
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            if lock(&identities).is_empty() {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "identities not consumed"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(lock(&identities).is_empty());
        consumer.abort();
        let _ = std::fs::remove_dir_all(&base);
    }
}
