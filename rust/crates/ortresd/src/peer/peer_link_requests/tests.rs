#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Mutex, MutexGuard};

use futures::FutureExt as _;
use ortres_orchestration::orchestrator::OrchestratorV2DispatchResult;
use ortres_store::thread_records::records::ThreadRecords;
use pretty_assertions::assert_eq;
use tokio::sync::Notify;

use super::PeerLinkRequestFailureReason as Reason;
use super::*;
use crate::mcp::mcp_invocation_context::{McpCapability, McpThreadCaller};
use crate::peer::peer_mcp_client::ResolvedPeerLink;

const THREAD: &str = "thread:laptop";
const BOX: &str = "environment-box";
const BOX_URL: &str = "https://box.example";
const SLOW_URL: &str = "https://slow.example";
const YEAR_MS: i64 = 365 * 24 * 60 * 60 * 1000;

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap()
}

/// The laptop's thread, as far as its cards go. What a record does to the other cards of a thread
/// is the orchestrator's, with its own tests in `cards/link_request_record/tests.rs`; here a link
/// ends every open card for its address, except those being answered.
struct Thread {
    runs: Mutex<Vec<Value>>,
    deleted_at: Mutex<Value>,
    cards: Mutex<Vec<Value>>,
    dispatched: Mutex<Vec<Value>>,
    /// What the agent hears.
    heard: Mutex<Vec<Value>>,
    reads_fail: AtomicBool,
    records_fail: AtomicBool,
}

fn unavailable() -> OrchestratorError {
    OrchestratorError::Projection {
        thread_id: THREAD.to_owned(),
        cause: None,
    }
}

impl ThreadManagement for Thread {
    fn get_thread_records<'a>(
        &'a self,
        thread_id: &'a str,
        _fields: &'a [ProjectionRecordField],
        _filter: ProjectionRecordFilter,
    ) -> BoxFuture<'a, Result<ThreadRecords, OrchestratorError>> {
        async move {
            assert_eq!(thread_id, THREAD);
            tokio::task::yield_now().await;
            if self.reads_fail.load(Ordering::SeqCst) {
                return Err(unavailable());
            }
            Ok(ThreadRecords {
                thread: json!({ "id": THREAD, "deletedAt": *locked(&self.deleted_at) }),
                runs: locked(&self.runs).clone(),
                turn_items: locked(&self.cards).clone(),
                ..ThreadRecords::default()
            })
        }
        .boxed()
    }

    fn dispatch<'a>(
        &'a self,
        command: &'a Value,
    ) -> BoxFuture<'a, Result<OrchestratorV2DispatchResult, OrchestratorError>> {
        async move {
            tokio::task::yield_now().await;
            if self.records_fail.load(Ordering::SeqCst) {
                return Err(unavailable());
            }
            locked(&self.dispatched).push(command.clone());
            let mut cards = locked(&self.cards);
            let id = &command["turnItemId"];
            let index = cards.iter().position(|card| card["id"] == *id);
            if index.is_some_and(|index| cards[index]["linkStatus"] != "pending") {
                return Ok(OrchestratorV2DispatchResult::default());
            }
            let index = index.unwrap_or_else(|| {
                cards.push(json!({ "id": id, "type": "link_request" }));
                cards.len() - 1
            });
            for (key, value) in command.as_object().unwrap() {
                if ![
                    "type",
                    "commandId",
                    "turnItemId",
                    "wake",
                    "answeringTurnItemIds",
                ]
                .contains(&key.as_str())
                {
                    cards[index][key] = value.clone();
                }
            }
            if let Some(wake) = command.get("wake") {
                locked(&self.heard).push(wake.clone());
            }
            if command["linkStatus"] == "linked" {
                let answering = command["answeringTurnItemIds"].as_array().unwrap();
                let url = cards[index]["url"].clone();
                for card in cards.iter_mut() {
                    if card["linkStatus"] == "pending"
                        && !url.is_null()
                        && card["url"] == url
                        && !answering.contains(&card["id"])
                    {
                        card["linkStatus"] = json!("cancelled");
                    }
                }
            }
            Ok(OrchestratorV2DispatchResult::default())
        }
        .boxed()
    }
}

/// The links of the laptop, and the box at the other end of them.
struct Links {
    enabled: AtomicBool,
    broken: AtomicBool,
    now: Arc<AtomicI64>,
    stored: Mutex<HashMap<String, PeerLink>>,
    /// Codes the box minted and nobody used.
    codes: Mutex<HashSet<String>>,
    made: Mutex<Vec<PeerLinkCreateInput>>,
    /// A link with this access, or to the slow machine, waits for `release`.
    held_access: Option<&'static str>,
    reached: Notify,
    release: Notify,
}

