#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::cell::RefCell;
use std::collections::HashSet;
use std::sync::atomic::{AtomicI64, Ordering};

use ortres_store::migrations::run_migration_module;
use pretty_assertions::assert_eq;

use super::waits::MailPut;
use super::*;
use crate::milestones::milestone_hub;
use crate::workflows::run_references::step_references;
use crate::workflows::workflows::{SignalAddress, WrittenText};

thread_local! {
    static PLANS: RefCell<Option<Vec<String>>> = const { RefCell::new(None) };
}

/// Keeps how SQLite would run each statement while a test asks for it.
pub(super) fn explain(
    connection: &Connection,
    sql: &str,
    params: &[&(dyn ToSql + Sync)],
) -> rusqlite::Result<()> {
    if PLANS.with_borrow(Option::is_none) {
        return Ok(());
    }
    let plan: Vec<String> = connection
        .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?
        .query_map(params_from_iter(params), |row| row.get("detail"))?
        .collect::<rusqlite::Result<_>>()?;
    PLANS.with_borrow_mut(|plans| plans.get_or_insert_default().extend(plan));
    Ok(())
}

async fn plan_of<T>(read: impl Future<Output = rusqlite::Result<T>>) -> Vec<String> {
    PLANS.set(Some(Vec::new()));
    let answer = read.await;
    let plan = PLANS.take().unwrap();
    assert!(answer.is_ok());
    plan
}

/// A store on a database the Rust migrations built, with a clock that starts at the epoch.
pub(crate) struct Fixture {
    pub(crate) store: WorkflowStore,
    pub(crate) hub: MilestoneHub,
    pub(crate) sql: SqlClient,
    pub(crate) now: Arc<AtomicI64>,
}

impl Fixture {
    pub(crate) fn new() -> Self {
        let connection = Connection::open_in_memory().unwrap();
        for id in [133, 136, 137, 138, 145] {
            run_migration_module(id, &connection).unwrap();
        }
        let now = Arc::new(AtomicI64::new(0));
        let clock: Clock = {
            let now = Arc::clone(&now);
            Arc::new(move || now.load(Ordering::SeqCst))
        };
        let hub = milestone_hub::make(Arc::clone(&clock));
        let sql = SqlClient::new(connection);
        Self {
            store: make(sql.clone(), clock, Some(hub.clone())),
            hub,
            sql,
            now,
        }
    }

    pub(crate) fn adjust(&self, millis: i64) {
        self.now.fetch_add(millis, Ordering::SeqCst);
    }
}

fn run(run_id: &str, workflow: &str, key: &str) -> RunStarted {
    RunStarted {
        run_id: run_id.to_owned(),
        workflow: workflow.to_owned(),
        version: 1.0,
        engine_tag: format!("{workflow}@1"),
        idempotency_key: key.to_owned(),
        input: json!({}),
        parent: None,
    }
}

fn wait(run_id: &str, name: &str, workflow: &str) -> WaitOpened {
    WaitOpened {
        run_id: run_id.to_owned(),
        name: name.to_owned(),
        workflow: workflow.to_owned(),
        key: None,
        token: format!("token-{name}"),
        schema_json: "{}".to_owned(),
        request_json: None,
        watch_json: None,
        deadline: None,
    }
}

fn at_run(run_id: &str, wait: &str) -> SignalAddress {
    SignalAddress::Run {
        run_id: run_id.to_owned(),
        wait: wait.to_owned(),
    }
}

fn at_channel(workflow: &str, channel: &str) -> SignalAddress {
    SignalAddress::Workflow {
        workflow: workflow.to_owned(),
        channel: channel.into(),
    }
}

fn mail(signal_id: &str, address: SignalAddress, value_json: &str, expires_at: &str) -> MailPut {
    MailPut {
        signal_id: signal_id.to_owned(),
        address,
        value_json: value_json.to_owned(),
        expires_at: expires_at.to_owned(),
    }
}

fn ids(runs: &[RunSummaryRow]) -> Vec<&str> {
    runs.iter().map(|run| run.run_id.as_str()).collect()
}

fn sorted_ids(runs: &[RunSummaryRow]) -> Vec<&str> {
    let mut ids = ids(runs);
    ids.sort_unstable();
    ids
}

const NEVER: &str = "2999-01-01T00:00:00.000Z";

#[tokio::test]
async fn a_run_still_waits_while_one_of_the_things_it_started_side_by_side_is_out() {
    let Fixture { store, .. } = Fixture::new();
    store.run_started(&run("r1", "duo", "k")).await.unwrap();
    // Started again under its key: nothing changed, so nobody is told.
    let mut told = store.changes();
    store.run_started(&run("r1", "duo", "k")).await.unwrap();
    assert!(told.is_empty());
    let now = async || {
        let run = store.run("r1").await.unwrap().unwrap();
        (run.status.clone(), run.detail.clone())
    };
    store.step_started("r1", "left", "agent").await.unwrap();
    store.step_started("r1", "right", "agent").await.unwrap();
    store.step_started("r1", "approve", "ask").await.unwrap();
    store
        .run_status("r1", "waiting", Some("agent left"))
        .await
        .unwrap();
    assert!(told.recv().await.is_some());

    store
        .step_ended("r1", "left", "completed", None)
        .await
        .unwrap();
    store.run_resumed("r1").await.unwrap();
    assert_eq!(
        now().await,
        ("waiting".to_owned(), Some("agent right".to_owned()))
    );

    store
        .step_ended("r1", "right", "completed", None)
        .await
        .unwrap();
    store.run_resumed("r1").await.unwrap();
    assert_eq!(
        now().await,
        ("waiting".to_owned(), Some("approve".to_owned()))
    );

    store
        .step_ended("r1", "approve", "completed", None)
        .await
        .unwrap();
    store.run_resumed("r1").await.unwrap();
    assert_eq!(now().await, ("running".to_owned(), None));

    // One of them failed and paused the run: the others ending do not take that back.
    store.step_started("r1", "again", "agent").await.unwrap();
    store.step_started("r1", "beside", "agent").await.unwrap();
    store.step_started("r1", "later", "wait").await.unwrap();
    store
        .run_paused("r1", "again gave up", Some(true))
        .await
        .unwrap();
    store
        .step_ended("r1", "beside", "completed", None)
        .await
        .unwrap();
    store.run_resumed("r1").await.unwrap();
    store
        .run_status("r1", "waiting", Some("later"))
        .await
        .unwrap();
    let paused = store.run("r1").await.unwrap().unwrap();
    assert_eq!(
        (
            paused.status.as_str(),
            paused.detail.as_deref(),
            paused.pauses,
            paused.held
        ),
        ("paused", Some("again gave up"), 1, 1)
    );
    // The sweep's resume is for the pause it read, not for one that came after it.
    assert!(store.run_unpaused("r1", None).await.unwrap());
    store.run_paused("r1", "gave up again", None).await.unwrap();
    let current = CurrentPause {
        pauses: 1,
        updated_at: paused.updated_at.clone(),
    };
    assert!(!store.run_unpaused("r1", Some(&current)).await.unwrap());
    assert_eq!(store.run("r1").await.unwrap().unwrap().status, "paused");
}

#[tokio::test]
async fn a_key_is_taken_by_the_first_run_started_under_it_whatever_its_version() {
    let Fixture { store, .. } = Fixture::new();
    for version in [1.0, 2.0] {
        store
            .run_started(&RunStarted {
                version,
                engine_tag: format!("fix@{version}"),
                ..run(&format!("r{version}"), "fix", "k")
            })
            .await
            .unwrap();
    }
    assert!(store.run("r2").await.unwrap().is_none());
    let taken = store.run_by_key("fix", "k").await.unwrap().unwrap();
    assert_eq!(taken.run_id, "r1");
}

