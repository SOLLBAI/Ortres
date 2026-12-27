#![allow(dead_code)]

//! Port of `apps/server/src/workspace/workspaceLease.ts`: who may change a folder's files now.
//! It holds between callers in this process only.

use std::io::ErrorKind;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use ortres_fs::read_file::node_realpath;
use ortres_shared::keyed_lock::{self, KeyedLock};
use tokio::sync::{Notify, watch};
use tokio::task::JoinHandle;

use crate::known_workspaces::is_within_root;
use crate::project::project_service::blocking;
use crate::worktrees_directory::{basename, dirname, join};

static LEASES: LazyLock<KeyedLock<String>> = LazyLock::new(keyed_lock::make);

tokio::task_local! {
    static OUTLIVING: Arc<Outliving>;
}

/// Counts the [`outlive`] work under a lease or a reservation, and under those taken inside it, or
/// that of the whole server.
struct Outliving(watch::Sender<usize>);

impl Default for Outliving {
    fn default() -> Self {
        Self(watch::Sender::new(0))
    }
}

/// One piece of work that is counted.
struct Outlives(Arc<Outliving>);

impl Outlives {
    fn new(outliving: Arc<Outliving>) -> Self {
        outliving.0.send_modify(|running| *running += 1);
        Self(outliving)
    }
}

impl Drop for Outlives {
    fn drop(&mut self) {
        self.0.0.send_modify(|running| *running -= 1);
    }
}

/// Runs `work` in a task of its own, for work that must reach its end when its caller is dropped,
/// as an Effect finalizer does. The leases and reservations around the caller stay held until then,
/// and a server that stops waits for it: see [`Ending`].
pub fn outlive<T: Send + 'static>(work: impl Future<Output = T> + Send + 'static) -> JoinHandle<T> {
    ENDING.outlive(work)
}

/// How a server that stops treats the work that outlives its callers.
#[derive(Default)]
pub struct Ending {
    outliving: Arc<Outliving>,
    stopping: watch::Sender<bool>,
}

/// This server's.
pub static ENDING: LazyLock<Ending> = LazyLock::new(Ending::default);

impl Ending {
    /// [`outlive`].
    pub fn outlive<T: Send + 'static>(
        &self,
        work: impl Future<Output = T> + Send + 'static,
    ) -> JoinHandle<T> {
        let leases = OUTLIVING.try_with(Arc::clone).ok().map(Outlives::new);
        let server = Outlives::new(Arc::clone(&self.outliving));
        tokio::spawn(async move {
            let done = work.await;
            drop((leases, server));
            done
        })
    }

    /// Turns `true` once the server stops, for work that can put back what it changed.
    pub fn stopping(&self) -> watch::Receiver<bool> {
        self.stopping.subscribe()
    }

    /// Tells the work that the server stops, and waits for its end. `false` when some still runs
    /// after `limit`.
    pub async fn close(&self, limit: Duration) -> bool {
        self.stopping.send_replace(true);
        let mut running = self.outliving.0.subscribe();
        let ended = running.wait_for(|running| *running == 0);
        tokio::time::timeout(limit, ended).await.is_ok()
    }
}

/// A lease or a reservation. Dropped while [`outlive`] work still runs, it is given up after it.
struct Held<Guard: Send + 'static> {
    guard: Option<Guard>,
    outliving: Arc<Outliving>,
}

impl<Guard: Send + 'static> Drop for Held<Guard> {
    fn drop(&mut self) {
        let mut running = self.outliving.0.subscribe();
        if *running.borrow() == 0 {
            return;
        }
        let guard = self.guard.take();
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                // The sender is kept by the work that is waited for.
                let _ = running.wait_for(|running| *running == 0).await;
                drop(guard);
            });
        }
    }
}

async fn holding<T>(guard: impl Send + 'static, effect: impl Future<Output = T>) -> T {
    let outliving = OUTLIVING.try_with(Arc::clone).unwrap_or_default();
    let _held = Held {
        guard: Some(guard),
        outliving: Arc::clone(&outliving),
    };
    OUTLIVING.scope(outliving, effect).await
}

/// Runs `effect` once every earlier holder of `cwd` is done. Not reentrant.
pub async fn with_workspace_lease<T>(cwd: &str, effect: impl Future<Output = T>) -> T {
    holding(LEASES.lock(cwd.to_owned()).await, effect).await
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReservationKind {
    Restore,
    TurnStart,
}

/// A restore rewrites files under its directory, so it must exclude provider startup in any
/// overlapping workspace: symlink aliases, parents, and children. Kept apart from
/// [`with_workspace_lease`] because that lease is non-reentrant and restores call Git work that
/// leases the project root.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Reservation {
    cwd: String,
    kind: ReservationKind,
}

static RESERVATIONS: Mutex<Vec<Reservation>> = Mutex::new(Vec::new());
static RESERVATION_RELEASED: Notify = Notify::const_new();

fn reservations() -> MutexGuard<'static, Vec<Reservation>> {
    RESERVATIONS.lock().unwrap_or_else(PoisonError::into_inner)
}