impl Links {
    fn store(&self, access: &str) {
        let link = PeerLink {
            environment_id: BOX.to_owned(),
            label: "Box".to_owned(),
            urls: vec![BOX_URL.to_owned()],
            access: access.to_owned(),
            expires_at: self.now.load(Ordering::SeqCst) + YEAR_MS,
        };
        locked(&self.stored).insert(BOX.to_owned(), link);
    }

    fn linked(&self) -> Option<PeerLink> {
        locked(&self.stored).get(BOX).cloned()
    }
}

impl PeerLinks for Links {
    fn enabled(&self) -> BoxFuture<'_, bool> {
        std::future::ready(self.enabled.load(Ordering::SeqCst)).boxed()
    }

    fn get<'a>(
        &'a self,
        environment_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<PeerLink>, PeerLinkError>> {
        let found = if self.broken.load(Ordering::SeqCst) {
            Err(PeerLinkError::new(
                PeerLinkErrorReason::Storage,
                "Linked environments could not be read.".to_owned(),
            ))
        } else {
            Ok(locked(&self.stored).get(environment_id).cloned())
        };
        std::future::ready(found).boxed()
    }

    fn resolve<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<ResolvedPeerLink, PeerLinkError>> {
        panic!("a request reaches no linked environment")
    }

    fn record_outcome<'a>(&'a self, _: &'a str, _: Option<&'a str>) -> BoxFuture<'a, ()> {
        panic!("a request calls no linked environment")
    }

    fn record_expiry<'a>(&'a self, _: &'a str, _: i64) -> BoxFuture<'a, ()> {
        panic!("a request calls no linked environment")
    }
}

impl LinkPeer for Links {
    fn link(&self, input: PeerLinkCreateInput) -> BoxFuture<'_, Result<PeerLink, PeerLinkError>> {
        async move {
            locked(&self.made).push(input.clone());
            if input.url == SLOW_URL || self.held_access == Some(input.access.as_str()) {
                self.reached.notify_one();
                self.release.notified().await;
            }
            let reaches_box = std::iter::once(&input.url)
                .chain(&input.alternate_urls)
                .any(|url| url == BOX_URL);
            if !reaches_box {
                return Err(PeerLinkError::new(
                    PeerLinkErrorReason::Unreachable,
                    format!("{} did not answer.", input.url),
                ));
            }
            if !locked(&self.codes).remove(&input.pairing_code) {
                return Err(PeerLinkError::new(
                    PeerLinkErrorReason::PairingRejected,
                    "Box refused the pairing code.".to_owned(),
                ));
            }
            self.store(&input.access);
            Ok(self.linked().unwrap())
        }
        .boxed()
    }
}

struct Laptop {
    requests: Arc<PeerLinkRequests>,
    thread: Arc<Thread>,
    links: Arc<Links>,
    now: Arc<AtomicI64>,
}

fn laptop() -> Laptop {
    laptop_holding(None)
}

/// The laptop with its agent mid-turn.
fn laptop_holding(held_access: Option<&'static str>) -> Laptop {
    let thread = Arc::new(Thread {
        runs: Mutex::new(vec![
            run("run:earlier", 1, "completed"),
            run("run:laptop", 2, "running"),
            run("run:queued", 3, "queued"),
        ]),
        deleted_at: Mutex::default(),
        cards: Mutex::default(),
        dispatched: Mutex::default(),
        heard: Mutex::default(),
        reads_fail: false.into(),
        records_fail: false.into(),
    });
    let now = Arc::new(AtomicI64::new(1_700_000_000_000));
    let links = Arc::new(Links {
        enabled: true.into(),
        broken: false.into(),
        now: Arc::clone(&now),
        stored: Mutex::default(),
        codes: Mutex::default(),
        made: Mutex::default(),
        held_access,
        reached: Notify::new(),
        release: Notify::new(),
    });
    let clock = Arc::clone(&now);
    let requests = Arc::new(make(PeerLinkRequestsDependencies {
        thread_management: Arc::clone(&thread) as Arc<dyn ThreadManagement>,
        peer_links: Arc::clone(&links) as Arc<dyn PeerLinks>,
        link_peer: Arc::clone(&links) as Arc<dyn LinkPeer>,
        now: Arc::new(move || clock.load(Ordering::SeqCst)),
    }));
    Laptop {
        requests,
        thread,
        links,
        now,
    }
}

fn run(id: &str, ordinal: u32, status: &str) -> Value {
    json!({
        "id": id,
        "ordinal": ordinal,
        "status": status,
        "providerInstanceId": "codex",
        "rootNodeId": format!("{id}:root"),
    })
}

