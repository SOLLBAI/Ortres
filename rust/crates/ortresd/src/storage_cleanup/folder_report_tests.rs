#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! `storageCleanup.test.ts`: the reports and local file policies.

use std::fs;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::StreamExt as _;
use ortres_fs::read_file::node_realpath;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

use super::folder_tests::*;
#[cfg(unix)]
use super::service::CleanupConfig;
use super::service::StartSources;
use super::testkit::*;
use super::{Counts, DAY_MS, Kind, Outcome, Report, ReportEntry, Trigger};
#[cfg(target_os = "linux")]
use crate::git_execute::{GitRun, execute_git};
use crate::workspace::workspace_lease::with_workspace_lease;

const CHANGED: &str = "Thread activity or shared worktree changed since check";

fn counts(removed: u64, kept: u64, failed: u64) -> Counts {
    Counts {
        removed,
        kept,
        failed,
    }
}

/// `pausedMeasurementFixture`: the first listing of the worktree waits until it is told to go on.
fn pause_at(
    f: &Fixture,
    directory: String,
) -> (mpsc::UnboundedReceiver<()>, std::sync::mpsc::Sender<()>) {
    let (measuring, waiting) = mpsc::unbounded_channel();
    let (resume, resumed) = std::sync::mpsc::channel();
    let gate = Mutex::new(Some(resumed));
    let directory = native(&directory);
    f.service
        .set_on_read_directory(Arc::new(move |listed: &str| {
            if listed != directory {
                return;
            }
            let resumed = gate.lock().unwrap().take();
            if let Some(resumed) = resumed {
                measuring.send(()).unwrap();
                let _ = resumed.recv_timeout(DEADLINE);
            }
        }));
    (waiting, resume)
}

fn run_in_background(f: &Fixture) -> tokio::task::JoinHandle<Report> {
    let service = Arc::clone(&f.service);
    tokio::spawn(async move { service.run_now().await.unwrap() })
}

fn session_updated(cwd: &str, status: &str) -> Value {
    json!({
        "type": "provider-session.updated",
        "threadId": "thread-1",
        "payload": { "id": "session-1", "status": status, "cwd": cwd },
    })
}

#[tokio::test]
async fn sweeps_on_runtime_retirement_rather_than_live_error_metadata() {
    for on_delete in [true, false] {
        let f = fixture_with(json!({
            "worktreeAfterDays": 8,
            "worktreeOnDelete": on_delete,
        }))
        .await;
        f.set_threads(Vec::new());
        let deleted = shell(json!({ "branch": "feature", "worktreePath": f.worktree }));
        f.delete_thread(deleted).await;
        write(&format!("{}/tracked.txt", f.worktree), "agent edit\n");
        store(&f, &[&f.worktree]).await;

        let (events, received) = mpsc::unbounded_channel::<(Value, oneshot::Sender<()>)>();
        // The next pull acknowledges that the listener handled the event before it.
        let domain_events = futures::stream::unfold(
            (received, None::<oneshot::Sender<()>>),
            |(mut received, processed)| async move {
                if let Some(processed) = processed {
                    let _ = processed.send(());
                }
                let (event, processed) = received.recv().await?;
                Some((event, (received, Some(processed))))
            },
        )
        .boxed();
        let sources = StartSources {
            activated: Box::pin(std::future::ready(())),
            settings_changes: futures::stream::empty().boxed(),
            domain_events,
        };
        f.service.start(sources).await.unwrap();
        let mut reports = f.service.reports();
        drop(
            within("startup sweep", reports.wait_for(Option::is_some))
                .await
                .unwrap(),
        );
        f.service.drain().await;
        let reads = || f.fake.counts.snapshot_reads.load(Ordering::SeqCst);
        let checks = || f.fake.counts.session_live_checks.load(Ordering::SeqCst);
        let startup = reads();
        let publish = async |event: Value| {
            let (processed, done) = oneshot::channel();
            events.send((event, processed)).unwrap();
            within("the event", done).await.unwrap();
            f.service.drain().await;
        };
        let swept_once = usize::from(on_delete);
        let asked = |times: usize| if on_delete { times } else { 0 };

        publish(session_updated(&f.worktree, "ready")).await;
        assert_eq!(reads(), startup);
        assert_eq!(checks(), 0);
        for _ in 0..5 {
            publish(session_updated(&f.worktree, "error")).await;
            assert_eq!(reads(), startup);
        }
        assert_eq!(checks(), asked(5));

        // Release removes the live entry before publishing its final error update.
        f.state().live_sessions = false;
        publish(session_updated(&f.worktree, "error")).await;
        assert_eq!(reads(), startup + swept_once);
        assert_eq!(checks(), asked(6));

        publish(session_updated(&f.worktree, "stopped")).await;
        assert_eq!(reads(), startup + 2 * swept_once);
        assert_eq!(checks(), asked(6));

        f.state().live_sessions = true;
        publish(json!({ "type": "thread.deleted", "threadId": "thread-1", "payload": {} })).await;
        // Deletion always sweeps so the deleted thread's checkpoint refs are pruned.
        assert_eq!(reads(), startup + 2 * swept_once + 1);
        assert_eq!(checks(), asked(6));
    }
}

#[tokio::test]
async fn automatically_removes_an_eligible_archived_thread_checkout() {
    let f = fixture().await;
    f.update_thread(json!({ "archivedAt": at(-DAY_MS) }));
    store(&f, &[&f.worktree]).await;
    let report = automatic_report(&f).await;
    assert_eq!(report.trigger, Trigger::Automatic);
    assert_eq!(report.counts, counts(1, 0, 0));
    assert_eq!(report.entries.len(), 1, "{report:?}");
    let entry = &report.entries[0];
    assert_eq!(entry.thread_id.as_deref(), Some("thread-1"));
    assert_eq!(entry.path.as_deref(), Some(f.worktree.as_str()));
    assert_eq!(said(entry), (Outcome::Removed, "Inactive for 30 days"));
    assert!(!f.exists(&f.worktree));
}

