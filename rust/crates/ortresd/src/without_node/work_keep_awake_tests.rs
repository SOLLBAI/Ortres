//! No program that keeps a machine awake is started here.

use std::sync::atomic::{AtomicUsize, Ordering};

use pretty_assertions::assert_eq;
use serde_json::json;
use tokio::time::sleep;

use super::*;
use crate::owned_tables::testing::tables;

struct Held<'a>(&'a AtomicUsize);

impl Drop for Held<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

#[test]
fn waits_for_this_server_on_every_platform() {
    let on = |platform: &str, is_wsl: bool| inhibitor(platform, 42, is_wsl, "powershell").unwrap();
    let mac = on("darwin", false);
    assert_eq!(mac.command, "sh");
    assert_eq!(mac.args[2], "42");
    let linux = on("linux", false);
    assert_eq!(linux.command, "sh");
    assert!(linux.args[1].contains("--no-ask-password"));
    assert_eq!(linux.args[2], "sh");
    assert_eq!(linux.args.last().unwrap(), "42");
    let windows = on("win32", false);
    assert_eq!(windows.command, "powershell");
    assert!(windows.args[3].ends_with("; Wait-Process -Id 42"));
    assert!(!windows.reads_stdin);
    let wsl = on("linux", true);
    assert_eq!(wsl.command, "powershell.exe");
    assert!(wsl.reads_stdin);
    assert_eq!(inhibitor("freebsd", 42, false, "powershell"), None);
}

#[tokio::test(start_paused = true)]
async fn one_hold_lasts_through_a_short_gap() {
    let started = AtomicUsize::new(0);
    let held = AtomicUsize::new(0);
    let hold = || async {
        started.fetch_add(1, Ordering::Relaxed);
        held.fetch_add(1, Ordering::Relaxed);
        let _held = Held(&held);
        std::future::pending().await
    };
    let counts = || {
        (
            started.load(Ordering::Relaxed),
            held.load(Ordering::Relaxed),
        )
    };
    let (wanted, wants) = watch::channel(false);
    let telling = async {
        sleep(Duration::from_secs(1)).await;
        assert_eq!(counts(), (0, 0));
        wanted.send_replace(true);
        sleep(Duration::from_secs(1)).await;
        assert_eq!(counts(), (1, 1));
        wanted.send_replace(false);
        sleep(Duration::from_secs(59)).await;
        wanted.send_replace(true);
        sleep(Duration::from_secs(300)).await;
        assert_eq!(counts(), (1, 1));
        wanted.send_replace(false);
        sleep(Duration::from_secs(61)).await;
        assert_eq!(counts(), (1, 0));
        wanted.send_replace(true);
        sleep(Duration::from_secs(1)).await;
        assert_eq!(counts(), (2, 1));
        drop(wanted);
    };
    // It ends once nobody is left to want it.
    tokio::join!(hold_while_wanted(wants, hold), telling);
    assert_eq!(counts(), (2, 0));
}

#[tokio::test(start_paused = true)]
async fn a_refused_lock_is_not_requested_again_until_work_stops_and_starts() {
    let attempts = AtomicUsize::new(0);
    let hold = || {
        attempts.fetch_add(1, Ordering::Relaxed);
        std::future::ready(Err::<Infallible, _>(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "sleep inhibitor denied: Failed to inhibit: Access denied",
        )))
    };
    keep_holding_with(hold).await;
    assert_eq!(attempts.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn wants_to_hold_while_a_run_works_and_the_setting_is_on() {
    let tables = tables();
    let database = tables.node();
    database
        .execute_batch(
            "CREATE TABLE orchestration_v2_projection_runs (run_id TEXT, status TEXT);
             INSERT INTO orchestration_v2_projection_runs VALUES ('a', 'completed'), ('b', 'queued');",
        )
        .unwrap();
    let (settings, followed) = watch::channel(Some(Arc::new(json!({}))));
    let (ran, runs) = tokio::sync::mpsc::unbounded_channel();
    let runs = stream::unfold(
        runs,
        |mut runs| async move { Some((runs.recv().await?, runs)) },
    );
    let (wanted, mut wants) = watch::channel(true);
    let owned = Arc::clone(&tables.owned);
    let following = tokio::spawn(follow(followed, runs.boxed(), owned, wanted));

    wants.wait_for(|wanted| !*wanted).await.unwrap();
    let set = |status: &str| {
        let update = "UPDATE orchestration_v2_projection_runs SET status = ?1 WHERE run_id = 'b'";
        database.execute(update, [status]).unwrap();
        ran.send(()).unwrap();
    };
    set("running");
    wants.wait_for(|wanted| *wanted).await.unwrap();
    settings.send_replace(Some(Arc::new(json!({ "keepAwakeWhileAgentsWork": false }))));
    wants.wait_for(|wanted| !*wanted).await.unwrap();
    settings.send_replace(Some(Arc::new(json!({ "keepAwakeWhileAgentsWork": true }))));
    wants.wait_for(|wanted| *wanted).await.unwrap();
    set("completed");
    wants.wait_for(|wanted| !*wanted).await.unwrap();

    drop(settings);
    following.await.unwrap();
}
