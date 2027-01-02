#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use futures::FutureExt;
use pretty_assertions::assert_eq;

use super::entry::{cancel, entries, entry, runs, signal, signal_all, start, transaction};
use super::*;
use crate::workflows::workflow::ask_kinds::{WorkflowOptions, workflow};
use crate::workflows::workflow::tests::services_of_a_step;
use crate::workflows::workflow::{ANY_JSON, Codec, SchemaError, codec_of, text};
use crate::workflows::workflow_forge::{IssueQuery, PullRequestQuery};

type Calls = Arc<Mutex<Vec<Value>>>;

fn at(address: &SignalAddress) -> Value {
    match address {
        SignalAddress::Run { run_id, wait } => json!([run_id, wait]),
        SignalAddress::Workflow { workflow, channel } => json!({ workflow: channel }),
    }
}

/// An engine that answers every call and keeps what it was asked.
fn engine(link: &EngineLink) -> Calls {
    let calls = Calls::default();
    let kept = |calls: &Calls, call: Value| calls.lock().unwrap().push(call);
    let [signalled, everyone, started, cancelled, listed] =
        std::array::from_fn(|_| Arc::clone(&calls));
    link.set_current(Some(EngineLinkCurrent {
        signal: Arc::new(move |address, value, SignalOptions { id, ttl }| {
            let call = json!({ "signal": at(&address), "value": value, "id": id, "ttl": ttl });
            kept(&signalled, call);
            std::future::ready(Ok(SignalOutcome::Delivered)).boxed()
        }),
        signal_all: Arc::new(move |EveryoneAt { channel, workflow }, value| {
            let call = json!({ "channel": channel, "workflow": workflow, "value": value });
            kept(&everyone, call);
            std::future::ready(Ok(2)).boxed()
        }),
        start: Arc::new(move |workflow, input, options| {
            assert_eq!(options.parent, None);
            let input = match input {
                Ok(input) => input,
                Err(misfit) => return std::future::ready(Err(misfit.into())).boxed(),
            };
            let (key, version) = (options.idempotency_key, options.version);
            let call = json!({ "start": workflow, "input": input, "key": key, "version": version });
            kept(&started, call);
            let run_id = "child-1".to_owned();
            std::future::ready(Ok(StartResult { run_id })).boxed()
        }),
        cancel: Arc::new(move |run_id, reason| {
            kept(&cancelled, json!({ "cancel": run_id, "reason": reason }));
            std::future::ready(Ok(())).boxed()
        }),
        list: Arc::new(move |filter| {
            let call = json!([
                filter.workflow,
                filter.status,
                filter.key_prefix,
                filter.kind,
                filter.tag,
            ]);
            kept(&listed, call);
            std::future::ready(Ok(Vec::new())).boxed()
        }),
        ended: Arc::new(|_| std::future::ready(Ok(())).boxed()),
        watch_turn: Arc::new(|_, _| std::future::ready(Ok(())).boxed()),
        pool: Arc::new(|_, _, _| {
            let ticket: PoolTicket = Box::new(());
            std::future::ready(Ok(ticket)).boxed()
        }),
    }));
    calls
}

fn message<T>(answer: Result<T, Cause>) -> String {
    match answer {
        Ok(_) => panic!("it did not fail"),
        Err(cause) => text(&cause),
    }
}

#[tokio::test]
async fn a_run_is_busy_until_the_last_of_its_steps_ends_however_it_ends() {
    let in_flight = InFlight::default();
    // Nothing runs, so there is nothing to wait for.
    in_flight.settled("r1").await;
    let mut first = Box::pin(in_flight.track("r1", std::future::pending::<()>()));
    let mut second = Box::pin(in_flight.track("r1", std::future::pending::<()>()));
    assert!(!in_flight.busy("r1"));
    assert!((&mut first).now_or_never().is_none());
    assert!((&mut second).now_or_never().is_none());
    assert!(in_flight.busy("r1") && !in_flight.busy("r2"));
    let mut settled = Box::pin(in_flight.settled("r1"));
    assert!((&mut settled).now_or_never().is_none());
    drop(first);
    assert!((&mut settled).now_or_never().is_none());
    assert!(in_flight.busy("r1"));
    drop(second);
    settled.await;
    assert!(!in_flight.busy("r1"));
    assert_eq!(in_flight.track("r1", async { 7 }).await, 7);
    assert!(!in_flight.busy("r1"));
}