fn scope(session: &str) -> McpInvocationScope {
    McpInvocationScope {
        environment_id: "environment-laptop".to_owned(),
        capabilities: HashSet::from([McpCapability::Orchestration]),
        issued_at: 1.0,
        request_namespace: session.to_owned(),
        thread: Some(McpThreadCaller {
            thread_id: THREAD.to_owned(),
            provider_session_id: session.to_owned(),
            provider_instance_id: "codex".to_owned(),
            subagent: false,
        }),
        client: None,
        linked_environments: None,
        runtime_mode_ceiling: None,
        workflows: false,
        origin: None,
        forge: None,
    }
}

fn at_box() -> EnvironmentLinkInput {
    EnvironmentLinkInput {
        url: Some(BOX_URL.to_owned()),
        ..EnvironmentLinkInput::default()
    }
}

fn named_box() -> EnvironmentLinkInput {
    EnvironmentLinkInput {
        environment_id: Some(BOX.to_owned()),
        ..EnvironmentLinkInput::default()
    }
}

fn keyed(input: EnvironmentLinkInput, key: &str) -> EnvironmentLinkInput {
    EnvironmentLinkInput {
        client_request_id: Some(key.to_owned()),
        ..input
    }
}

fn link_with(code: &str, access: &str) -> PeerLinkCreateInput {
    PeerLinkCreateInput {
        url: BOX_URL.to_owned(),
        alternate_urls: Vec::new(),
        pairing_code: code.to_owned(),
        access: access.to_owned(),
        expected_environment_id: None,
        expected_label: None,
    }
}

fn linked_box(access: &str) -> EnvironmentLinkResult {
    EnvironmentLinkResult::Linked {
        environment_id: BOX.to_owned(),
        label: "Box".to_owned(),
        access: access.to_owned(),
    }
}

impl Laptop {
    async fn call(
        &self,
        input: EnvironmentLinkInput,
    ) -> Result<EnvironmentLinkResult, OrchestratorMcpFailure> {
        self.requests
            .request(&scope("provider-session:laptop"), input)
            .await
    }

    /// Asks, and gives the id of the card that shows.
    async fn ask(&self, input: EnvironmentLinkInput) -> String {
        match self.call(input).await.expect("asked") {
            EnvironmentLinkResult::Pending { turn_item_id } => turn_item_id,
            other => panic!("expected a card, not {other:?}"),
        }
    }

    async fn answer(
        &self,
        turn_item_id: &str,
        answer: PeerLinkRequestAnswer,
    ) -> Result<(), PeerLinkRequestError> {
        self.requests
            .answer(PeerLinkRequestAnswerInput {
                thread_id: THREAD.to_owned(),
                turn_item_id: turn_item_id.to_owned(),
                answer,
            })
            .await
    }

    fn mint_code(&self, code: &str) -> String {
        locked(&self.links.codes).insert(code.to_owned());
        code.to_owned()
    }

    fn card(&self, id: &str) -> Value {
        let cards = locked(&self.thread.cards);
        cards.iter().find(|card| card["id"] == id).unwrap().clone()
    }

    fn cards(&self) -> usize {
        locked(&self.thread.cards).len()
    }

    fn heard(&self) -> Vec<Value> {
        locked(&self.thread.heard).clone()
    }

    fn links_made(&self) -> usize {
        locked(&self.links.made).len()
    }

    /// Everything the thread was told.
    fn told(&self) -> String {
        json!(*locked(&self.thread.dispatched)).to_string()
    }

    fn end_run(&self) {
        *locked(&self.thread.runs) = vec![run("run:laptop", 2, "completed")];
    }
}