#[tokio::test]
async fn pages_of_runs_list_every_run_once() {
    let fixture = Fixture::new();
    let store = &fixture.store;
    for index in 0..5 {
        let run_id = format!("r{index}");
        store
            .run_started(&run(&run_id, "intake", &format!("hook:{index}")))
            .await
            .unwrap();
    }
    let of_intake = RunsWhere {
        workflow: Some("intake".to_owned()),
        ..RunsWhere::default()
    };
    let every = store.runs_where(&of_intake).await.unwrap();
    let all: Vec<String> = ids(&every).into_iter().map(str::to_owned).collect();
    assert_eq!(all.len(), 5);
    let mut paged = Vec::new();
    let mut before: Option<String> = None;
    loop {
        let page = store
            .runs_where(&RunsWhere {
                workflow: Some("intake".to_owned()),
                before: before.clone(),
                limit: Some(2),
                ..RunsWhere::default()
            })
            .await
            .unwrap();
        let page_ids: Vec<String> = page.iter().map(|run| run.run_id.clone()).collect();
        paged.extend(page_ids.iter().cloned());
        if page.len() < 2 {
            break;
        }
        before = page_ids.last().cloned();
    }
    assert_eq!(paged, all);
}

#[tokio::test]
async fn a_waiting_run_older_than_500_newer_runs_is_still_listed() {
    let fixture = Fixture::new();
    let store = &fixture.store;
    store
        .run_started(&run("waiting-old", "gate", "old"))
        .await
        .unwrap();
    fixture
        .sql
        .run(|connection| {
            connection
                .execute(
                    "UPDATE workflow_runs SET status = 'waiting' WHERE run_id = 'waiting-old'",
                    [],
                )
                .map(|_| ())
        })
        .await
        .unwrap();
    fixture.adjust(1);
    for index in 0..501 {
        let run_id = format!("new-{index}");
        store
            .run_started(&run(&run_id, "gate", &run_id))
            .await
            .unwrap();
        store
            .run_ended(&run_id, "completed", None, &Value::Null)
            .await
            .unwrap();
    }
    let every = store.runs(None).await.unwrap();
    let listed = ids(&every);
    assert!(listed.contains(&"waiting-old"), "{}", listed.len());
    assert!(listed.len() <= 501);
    let waiting = store.runs(Some("waiting")).await.unwrap();
    assert_eq!(ids(&waiting), ["waiting-old"]);
}

#[tokio::test]
async fn a_run_of_a_version_that_is_not_whole_is_read_like_any_other() {
    let Fixture { store, sql, .. } = Fixture::new();
    store.run_started(&run("r1", "fix", "k1")).await.unwrap();
    store.run_started(&run("r2", "fix", "k2")).await.unwrap();
    sql.run(|connection| {
        let half =
            "UPDATE workflow_runs SET version = 1.5, engine_tag = 'fix@1.5' WHERE run_id = ?";
        connection.execute(half, ["r2"]).unwrap();
    })
    .await;
    let versions = |runs: &[RunSummaryRow]| -> Vec<f64> {
        let mut versions: Vec<f64> = runs.iter().map(|run| run.version).collect();
        versions.sort_by(f64::total_cmp);
        versions
    };
    assert_eq!(versions(&store.runs(None).await.unwrap()), [1.0, 1.5]);
    let running = store.runs(Some("running")).await.unwrap();
    assert_eq!(versions(&running), [1.0, 1.5]);
    let found = store.runs_where(&RunsWhere::default()).await.unwrap();
    assert_eq!(versions(&found), [1.0, 1.5]);
    assert_eq!(store.every_run("running").await.unwrap().len(), 2);
    assert_eq!(store.run("r2").await.unwrap().unwrap().version, 1.5);
    let unfinished = store.unfinished().await.unwrap();
    assert!(unfinished.iter().any(|run| run.version == 1.5));
}

/// The rows of a list are `RunSummaryRow`s, which have no input: that part of the TypeScript case
/// is the type. What is left is that lists do not select it.
#[tokio::test]
async fn lists_of_runs_leave_out_what_each_run_was_started_with() {
    let Fixture { store, .. } = Fixture::new();
    let input = json!({ "payload": "x".repeat(20_000) });
    store
        .run_started(&RunStarted {
            input: input.clone(),
            ..run("r1", "intake", "k")
        })
        .await
        .unwrap();
    let of_workflow = RunsWhere {
        workflow: Some("intake".to_owned()),
        ..RunsWhere::default()
    };
    assert_eq!(ids(&store.runs(None).await.unwrap()), ["r1"]);
    assert_eq!(ids(&store.runs(Some("running")).await.unwrap()), ["r1"]);
    assert_eq!(ids(&store.runs_where(&of_workflow).await.unwrap()), ["r1"]);
    assert!(!rows::SUMMARY_COLUMNS.contains("input_json"));
    let one = store.run("r1").await.unwrap().unwrap();
    assert_eq!(json_value(one.input_json.as_ref().unwrap()).unwrap(), input);
}

fn issue(title: &str, url: Option<&str>, state: Option<&str>) -> ReferenceInput {
    ReferenceInput {
        kind: "issue".to_owned(),
        key: "i1".to_owned(),
        address: json!({ "scope": "me/app", "key": "1" }),
        title: title.to_owned(),
        url: url.map(str::to_owned),
        state: state.map(str::to_owned),
    }
}

#[tokio::test]
async fn keeps_each_thing_a_run_touched_once_with_what_the_latest_touch_knew() {
    let Fixture { store, .. } = Fixture::new();
    let first = issue("Crash", Some("https://x/1"), Some("open"));
    store.reference_noted("r1", None, &first).await.unwrap();
    let seen = issue("", None, None);
    store
        .reference_noted("r1", Some("triage"), &seen)
        .await
        .unwrap();
    // A kind the engine has never heard of comes back as it went in.
    let machine = ReferenceInput {
        kind: "machine".to_owned(),
        key: "m1".to_owned(),
        address: json!({ "id": [1, 2] }),
        title: "box".to_owned(),
        url: None,
        state: None,
    };
    store
        .reference_noted("r1", Some("make"), &machine)
        .await
        .unwrap();
    let closed = issue("Crash at noon", None, Some("closed"));
    store
        .reference_noted("r1", Some("fix"), &closed)
        .await
        .unwrap();
    // Seen again by a step that already touched it, with nothing new: nobody is told.
    let told = store.changes();
    store
        .reference_noted("r1", Some("triage"), &seen)
        .await
        .unwrap();
    assert!(told.is_empty());
    assert_eq!(
        store.references("r1").await.unwrap(),
        [
            WorkflowRunReference {
                kind: "issue".to_owned(),
                key: "i1".to_owned(),
                address: json!({ "scope": "me/app", "key": "1" }),
                title: "Crash at noon".to_owned(),
                url: Some("https://x/1".to_owned()),
                state: Some("closed".to_owned()),
                steps: vec!["triage".to_owned(), "fix".to_owned()],
                origin: "trigger".to_owned(),
            },
            WorkflowRunReference {
                kind: "machine".to_owned(),
                key: "m1".to_owned(),
                address: json!({ "id": [1, 2] }),
                title: "box".to_owned(),
                url: None,
                state: None,
                steps: vec!["make".to_owned()],
                origin: "step".to_owned(),
            },
        ]
    );
    assert_eq!(store.references("r2").await.unwrap(), []);
}