fn scratch_thread(folder: &str) -> Value {
    shell(json!({
        "worktreePath": folder,
        "settledAt": at(-20 * DAY_MS),
        "status": "completed",
    }))
}

#[tokio::test]
async fn removes_an_idle_no_project_threads_scratch_folder_past_the_retention() {
    let f = fixture().await;
    let scratch = format!("{}/scratch", f.config.base_dir);
    let folder = format!("{scratch}/quiet-otter");
    write(&format!("{folder}/notes.md"), "scratch\n");
    let folder = node_realpath(&folder).unwrap();
    f.state().project_roots = vec![node_realpath(&scratch).unwrap()];
    // Only this rule lets cleanup delete untracked files, which is all a scratch folder has.
    f.set_policy(json!({ "worktreeKeepWhen": "tracked-changes" }));
    f.set_threads(vec![scratch_thread(&folder)]);
    store(&f, &[]).await;
    f.fake.leases_lost.store(true, Ordering::SeqCst);
    f.run().await;
    assert!(f.exists(&folder), "removed without a lease");
    f.fake.leases_lost.store(false, Ordering::SeqCst);
    let report = f.run().await;
    assert_eq!(report.entries.len(), 1, "{report:?}");
    assert_eq!(report.entries[0].path.as_deref(), Some(folder.as_str()));
    assert_eq!(report.entries[0].outcome, Outcome::Removed);
    assert!(!f.exists(&folder));
}

struct Scratch {
    policy: Option<&'static str>,
    repository: Option<&'static str>,
    scheduled: bool,
    reason: &'static str,
}

#[tokio::test]
async fn keeps_an_idle_no_project_threads_scratch_folder() {
    let rows = [
        // A Git repository in a subfolder.
        Scratch {
            policy: Some("tracked-changes"),
            repository: Some("clone/.git"),
            scheduled: false,
            reason: "Contains a nested Git repository",
        },
        // A Git repository of its own.
        Scratch {
            policy: Some("tracked-changes"),
            repository: Some(".git"),
            scheduled: false,
            reason: "Contains a nested Git repository",
        },
        // Files under the default keep rule.
        Scratch {
            policy: None,
            repository: None,
            scheduled: false,
            reason: "Has local files (notes.md)",
        },
        // A scheduled task.
        Scratch {
            policy: Some("tracked-changes"),
            repository: None,
            scheduled: true,
            reason: "Thread has a scheduled task",
        },
    ];
    for row in rows {
        let f = fixture().await;
        let scratch = format!("{}/scratch", f.config.base_dir);
        let folder = format!("{scratch}/quiet-otter");
        match row.repository {
            Some(repository) => mkdir(&format!("{folder}/{repository}")),
            None => mkdir(&folder),
        }
        write(&format!("{folder}/notes.md"), "scratch\n");
        // No thread owns this one, so it is listed and never removed.
        let leftover = format!("{scratch}/leftover");
        mkdir(&leftover);
        utime(&leftover);
        let scratch = node_realpath(&scratch).unwrap();
        let (folder, leftover) = (
            native(&format!("{scratch}/quiet-otter")),
            native(&format!("{scratch}/leftover")),
        );
        f.state().project_roots = vec![scratch];
        if let Some(policy) = row.policy {
            f.set_policy(json!({ "worktreeKeepWhen": policy }));
        }
        if row.scheduled {
            f.schedule_task("thread-1").await;
        }
        f.set_threads(vec![scratch_thread(&folder)]);
        store(&f, &[]).await;
        let report = f.run().await;
        let told: Vec<_> = (report.entries.iter())
            .map(|entry| {
                let (outcome, reason) = said(entry);
                (entry.path.clone().unwrap(), outcome, reason.to_owned())
            })
            .collect();
        assert_eq!(
            told,
            vec![
                (
                    leftover,
                    Outcome::Kept,
                    "No thread uses this folder".to_owned()
                ),
                (folder.clone(), Outcome::Kept, row.reason.to_owned()),
            ]
        );
        assert!(f.exists(&format!("{folder}/notes.md")));
    }
}

#[tokio::test]
async fn keeps_a_threads_worktree_folder_that_lost_its_git_link() {
    let f = fixture().await;
    f.update_thread(json!({ "archivedAt": at(-DAY_MS) }));
    fs::remove_file(format!("{}/.git", f.worktree)).unwrap();
    mkdir(&format!("{}/node_modules", f.worktree));
    let report = swept(&f).await;
    assert_eq!(report.entries.len(), 1, "{report:?}");
    assert_eq!(report.entries[0].path.as_deref(), Some(f.worktree.as_str()));
    assert_eq!(report.entries[0].outcome, Outcome::Kept);
    assert!(f.exists(&format!("{}/node_modules", f.worktree)));
}

fn only<'a>(report: &'a Report, path: &str) -> &'a ReportEntry {
    assert_eq!(report.entries.len(), 1, "{report:?}");
    assert_eq!(report.entries[0].path, Some(native(path)));
    &report.entries[0]
}