#[tokio::test]
async fn the_agent_asks_without_waiting_and_the_user_links_the_box_after_its_turn_ended() {
    let a = laptop();
    let input = EnvironmentLinkInput {
        reason: Some("Run the suite on the box.".to_owned()),
        requested_access: Some("approval-required".to_owned()),
        ..keyed(at_box(), "link box")
    };
    let id = a.ask(input).await;
    assert_eq!(
        id,
        "turn-item:link-request:thread%3Alaptop:provider-session%3Alaptop:link%20box"
    );
    // Anything can answer at an address as the box, so the card names no machine.
    assert_eq!(
        *locked(&a.thread.dispatched),
        [json!({
            "type": "link_request.record",
            "commandId": "command:mcp:provider-session%3Alaptop:link-pending:link%20box",
            "threadId": THREAD,
            "runId": "run:laptop",
            "nodeId": "run:laptop:root",
            "turnItemId": id,
            "url": BOX_URL,
            "reason": "Run the suite on the box.",
            "requestedAccess": "approval-required",
            "linkStatus": "pending",
        })]
    );

    // The agent ends its turn; the card stays answerable.
    a.end_run();
    // The user's client mints a code on the box and picks more than the agent suggested.
    let code = a.mint_code("box-code");
    let answer = PeerLinkRequestAnswer::Link(link_with(&code, "auto"));
    a.answer(&id, answer).await.expect("answered");
    assert_eq!(a.links.linked().expect("linked").access, "auto");
    let wake = json!({
        "messageId": format!("message:link-request:{id}"),
        "text": "The user linked Box with auto access. Pass environmentId environment-box to act there.",
        "notification": {
            "source": { "kind": "background_task" },
            "outcome": "completed",
            "summary": "Linked Box",
        },
    });
    assert_eq!(
        locked(&a.thread.dispatched)[1],
        json!({
            "type": "link_request.record",
            "commandId": format!("link-request:{id}:linked"),
            "threadId": THREAD,
            "runId": "run:laptop",
            "nodeId": "run:laptop:root",
            "turnItemId": id,
            "url": BOX_URL,
            "reason": "Run the suite on the box.",
            "requestedAccess": "approval-required",
            "linkStatus": "linked",
            "linkedEnvironmentId": BOX,
            "linkedLabel": "Box",
            "linkedAccess": "auto",
            "wake": wake,
            "answeringTurnItemIds": [id],
        })
    );
    // The code appears in nothing the thread recorded or the agent received.
    assert!(!a.told().contains(&code));

    // A card is answered once.
    let again = a.answer(&id, PeerLinkRequestAnswer::Decline).await;
    assert_eq!(again.expect_err("again").reason, Reason::AlreadyAnswered);

    // A retry that lost the first result gets the card's outcome, and records nothing.
    let retried = a.call(keyed(at_box(), "link box")).await;
    assert_eq!(retried.expect("retried"), linked_box("auto"));
    assert_eq!(locked(&a.thread.dispatched).len(), 2);
    assert_eq!(a.heard().len(), 1);
}

#[tokio::test]
async fn a_retry_of_a_pending_request_returns_pending_and_shows_no_second_card() {
    let a = laptop();
    let first = a.ask(keyed(at_box(), "link-box")).await;
    assert_eq!(a.ask(keyed(at_box(), "link-box")).await, first);
    assert_eq!(a.cards(), 1);
    // Without a key every call is a request of its own.
    let other = a.ask(at_box()).await;
    assert_ne!(other, a.ask(at_box()).await);
    assert_eq!(a.cards(), 3);
}

#[tokio::test]
async fn a_new_mcp_credential_reusing_a_client_request_id_gets_a_card_of_its_own() {
    let a = laptop();
    let first = a.ask(keyed(at_box(), "link")).await;
    let later = a
        .requests
        .request(
            &scope("provider-session:laptop-2"),
            keyed(named_box(), "link"),
        )
        .await
        .expect("asked");
    let EnvironmentLinkResult::Pending { turn_item_id } = later else {
        panic!("expected a card");
    };
    assert_ne!(turn_item_id, first);
    assert_eq!(a.cards(), 2);
}

#[tokio::test]
async fn a_declined_request_links_nothing_and_tells_the_agent() {
    let a = laptop();
    let id = a.ask(keyed(at_box(), "link-box")).await;
    a.answer(&id, PeerLinkRequestAnswer::Decline)
        .await
        .expect("answered");
    assert_eq!(a.links_made(), 0);
    assert_eq!(a.card(&id)["linkStatus"], "declined");
    let heard = a.heard();
    assert_eq!(heard.len(), 1);
    assert_eq!(
        heard[0]["text"],
        "The user declined to link https://box.example."
    );
    assert_eq!(heard[0]["notification"]["outcome"], "cancelled");
    assert_eq!(
        heard[0]["notification"]["summary"],
        "Declined to link https://box.example"
    );
    let retried = a.call(keyed(at_box(), "link-box")).await;
    assert_eq!(retried.expect("retried"), EnvironmentLinkResult::Declined);
}

#[tokio::test]
async fn stopping_the_thread_closes_its_open_card_which_then_takes_no_answer() {
    let a = laptop();
    let id = a.ask(keyed(at_box(), "link-box")).await;
    locked(&a.thread.cards)[0]["linkStatus"] = json!("cancelled");
    let code = a.mint_code("late-code");
    let answer = PeerLinkRequestAnswer::Link(link_with(&code, "auto"));
    let late = a.answer(&id, answer).await.expect_err("late");
    assert_eq!(late.reason, Reason::AlreadyAnswered);
    assert_eq!(late.to_string(), "This link request was already answered.");
    assert_eq!(a.links_made(), 0);
    assert!(a.heard().is_empty());
    let retried = a.call(keyed(at_box(), "link-box")).await;
    assert_eq!(retried.expect("retried"), EnvironmentLinkResult::Cancelled);
}