#[tokio::test]
async fn counts_what_waits_on_a_person_and_finds_the_runs_latest_agent_thread() {
    let Fixture { store, .. } = Fixture::new();
    let counts = |needs_you, active, total| WorkflowCounts {
        needs_you,
        active,
        total,
    };
    assert_eq!(store.counts().await.unwrap(), counts(0, 0, 0));
    for run_id in ["r1", "r2", "r3"] {
        store
            .run_started(&run(run_id, "fix", run_id))
            .await
            .unwrap();
    }
    store
        .run_paused("r1", "the build failed", None)
        .await
        .unwrap();
    let end = store.run_ended("r3", "completed", None, &Value::Null);
    assert!(end.await.unwrap());
    // A second ending, such as a cancel that lost the race, is not recorded and says so.
    let late = store.run_ended("r3", "cancelled", Some("late"), &Value::Null);
    assert!(!late.await.unwrap());
    assert_eq!(store.run("r3").await.unwrap().unwrap().status, "completed");
    // Every run still going, with no list limit: the guard on dropping a version reads this.
    assert_eq!(store.unfinished().await.unwrap().len(), 2);
    store
        .wait_opened(&WaitOpened {
            request_json: Some("{\"title\":\"Merge?\"}".to_owned()),
            ..wait("r2", "merge", "fix")
        })
        .await
        .unwrap();
    // A paused run and an open question each wait on someone; a plain wait does not.
    store.wait_opened(&wait("r2", "ci", "fix")).await.unwrap();
    assert_eq!(store.counts().await.unwrap(), counts(2, 2, 3));

    assert_eq!(store.latest_thread("r2").await.unwrap(), None);
    store.step_started("r2", "write", "agent").await.unwrap();
    store
        .step_thread("r2", "write", "thread-1", None, "turn-1")
        .await
        .unwrap();
    store.step_started("r2", "review", "agent").await.unwrap();
    store
        .step_thread("r2", "review", "thread-2", Some("env-b"), "turn-2")
        .await
        .unwrap();
    assert_eq!(
        store.latest_thread("r2").await.unwrap(),
        Some(LatestThread {
            thread_id: "thread-2".to_owned(),
            environment_id: Some("env-b".to_owned()),
        })
    );
    // The read names no order.
    let mut running = store.running_threads("r2").await.unwrap();
    running.sort_by(|one, other| one.thread_id.cmp(&other.thread_id));
    assert_eq!(
        running,
        [
            RunningThread {
                name: "write".to_owned(),
                thread_id: "thread-1".to_owned(),
                environment: None,
                turn_id: Some("turn-1".to_owned()),
            },
            RunningThread {
                name: "review".to_owned(),
                thread_id: "thread-2".to_owned(),
                environment: Some("env-b".to_owned()),
                turn_id: Some("turn-2".to_owned()),
            },
        ]
    );
}

#[tokio::test]
async fn a_long_step_result_is_cut_without_leaving_half_an_emoji() {
    let Fixture { store, .. } = Fixture::new();
    store.step_started("r1", "write", "step").await.unwrap();
    let long = json!(format!("{}\u{1F680}tail", "a".repeat(7_998)));
    store.step_result("r1", "write", &long, None).await.unwrap();
    let steps = store.steps("r1").await.unwrap();
    // The cut is of the JSON text, which opens with a quote.
    assert_eq!(
        json_value(steps[0].result_json.as_ref().unwrap()).unwrap(),
        json!(format!("\"{}…", "a".repeat(7_998)))
    );
}

#[tokio::test]
async fn what_a_long_agent_step_said_is_cut_without_leaving_half_an_emoji() {
    let Fixture { store, .. } = Fixture::new();
    store.step_started("r1", "write", "agent").await.unwrap();
    let said = format!("{}\u{1F680}tail", "a".repeat(7_999));
    store
        .step_result("r1", "write", &Value::Null, Some(&said))
        .await
        .unwrap();
    let steps = store.steps("r1").await.unwrap();
    assert_eq!(
        steps[0].said.as_deref(),
        Some(format!("{}…", "a".repeat(7_999)).as_str())
    );
}

#[tokio::test]
async fn a_long_failure_detail_is_cut_without_leaving_half_an_emoji() {
    let Fixture { store, .. } = Fixture::new();
    store.run_started(&run("r1", "fail", "k")).await.unwrap();
    store.step_started("r1", "work", "step").await.unwrap();
    let detail = format!("{}\u{1F680}tail", "a".repeat(1_999));
    store
        .step_ended("r1", "work", "failed", Some(&detail))
        .await
        .unwrap();
    store.run_paused("r1", &detail, None).await.unwrap();
    let steps = store.steps("r1").await.unwrap();
    let run = store.run("r1").await.unwrap().unwrap();
    assert_eq!(steps[0].detail, Some("a".repeat(1_999)));
    assert_eq!(run.detail, Some("a".repeat(1_999)));
}

#[tokio::test]
async fn a_long_run_title_is_cut_without_leaving_half_an_emoji() {
    let Fixture { store, .. } = Fixture::new();
    store.run_started(&run("r1", "titled", "k")).await.unwrap();
    let title = format!("{}\u{1F680}tail", "a".repeat(199));
    store.run_title("r1", &title).await.unwrap();
    let run = store.run("r1").await.unwrap().unwrap();
    assert_eq!(run.title, "a".repeat(199));
}

#[tokio::test]
async fn one_buffered_signal_goes_to_one_wait_and_a_claimed_wait_keeps_what_woke_it() {
    let fixture = Fixture::new();
    let store = &fixture.store;
    let open = async |run_id: &str| {
        store
            .run_started(&run(run_id, "gate", run_id))
            .await
            .unwrap();
        store
            .wait_opened(&WaitOpened {
                key: Some("ready".into()),
                token: format!("token-{run_id}"),
                ..wait(run_id, "go", "gate")
            })
            .await
            .unwrap();
    };
    let none = HashSet::new();
    let still_open = async || {
        let open = store.wait_at(&at_run("r2", "go")).await.unwrap();
        open.is_some()
    };
    open("r1").await;
    open("r2").await;
    // The parts of an address are kept apart: this one is for another workflow's other key.
    store
        .mail_put(&mail("other", at_channel("gate:ready", "x"), "1", NEVER))
        .await
        .unwrap();
    let elsewhere = [at_channel("gate", "ready:x")];
    let next = store.mail_next(&elsewhere, &none);
    assert!(next.await.unwrap().is_none());

    let ready = at_channel("gate", "ready");
    store
        .mail_put(&mail("s1", ready.clone(), "\"yes\"", NEVER))
        .await
        .unwrap();
    let woke = json!({ "expired": false, "value": "yes" });
    assert_eq!(
        store.mail_deliver("s1", "r1", "go", &woke).await.unwrap(),
        MailDeliverOutcome::Delivered
    );
    // The second wait finds the signal gone and stays open for the next one.
    assert_eq!(
        store.mail_deliver("s1", "r2", "go", &woke).await.unwrap(),
        MailDeliverOutcome::Gone
    );
    assert!(still_open().await);
    assert!(store.signal_seen("s1").await.unwrap());
    // Nor can the id, sent again straight to that wait, claim it: one id wakes one wait.
    let again = store.wait_signalled("r2", "go", &woke, Some("s1"));
    assert!(!again.await.unwrap());
    assert!(still_open().await);
    // And a kept copy of an id that already woke a wait straight wakes none: the two sends of a
    // retry that overlapped, one buffered and one delivered.
    store
        .mail_put(&mail("s1", ready.clone(), "\"yes\"", NEVER))
        .await
        .unwrap();
    assert_eq!(
        store.mail_deliver("s1", "r2", "go", &woke).await.unwrap(),
        MailDeliverOutcome::Gone
    );
    assert!(still_open().await);
    // It is dropped, so a wait looking through its mail is not handed it again.
    let next = store.mail_next(std::slice::from_ref(&ready), &none).await;
    assert!(next.unwrap().is_none());
    // A wait that is already claimed takes no second wake.
    assert_eq!(
        store
            .mail_deliver("other", "r1", "go", &woke)
            .await
            .unwrap(),
        MailDeliverOutcome::Claimed
    );

    // Its wake is redone once the claim has gone unanswered for a while.
    assert!(store.waits_to_wake().await.unwrap().is_empty());
    fixture.adjust(60_000);
    let again = store.waits_to_wake().await.unwrap();
    let again: Vec<_> = again
        .iter()
        .map(|wait| (wait.run_id.as_str(), wait.woke_json.as_deref()))
        .collect();
    assert_eq!(
        again,
        [("r1", Some("{\"expired\":false,\"value\":\"yes\"}"))]
    );

    // An id is remembered as long as its signal could have been kept, so a sender's retry within
    // a long time to live is still the same signal.
    open("r3").await;
    let long = mail(
        "long",
        at_run("r3", "go"),
        "\"yes\"",
        "1970-01-31T00:00:00.000Z",
    );
    store.mail_put(&long).await.unwrap();
    assert_eq!(
        store.mail_deliver("long", "r3", "go", &woke).await.unwrap(),
        MailDeliverOutcome::Delivered
    );
    fixture.adjust(10 * 24 * 60 * 60 * 1_000);
    store.mail_expire().await.unwrap();
    assert!(store.signal_seen("long").await.unwrap());
}