#[cfg(unix)]
#[tokio::test]
async fn keeps_reporting_a_worktree_whose_git_metadata_cannot_be_deleted() {
    if permissions_are_ignored() {
        return;
    }
    let f = live_fixture().await;
    let admin = stdout(&f.worktree, &["rev-parse", "--absolute-git-dir"]).await;
    // Stands in for root-owned files a container wrote into the worktree's git dir.
    let stuck = format!("{admin}/scratch/fanal");
    write(&format!("{stuck}/f"), "x\n");
    chmod(&stuck, 0o555);
    let _writable = Writable(stuck.clone());
    swept(&f).await;
    // Git may delete these before it reaches the folder it cannot, and then stops listing the
    // worktree.
    let _ = fs::remove_file(format!("{admin}/gitdir"));
    let _ = fs::remove_file(format!("{admin}/HEAD"));
    let later = f.run().await;
    assert!(only(&later, &f.worktree).outcome != Outcome::Removed);
    assert_eq!(f.run().await.entries, later.entries);
    assert!(f.exists(&stuck));
    chmod(&stuck, 0o755);
    assert_eq!(only(&f.run().await, &f.worktree).outcome, Outcome::Removed);
    assert!(!f.exists(&admin));
    assert_eq!(f.run().await.entries, Vec::new());
    // An unreadable record may still name leftovers, so it is reported and kept as it is.
    let record = format!("{}/storage-cleanup-leftovers.json", f.config.state_dir);
    write(&record, "{");
    assert_eq!(only(&f.run().await, &record).outcome, Outcome::Failed);
    assert_eq!(read(&record), "{");
}

#[cfg(unix)]
#[tokio::test]
async fn leaves_git_metadata_that_a_recreated_worktree_took_over_from_a_failed_removal() {
    if permissions_are_ignored() {
        return;
    }
    let f = live_fixture().await;
    let admin = stdout(&f.worktree, &["rev-parse", "--absolute-git-dir"]).await;
    let stuck = format!("{admin}/scratch");
    write(&format!("{stuck}/f"), "x\n");
    chmod(&stuck, 0o555);
    let _writable = Writable(stuck.clone());
    swept(&f).await;
    // The user repairs and prunes the leftover, then the thread resumes under the same name.
    chmod(&stuck, 0o755);
    git(&f.repo, &["worktree", "prune"]).await;
    git(&f.repo, &["worktree", "add", &f.worktree, "feature"]).await;
    // Only the cleanup rules remove it now: its metadata is no longer a leftover.
    let report = f.run().await;
    let entry = only(&report, &f.worktree);
    assert_eq!(entry.outcome, Outcome::Removed);
    assert!(entry.reason.starts_with("Inactive for"), "{}", entry.reason);
}

#[tokio::test]
async fn skips_a_stored_worktree_path_whose_parent_is_a_regular_file() {
    let f = live_fixture().await;
    let legacy = format!("{}/legacy-root", f.config.worktrees_dir);
    write(&legacy, "");
    f.set_threads(vec![shell(json!({
        "branch": "feature",
        "worktreePath": format!("{legacy}/stored-workspace"),
    }))]);
    let report = swept(&f).await;
    assert_eq!(report.entries, Vec::new());
    assert_eq!(report.counts, counts(0, 0, 0));
}

#[tokio::test]
async fn keeps_a_worktree_protected_by_a_missing_project_root() {
    let spellings: &[&str] = &[
        "stored",
        #[cfg(unix)]
        "symlinked parent",
    ];
    for &spelling in spellings {
        for timing in ["before-check", "while-measuring"] {
            let f = fixture().await;
            #[allow(unused_mut)]
            let mut worktree = f.worktree.clone();
            #[cfg(unix)]
            if spelling == "symlinked parent" {
                let parent = format!("{}/cleanup-link", base(&f));
                mkdir(&parent);
                let linked = format!("{parent}/worktrees");
                symlink(&f.config.worktrees_dir, &linked);
                worktree = format!("{linked}/feature");
                f.set_threads(vec![shell(
                    json!({ "branch": "feature", "worktreePath": worktree }),
                )]);
            }
            let roots = vec![f.repo.clone(), format!("{worktree}/removed-checkout")];
            if timing == "before-check" {
                f.state().project_roots = roots.clone();
            }
            store(&f, &[&f.worktree]).await;
            let (mut measuring, resume) = pause_at(&f, f.worktree.clone());
            if timing == "before-check" {
                resume.send(()).unwrap();
            }
            let cleanup = run_in_background(&f);
            if timing == "while-measuring" {
                within("the walk", measuring.recv()).await.unwrap();
                f.state().project_roots = roots;
                resume.send(()).unwrap();
            }
            let report = within("cleanup", cleanup).await.unwrap();
            assert_eq!(
                said(&report.entries[0]),
                (Outcome::Kept, "Contains a project checkout"),
                "{timing}, {spelling}"
            );
            assert_eq!(read(&format!("{}/tracked.txt", f.worktree)), "original\n");
        }
    }
}

fn top_level(directory: &str) -> Vec<String> {
    fs::read_dir(directory)
        .unwrap()
        .map(|entry| {
            let name = entry.unwrap().file_name().into_string().unwrap();
            format!("{directory}/{name}")
        })
        .collect()
}

#[cfg(unix)]
#[tokio::test]
async fn reports_allocated_bytes_of_single_link_files_without_following_symlinks() {
    let f = live_fixture().await;
    f.set_policy(json!({ "worktreeKeepWhen": "tracked-changes" }));
    let mut sizes: Vec<u64> = top_level(&f.worktree)
        .iter()
        .map(|file| allocated(file))
        .collect();
    let outside = format!("{}/outside", base(&f));
    write(&format!("{outside}/external"), "must not count");
    write(&format!("{outside}/store-file"), &"shared ".repeat(10_000));
    let modules = format!("{}/node_modules", f.worktree);
    write(&format!("{modules}/nested/file"), "count me");
    sizes.push(allocated(&format!("{modules}/nested/file")));
    fs::hard_link(
        format!("{outside}/store-file"),
        format!("{modules}/hardlinked"),
    )
    .unwrap();
    symlink(&outside, &format!("{modules}/directory-link"));
    symlink(
        &format!("{outside}/external"),
        &format!("{modules}/file-link"),
    );
    symlink(
        &format!("{outside}/missing"),
        &format!("{modules}/dangling-link"),
    );
    let report = swept(&f).await;
    let bytes: u64 = sizes.iter().sum();
    let entry = &report.entries[0];
    assert_eq!(
        (entry.outcome, entry.bytes, entry.files),
        (Outcome::Removed, Some(bytes), None)
    );
    assert_eq!(report.bytes_freed, bytes);
    assert_eq!(read(&format!("{outside}/external")), "must not count");
    assert_eq!(
        read(&format!("{outside}/store-file")),
        "shared ".repeat(10_000)
    );
    assert!(!f.exists(&f.worktree));
}