#[tokio::test]
async fn a_steer_that_restarts_the_turn_leaves_its_open_card_answerable() {
    let a = laptop();
    let id = a.ask(at_box()).await;
    locked(&a.thread.runs)[1]["rootNodeId"] = json!("node:laptop:root:2");
    let code = a.mint_code("box-code");
    let answer = PeerLinkRequestAnswer::Link(link_with(&code, "auto"));
    a.answer(&id, answer).await.expect("answered");
    // The card keeps the node it was asked from, and the agent hears the answer.
    assert_eq!(a.card(&id)["linkStatus"], "linked");
    assert_eq!(a.card(&id)["nodeId"], "run:laptop:root");
    assert_eq!(a.heard().len(), 1);
}

#[tokio::test]
async fn a_slow_machine_holds_up_only_its_own_cards_answer() {
    let a = laptop();
    let slow = EnvironmentLinkInput {
        url: Some(SLOW_URL.to_owned()),
        ..EnvironmentLinkInput::default()
    };
    let slow = a.ask(slow).await;
    let other = a.ask(at_box()).await;
    let answer = PeerLinkRequestAnswer::Link(PeerLinkCreateInput {
        url: SLOW_URL.to_owned(),
        ..link_with("code", "auto")
    });
    let answered = async {
        a.links.reached.notified().await;
        // While the slow machine holds its card, the user answers the other one.
        a.answer(&other, PeerLinkRequestAnswer::Decline)
            .await
            .expect("answered");
        assert_eq!(a.card(&other)["linkStatus"], "declined");
        assert_eq!(a.card(&slow)["linkStatus"], "pending");
        a.links.release.notify_one();
    };
    let (slow_answer, ()) = futures::join!(a.answer(&slow, answer), answered);
    slow_answer.expect("answered");
    assert_eq!(a.card(&slow)["linkStatus"], "failed");
}

#[tokio::test]
async fn a_code_the_box_refuses_fails_the_request_with_its_reason_and_links_nothing() {
    let a = laptop();
    let id = a.ask(keyed(at_box(), "link-box")).await;
    let answer = PeerLinkRequestAnswer::Link(link_with("not-a-real-code", "auto"));
    a.answer(&id, answer).await.expect("answered");
    assert_eq!(a.card(&id)["linkStatus"], "failed");
    assert_eq!(a.card(&id)["failure"], "Box refused the pairing code.");
    let heard = a.heard();
    assert_eq!(heard[0]["notification"]["outcome"], "failed");
    assert_eq!(
        heard[0]["notification"]["summary"],
        "Could not link https://box.example"
    );
    assert_eq!(
        heard[0]["text"],
        "Linking https://box.example failed: Box refused the pairing code.. Call t3_environment_link again if the user still wants it."
    );
    assert_eq!(a.links.linked(), None);
    assert!(!a.told().contains("not-a-real-code"));
    let retried = a.call(keyed(at_box(), "link-box")).await;
    assert_eq!(
        retried.expect("retried"),
        EnvironmentLinkResult::Failed {
            message: "Box refused the pairing code.".to_owned()
        }
    );
    // A refused card is answered too: the same code cannot be tried again on it.
    let code = a.mint_code("box-code");
    let answer = PeerLinkRequestAnswer::Link(link_with(&code, "auto"));
    let late = a.answer(&id, answer).await.expect_err("late");
    assert_eq!(late.reason, Reason::AlreadyAnswered);
    assert_eq!(a.links_made(), 1);
}

#[tokio::test]
async fn a_card_an_older_server_left_naming_a_machine_beside_its_address_links_no_machine() {
    let a = laptop();
    let id = a.ask(at_box()).await;
    locked(&a.thread.cards)[0]["environmentId"] = json!(BOX);
    // An older client takes the machine from the card and mints a code on it.
    let code = a.mint_code("box-code");
    let answer = PeerLinkRequestAnswer::Link(PeerLinkCreateInput {
        expected_environment_id: Some(BOX.to_owned()),
        expected_label: Some("Box".to_owned()),
        ..link_with(&code, "auto")
    });
    a.answer(&id, answer).await.expect("answered");
    assert_eq!(a.card(&id)["linkStatus"], "failed");
    assert_eq!(
        a.card(&id)["failure"],
        "This request is from before an update. Ask for the link again."
    );
    assert_eq!(a.links_made(), 0);
    assert_eq!(locked(&a.links.codes).len(), 1);
}