#[tokio::test]
async fn tells_the_milestone_hub_of_each_run_and_question_transition_once() {
    let Fixture { store, hub, .. } = Fixture::new();
    let start = run("r1", "review", "k");
    let ask = async |name: &str, request: Value| {
        store
            .wait_opened(&WaitOpened {
                request_json: Some(json_text(&request).unwrap()),
                ..wait("r1", name, "review")
            })
            .await
            .unwrap();
    };
    let signal = async |name: &str, expired: bool, value: Value| {
        let woke = json!({ "expired": expired, "value": value });
        store.wait_signalled("r1", name, &woke, None).await.unwrap();
    };
    store.run_started(&start).await.unwrap();
    store.run_started(&start).await.unwrap();
    ask("approve", json!({ "title": "Ship it?" })).await;
    ask("approve", json!({ "title": "Ship it?" })).await;
    // A wait nobody is asked is no question.
    store
        .wait_opened(&wait("r1", "checks", "review"))
        .await
        .unwrap();
    signal("approve", false, json!(true)).await;
    signal("approve", false, json!(false)).await;
    signal("checks", false, Value::Null).await;
    ask("later", json!({})).await;
    signal("later", true, Value::Null).await;
    ask("last", json!({ "title": "Anything else?" })).await;
    store.run_paused("r1", "agent failed", None).await.unwrap();
    store
        .run_paused("r1", "agent failed again", None)
        .await
        .unwrap();
    store.run_unpaused("r1", None).await.unwrap();
    store.run_unpaused("r1", None).await.unwrap();
    // A run another run invoked is muted unless asked for, as a subagent's thread is.
    store
        .run_started(&RunStarted {
            parent: Some(RunParent {
                run_id: "r1".to_owned(),
                wait: "child".to_owned(),
            }),
            ..run("r2", "review", "child")
        })
        .await
        .unwrap();
    store
        .run_ended("r1", "cancelled", Some("stopped by a person"), &Value::Null)
        .await
        .unwrap();
    store
        .run_ended("r1", "completed", None, &Value::Null)
        .await
        .unwrap();

    let (muted, _) = hub.recent(None, None, None);
    assert!(muted.iter().all(|event| event["workflowRunId"] != "r2"));
    let everything = json!({ "includeSubagentChildren": true });
    let (events, _) = hub.recent(None, None, Some(&everything));
    let told: Vec<Value> = events
        .into_iter()
        .map(|mut event| {
            let fields = event.as_object_mut().unwrap();
            fields.remove("id").unwrap();
            fields.remove("occurredAt").unwrap();
            event
        })
        .collect();
    let expected: Vec<Value> = [
        json!({ "type": "workflow.run_started" }),
        json!({ "type": "workflow.needs_input", "step": "approve", "question": "Ship it?" }),
        json!({ "type": "workflow.input_resolved", "step": "approve", "resolution": "answered" }),
        json!({ "type": "workflow.needs_input", "step": "later", "question": "later" }),
        json!({ "type": "workflow.input_resolved", "step": "later", "resolution": "expired" }),
        json!({ "type": "workflow.needs_input", "step": "last", "question": "Anything else?" }),
        json!({ "type": "workflow.run_paused", "reason": "agent failed" }),
        json!({ "type": "workflow.run_resumed" }),
        json!({
            "type": "workflow.run_started",
            "isSubagentChild": true,
            "workflowRunId": "r2",
            "runTitle": "review child",
            "parentWorkflowRunId": "r1",
        }),
        json!({ "type": "workflow.input_resolved", "step": "last", "resolution": "cancelled" }),
        json!({
            "type": "workflow.run_ended",
            "outcome": "cancelled",
            "detail": "stopped by a person",
        }),
    ]
    .into_iter()
    .map(|news| {
        let mut event = json!({
            "projectId": null,
            "threadId": null,
            "parentThreadId": null,
            "actor": { "type": "system" },
            "isSubagentChild": false,
            "workflowRunId": "r1",
            "workflow": "review",
            "runTitle": "review k",
            "parentWorkflowRunId": null,
        });
        let fields = event.as_object_mut().unwrap();
        fields.extend(news.as_object().unwrap().clone());
        event
    })
    .collect();
    assert_eq!(told, expected);
}

async fn started(fixture: &Fixture, run_id: &str, workflow: &str, parent: Option<RunParent>) {
    fixture.adjust(1_000);
    fixture
        .store
        .run_started(&RunStarted {
            input: json!({ "body": "a webhook payload" }),
            parent,
            ..run(run_id, workflow, run_id)
        })
        .await
        .unwrap();
}

fn child_of(run_id: &str) -> Option<RunParent> {
    Some(RunParent {
        run_id: run_id.to_owned(),
        wait: "w".to_owned(),
    })
}

#[tokio::test]
async fn a_skipped_top_level_run_drops_the_input_it_started_with_other_ends_keep_theirs() {
    let fixture = Fixture::new();
    let store = &fixture.store;
    started(&fixture, "skipped", "intake", None).await;
    started(&fixture, "stopped", "intake", None).await;
    started(&fixture, "child", "intake", child_of("stopped")).await;
    for (run_id, status, detail) in [
        ("skipped", "skipped", "only a ping"),
        ("stopped", "stopped", "no need"),
        ("child", "skipped", "nothing to do"),
    ] {
        store
            .run_ended(run_id, status, Some(detail), &Value::Null)
            .await
            .unwrap();
    }
    let input = async |run_id: &str| store.run(run_id).await.unwrap().unwrap().input_json;
    assert!(input("skipped").await.is_none());
    assert!(input("stopped").await.is_some());
    assert!(input("child").await.is_some());
}

async fn end_skipped(store: &WorkflowStore, run_id: &str) {
    store
        .run_ended(run_id, "skipped", Some("only a ping"), &Value::Null)
        .await
        .unwrap();
}