/// The `other-device` row of the TypeScript case fakes the device of the store, which `std::fs`
/// cannot.
#[tokio::test]
async fn counts_the_pnpm_virtual_store_only_when_its_store_forces_copies() {
    for store_kind in ["same-device", "no-manifest"] {
        let f = live_fixture().await;
        let store_dir = format!("{}/pnpm-store", base(&f));
        mkdir(&store_dir);
        f.set_policy(json!({ "worktreeKeepWhen": "tracked-changes" }));
        let modules = format!("{}/node_modules", f.worktree);
        let package = format!("{modules}/.pnpm/pkg@1.0.0/index.js");
        write(&package, &"clone ".repeat(10_000));
        write(&format!("{modules}/.vite/deps.js"), "cache");
        let manifest = format!("{modules}/.modules.yaml");
        if store_kind != "no-manifest" {
            write(
                &manifest,
                &json!({ "storeDir": store_dir, "virtualStoreDir": ".pnpm" }).to_string(),
            );
        }
        let mut counted = top_level(&f.worktree);
        counted.retain(|file| !file.ends_with("/node_modules"));
        counted.push(format!("{modules}/.vite/deps.js"));
        if store_kind != "no-manifest" {
            counted.push(manifest);
        }
        if store_kind != "same-device" {
            counted.push(package);
        }
        let bytes: u64 = counted.iter().map(|file| allocated(file)).sum();
        let report = swept(&f).await;
        let entry = &report.entries[0];
        assert_eq!(
            (entry.outcome, entry.bytes),
            (Outcome::Removed, Some(bytes)),
            "{store_kind}"
        );
    }
}

/// An agent can write this manifest. Statting its store sent the Windows user's NTLM credentials to
/// attacker.test during a background sweep. The TypeScript case also watches the `stat` calls, which
/// nothing here can.
#[tokio::test]
async fn never_stats_a_network_pnpm_store() {
    let manifests = [
        json!({ "storeDir": "\\\\attacker.test\\s" }),
        json!({ "storeDir": "/local/store", "virtualStoreDir": "//attacker.test/s" }),
    ];
    for manifest in manifests {
        let f = live_fixture().await;
        f.set_policy(json!({ "worktreeKeepWhen": "tracked-changes" }));
        write(
            &format!("{}/node_modules/.modules.yaml", f.worktree),
            &manifest.to_string(),
        );
        let report = swept(&f).await;
        assert_eq!(report.entries[0].outcome, Outcome::Removed, "{manifest}");
    }
}

#[tokio::test]
async fn keeps_an_ineligible_age_or_delete_only_worktree_without_git() {
    for (days, reason) in [
        (json!(8), "Inactive for 1 of 8 days"),
        (Value::Null, "No rules apply"),
    ] {
        let f = fixture_with(json!({ "worktreeAfterDays": days, "worktreeOnDelete": true })).await;
        f.update_thread(json!({ "latestUserMessageAt": at(-DAY_MS) }));
        write(&format!("{}/tracked.txt", f.worktree), "local edit\n");
        let report = swept(&f).await;
        let entry = &report.entries[0];
        assert_eq!(said(entry), (Outcome::Kept, reason));
        assert_eq!(entry.bytes, None);
        // The sweep of old checkpoint files asks Git about the project, not about this worktree.
        let folders = f.fake.counts.git_folders.lock().unwrap().clone();
        assert!(!folders.contains(&f.worktree), "{folders:?}");
        assert!(f.exists(&f.worktree));
    }
}

#[tokio::test]
async fn lets_a_turn_acquire_the_checkout_during_accounting_and_protects_its_new_activity() {
    let f = live_fixture().await;
    store(&f, &[&f.worktree]).await;
    let (mut measuring, resume) = pause_at(&f, f.worktree.clone());
    let cleanup = run_in_background(&f);
    within("the walk", measuring.recv()).await.unwrap();
    with_workspace_lease(&f.worktree, async {
        f.set_threads(vec![shell(json!({
            "branch": "feature",
            "worktreePath": f.worktree,
            "status": "running",
        }))]);
    })
    .await;
    resume.send(()).unwrap();
    let report = within("cleanup", cleanup).await.unwrap();
    assert_eq!(said(&report.entries[0]), (Outcome::Kept, CHANGED));
    assert_eq!(report.entries[0].bytes, None);
    assert!(f.exists(&f.worktree));
}

#[cfg(unix)]
#[tokio::test]
async fn removes_a_worktree_whose_git_file_git_annex_replaced_with_a_symlink() {
    let mut f = live_fixture().await;
    use_real_removal(&mut f);
    annex(&f.worktree).await;
    let report = swept(&f).await;
    assert_eq!(report.entries[0].outcome, Outcome::Removed);
    assert!(!f.exists(&f.worktree));
}

#[tokio::test]
async fn keeps_a_worktree_when_the_inspection_cannot_read_its_directories() {
    let f = live_fixture().await;
    let away = format!("{}-away", f.worktree);
    let (worktree, moved) = (f.worktree.clone(), away.clone());
    // The walk finds the folder gone when it comes to list it.
    f.service
        .set_on_read_directory(Arc::new(move |listed: &str| {
            if listed == worktree {
                fs::rename(&worktree, &moved).unwrap();
            }
        }));
    let report = swept(&f).await;
    let entry = &report.entries[0];
    assert_eq!(
        said(entry),
        (Outcome::Kept, "Worktree could not be fully inspected")
    );
    assert_eq!((entry.bytes, entry.files), (None, None));
    assert_eq!(report.bytes_freed, 0);
    assert!(f.exists(&away));
    fs::rename(&away, &f.worktree).unwrap();
}