fn conflicts(a: &Reservation, b: &Reservation) -> bool {
    (a.kind == ReservationKind::Restore || b.kind == ReservationKind::Restore)
        && (is_within_root(&b.cwd, &a.cwd) || is_within_root(&a.cwd, &b.cwd))
}

/// A reservation that is held. Dropping it is `release`.
struct Reserved(Reservation);

impl Drop for Reserved {
    fn drop(&mut self) {
        let mut held = reservations();
        // Equal reservations are interchangeable, so any one of them may go.
        if let Some(position) = held.iter().position(|held| *held == self.0) {
            held.swap_remove(position);
        }
        drop(held);
        RESERVATION_RELEASED.notify_waiters();
    }
}

async fn reserve(reservation: Reservation) -> Reserved {
    loop {
        // Made before the check, so a release in between still wakes it.
        let released = RESERVATION_RELEASED.notified();
        {
            let mut held = reservations();
            if !held.iter().any(|held| conflicts(held, &reservation)) {
                held.push(reservation.clone());
                return Reserved(reservation);
            }
        }
        released.await;
    }
}

/// A worktree removed by storage cleanup is recreated inside the reserved section, so resolve its
/// nearest existing ancestor: a symlink alias above it must still canonicalize the same on both
/// sides. Walks at most the path depth.
fn canonicalize(target: &str) -> String {
    match node_realpath(target) {
        Ok(real) => real,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            let parent = dirname(target);
            if parent == target {
                parent
            } else {
                join(&canonicalize(&parent), basename(target))
            }
        }
        Err(_) => target.to_owned(),
    }
}

async fn with_reservation<T>(
    kind: ReservationKind,
    cwd: &str,
    effect: impl Future<Output = T>,
) -> T {
    let target = cwd.to_owned();
    let cwd = blocking(move || canonicalize(&target)).await;
    holding(reserve(Reservation { cwd, kind }).await, effect).await
}

/// Exclusive over every overlapping workspace while checkpoint files are restored.
pub async fn with_checkpoint_restore_reservation<T>(
    cwd: &str,
    effect: impl Future<Output = T>,
) -> T {
    with_reservation(ReservationKind::Restore, cwd, effect).await
}