#[tokio::test]
async fn keeps_each_workflows_latest_skipped_runs_and_deletes_older_ones_with_their_steps() {
    let fixture = Fixture::new();
    let store = &fixture.store;
    let skipped = async |run_id: &str, workflow: &str| {
        started(&fixture, run_id, workflow, None).await;
        store.step_started(run_id, "look", "step").await.unwrap();
        store
            .step_ended(run_id, "look", "completed", None)
            .await
            .unwrap();
        end_skipped(store, run_id).await;
        store.engine_pruned(run_id).await.unwrap();
    };
    for run_id in ["old1", "old2", "old3", "old4"] {
        skipped(run_id, "intake").await;
    }
    // Not deleted: it did something, its journal is still kept, or it invoked a run.
    started(&fixture, "done", "intake", None).await;
    store
        .run_ended("done", "completed", None, &Value::Null)
        .await
        .unwrap();
    store.engine_pruned("done").await.unwrap();
    started(&fixture, "journaled", "intake", None).await;
    end_skipped(store, "journaled").await;
    skipped("parent", "intake").await;
    started(&fixture, "invoked", "intake", child_of("parent")).await;
    skipped("new1", "intake").await;
    skipped("new2", "intake").await;
    skipped("other", "sweep").await;

    // A small batch leaves the rest to the next sweep.
    assert_eq!(store.prune_skipped(2, 3).await.unwrap(), 3);
    assert_eq!(store.prune_skipped(2, 100).await.unwrap(), 1);
    assert_eq!(store.prune_skipped(2, 100).await.unwrap(), 0);

    assert_eq!(
        sorted_ids(&store.runs(None).await.unwrap()),
        [
            "done",
            "invoked",
            "journaled",
            "new1",
            "new2",
            "other",
            "parent"
        ]
    );
    assert!(store.steps("old1").await.unwrap().is_empty());
    assert_eq!(store.steps("new1").await.unwrap().len(), 1);

    // Keeping none deletes every skipped run the rules allow, in every workflow.
    assert_eq!(store.prune_skipped(0, 100).await.unwrap(), 3);
    assert_eq!(
        sorted_ids(&store.runs(None).await.unwrap()),
        ["done", "invoked", "journaled", "parent"]
    );
}

#[tokio::test]
async fn pruning_keeps_the_keys_of_runs_opened_items_started() {
    let fixture = Fixture::new();
    let store = &fixture.store;
    let keys = [
        "trigger:intake/[\"issues\",\"app\",[],\"\"]:https://tracker.example/issues/1",
        "trigger:intake/[\"pullRequests\",\"app\",[],\"\"]:https://forge.example/pull/1",
        "trigger:intake/every:60000:1970-01-01T00:01:00.000Z",
        "hook:intake/push:first",
    ];
    for (index, key) in keys.iter().enumerate() {
        let run_id = format!("r{index}");
        store
            .run_started(&run(&run_id, "intake", key))
            .await
            .unwrap();
        end_skipped(store, &run_id).await;
        store.engine_pruned(&run_id).await.unwrap();
    }
    assert_eq!(store.prune_skipped(0, 100).await.unwrap(), 4);
    assert!(ids(&store.runs(None).await.unwrap()).is_empty());
    for (index, key) in keys.iter().enumerate() {
        assert_eq!(
            store.opened_run_seen("intake", key).await.unwrap(),
            index < 2,
            "{key}"
        );
    }
}

#[tokio::test]
async fn prunes_past_the_kept_number_when_runs_share_a_start_time_and_tells_watchers_once() {
    let Fixture { store, .. } = Fixture::new();
    // A webhook burst: every run starts in the same instant.
    for run_id in ["a", "b", "c", "d"] {
        store
            .run_started(&run(run_id, "intake", run_id))
            .await
            .unwrap();
        end_skipped(&store, run_id).await;
        store.engine_pruned(run_id).await.unwrap();
    }
    let told = store.changes();
    assert_eq!(store.prune_skipped(2, 100).await.unwrap(), 2);
    assert_eq!(told.len(), 1);
    assert_eq!(store.prune_skipped(2, 100).await.unwrap(), 0);
    assert_eq!(told.len(), 1);
    assert_eq!(sorted_ids(&store.runs(None).await.unwrap()), ["c", "d"]);
}

#[tokio::test]
async fn tells_watchers_of_the_deletions_that_committed_when_a_later_workflows_fails() {
    let fixture = Fixture::new();
    let store = &fixture.store;
    for (run_id, workflow) in [("a1", "a"), ("b1", "b")] {
        started(&fixture, run_id, workflow, None).await;
        end_skipped(store, run_id).await;
        store.engine_pruned(run_id).await.unwrap();
    }
    fixture
        .sql
        .run(|connection| {
            connection.execute_batch(
                "
        CREATE TRIGGER refuse_b BEFORE DELETE ON workflow_runs WHEN OLD.workflow = 'b'
        BEGIN SELECT RAISE(ABORT, 'refused'); END
      ",
            )
        })
        .await
        .unwrap();
    let told = store.changes();
    assert!(store.prune_skipped(0, 100).await.is_err());
    assert_eq!(told.len(), 1);
    assert_eq!(ids(&store.runs(None).await.unwrap()), ["b1"]);
}

#[tokio::test]
async fn reads_that_run_on_every_change_or_sweep_do_not_read_every_run() {
    let Fixture { store, .. } = Fixture::new();
    for (index, status) in ["skipped", "skipped", "completed", "running"]
        .into_iter()
        .enumerate()
    {
        let run_id = format!("r{index}");
        store
            .run_started(&run(&run_id, "intake", &format!("hook:{index}")))
            .await
            .unwrap();
        if status != "running" {
            store
                .run_ended(&run_id, status, None, &Value::Null)
                .await
                .unwrap();
        }
    }
    let intake = RunsWhere {
        workflow: Some("intake".to_owned()),
        ..RunsWhere::default()
    };
    let completed = RunsWhere {
        status: Some("completed".to_owned()),
        ..intake.clone()
    };
    let keys = RunsWhere {
        key_prefix: Some("hook:".to_owned()),
        ..intake.clone()
    };
    let list = plan_of(store.runs(None)).await;
    let list_of_status = plan_of(store.runs(Some("skipped"))).await;
    let prune_skipped = plan_of(store.prune_skipped(1, 100)).await;
    let plans = [
        ("list", list.clone()),
        ("listOfStatus", list_of_status.clone()),
        ("listOfWorkflow", plan_of(store.runs_where(&intake)).await),
        (
            "listOfWorkflowStatus",
            plan_of(store.runs_where(&completed)).await,
        ),
        ("listOfKeys", plan_of(store.runs_where(&keys)).await),
        ("counts", plan_of(store.counts()).await),
        ("unfinished", plan_of(store.unfinished()).await),
        ("untold", plan_of(store.untold()).await),
        ("waitsToWake", plan_of(store.waits_to_wake()).await),
        ("pruneSkipped", prune_skipped.clone()),
    ];
    for (name, plan) in plans {
        assert!(!plan.is_empty(), "{name}");
        // A scan of an index is fine: a partial one holds only the few rows it is for.
        let scans = plan
            .iter()
            .any(|detail| ["SCAN workflow_runs", "SCAN c", "SCAN r"].contains(&detail.as_str()));
        assert!(!scans, "{name}: {plan:?}");
    }
    // A list of one status comes in index order, with no sort of every run of that status.
    assert!(
        !list_of_status
            .iter()
            .any(|detail| detail.contains("TEMP B-TREE")),
        "{list_of_status:?}"
    );
    // The sweep stays on one workflow's skipped runs, not every workflow's.
    assert!(
        prune_skipped
            .iter()
            .filter(|detail| {
                ["SCAN", "SEARCH"].iter().any(|how| {
                    detail.starts_with(&format!("{how} workflow_runs "))
                        || detail.starts_with(&format!("{how} r "))
                })
            })
            .all(|detail| detail.contains("workflow_runs_skipped")),
        "{prune_skipped:?}"
    );
    // The list leaves skipped runs to their own index-ordered half.
    assert!(
        list.iter()
            .any(|detail| detail.contains("workflow_runs_listed")),
        "{list:?}"
    );
    let skipped = RunsWhere {
        status: Some("skipped".to_owned()),
        ..intake
    };
    assert_eq!(
        ids(&store.runs_where(&skipped).await.unwrap()),
        ["r1", "r0"]
    );
}