#[tokio::test]
async fn a_step_cannot_reach_other_runs_before_the_engine_is_up() {
    let (step, _, link, _fixture) = services_of_a_step().await;
    let address = SignalAddress::Run {
        run_id: "r2".to_owned(),
        wait: "go".to_owned(),
    };
    let down = "The workflow engine is not up.";
    let send = || step.signals.send(address.clone(), json!(1), None, None);
    let sent = send().await;
    // Nothing is wrong with the step, so trying it again at once would not help.
    assert!(matches!(sent, Err(Cause::Die(_))));
    assert_eq!(message(sent), down);
    let everyone = EveryoneAt {
        channel: "ready".into(),
        workflow: None,
    };
    assert_eq!(
        message(step.signals.send_all(everyone, json!(1)).await),
        down
    );
    assert_eq!(message(cancel(&step.runs, "r2", "no").await), down);
    assert_eq!(message(runs(&step.runs, None).await), down);
    // A signal that never left is not counted: the first one sent is still number 0.
    let calls = engine(&link);
    send().await.unwrap();
    assert_eq!(
        calls.lock().unwrap()[0]["id"],
        "run-1/tell/signal/run/r2/go/0"
    );
}

#[tokio::test]
async fn a_signal_is_numbered_by_where_it_goes_unless_it_brings_an_id() {
    let (step, _, link, _fixture) = services_of_a_step().await;
    let calls = engine(&link);
    let to_run = json!({ "runId": "r/2", "wait": "go on" });
    let by_name = json!({ "workflow": "fix", "channel": "é" });
    let by_definition = json!({ "workflow": { "name": "fix", "version": 1 }, "channel": "é" });
    let send = async |address: &Value, options: Option<Value>| {
        let sent = signal(&step.signals, address, json!(1), options.as_ref()).await;
        assert_eq!(sent.unwrap(), SignalOutcome::Delivered);
    };
    send(&to_run, None).await;
    send(&by_name, None).await;
    send(&by_definition, Some(json!({ "ttl": 5000 }))).await;
    send(&to_run, Some(json!({ "id": "mine", "ttl": "1 hour" }))).await;
    send(&to_run, None).await;
    let run = json!(["r/2", "go on"]);
    let key = json!({ "fix": "é" });
    let own = "run-1/tell/signal";
    let call = |at: &Value, id: String, ttl: Value| json!({ "signal": at, "value": 1, "id": id, "ttl": ttl });
    assert_eq!(
        *calls.lock().unwrap(),
        [
            call(&run, format!("{own}/run/r%2F2/go%20on/0"), json!(null)),
            call(&key, format!("{own}/key/fix/%C3%A9/0"), json!(null)),
            call(&key, format!("{own}/key/fix/%C3%A9/1"), json!(5000)),
            call(&run, "mine".to_owned(), json!("1 hour")),
            // The one with an id of its own was counted too.
            call(&run, format!("{own}/run/r%2F2/go%20on/2"), json!(null)),
        ]
    );
}