/// Waits out overlapping restores; turn startups never wait on each other.
pub async fn with_turn_start_reservation<T>(cwd: &str, effect: impl Future<Output = T>) -> T {
    with_reservation(ReservationKind::TurnStart, cwd, effect).await
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::pin::pin;

    use futures::poll;
    use pretty_assertions::assert_eq;

    use super::ReservationKind::{Restore, TurnStart};
    use super::*;
    use crate::project::project_service::test_fixture::{native, temp_directory};

    fn reservation(kind: ReservationKind, cwd: &str) -> Reservation {
        Reservation {
            cwd: canonicalize(cwd),
            kind,
        }
    }

    /// Whether `next` waits while `held` is held, and goes on once it is released.
    async fn waits_for(held: Reservation, next: Reservation) -> bool {
        let holder = reserve(held).await;
        let mut waiting = pin!(reserve(next));
        if poll!(waiting.as_mut()).is_ready() {
            return false;
        }
        drop(holder);
        assert!(poll!(waiting.as_mut()).is_ready());
        true
    }

    fn is_leased(cwd: &str) -> bool {
        LEASES.active_keys().iter().any(|key| key == cwd)
    }

    #[tokio::test]
    async fn runs_one_holder_of_a_folder_at_a_time() {
        let release = Notify::new();
        let mut first = pin!(with_workspace_lease("/lease/a", release.notified()));
        let mut second = pin!(with_workspace_lease("/lease/a", async { "second" }));
        assert!(poll!(first.as_mut()).is_pending());
        assert!(poll!(second.as_mut()).is_pending());
        // Only the same text is the same folder: callers resolve it.
        assert_eq!(
            with_workspace_lease("/lease/a/child", async { "child" }).await,
            "child"
        );
        release.notify_one();
        first.await;
        assert_eq!(second.await, "second");
        assert!(!is_leased("/lease/a"));
    }

    #[tokio::test]
    async fn forgets_a_folder_once_a_dropped_holder_and_a_dropped_waiter_are_gone() {
        let mut holder = Box::pin(with_workspace_lease(
            "/lease/b",
            std::future::pending::<()>(),
        ));
        let mut waiter = Box::pin(with_workspace_lease("/lease/b", async {}));
        assert!(poll!(holder.as_mut()).is_pending());
        assert!(poll!(waiter.as_mut()).is_pending());
        drop(waiter);
        assert!(is_leased("/lease/b"));
        let mut next = pin!(with_workspace_lease("/lease/b", async { "next" }));
        assert!(poll!(next.as_mut()).is_pending());
        drop(holder);
        assert_eq!(next.await, "next");
        assert!(!is_leased("/lease/b"));
    }

    #[tokio::test]
    async fn a_dropped_holder_keeps_the_folder_until_the_work_that_outlives_it_ends() {
        let (_folder, root) = temp_directory("lease-outlived-");
        let release = Arc::new(Notify::new());
        let started = std::cell::Cell::new(false);
        let work = async {
            let release = Arc::clone(&release);
            let running = outlive(async move { release.notified().await });
            started.set(true);
            running.await.unwrap();
        };
        // Nested as a rollback nests them.
        let mut holder = Box::pin(with_checkpoint_restore_reservation(
            &root,
            with_workspace_lease(&root, work),
        ));
        while !started.get() {
            assert!(poll!(holder.as_mut()).is_pending());
            tokio::task::yield_now().await;
        }
        drop(holder);

        let mut lease = pin!(with_workspace_lease(&root, async {}));
        let mut turn = pin!(reserve(reservation(TurnStart, &root)));
        for _ in 0..100 {
            assert!(poll!(lease.as_mut()).is_pending());
            assert!(poll!(turn.as_mut()).is_pending());
            tokio::task::yield_now().await;
        }
        release.notify_one();
        lease.await;
        drop(turn.await);
        assert!(!is_leased(&root));
    }

    #[tokio::test]
    async fn a_server_that_stops_waits_for_work_without_a_caller_up_to_a_limit() {
        let ending = Ending::default();
        let stopping = ending.stopping();
        let release = Arc::new(Notify::new());
        let work = Arc::clone(&release);
        drop(ending.outlive(async move { work.notified().await }));
        {
            let mut closing = pin!(ending.close(Duration::from_secs(30)));
            for _ in 0..100 {
                assert!(poll!(closing.as_mut()).is_pending());
                tokio::task::yield_now().await;
            }
            assert!(*stopping.borrow());
            release.notify_one();
            assert!(closing.await);
        }
        drop(ending.outlive(std::future::pending::<()>()));
        assert!(!ending.close(Duration::from_millis(1)).await);
    }

    #[tokio::test]
    async fn a_restore_excludes_the_same_folder_its_parents_and_its_children() {
        let (_folder, root) = temp_directory("lease-overlap-");
        let child = native(format!("{root}/packages/web"));
        for (held, next) in [(&root, &root), (&root, &child), (&child, &root)] {
            for (held_kind, next_kind) in [
                (Restore, TurnStart),
                (TurnStart, Restore),
                (Restore, Restore),
            ] {
                assert!(
                    waits_for(reservation(held_kind, held), reservation(next_kind, next)).await,
                    "{next_kind:?} {next} after {held_kind:?} {held}"
                );
            }
        }
    }

    #[tokio::test]
    async fn turn_starts_and_unrelated_folders_never_wait() {
        let (_folder, root) = temp_directory("lease-apart-");
        let start = reservation(TurnStart, &root);
        assert!(!waits_for(start.clone(), start).await);
        // A name that begins with the other's is a sibling, not a child.
        let (app, sibling) = (
            native(format!("{root}/app")),
            native(format!("{root}/app-2")),
        );
        assert!(!waits_for(reservation(Restore, &app), reservation(Restore, &sibling)).await);
        let dotted = native(format!("{root}/app/..notes"));
        assert!(waits_for(reservation(Restore, &app), reservation(Restore, &dotted)).await);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_symlink_alias_is_the_folder_it_points_at_even_before_that_folder_exists() {
        let (_folder, root) = temp_directory("lease-alias-");
        let (real, alias) = (
            native(format!("{root}/real")),
            native(format!("{root}/alias")),
        );
        std::fs::create_dir(&real).unwrap();
        std::os::unix::fs::symlink(&real, &alias).unwrap();
        assert_eq!(canonicalize(&alias), real);
        assert_eq!(
            canonicalize(&native(format!("{alias}/gone/worktree"))),
            native(format!("{real}/gone/worktree"))
        );
        for name in ["", "/gone/worktree"] {
            let held = reservation(Restore, &format!("{real}{name}"));
            let next = reservation(TurnStart, &format!("{alias}{name}"));
            assert!(waits_for(held, next).await);
        }
        // Only a missing folder is looked up through its parent.
        let looped = native(format!("{root}/loop"));
        std::os::unix::fs::symlink(&looped, &looped).unwrap();
        assert_eq!(canonicalize(&looped), looped);
    }

    #[tokio::test]
    async fn a_dropped_waiter_or_holder_leaves_no_reservation_behind() {
        let (_folder, root) = temp_directory("lease-dropped-");
        let restore = reservation(Restore, &root);
        let holds = |restore: &Reservation| {
            (reservations().iter())
                .filter(|held| *held == restore)
                .count()
        };
        let mut holder = Box::pin(with_checkpoint_restore_reservation(
            &root,
            std::future::pending::<()>(),
        ));
        while holds(&restore) == 0 {
            assert!(poll!(holder.as_mut()).is_pending());
            tokio::task::yield_now().await;
        }
        let mut waiter = Box::pin(reserve(restore.clone()));
        assert!(poll!(waiter.as_mut()).is_pending());
        drop(waiter);
        assert_eq!(holds(&restore), 1);
        drop(holder);
        assert_eq!(holds(&restore), 0);
        let started = with_turn_start_reservation(&root, async { "started" });
        assert_eq!(started.await, "started");
        assert_eq!(holds(&reservation(TurnStart, &root)), 0);
    }
}