// One test for each method the TypeScript cases do not reach.

#[tokio::test]
async fn a_failed_step_is_no_progress_and_a_completed_one_starts_the_pauses_again() {
    let Fixture { store, .. } = Fixture::new();
    store.run_started(&run("r1", "fix", "k")).await.unwrap();
    assert_eq!(store.step_started("r1", "a", "step").await.unwrap(), 1);
    store.run_paused("r1", "broke", Some(true)).await.unwrap();
    store.run_unpaused("r1", None).await.unwrap();
    // Unpaused by a person, but their resume has not reached the engine yet.
    let run = store.run("r1").await.unwrap().unwrap();
    assert_eq!((run.pauses, run.held), (1, 1));
    store.run_unheld("r1").await.unwrap();
    assert_eq!(store.run("r1").await.unwrap().unwrap().held, 0);

    assert_eq!(store.step_started("r1", "a", "step").await.unwrap(), 2);
    store
        .step_ended("r1", "a", "failed", Some("no"))
        .await
        .unwrap();
    assert_eq!(store.run("r1").await.unwrap().unwrap().pauses, 1);
    store
        .step_ended("r1", "a", "completed", None)
        .await
        .unwrap();
    assert_eq!(store.run("r1").await.unwrap().unwrap().pauses, 0);
}

#[tokio::test]
async fn run_unheld_leaves_a_pause_that_came_since_as_it_was() {
    let Fixture { store, .. } = Fixture::new();
    store.run_started(&run("r1", "fix", "k")).await.unwrap();
    store.run_paused("r1", "broke", Some(true)).await.unwrap();
    store.run_unheld("r1").await.unwrap();
    assert_eq!(store.run("r1").await.unwrap().unwrap().held, 1);
    store.run_unpaused("r1", None).await.unwrap();
    store.run_paused("r1", "again", Some(false)).await.unwrap();
    assert_eq!(store.run("r1").await.unwrap().unwrap().held, 0);
}

#[tokio::test]
async fn run_tags_replace_what_the_run_had_and_filter_lists_with_the_kind_of_an_open_question() {
    let Fixture { store, .. } = Fixture::new();
    for run_id in ["r1", "r2"] {
        store
            .run_started(&run(run_id, "fix", run_id))
            .await
            .unwrap();
    }
    store.run_tags("r1", &["old".to_owned()]).await.unwrap();
    let tags = ["pr".to_owned(), "backlog".to_owned()];
    store.run_tags("r1", &tags).await.unwrap();
    let run = store.run("r1").await.unwrap().unwrap();
    assert_eq!(run.tags_json, "[\"pr\",\"backlog\"]");
    let tagged = |tag: &str| RunsWhere {
        tag: Some(tag.to_owned()),
        ..RunsWhere::default()
    };
    let listed = store.runs_where(&tagged("backlog")).await.unwrap();
    assert_eq!(ids(&listed), ["r1"]);
    assert!(store.runs_where(&tagged("old")).await.unwrap().is_empty());

    store
        .wait_opened(&WaitOpened {
            request_json: Some("{\"title\":\"Ship?\",\"kind\":\"release\"}".to_owned()),
            ..wait("r2", "ship", "fix")
        })
        .await
        .unwrap();
    let kind = RunsWhere {
        kind: Some("release".to_owned()),
        ..RunsWhere::default()
    };
    assert_eq!(ids(&store.runs_where(&kind).await.unwrap()), ["r2"]);
    let woke = json!({ "expired": false, "value": true });
    store
        .wait_signalled("r2", "ship", &woke, None)
        .await
        .unwrap();
    assert!(store.runs_where(&kind).await.unwrap().is_empty());
    let all = store.runs_where(&RunsWhere::default()).await.unwrap();
    assert_eq!(ids(&all), ["r2", "r1"]);
}

#[tokio::test]
async fn a_list_by_tag_keeps_real_runs_apart_from_more_than_500_newer_skipped_ones() {
    let fixture = Fixture::new();
    let store = &fixture.store;
    store
        .run_started(&run("kept", "sorter", "kept"))
        .await
        .unwrap();
    store.run_tags("kept", &["pr".to_owned()]).await.unwrap();
    fixture
        .sql
        .run(|connection| {
            connection
                .execute_batch(
                    "
          WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 500)
          INSERT INTO workflow_runs (
            run_id, workflow, version, engine_tag, idempotency_key, title, status, pauses,
            started_at, updated_at, ended_at, held, tags_json
          )
          SELECT 'skip-' || i, workflow, version, engine_tag, 'skip-' || i, title, 'skipped', 0,
            '2999-01-01T00:00:00.000Z', '2999-01-01T00:00:00.000Z',
            '2999-01-01T00:00:00.000Z', 0, tags_json
          FROM n, workflow_runs WHERE run_id = 'kept'
        ",
                )
                .unwrap();
        })
        .await;
    let tagged = RunsWhere {
        tag: Some("pr".to_owned()),
        ..RunsWhere::default()
    };
    let listed = store.runs_where(&tagged).await.unwrap();
    assert_eq!(listed.len(), 501);
    assert_eq!(ids(&listed).last(), Some(&"kept"));
    assert!(ids(&store.runs(None).await.unwrap()).contains(&"kept"));
}

#[tokio::test]
async fn a_key_prefix_is_text_and_no_pattern() {
    let Fixture { store, .. } = Fixture::new();
    for key in ["a%1", "ab1", "a%2"] {
        store.run_started(&run(key, "fix", key)).await.unwrap();
    }
    let prefix = RunsWhere {
        key_prefix: Some("a%".to_owned()),
        ..RunsWhere::default()
    };
    let listed = store.runs_where(&prefix).await.unwrap();
    assert_eq!(ids(&listed), ["a%2", "a%1"]);
}

#[tokio::test]
async fn a_wait_opens_closes_and_takes_signals_again_under_a_fresh_wake() {
    let Fixture { store, .. } = Fixture::new();
    store.run_started(&run("r1", "gate", "k")).await.unwrap();
    store.wait_opened(&wait("r1", "go", "gate")).await.unwrap();
    // Opened again by a replay: the wait there keeps its token.
    let again = WaitOpened {
        token: "other".to_owned(),
        ..wait("r1", "go", "gate")
    };
    store.wait_opened(&again).await.unwrap();
    let here = at_run("r1", "go");
    let open = store.wait_at(&here).await.unwrap().unwrap();
    assert_eq!(open.token, "token-go");

    let woke = json!({ "expired": false, "value": 1 });
    let first = store.wait_signalled("r1", "go", &woke, Some("s1"));
    assert!(first.await.unwrap());
    let late = json!({ "expired": false, "value": 2 });
    let second = store.wait_signalled("r1", "go", &late, Some("s2"));
    assert!(!second.await.unwrap());
    // The one that lost left no receipt, so its sender's retry still counts.
    assert!(!store.signal_seen("s2").await.unwrap());
    assert!(store.wait_at(&here).await.unwrap().is_none());
    let claimed = store.waits_claimed("r1").await.unwrap();
    assert_eq!(claimed.len(), 1);
    assert_eq!(
        claimed[0].woke_json.as_deref(),
        Some("{\"expired\":false,\"value\":1}")
    );

    store.wait_reopened("r1", "go", "fresh").await.unwrap();
    let open = store.wait_at(&here).await.unwrap().unwrap();
    assert_eq!((open.token.as_str(), open.woke_json), ("fresh", None));
    assert!(store.waits_claimed("r1").await.unwrap().is_empty());
    store.wait_closed("r1", "go").await.unwrap();
    assert!(store.wait_at(&here).await.unwrap().is_none());
}