#[tokio::test]
async fn a_call_refuses_an_option_or_address_it_does_not_take() {
    let (step, _, link, _fixture) = services_of_a_step().await;
    let calls = engine(&link);
    let signalled = async |address: Value, options: Option<Value>| {
        message(signal(&step.signals, &address, json!(1), options.as_ref()).await)
    };
    let to_run = || json!({ "runId": "r2", "wait": "go" });
    assert_eq!(
        signalled(json!({ "runId": "r2", "wait": "go", "channel": "x" }), None).await,
        "signal's address does not take `channel`. It takes `runId`, `wait`."
    );
    assert_eq!(
        signalled(json!({ "workflow": "fix", "key": "x" }), None).await,
        "signal's address does not take `key`. It takes `workflow`, `channel`."
    );
    assert_eq!(
        signalled(to_run(), Some(json!({ "timeout": 1 }))).await,
        "signal does not take `timeout`. It takes `id`, `ttl`."
    );
    signalled(json!({ "runId": "r2" }), None).await;
    signalled(json!({ "channel": "ready" }), None).await;
    let address = json!({ "channel": "ready", "wait": "go" });
    assert_eq!(
        message(signal_all(&step.signals, &address, json!(1)).await),
        "signalAll's address does not take `wait`. It takes `channel`, `workflow`."
    );
    assert_eq!(
        message(runs(&step.runs, Some(&json!({ "prefix": "x" }))).await),
        "runs does not take `prefix`. It takes `workflow`, `status`, `keyPrefix`, `kind`, `tag`."
    );
    assert!(calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn everyone_on_a_channel_is_woken_in_one_workflow_or_in_all_of_them() {
    let (step, _, link, _fixture) = services_of_a_step().await;
    let calls = engine(&link);
    for address in [
        json!({ "channel": "ready" }),
        json!({ "channel": "ready", "workflow": "fix" }),
        json!({ "channel": "ready", "workflow": { "name": "fix" } }),
    ] {
        let woken = signal_all(&step.signals, &address, json!(1)).await;
        assert_eq!(woken.unwrap(), 2);
    }
    let call = |workflow| json!({ "channel": "ready", "workflow": workflow, "value": 1 });
    assert_eq!(
        *calls.lock().unwrap(),
        [call(json!(null)), call(json!("fix")), call(json!("fix"))]
    );
}

#[tokio::test]
async fn a_run_cannot_cancel_itself_and_can_cancel_and_find_others() {
    let (step, _, link, _fixture) = services_of_a_step().await;
    let calls = engine(&link);
    assert_eq!(
        message(cancel(&step.runs, "run-1", "no").await),
        "A run cannot cancel itself. End it from its body with `stop`."
    );
    cancel(&step.runs, "r2", "not needed").await.unwrap();
    let filter = json!({
        "workflow": { "name": "fix" },
        "status": "paused",
        "keyPrefix": "pr-",
        "kind": "review",
        "tag": "pr",
    });
    runs(&step.runs, Some(&filter)).await.unwrap();
    runs(&step.runs, None).await.unwrap();
    assert_eq!(
        *calls.lock().unwrap(),
        [
            json!({ "cancel": "r2", "reason": "not needed" }),
            json!(["fix", "paused", "pr-", "review", "pr"]),
            json!([null, null, null, null, null]),
        ]
    );
}

/// Each beside what the TypeScript engine does with the same filter or address.
#[tokio::test]
async fn a_null_finds_nothing_and_names_no_workflow_where_one_left_out_means_all() {
    let (step, _, link, _fixture) = services_of_a_step().await;
    let calls = engine(&link);
    for given in [json!(null), json!(5), json!(true)] {
        for key in ["status", "kind", "tag"] {
            let found = runs(&step.runs, Some(&json!({ "workflow": "fix", key: given }))).await;
            assert_eq!(found.unwrap(), []);
        }
    }
    let nobody = json!({ "channel": "ready", "workflow": null });
    let one = signal(&step.signals, &nobody, json!(1), None).await;
    let all = signal_all(&step.signals, &nobody, json!(1)).await;
    let listed = runs(&step.runs, Some(&json!({ "workflow": null, "tag": null }))).await;
    let said = "Cannot read properties of null (reading 'name')";
    assert_eq!([message(one), message(all), message(listed)], [said; 3]);
    assert!(calls.lock().unwrap().is_empty());

    let any_key = json!({ "keyPrefix": null });
    runs(&step.runs, Some(&any_key)).await.unwrap();
    let all = json!([null, null, null, null, null]);
    assert_eq!(*calls.lock().unwrap(), [all]);
}

#[tokio::test]
async fn a_channel_or_an_id_may_be_a_number() {
    let (step, _, link, _fixture) = services_of_a_step().await;
    let calls = engine(&link);
    let address = json!({ "workflow": "fix", "channel": 5 });
    for options in [None, Some(json!({ "id": 77 }))] {
        let sent = signal(&step.signals, &address, json!(1), options.as_ref()).await;
        assert_eq!(sent.unwrap(), SignalOutcome::Delivered);
    }
    let woken = signal_all(&step.signals, &json!({ "channel": 5 }), json!(1)).await;
    assert_eq!(woken.unwrap(), 2);
    let call = |id: &str| json!({ "signal": { "fix": 5.0 }, "value": 1, "id": id, "ttl": null });
    assert_eq!(
        *calls.lock().unwrap(),
        [
            call("run-1/tell/signal/key/fix/5/0"),
            call("77.0"),
            json!({ "channel": 5.0, "workflow": null, "value": 1 }),
        ]
    );
}

#[tokio::test]
async fn a_step_starts_a_run_with_its_payload_as_the_schema_writes_it() {
    let (step, _, link, _fixture) = services_of_a_step().await;
    let calls = engine(&link);
    // A date the schema keeps as text.
    let day = Codec::new(
        |day: &u32| match day {
            1..=31 => Ok(json!(format!("day {day}"))),
            _ => Err(SchemaError {
                message: "Expected a day".to_owned(),
            }),
        },
        |_| Ok(1),
    );
    let options = WorkflowOptions {
        version: 3,
        payload: day,
        returns: ANY_JSON.clone(),
        resume_after: None,
        pools: None,
        triggers: Vec::new(),
        asks: None,
        on_end: None,
    };
    let child = workflow("child", options, Arc::new(|_, _| panic!("it ran here"))).unwrap();
    let started = start(&step.runs, &child, &7, &json!({ "key": "pr-7" })).await;
    assert_eq!(started.unwrap().run_id, "child-1");
    let misfit = start(&step.runs, &child, &40, &json!({ "key": "pr-7" })).await;
    assert_eq!(
        message(misfit),
        "The payload does not fit workflow child: Expected a day"
    );
    let unnamed = start(&step.runs, &child, &7, &json!({ "id": "pr-7" })).await;
    assert_eq!(
        message(unnamed),
        "start does not take `id`. It takes `key`."
    );
    let once = json!({ "start": "child", "input": "day 7", "key": "pr-7", "version": 3 });
    assert_eq!(*calls.lock().unwrap(), [once]);

    // An earlier run under the key is the answer, whatever this payload is.
    let mut current = link.current().unwrap();
    current.start = Arc::new(|_, _, _| {
        let run_id = "earlier".to_owned();
        std::future::ready(Ok(StartResult { run_id })).boxed()
    });
    link.set_current(Some(current));
    let again = start(&step.runs, &child, &40, &json!({ "key": "pr-7" })).await;
    assert_eq!(again.unwrap().run_id, "earlier");
}

#[tokio::test]
async fn a_step_without_a_forge_is_told_so() {
    let (step, ..) = services_of_a_step().await;
    let issues = step.forge.issues_list(&IssueQuery::default()).await;
    assert_eq!(
        message(issues.map_err(Cause::from)),
        "Issues are not available to workflows on this server."
    );
    let pull_requests = step
        .forge
        .pull_requests_list(&PullRequestQuery::default())
        .await;
    assert!(pull_requests.is_err());
}

#[tokio::test]
async fn keys_are_listed_by_a_prefix_read_as_it_is_written() {
    let (_, store, _, fixture) = services_of_a_step().await;
    for key in ["a_b/2", "a_b/1", "a_b/\u{1F680}", "axb/1", "a_c"] {
        store.set(key, "1").await.unwrap();
    }
    let listed: Vec<String> = (store.list("a_b/").await.unwrap().into_iter())
        .map(|(key, _)| key)
        .collect();
    assert_eq!(listed, ["a_b/1", "a_b/2", "a_b/\u{1F680}"]);
    assert_eq!(store.list("").await.unwrap().len(), 5);

    fixture.adjust(1_000);
    store.set("a_c", "2").await.unwrap();
    assert_eq!(store.get("a_c").await.unwrap().as_deref(), Some("2"));
    let updated: String = fixture
        .sql
        .run(|connection| {
            connection
                .query_row(
                    "SELECT updated_at FROM workflow_store WHERE key = 'a_c'",
                    [],
                    |row| row.get(0),
                )
                .unwrap()
        })
        .await;
    assert_eq!(updated, "1970-01-01T00:00:01.000Z");
    store.delete("a_c").await.unwrap();
    assert_eq!(store.get("a_c").await.unwrap(), None);
}

#[tokio::test]
async fn an_entry_holds_what_its_schema_reads() {
    let (_, store, ..) = services_of_a_step().await;
    let count = entry("count", codec_of::<u32>());
    assert_eq!(count.get(&store).await.unwrap(), None);
    count.set(&store, &3).await.unwrap();
    assert_eq!(count.get(&store).await.unwrap(), Some(3));
    let added = count.update(&store, |now| now.map(|now| now + 1)).await;
    assert_eq!(added.unwrap(), Some(4));
    let gone = count.update(&store, |_| None).await;
    assert_eq!(gone.unwrap(), None);
    assert_eq!(store.get("count").await.unwrap(), None);
    count.set(&store, &5).await.unwrap();
    count.delete(&store).await.unwrap();
    assert_eq!(count.get(&store).await.unwrap(), None);
}

#[tokio::test]
async fn a_value_that_does_not_fit_says_which_key_and_stays_as_it_was() {
    let (_, store, ..) = services_of_a_step().await;
    let only_small = Codec::new(
        |value: &u32| match value {
            0..=9 => Ok(json!(value)),
            _ => Err(SchemaError {
                message: "Expected a digit".to_owned(),
            }),
        },
        |value| {
            let digit = value.as_u64().and_then(|value| u32::try_from(value).ok());
            digit.ok_or_else(|| SchemaError {
                message: "Expected number".to_owned(),
            })
        },
    );
    let digit = entry("digits/1", only_small.clone());
    let problem = |key: &str, problem: &str| {
        format!("The stored value at {key} does not fit its schema: SchemaError({problem})")
    };
    digit.set(&store, &3).await.unwrap();
    let too_big = digit.set(&store, &10).await;
    assert!(matches!(too_big, Err(Cause::Fail(_))));
    assert_eq!(message(too_big), problem("digits/1", "Expected a digit"));
    let too_big = digit.update(&store, |_| Some(10)).await;
    assert_eq!(message(too_big), problem("digits/1", "Expected a digit"));
    assert_eq!(digit.get(&store).await.unwrap(), Some(3));

    let listed = entries(&store, "digits/", &only_small).await.unwrap();
    assert_eq!(listed, [("digits/1".to_owned(), 3)]);
    store.set("digits/2", "\"x\"").await.unwrap();
    let listed = entries(&store, "digits/", &only_small).await;
    assert_eq!(message(listed), problem("digits/2", "Expected number"));
    store.set("digits/1", "{").await.unwrap();
    assert_eq!(
        message(digit.get(&store).await),
        problem("digits/1", "Expected a valid JSON string")
    );
}

#[tokio::test]
async fn several_writes_happen_together_or_not_at_all() {
    let (_, store, ..) = services_of_a_step().await;
    let count = entry("count", codec_of::<u32>());
    let refused = transaction(&store, async {
        count.set(&store, &1).await?;
        Err::<(), _>(Cause::die("no"))
    });
    assert_eq!(message(refused.await), "no");
    assert_eq!(count.get(&store).await.unwrap(), None);
    // Runs that count on one key at the same time: all of them wait for the same transaction, so
    // each would read before any of them wrote.
    let go = tokio::sync::Notify::new();
    let mut held = Box::pin(transaction(&store, async {
        go.notified().await;
        Ok(())
    }));
    assert!((&mut held).now_or_never().is_none());
    let add = |now: Option<u32>| Some(now.unwrap_or_default() + 1);
    let adding = (0..20).map(|_| count.update(&store, add));
    let mut adding = Box::pin(futures::future::join_all(adding));
    assert!((&mut adding).now_or_never().is_none());
    go.notify_one();
    held.await.unwrap();
    for added in adding.await {
        added.unwrap();
    }
    assert_eq!(count.get(&store).await.unwrap(), Some(20));
}