#[tokio::test]
async fn an_agent_that_names_no_machine_leaves_the_pick_to_the_user_who_links_one_by_its_addresses()
{
    let a = laptop();
    let id = a
        .ask(EnvironmentLinkInput {
            reason: Some("Delegate the build to the vps.".to_owned()),
            hint: Some("vps".to_owned()),
            ..EnvironmentLinkInput::default()
        })
        .await;
    let card = a.card(&id);
    assert_eq!(card["reason"], "Delegate the build to the vps.");
    assert_eq!(card["hint"], "vps");
    assert_eq!(card.get("url"), None);
    assert_eq!(card.get("environmentId"), None);

    // The user picks the box; their client knows a stale address for it first.
    let code = a.mint_code("box-code");
    let answer = PeerLinkRequestAnswer::Link(PeerLinkCreateInput {
        url: "http://127.0.0.1:9".to_owned(),
        alternate_urls: vec![BOX_URL.to_owned()],
        expected_environment_id: Some(BOX.to_owned()),
        expected_label: Some("Box".to_owned()),
        ..link_with(&code, "auto")
    });
    a.answer(&id, answer).await.expect("answered");
    let made = locked(&a.links.made)[0].clone();
    assert_eq!(made.expected_environment_id.as_deref(), Some(BOX));
    assert_eq!(made.expected_label.as_deref(), Some("Box"));
    assert_eq!(a.card(&id)["linkedEnvironmentId"], BOX);
    assert!(
        a.heard()[0]["text"]
            .as_str()
            .unwrap()
            .contains("linked Box")
    );
}

#[tokio::test]
async fn a_request_for_no_machine_that_ends_calls_it_a_machine() {
    let a = laptop();
    let id = a.ask(EnvironmentLinkInput::default()).await;
    assert_eq!(a.card(&id)["reason"], "");
    a.answer(&id, PeerLinkRequestAnswer::Decline)
        .await
        .expect("answered");
    assert_eq!(a.heard()[0]["text"], "The user declined to link a machine.");
}

#[tokio::test]
async fn naming_a_machine_that_is_already_linked_returns_the_link_at_once_with_no_card() {
    let a = laptop();
    a.links.store("auto");
    let asked = a.call(named_box()).await.expect("asked");
    assert_eq!(asked, linked_box("auto"));
    assert_eq!(
        json!(asked),
        json!({
            "status": "linked", "environmentId": BOX, "label": "Box", "access": "auto",
        })
    );
    assert_eq!(a.cards(), 0);

    // Not both: the address could name another machine than the id.
    let both = EnvironmentLinkInput {
        environment_id: Some(BOX.to_owned()),
        ..at_box()
    };
    let both = a.call(both).await.expect_err("refused");
    assert_eq!(both.code, "invalid_request");
}

#[tokio::test]
async fn a_retry_naming_a_machine_linked_meanwhile_closes_the_card_it_left_as_linked() {
    let a = laptop();
    let id = a.ask(keyed(at_box(), "link-box")).await;
    // Linked from Settings meanwhile, not through the card.
    a.links.store("auto");
    for _ in 0..2 {
        let retried = a.call(keyed(named_box(), "link-box")).await;
        assert_eq!(retried.expect("retried"), linked_box("auto"));
    }
    assert_eq!(a.card(&id)["linkStatus"], "linked");
    assert_eq!(a.card(&id)["linkedEnvironmentId"], BOX);
    // The first retry closed the card, and nothing woke the agent.
    let dispatched = locked(&a.thread.dispatched).clone();
    assert_eq!(dispatched.len(), 2);
    assert_eq!(
        dispatched[1]["commandId"],
        json!(format!("link-request:{id}:linked-on-retry"))
    );
    assert_eq!(dispatched[1]["answeringTurnItemIds"], json!([id]));
    assert_eq!(dispatched[1].get("wake"), None);
    assert!(a.heard().is_empty());
}

/// A link made before links were fenced reads as one that ended when it was made.
#[tokio::test]
async fn a_link_that_expired_goes_through_the_card_so_the_user_can_link_it_again() {
    let a = laptop();
    a.links.store("read-only");
    a.now.fetch_add(YEAR_MS, Ordering::SeqCst);
    let id = a.ask(named_box()).await;
    // Keeping the expired link is no answer: the card fails and says why.
    let keep = PeerLinkRequestAnswer::UseExisting {
        environment_id: BOX.to_owned(),
    };
    a.answer(&id, keep).await.expect("answered");
    assert_eq!(a.card(&id)["linkStatus"], "failed");
    assert_eq!(
        a.card(&id)["failure"],
        "That environment is no longer linked here, or its link expired. Link it again."
    );
    assert!(a.heard()[0]["text"].as_str().unwrap().contains("expired"));
}