#[tokio::test]
async fn finds_waits_by_channel_deadline_question_and_watch() {
    let fixture = Fixture::new();
    let store = &fixture.store;
    let on = |run_id: &str, workflow: &str, name: &str| WaitOpened {
        key: Some("ready".into()),
        ..wait(run_id, name, workflow)
    };
    store.wait_opened(&on("r1", "gate", "a")).await.unwrap();
    fixture.adjust(1);
    store
        .wait_opened(&WaitOpened {
            deadline: Some("1970-01-01T00:00:01.000Z".to_owned()),
            ..on("r2", "gate", "b")
        })
        .await
        .unwrap();
    fixture.adjust(1);
    store
        .wait_opened(&WaitOpened {
            request_json: Some("{}".to_owned()),
            watch_json: Some("{\"kind\":\"pullRequest\"}".to_owned()),
            ..on("r3", "other", "c")
        })
        .await
        .unwrap();
    let names =
        |waits: Vec<WaitRow>| -> Vec<String> { waits.into_iter().map(|wait| wait.name).collect() };
    let first = store.wait_at(&at_channel("gate", "ready")).await.unwrap();
    assert_eq!(first.unwrap().name, "a");
    assert_eq!(
        names(store.waits_on(&"ready".into(), None).await.unwrap()),
        ["a", "b", "c"]
    );
    assert_eq!(
        names(store.waits_on(&"ready".into(), Some("gate")).await.unwrap()),
        ["a", "b"]
    );
    assert!(store.waits_past_deadline().await.unwrap().is_empty());
    fixture.adjust(1_000);
    assert_eq!(names(store.waits_past_deadline().await.unwrap()), ["b"]);
    assert_eq!(names(store.requests().await.unwrap()), ["c"]);
    assert_eq!(names(store.watches().await.unwrap()), ["c"]);
}