#[tokio::test]
async fn removes_an_eligible_worktree_whose_ignored_files_take_over_30_seconds_to_walk() {
    let f = fixture().await;
    write(
        &format!("{}/node_modules/pkg/index.js", f.worktree),
        "export {};\n",
    );
    store(&f, &[&f.worktree]).await;
    // Stands in for a flat Bun or npm node_modules with hundreds of thousands of files.
    let (mut walking, resume) = pause_at(&f, format!("{}/node_modules", f.worktree));
    let cleanup = run_in_background(&f);
    within("the walk", walking.recv()).await.unwrap();
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(31)).await;
    tokio::time::resume();
    resume.send(()).unwrap();
    let report = within("cleanup", cleanup).await.unwrap();
    assert_eq!(report.entries[0].outcome, Outcome::Removed);
    assert!(!f.exists(&f.worktree));
}

#[tokio::test]
async fn removes_a_worktree_owned_by_a_repository_other_than_the_project_root() {
    let f = fixture().await;
    let old = format!("{}/old-repo", base(&f));
    mkdir(&old);
    git(&old, &["init", "-b", "main"]).await;
    git(&old, &["config", "user.email", "cleanup@example.test"]).await;
    git(&old, &["config", "user.name", "Cleanup test"]).await;
    write(&format!("{old}/tracked.txt"), "original\n");
    git(&old, &["add", "."]).await;
    git(&old, &["commit", "-m", "initial"]).await;
    mkdir(&format!("{}/old-repo", f.config.worktrees_dir));
    let worktree = format!("{}/old-repo/feature", f.config.worktrees_dir);
    git(&old, &["worktree", "add", "-b", "feature", &worktree]).await;
    f.set_threads(vec![shell(
        json!({ "branch": "feature", "worktreePath": worktree }),
    )]);
    let report = swept(&f).await;
    assert_eq!(found(&report, &worktree).outcome, Outcome::Removed);
    assert!(!f.exists(&worktree));
    let listed = git(&old, &["worktree", "list", "--porcelain"]).await;
    let slashed = |text: &str| text.replace('\\', "/");
    assert!(!slashed(&listed).contains(&slashed(&worktree)), "{listed}");
}

#[tokio::test]
async fn keeps_a_worktree_when_its_threads_change_during_size_measurement() {
    type Threads = fn(&str) -> Vec<Value>;
    fn own(worktree: &str, over: Value) -> Value {
        let base = json!({ "branch": "feature", "worktreePath": worktree });
        shell(with(base, over))
    }
    let rows: [(&str, Threads); 5] = [
        ("its owner's branch is cleared", |worktree| {
            vec![own(worktree, json!({ "branch": null, "updatedAt": at(0) }))]
        }),
        ("its owner's branch changes", |worktree| {
            vec![own(
                worktree,
                json!({ "branch": "other", "updatedAt": at(0) }),
            )]
        }),
        ("its thread starts", |worktree| {
            vec![own(worktree, json!({ "status": "running" }))]
        }),
        ("another thread starts using it", |worktree| {
            vec![
                own(worktree, json!({})),
                own(worktree, json!({ "id": "thread-2" })),
            ]
        }),
        ("an archived thread starts using it", |worktree| {
            vec![
                own(worktree, json!({})),
                own(
                    worktree,
                    json!({ "id": "thread-2", "archivedAt": at(-DAY_MS) }),
                ),
            ]
        }),
    ];
    for (name, threads_while_measuring) in rows {
        let f = fixture().await;
        f.set_policy(json!({ "worktreeKeepWhen": "tracked-changes" }));
        let notes = format!("{}/notes.txt", f.worktree);
        write(&notes, "untracked\n");
        store(&f, &[&f.worktree]).await;
        let (mut measuring, resume) = pause_at(&f, f.worktree.clone());
        let cleanup = run_in_background(&f);
        within("the walk", measuring.recv()).await.unwrap();
        f.set_threads(threads_while_measuring(&f.worktree));
        resume.send(()).unwrap();
        let report = within("cleanup", cleanup).await.unwrap();
        let entry = &report.entries[0];
        assert_eq!(said(entry), (Outcome::Kept, CHANGED), "{name}");
        assert_eq!(entry.bytes, None);
        assert_eq!(report.bytes_freed, 0);
        assert!(f.exists(&f.worktree));
        assert_eq!(read(&notes), "untracked\n");
    }
}

#[tokio::test]
async fn caps_entries_while_preserving_totals_and_prioritizing_removals() {
    let f = live_fixture().await;
    let mut threads = Vec::new();
    for index in 0..205 {
        let worktree = format!("{}-{index}", f.worktree);
        mkdir(&worktree);
        threads.push(shell(json!({
            "id": format!("thread-{}", index + 2),
            "branch": "feature",
            "worktreePath": worktree,
            "status": "running",
        })));
    }
    threads.push(shell(
        json!({ "branch": "feature", "worktreePath": f.worktree }),
    ));
    f.set_threads(threads);
    let report = swept(&f).await;
    assert_eq!(report.entries.len(), 200);
    assert_eq!(report.omitted_count, 6);
    assert_eq!(report.counts, counts(1, 205, 0));
    assert_eq!(report.entries[0].outcome, Outcome::Removed);
    let bytes = report.entries[0].bytes.unwrap();
    assert!(bytes > 0);
    assert_eq!(report.bytes_freed, bytes);
}

#[tokio::test]
async fn keeps_staged_edits_in_tracked_only_mode() {
    let f = live_fixture().await;
    f.set_policy(json!({ "worktreeKeepWhen": "tracked-changes" }));
    write(&format!("{}/tracked.txt", f.worktree), "staged\n");
    git(&f.worktree, &["add", "tracked.txt"]).await;
    let report = swept(&f).await;
    assert_eq!(
        said(&report.entries[0]),
        (Outcome::Kept, "Has uncommitted changes (1 file)")
    );
    assert!(f.exists(&f.worktree));
}