#[tokio::test]
async fn a_card_for_a_machine_named_by_id_keeps_it_and_the_user_may_keep_a_link_it_already_has() {
    let a = laptop();
    let id = a.ask(named_box()).await;
    assert_eq!(a.card(&id)["environmentId"], BOX);
    // Linked from Settings meanwhile; the card answers with that link.
    a.links.store("read-only");
    let keep = PeerLinkRequestAnswer::UseExisting {
        environment_id: BOX.to_owned(),
    };
    a.answer(&id, keep).await.expect("answered");
    assert_eq!(a.card(&id)["linkStatus"], "linked");
    assert_eq!(a.card(&id)["linkedAccess"], "read-only");
    assert_eq!(a.links_made(), 0);
}

#[tokio::test]
async fn an_older_card_answered_while_a_newer_one_links_the_same_machine_keeps_its_own_link() {
    let a = laptop_holding(Some("full-access"));
    // Both cards suggest the same machine and access.
    let older = a.ask(keyed(at_box(), "older")).await;
    let newer = a.ask(keyed(at_box(), "newer")).await;
    let older_code = a.mint_code("older-code");
    let newer_code = a.mint_code("newer-code");
    // The user grants full access on the older card, which stalls while linking.
    let stalled = PeerLinkRequestAnswer::Link(link_with(&older_code, "full-access"));
    let meanwhile = async {
        a.links.reached.notified().await;
        // Meanwhile the newer card links with read-only access and finishes.
        let answer = PeerLinkRequestAnswer::Link(link_with(&newer_code, "read-only"));
        a.answer(&newer, answer).await.expect("answered");
        // The older card is still being answered, so the newer link leaves it open.
        assert_eq!(a.card(&older)["linkStatus"], "pending");
        a.links.release.notify_one();
    };
    let (older_answer, ()) = futures::join!(a.answer(&older, stalled), meanwhile);
    older_answer.expect("answered");
    assert_eq!(a.card(&newer)["linkedAccess"], "read-only");
    // The older card says what the link the box now has grants, and the agent hears it.
    assert_eq!(a.links.linked().expect("linked").access, "full-access");
    assert_eq!(a.card(&older)["linkStatus"], "linked");
    assert_eq!(a.card(&older)["linkedAccess"], "full-access");
    let outcomes: Vec<Value> = a
        .heard()
        .iter()
        .map(|wake| wake["notification"]["outcome"].clone())
        .collect();
    assert_eq!(outcomes, ["completed", "completed"]);
}

#[tokio::test]
async fn a_card_a_newer_link_ended_links_nothing_when_answered_after() {
    let a = laptop();
    let older = a.ask(keyed(at_box(), "older")).await;
    let newer = a.ask(keyed(at_box(), "newer")).await;
    let code = a.mint_code("newer-code");
    let answer = PeerLinkRequestAnswer::Link(link_with(&code, "full-access"));
    a.answer(&newer, answer).await.expect("answered");
    assert_eq!(a.links_made(), 1);

    let code = a.mint_code("older-code");
    let answer = PeerLinkRequestAnswer::Link(link_with(&code, "read-only"));
    let late = a.answer(&older, answer).await.expect_err("late");
    assert_eq!(late.reason, Reason::AlreadyAnswered);
    assert_eq!(a.links_made(), 1);
    assert_eq!(a.links.linked().expect("linked").access, "full-access");
}

#[tokio::test]
async fn two_answers_racing_on_one_card_link_once() {
    let a = laptop();
    let id = a.ask(at_box()).await;
    let answers = ["first-code", "second-code"].map(|code| {
        let code = a.mint_code(code);
        a.answer(&id, PeerLinkRequestAnswer::Link(link_with(&code, "auto")))
    });
    let results = futures::future::join_all(answers).await;
    let reasons: Vec<_> = results
        .into_iter()
        .map(|result| result.err().map(|error| error.reason))
        .collect();
    assert_eq!(reasons, [None, Some(Reason::AlreadyAnswered)]);
    assert_eq!(a.links_made(), 1);
    assert_eq!(a.heard().len(), 1);
}

#[tokio::test]
async fn an_answer_dropped_while_linking_leaves_the_card_open_for_another() {
    let a = laptop_holding(Some("full-access"));
    let id = a.ask(at_box()).await;
    let answer = PeerLinkRequestAnswer::Link(link_with("code", "full-access"));
    tokio::select! {
        biased;
        _ = a.answer(&id, answer) => panic!("the link is held"),
        () = a.links.reached.notified() => {}
    }
    assert_eq!(a.card(&id)["linkStatus"], "pending");
    assert!(a.requests.answer_locks.active_keys().is_empty());
    a.answer(&id, PeerLinkRequestAnswer::Decline)
        .await
        .expect("answered");
    assert_eq!(a.card(&id)["linkStatus"], "declined");
}