#[tokio::test]
async fn a_channel_that_is_a_number_is_kept_as_typescript_kept_it() {
    let fixture = Fixture::new();
    let store = &fixture.store;
    // Beside what the TypeScript server left in `workflow_waits.key`.
    for (number, kept) in [
        (5.0, "5.0"),
        (5.5, "5.5"),
        (0.0, "0.0"),
        (-3.0, "-3.0"),
        (123_456_789_012_345.0, "123456789012345.0"),
    ] {
        let channel = WrittenText::Number(number);
        assert_eq!(channel.kept(), kept);
        let opened = WaitOpened {
            key: Some(channel.clone()),
            ..wait("r1", kept, "gate")
        };
        store.wait_opened(&opened).await.unwrap();
        assert_eq!(store.waits_on(&channel, None).await.unwrap().len(), 1);
        assert_eq!(store.waits_on(&kept.into(), None).await.unwrap().len(), 1);
    }
    let five = SignalAddress::Workflow {
        workflow: "gate".to_owned(),
        channel: WrittenText::Number(5.0),
    };
    let waits = store.wait_at(&five).await.unwrap().unwrap();
    assert_eq!(waits.name, "5.0");
    assert!(store.waits_on(&"5".into(), None).await.unwrap().is_empty());

    store
        .mail_put(&mail("one", five.clone(), "1", NEVER))
        .await
        .unwrap();
    let address: String = fixture
        .sql
        .run(|connection| {
            let read = "SELECT address FROM workflow_mail";
            connection.query_row(read, [], |row| row.get(0)).unwrap()
        })
        .await;
    assert_eq!(address, r#"["key","gate",5]"#);
    let none = HashSet::new();
    let text = store.mail_next(&[at_channel("gate", "5")], &none).await;
    assert!(text.unwrap().is_none());
    let kept = store.mail_next(&[five], &none).await.unwrap();
    assert_eq!(kept.unwrap().signal_id, "one");
}

#[tokio::test]
async fn mail_is_offered_oldest_first_past_what_was_passed_until_deleted_or_expired() {
    let fixture = Fixture::new();
    let store = &fixture.store;
    let here = at_run("r1", "go");
    let channel = at_channel("gate", "ready");
    let soon = "1970-01-01T00:00:01.000Z";
    for kept in [
        mail("one", here.clone(), "1", NEVER),
        mail("two", here.clone(), "2", NEVER),
        mail("three", channel.clone(), "3", soon),
        // Sent again under the same id: the first copy stays.
        mail("one", here.clone(), "9", NEVER),
    ] {
        store.mail_put(&kept).await.unwrap();
    }
    let addresses = [here.clone(), channel.clone()];
    let next = async |passed: &[&str]| {
        let passed = passed.iter().map(|id| (*id).to_owned()).collect();
        let next = store.mail_next(&addresses, &passed).await.unwrap();
        next.map(|mail| (mail.signal_id, mail.value_json, mail.address))
    };
    let kept = |id: &str, value: &str, at: &SignalAddress| {
        Some((id.to_owned(), value.to_owned(), at.clone()))
    };
    assert_eq!(next(&[]).await, kept("one", "1", &here));
    assert_eq!(next(&["one"]).await, kept("two", "2", &here));
    assert_eq!(next(&["one", "two"]).await, kept("three", "3", &channel));
    store.mail_delete("one").await.unwrap();
    assert_eq!(next(&[]).await, kept("two", "2", &here));
    fixture.adjust(1_000);
    store.mail_expire().await.unwrap();
    assert_eq!(next(&["two"]).await, None);
}

#[tokio::test]
async fn a_receipt_is_forgotten_a_week_after_its_signal() {
    let fixture = Fixture::new();
    let store = &fixture.store;
    store.wait_opened(&wait("r1", "go", "gate")).await.unwrap();
    store
        .wait_signalled("r1", "go", &json!({}), Some("s1"))
        .await
        .unwrap();
    fixture.adjust(SIGNAL_IDS_KEPT - 1);
    store.mail_expire().await.unwrap();
    assert!(store.signal_seen("s1").await.unwrap());
    fixture.adjust(1);
    store.mail_expire().await.unwrap();
    assert!(!store.signal_seen("s1").await.unwrap());
}

#[tokio::test]
async fn finds_what_a_sweep_has_to_finish() {
    let fixture = Fixture::new();
    let store = &fixture.store;
    started(&fixture, "parent", "fix", None).await;
    started(&fixture, "child", "fix", child_of("parent")).await;
    let run_ids = |runs: Vec<RunRow>| -> Vec<String> {
        runs.into_iter().map(|run| run.run_id.clone()).collect()
    };
    assert_eq!(run_ids(store.children("parent").await.unwrap()), ["child"]);
    assert_eq!(
        run_ids(store.every_run("running").await.unwrap()),
        ["parent", "child"]
    );
    assert!(store.orphans().await.unwrap().is_empty());

    store.step_started("parent", "work", "step").await.unwrap();
    store
        .run_ended("parent", "cancelled", None, &Value::Null)
        .await
        .unwrap();
    assert_eq!(run_ids(store.orphans().await.unwrap()), ["child"]);
    // Its step still runs, so its journal stays and its cancel is not finished.
    assert!(store.prunable(NEVER, 10).await.unwrap().is_empty());
    assert_eq!(
        run_ids(store.cancels_cut_short("onEnd").await.unwrap()),
        ["parent"]
    );
    store.steps_cancelled("parent", "onEnd", &[]).await.unwrap();
    let steps = store.steps("parent").await.unwrap();
    assert_eq!(
        (steps[0].status.as_str(), steps[0].detail.as_deref()),
        ("failed", Some("cancelled"))
    );
    assert!(store.cancels_cut_short("onEnd").await.unwrap().is_empty());
    assert_eq!(
        store.prunable(NEVER, 10).await.unwrap(),
        [("parent".to_owned(), "fix@1".to_owned())]
    );
    store.engine_pruned("parent").await.unwrap();
    assert!(store.prunable(NEVER, 10).await.unwrap().is_empty());
    assert!(
        store
            .run_ended("child", "completed", None, &json!(1))
            .await
            .unwrap()
    );

    // The cleanup may be tried twice; one that completed is not tried again.
    let to_end = store.runs_to_end("onEnd", 2).await.unwrap();
    assert_eq!((to_end.len(), to_end[0].end_attempts), (1, None));
    store.step_started("parent", "onEnd", "step").await.unwrap();
    store
        .step_ended("parent", "onEnd", "failed", None)
        .await
        .unwrap();
    let to_end = store.runs_to_end("onEnd", 2).await.unwrap();
    assert_eq!((to_end.len(), to_end[0].end_attempts), (1, Some(1)));
    assert!(to_end[0].end_ended_at.is_some());
    store.step_started("parent", "onEnd", "step").await.unwrap();
    assert!(store.runs_to_end("onEnd", 2).await.unwrap().is_empty());
}

#[tokio::test]
async fn an_ended_child_is_untold_until_its_parents_wait_is_claimed() {
    let fixture = Fixture::new();
    let store = &fixture.store;
    started(&fixture, "parent", "fix", None).await;
    store
        .wait_opened(&wait("parent", "w", "fix"))
        .await
        .unwrap();
    started(&fixture, "child", "fix", child_of("parent")).await;
    assert!(store.untold().await.unwrap().is_empty());
    store
        .run_ended("child", "completed", None, &Value::Null)
        .await
        .unwrap();
    assert_eq!(store.untold().await.unwrap()[0].run_id, "child");
    store
        .wait_signalled("parent", "w", &json!({}), None)
        .await
        .unwrap();
    assert!(store.untold().await.unwrap().is_empty());
}

#[tokio::test]
async fn marks_count_up_and_step_details_are_kept() {
    let Fixture { store, .. } = Fixture::new();
    assert_eq!(store.mark("r1", "loop").await.unwrap(), 1);
    assert_eq!(store.mark("r1", "loop").await.unwrap(), 2);
    assert_eq!(store.mark("r2", "loop").await.unwrap(), 1);
    store.step_started("r1", "nap", "sleep").await.unwrap();
    store.step_detail("r1", "nap", "until noon").await.unwrap();
    let steps = store.steps("r1").await.unwrap();
    assert_eq!(steps[0].detail.as_deref(), Some("until noon"));
}

#[tokio::test]
async fn triggers_and_hook_tokens_are_kept_between_starts() {
    let Fixture { store, .. } = Fixture::new();
    assert_eq!(store.trigger_next("t1").await.unwrap(), None);
    store.trigger_set("t1", "a").await.unwrap();
    store.trigger_set("t1", "b").await.unwrap();
    store.trigger_set("t2", "c").await.unwrap();
    assert_eq!(
        store.trigger_next("t1").await.unwrap().as_deref(),
        Some("b")
    );
    store.triggers_keep(&["t2".to_owned()]).await.unwrap();
    assert_eq!(store.trigger_next("t1").await.unwrap(), None);
    assert_eq!(
        store.trigger_next("t2").await.unwrap().as_deref(),
        Some("c")
    );

    assert_eq!(store.hook_token("h", "first").await.unwrap(), "first");
    assert_eq!(store.hook_token("h", "second").await.unwrap(), "first");
}

#[tokio::test]
async fn a_reference_title_keeps_300_units_and_a_step_reaches_the_real_store() {
    let Fixture { store, .. } = Fixture::new();
    let step = step_references(Arc::new(store.clone()), "r1".to_owned(), "look".to_owned());
    let long = format!("{}\u{1F680}", "a".repeat(299));
    step.note(issue(&long, None, None)).await;
    let kept = store.references("r1").await.unwrap();
    assert_eq!(kept[0].steps, ["look"]);
    // `slice` cuts between the halves of the emoji, and SQLite keeps what is left as U+FFFD.
    assert_eq!(kept[0].title, format!("{}\u{FFFD}", "a".repeat(299)));
}

#[tokio::test]
async fn without_a_hub_the_store_writes_and_tells_nobody() {
    let fixture = Fixture::new();
    let store = make(fixture.sql.clone(), Arc::new(|| 0), None);
    store.run_started(&run("r1", "fix", "k")).await.unwrap();
    store
        .wait_opened(&WaitOpened {
            request_json: Some("{}".to_owned()),
            ..wait("r1", "go", "fix")
        })
        .await
        .unwrap();
    let woke = json!({ "expired": false, "value": 1 });
    let claimed = store.wait_signalled("r1", "go", &woke, None);
    assert!(claimed.await.unwrap());
    assert!(fixture.hub.recent(None, None, None).0.is_empty());
}

/// The engine runs a step's bookkeeping on whichever thread is free, so no call may hold what
/// belongs to one thread while it waits for the connection.
#[tokio::test]
async fn every_call_can_move_between_threads() {
    fn movable<T: Send>(_: &T) {}
    let Fixture { store, .. } = Fixture::new();
    let (address, none) = (at_run("r1", "go"), HashSet::new());
    let ready = "ready".into();
    movable(&store.waits_to_wake());
    movable(&store.waits_claimed("r1"));
    movable(&store.orphans());
    movable(&store.prunable(NEVER, 1));
    movable(&store.every_run("paused"));
    movable(&store.unfinished());
    movable(&store.signal_seen("s1"));
    movable(&store.children("r1"));
    movable(&store.runs_to_end("onEnd", 3));
    movable(&store.cancels_cut_short("r1"));
    movable(&store.untold());
    movable(&store.running_threads("r1"));
    movable(&store.wait_at(&address));
    movable(&store.waits_on(&ready, Some("fix")));
    movable(&store.waits_past_deadline());
    movable(&store.requests());
    movable(&store.watches());
    movable(&store.latest_thread("r1"));
    movable(&store.counts());
    movable(&store.run_by_key("fix", "k"));
    movable(&store.runs(None));
    movable(&store.trigger_next("t1"));
    movable(&store.references("r1"));
    movable(&store.run_unpaused("r1", None));
    movable(&store.run_unheld("r1"));
    movable(&store.steps_cancelled("r1", "onEnd", &[]));
    movable(&store.step_thread("r1", "go", "thread-1", None, "turn-1"));
    movable(&store.mark("r1", "told"));
    movable(&store.engine_pruned("r1"));
    movable(&store.prune_skipped(1, 1));
    movable(&store.trigger_set("t1", NEVER));
    movable(&store.triggers_keep(&[]));
    movable(&store.hook_token("h1", "token"));
    movable(&store.mail_next(std::slice::from_ref(&address), &none));
    movable(&store.mail_expire());
}