#[tokio::test]
async fn keeps_tracked_edits_that_git_status_hides() {
    for flag in ["--assume-unchanged", "--skip-worktree"] {
        let f = live_fixture().await;
        git(&f.worktree, &["update-index", flag, "tracked.txt"]).await;
        write(&format!("{}/tracked.txt", f.worktree), "hidden edit\n");
        let report = swept(&f).await;
        assert_eq!(report.entries[0].outcome, Outcome::Kept, "{flag}");
        assert_eq!(
            read(&format!("{}/tracked.txt", f.worktree)),
            "hidden edit\n"
        );
    }
}

#[cfg(target_os = "linux")]
async fn git_with_input(cwd: &str, args: &[&str], input: &str) -> String {
    let args = args.iter().map(|arg| (*arg).to_owned()).collect();
    let mut run = GitRun::new("cleanup-test", cwd, args);
    run.stdin = Some(input.to_owned());
    execute_git("git", &run).await.unwrap().stdout
}

/// macOS and Windows file systems reject names that are not valid UTF-8.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn keeps_hidden_edits_to_files_whose_names_are_not_valid_utf8() {
    let f = live_fixture().await;
    let cwd = f.worktree.as_str();
    // Git unquotes C-quoted paths on stdin, which reaches a name a string cannot.
    let quoted = "\"bad-\\377.txt\"";
    let blob = async |content: &str| {
        let out = git_with_input(cwd, &["hash-object", "-w", "--stdin"], content).await;
        out.trim().to_owned()
    };
    let index = |blob: &str| format!("100644 {blob}\t{quoted}\n");
    let original = blob("original\n").await;
    git_with_input(cwd, &["update-index", "--index-info"], &index(&original)).await;
    git_with_input(cwd, &["checkout-index", "--stdin"], &format!("{quoted}\n")).await;
    git(cwd, &["commit", "-m", "bad name"]).await;
    // The committed content moves on while the file on disk keeps the other version.
    let edited = blob("edited\n").await;
    git_with_input(cwd, &["update-index", "--index-info"], &index(&edited)).await;
    git(cwd, &["commit", "-m", "edit"]).await;
    let assume = ["update-index", "--assume-unchanged", "--stdin"];
    git_with_input(cwd, &assume, &format!("{quoted}\n")).await;
    assert_eq!(git(cwd, &["status", "--porcelain"]).await, "");
    let report = swept(&f).await;
    assert_eq!(report.entries[0].outcome, Outcome::Kept);
    let still_there = fs::read_dir(cwd).unwrap().any(|entry| {
        entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with("bad-")
    });
    assert!(still_there);
}

#[tokio::test]
async fn removes_worktrees_whose_flagged_files_are_unchanged_or_outside_a_sparse_checkout() {
    let f = live_fixture().await;
    git(
        &f.worktree,
        &["update-index", "--skip-worktree", "tracked.txt"],
    )
    .await;
    fs::remove_file(format!("{}/tracked.txt", f.worktree)).unwrap();
    git(
        &f.worktree,
        &["update-index", "--assume-unchanged", ".gitignore"],
    )
    .await;
    let report = swept(&f).await;
    assert_eq!(report.entries[0].outcome, Outcome::Removed);
}

#[cfg(unix)]
#[tokio::test]
async fn compares_flagged_tracked_symlinks_by_target() {
    for (target, kind) in [
        ("missing", "symlink"),
        ("tracked.txt", "symlink"),
        ("missing", "file"),
        ("tracked.txt", "file"),
    ] {
        let f = live_fixture().await;
        let link = format!("{}/link", f.worktree);
        symlink("tracked.txt", &link);
        git(&f.worktree, &["add", "link"]).await;
        git(&f.worktree, &["commit", "-m", "link"]).await;
        git(&f.worktree, &["update-index", "--assume-unchanged", "link"]).await;
        fs::remove_file(&link).unwrap();
        // Without core.symlinks, Git checks a link out as a regular file holding its target.
        if kind == "file" {
            git(&f.worktree, &["config", "core.symlinks", "false"]).await;
            write(&link, target);
        } else {
            symlink(target, &link);
        }
        let report = swept(&f).await;
        let entry = &report.entries[0];
        if target == "missing" {
            assert_eq!(entry.outcome, Outcome::Kept, "{kind}");
            assert!(entry.reason.contains("(link)"), "{}", entry.reason);
        } else {
            assert_eq!(entry.outcome, Outcome::Removed, "{kind}: {}", entry.reason);
        }
    }
}

#[tokio::test]
async fn keeps_a_worktree_whose_file_listing_exceeds_the_inspection_limit() {
    for (policy, kind, reason) in [
        (
            "uncommitted-changes",
            "untracked",
            "Local changes exceed the inspection limit",
        ),
        (
            "any-local-files",
            "ignored",
            "Ignored files exceed the inspection limit",
        ),
    ] {
        let f = live_fixture().await;
        f.set_policy(json!({ "worktreeKeepWhen": policy }));
        let many = format!("{}/many", f.worktree);
        let files: Vec<String> = (0..3000)
            .map(|index| {
                if kind == "untracked" {
                    format!("{many}/untracked-file-with-a-long-name-{index}.txt")
                } else {
                    format!("{many}/ignored-directory-with-a-long-name-{index}/.env")
                }
            })
            .collect();
        for file in &files {
            write(file, "local\n");
        }
        let report = swept(&f).await;
        assert_eq!(said(&report.entries[0]), (Outcome::Kept, reason));
        assert!(f.exists(&files[0]));
    }
}