#[tokio::test]
async fn a_card_that_is_not_there_is_not_found() {
    let a = laptop();
    let id = a.ask(at_box()).await;
    let missing = a
        .answer("turn-item:other", PeerLinkRequestAnswer::Decline)
        .await;
    assert_eq!(missing.expect_err("missing").reason, Reason::NotFound);
    for key in ["runId", "nodeId"] {
        let before = std::mem::replace(&mut locked(&a.thread.cards)[0][key], Value::Null);
        let missing = a.answer(&id, PeerLinkRequestAnswer::Decline).await;
        assert_eq!(missing.expect_err("missing").reason, Reason::NotFound);
        locked(&a.thread.cards)[0][key] = before;
    }
    // A deleted thread's cards went with it.
    *locked(&a.thread.deleted_at) = json!("2026-01-01T00:00:00.000Z");
    let gone = a.answer(&id, PeerLinkRequestAnswer::Decline).await;
    let gone = gone.expect_err("gone");
    assert_eq!(gone.to_string(), "This link request no longer exists.");
    assert!(a.heard().is_empty());
}

#[tokio::test]
async fn a_request_needs_the_running_turn_of_its_own_provider_session() {
    let a = laptop();
    let running = locked(&a.thread.runs)[1].clone();
    for (key, value) in [
        ("status", json!("completed")),
        ("status", json!("queued")),
        ("rootNodeId", Value::Null),
        ("providerInstanceId", json!("claude")),
    ] {
        let mut changed = running.clone();
        changed[key] = value;
        *locked(&a.thread.runs) = vec![changed];
        let refused = a.call(at_box()).await.expect_err("refused");
        assert_eq!(refused.code, "parent_not_active", "{key}");
    }
    assert_eq!(a.cards(), 0);
}

#[tokio::test]
async fn a_request_is_refused_outside_a_thread_and_while_linked_environments_is_off() {
    let a = laptop();
    let outside = McpInvocationScope {
        thread: None,
        ..scope("client:1")
    };
    let refused = a.requests.request(&outside, at_box()).await;
    assert!(
        refused
            .expect_err("refused")
            .message
            .contains("t3_environment_link")
    );
    a.links.enabled.store(false, Ordering::SeqCst);
    let off = a.call(at_box()).await.expect_err("off");
    assert_eq!(off.code, "capability_denied");
    assert_eq!(off.message, LINKED_ENVIRONMENTS_OFF);
    assert_eq!(a.cards(), 0);
}

#[tokio::test]
async fn what_cannot_be_read_or_recorded_is_an_error_that_says_which() {
    let a = laptop();
    let id = a.ask(keyed(at_box(), "link-box")).await;
    let cause = unavailable().to_string();

    a.links.broken.store(true, Ordering::SeqCst);
    let unread = a.call(named_box()).await.expect_err("links");
    assert_eq!(unread.code, "orchestration_error");
    assert_eq!(unread.message, "Linked environments could not be read.");
    a.links.broken.store(false, Ordering::SeqCst);

    a.thread.records_fail.store(true, Ordering::SeqCst);
    let unrecorded = a.call(at_box()).await.expect_err("records");
    assert_eq!(
        unrecorded.message,
        format!("Could not record the link request: {cause}")
    );
    a.links.store("auto");
    let unclosed = a.call(keyed(named_box(), "link-box")).await;
    assert_eq!(
        unclosed.expect_err("records").message,
        format!("Could not close the link request: {cause}")
    );
    let unanswered = a.answer(&id, PeerLinkRequestAnswer::Decline).await;
    assert_eq!(
        unanswered.expect_err("records").reason,
        Reason::RecordFailed
    );

    a.thread.reads_fail.store(true, Ordering::SeqCst);
    for input in [at_box(), keyed(at_box(), "link-box")] {
        let unread = a.call(input).await.expect_err("reads");
        assert_eq!(
            unread.message,
            format!("Unable to read the link request: {cause}")
        );
    }
    let unread = a.answer(&id, PeerLinkRequestAnswer::Decline).await;
    assert_eq!(unread.expect_err("reads").reason, Reason::LoadFailed);
}

#[test]
fn an_answer_shows_no_pairing_code() {
    let input = PeerLinkRequestAnswerInput {
        thread_id: THREAD.to_owned(),
        turn_item_id: "turn-item:1".to_owned(),
        answer: PeerLinkRequestAnswer::Link(link_with("box-code", "auto")),
    };
    let shown = format!("{input:?}");
    assert!(shown.contains("Link(<redacted>)"));
    assert!(!shown.contains("box-code"));
}