#[tokio::test]
async fn serializes_concurrent_requests_and_returns_each_runs_report() {
    let f = live_fixture().await;
    store(&f, &[&f.worktree]).await;
    let (first, second) = tokio::join!(f.run(), f.run());
    f.service.drain().await;
    let worktrees: Vec<_> = (first.entries.iter().chain(&second.entries))
        .filter(|entry| entry.kind == Kind::Worktree)
        .map(|entry| entry.outcome)
        .collect();
    assert_eq!(worktrees, vec![Outcome::Removed]);
    assert_eq!(f.service.latest_report(), Some(second));
}

fn enable_files(f: &Fixture) {
    f.set_policy(json!({ "browserArtifactsAfterDays": 8, "logsAfterDays": 8 }));
}

fn names(directory: &str) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// What a file category's entry says: kind, outcome, reason, bytes and files.
type Told = (Kind, Outcome, String, Option<u64>, Option<u64>);

fn told(report: &Report, keep: impl Fn(Kind) -> bool) -> Vec<Told> {
    (report.entries.iter())
        .filter(|entry| keep(entry.kind))
        .map(|entry| {
            let reason = entry.reason.clone();
            (entry.kind, entry.outcome, reason, entry.bytes, entry.files)
        })
        .collect()
}

#[tokio::test]
async fn aggregates_expired_artifacts_and_rotated_logs_while_retaining_current_logs() {
    let f = live_fixture().await;
    disable(&f);
    enable_files(&f);
    let (artifacts, logs) = (&f.config.browser_artifacts_dir, &f.config.logs_dir);
    for name in ["one.png", "two.webm"] {
        write(&format!("{artifacts}/{name}"), "capture");
        utime(&format!("{artifacts}/{name}"));
    }
    for name in ["server.log.1", "server.log.2", "server.log"] {
        write(&format!("{logs}/{name}"), "log");
        utime(&format!("{logs}/{name}"));
    }
    let report = swept(&f).await;
    assert_eq!(
        told(&report, |kind| kind != Kind::Worktree),
        vec![
            (
                Kind::BrowserArtifacts,
                Outcome::Removed,
                "Removed 2 browser artifacts".to_owned(),
                Some(14),
                Some(2)
            ),
            (
                Kind::Logs,
                Outcome::Removed,
                "Removed 2 rotated logs".to_owned(),
                Some(6),
                Some(2)
            ),
        ]
    );
    assert_eq!(report.bytes_freed, 20);
    assert_eq!(names(artifacts), Vec::<String>::new());
    assert!(f.exists(&format!("{logs}/server.log")));
    assert!(!f.exists(&format!("{logs}/server.log.1")));
    assert!(!f.exists(&format!("{logs}/server.log.2")));
}

async fn add_thread_log_row(f: &Fixture, id: &str, deleted: bool) {
    let deleted_at = deleted.then_some("2026-01-01T00:00:00.000Z");
    let payload = json!({ "id": id, "deletedAt": deleted_at });
    let payload = payload.to_string();
    let values = [
        ("thread_id", Some(id)),
        ("project_id", Some("project-1")),
        ("deleted_at", deleted_at),
        ("payload_json", Some(payload.as_str())),
    ];
    insert(&f.sql, "orchestration_v2_projection_threads", AT, &values).await;
}

#[tokio::test]
async fn removes_deleted_thread_provider_logs_even_without_retention() {
    let f = fixture().await;
    disable(&f);
    add_thread_log_row(&f, "deleted", true).await;
    add_thread_log_row(&f, "active", false).await;
    let provider = format!("{}/provider", f.config.logs_dir);
    let deleted_log = format!("{provider}/events.deleted.log");
    let deleted_rotated = format!("{deleted_log}.1");
    let active_log = format!("{provider}/events.active.log");
    write(&deleted_log, "deleted");
    write(&deleted_rotated, "deleted rotated");
    write(&active_log, "active");
    swept(&f).await;
    assert!(!f.exists(&deleted_log));
    assert!(!f.exists(&deleted_rotated));
    assert!(f.exists(&active_log));
}

#[tokio::test]
async fn retains_expired_provider_logs_only_for_live_threads() {
    let f = fixture().await;
    disable(&f);
    enable_files(&f);
    add_thread_log_row(&f, "deleted", true).await;
    add_thread_log_row(&f, "active", false).await;
    let provider = format!("{}/provider", f.config.logs_dir);
    let deleted_log = format!("{provider}/events.deleted.log");
    let orphan_log = format!("{provider}/events.orphan.log");
    let active_log = format!("{provider}/events.active.log");
    for log in [&deleted_log, &orphan_log, &active_log] {
        write(log, "events");
        utime(log);
    }
    let report = swept(&f).await;
    let logs = report
        .entries
        .iter()
        .find(|entry| entry.kind == Kind::Logs)
        .unwrap();
    assert_eq!(logs.outcome, Outcome::Removed);
    assert_eq!(logs.files, Some(2));
    assert!(!f.exists(&deleted_log));
    assert!(!f.exists(&orphan_log));
    assert!(f.exists(&active_log));
}

#[cfg(unix)]
#[tokio::test]
async fn skips_dangling_symlinks_during_file_cleanup() {
    for (kind, name, label) in [
        (Kind::Logs, "server.log.1", "rotated logs"),
        (Kind::BrowserArtifacts, "capture.png", "browser artifacts"),
    ] {
        let f = live_fixture().await;
        disable(&f);
        enable_files(&f);
        let directory = if kind == Kind::Logs {
            format!("{}/nested", f.config.logs_dir)
        } else {
            f.config.browser_artifacts_dir.clone()
        };
        mkdir(&directory);
        let expired = format!("{directory}/{name}");
        symlink("missing", &format!("{directory}/00-dangling-{name}"));
        symlink(&directory, &format!("{directory}/01-linked-{name}"));
        write(&expired, "expired");
        utime(&expired);

        let report = swept(&f).await;

        assert_eq!(
            told(&report, |other| other == kind),
            vec![(
                kind,
                Outcome::Removed,
                format!("Removed 1 {label}"),
                Some(7),
                Some(1)
            )]
        );
        assert_eq!(
            names(&directory),
            vec![format!("00-dangling-{name}"), format!("01-linked-{name}")]
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn keeps_or_removes_rotated_logs_behind_a_symlinked_folder() {
    for (linked, outcome, reason) in [
        ("home", Outcome::Removed, "Removed 1 rotated logs"),
        ("logs folder", Outcome::Kept, "No expired files"),
    ] {
        let mut f = live_fixture().await;
        let disk = format!("{}/disk", base(&f));
        mkdir(&format!("{disk}/real/logs"));
        if linked == "home" {
            symlink(&format!("{disk}/real"), &format!("{disk}/home"));
        } else {
            mkdir(&format!("{disk}/home"));
            symlink(&format!("{disk}/real/logs"), &format!("{disk}/home/logs"));
        }
        let log = format!("{disk}/real/logs/server.log.1");
        write(&log, "log");
        utime(&log);
        let config = CleanupConfig {
            logs_dir: format!("{disk}/home/logs"),
            ..f.config.clone()
        };
        let inputs = Arc::clone(&f.fake) as _;
        rebuild(&mut f, inputs, config);
        disable(&f);
        enable_files(&f);
        let report = swept(&f).await;
        let logs: Vec<_> = (report.entries.iter())
            .filter(|entry| entry.kind == Kind::Logs)
            .map(said)
            .collect();
        assert_eq!(logs, vec![(outcome, reason)], "{linked}");
        assert_eq!(f.exists(&log), outcome == Outcome::Kept);
    }
}

#[tokio::test]
async fn reports_git_failures_without_aborting_the_remaining_categories() {
    let mut f = live_fixture().await;
    use_real_removal(&mut f);
    enable_files(&f);
    git(&f.worktree, &["worktree", "lock", &f.worktree]).await;
    let report = swept(&f).await;
    assert_eq!(report.entries[0].outcome, Outcome::Failed);
    assert!(
        report.entries[0]
            .reason
            .contains("git worktree remove: fatal:"),
        "{}",
        report.entries[0].reason
    );
    let kinds: Vec<_> = report.entries.iter().map(|entry| entry.kind).collect();
    assert_eq!(
        kinds,
        vec![Kind::Worktree, Kind::BrowserArtifacts, Kind::Logs]
    );
}

#[cfg(unix)]
#[tokio::test]
async fn keeps_external_rotated_logs_when_a_scanned_directory_is_replaced_by_a_symlink() {
    let f = fixture().await;
    let logs = f.config.logs_dir.clone();
    let nested = format!("{logs}/nested");
    let outside = format!("{}/outside", f.tmp.path().to_str().unwrap());
    let expired = format!("{outside}/server.log.1");
    for directory in [&nested, &outside] {
        std::fs::create_dir_all(directory).unwrap();
    }
    std::fs::write(&expired, "external log").unwrap();
    age_tree(&outside);
    let (scanned, target) = (nested.clone(), outside.clone());
    f.service
        .set_on_read_directory(Arc::new(move |directory: &str| {
            if directory == scanned {
                std::fs::rename(&scanned, format!("{scanned}-original")).unwrap();
                std::os::unix::fs::symlink(&target, &scanned).unwrap();
            }
        }));
    f.set_policy(serde_json::json!({
        "worktreeAfterDays": null,
        "worktreeOnDelete": false,
        "browserArtifactsAfterDays": 8,
        "logsAfterDays": 8,
    }));

    let report = f.run().await;

    assert!(f.exists(&expired));
    let entry = (report.entries.iter())
        .find(|entry| entry.kind == crate::storage_cleanup::Kind::Logs)
        .unwrap();
    assert_eq!(entry.outcome, crate::storage_cleanup::Outcome::Kept);
    assert_eq!(entry.reason, "No expired files");
    assert!(std::fs::symlink_metadata(&nested).unwrap().is_symlink());
}

/// The whole answer, as text, so that null keys and the key order count. Only the times are masked.
#[tokio::test]
async fn answers_a_manual_run_as_node_recorded_it() {
    let golden = include_str!("../../../../fixtures/golden/server.runStorageCleanup/node.ndjson");
    let mut cases = golden
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap());
    let mut recorded = cases.next().unwrap()["exit"]["ok"].take();
    assert!(cases.next().is_none(), "every recorded case is compared");

    let f = fixture().await;
    git(&f.repo, &["worktree", "remove", &f.worktree]).await;
    f.set_threads(Vec::new());
    let folders = [
        format!("{}/repo/leftover-branch", f.config.worktrees_dir),
        format!("{}/scratch/old-folder", f.config.base_dir),
    ];
    for folder in &folders {
        mkdir(folder);
        // One whole block, which every file system stores as such.
        write(&format!("{folder}/notes.txt"), &"n".repeat(4096));
        utime(folder);
    }
    let mut answer =
        crate::server_get_storage_cleanup_report::encode_report(&f.run().await).unwrap();
    for entry in answer["entries"].as_array_mut().unwrap() {
        let path = entry["path"].as_str().unwrap().replace('\\', "/");
        let path = path
            .replace(
                &f.config.worktrees_dir.replace('\\', "/"),
                "<base>/worktrees",
            )
            .replace(&f.config.base_dir.replace('\\', "/"), "<base>");
        entry["path"] = json!(path);
    }
    for report in [&mut recorded, &mut answer] {
        for time in ["startedAt", "finishedAt"] {
            assert!(report[time].is_string());
            report[time] = json!("<time>");
        }
    }
    assert_eq!(answer.to_string(), recorded.to_string());
    assert!(folders.iter().all(|folder| f.exists(folder)));
}
