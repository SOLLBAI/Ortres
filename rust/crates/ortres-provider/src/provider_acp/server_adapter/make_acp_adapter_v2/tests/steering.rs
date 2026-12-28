//! The notes a steer carries, and what the agent has received when a steer fails.

use pretty_assertions::assert_eq;

use super::background::turn_id;
use super::*;
use crate::provider_acp::server_adapter::acp_model_selection_error::{
    AcpSteerSendInput, AcpSteering,
};

fn tag(note: &str) -> String {
    format!("<external_mcp_app_item-1>{note}</external_mcp_app_item-1>")
}

const ANY_NOTE: &str = "external_mcp_app_item-1";

impl Open {
    fn steer(
        &self,
        ordinal: u64,
        text: &str,
        note: &str,
    ) -> impl Future<Output = Result<(), ProviderAdapterV2Error>> + Send + 'static {
        let input: ProviderAdapterV2SteerInput = serde_json::from_value(json!({
            "threadId": "thread",
            "runId": "run",
            "providerThread": self.thread,
            "providerTurnId": turn_id(ordinal),
            "message": {
                "createdBy": "user",
                "creationSource": "web",
                "messageId": format!("steer-{text}"),
                "text": text,
                "attachments": [],
            },
            "appContext": [{ "key": "mcp_app_item-1", "text": note }],
        }))
        .unwrap();
        self.runtime.steer_turn(input)
    }

    fn last_prompt(&self) -> String {
        prompt_text(self.agents.prompts().last().unwrap())
    }
}

fn held(gate: &AcpDeferred, result: Result<Value, AcpError>) -> ScriptedPrompt {
    ScriptedPrompt {
        gate: Some(gate.clone()),
        ..answer(result)
    }
}

// 13231
#[tokio::test]
async fn a_prompt_steer_carries_changed_notes_and_keeps_the_ones_not_delivered() {
    let gates: Vec<AcpDeferred> = (0..7).map(|_| AcpDeferred::new()).collect();
    let scripted = gates.clone();
    let harness = adapter(
        |flavor| flavor.steers_with_prompt = Some(Arc::new(|_| true)),
        move |native, _| {
            for (index, gate) in scripted.iter().enumerate() {
                let result = if index == 6 {
                    Err(internal_error("Steer prompt rejected"))
                } else {
                    ended()
                };
                play(native, held(gate, result));
            }
        },
    )
    .await;
    let mut open = harness.open(None).await;
    open.start_noted(1, "Start turn 1", "Note A").await;
    settle().await;
    assert!(open.last_prompt().contains(&tag("Note A")));

    // A slash steer carries no note, so the next normal one brings the changed note.
    for (index, (text, note, delivers)) in [
        ("Keep going", "Note A", false),
        ("/status", "Note B", false),
        ("Use updated note", "Note B", true),
        ("One more detail", "Note B", false),
    ]
    .into_iter()
    .enumerate()
    {
        soon(open.steer(1, text, note)).await.unwrap();
        settle().await;
        assert_eq!(open.agents.prompts().len(), index + 2);
        let sent = open.last_prompt();
        assert!(sent.contains(text));
        assert_eq!(sent.contains(&tag(note)), delivers, "{text}");
        assert_eq!(sent.contains(ANY_NOTE), delivers, "{text}");
        gates[index].succeed(());
    }
    gates[4].succeed(());
    assert_eq!(open.terminal().await["status"], "completed");

    open.start_noted(2, "Start turn 2", "Note B").await;
    settle().await;
    assert!(!open.last_prompt().contains(ANY_NOTE));
    soon(open.steer(2, "Try Note C", "Note C")).await.unwrap();
    settle().await;
    assert!(open.last_prompt().contains(&tag("Note C")));
    gates[5].succeed(());
    gates[6].succeed(());
    assert_eq!(open.terminal().await["status"], "failed");

    // The failed steer did not deliver its note.
    let (prompt, _) = open.run_noted(3, "Start turn 3", "Note C").await;
    assert!(prompt.contains(&tag("Note C")));
}

/// How the agent takes one steer.
enum Steered {
    Accepts,
    Fails,
    /// Queued under this id, and delivered once the agent names it.
    Queues(&'static str),
}

// 13446
#[tokio::test]
async fn a_native_steer_carries_changed_notes_and_keeps_the_ones_not_delivered() {
    let steered = Arc::new(Mutex::new(Vec::<String>::new()));
    let outcomes = Arc::new(Mutex::new(VecDeque::from([
        Steered::Accepts,
        Steered::Accepts,
        Steered::Fails,
        Steered::Accepts,
        Steered::Accepts,
        Steered::Queues("steer-dropped-1"),
        Steered::Queues("steer-injected-1"),
    ])));
    let gates: Vec<AcpDeferred> = (0..3).map(|_| AcpDeferred::new()).collect();
    let (texts, scripted) = (Arc::clone(&steered), gates.clone());
    let harness = adapter(
        |flavor| {
            flavor.capabilities["turns"]["supportsActiveSteering"] = json!(true);
            flavor.steering = Some(AcpSteering {
                send: Arc::new(move |input: AcpSteerSendInput<AcpRuntimeRef>| {
                    lock(&texts).push(input.text);
                    let result = match lock(&outcomes).pop_front().unwrap() {
                        Steered::Accepts => Ok(None),
                        Steered::Fails => Err(internal_error("Steering rejected")),
                        Steered::Queues(id) => Ok(Some(id.to_owned())),
                    };
                    Box::pin(std::future::ready(result))
                }),
                injected_steer_id: Some(Arc::new(|notification| {
                    let update = &notification["update"];
                    (update["sessionUpdate"] == "session_info_update")
                        .then(|| update["_meta"]["injectedSteerId"].as_str())
                        .flatten()
                        .map(str::to_owned)
                })),
            });
        },
        move |native, _| {
            for gate in &scripted {
                play(native, held(gate, ended()));
            }
        },
    )
    .await;
    let last = || lock(&steered).last().unwrap().clone();
    let mut open = harness.open(None).await;
    open.start_noted(1, "Start native turn 1", "Note A").await;
    settle().await;
    assert!(open.last_prompt().contains(&tag("Note A")));

    soon(open.steer(1, "Keep working", "Note A")).await.unwrap();
    assert_eq!(last(), "Keep working");
    soon(open.steer(1, "/status", "Note B")).await.unwrap();
    assert_eq!(last(), "/status");
    let refused = soon(open.steer(1, "Failed steer", "Note B")).await;
    assert!(refused.is_err());
    assert!(last().contains(&tag("Note B")));
    soon(open.steer(1, "Retry Note B", "Note B")).await.unwrap();
    assert!(last().contains(&tag("Note B")));
    soon(open.steer(1, "After Note B", "Note B")).await.unwrap();
    assert_eq!(last(), "After Note B");
    gates[0].succeed(());
    open.terminal().await;

    // The end of turn 1 does not put its earlier note back.
    open.start_noted(2, "Start native turn 2", "Note B").await;
    settle().await;
    assert!(!open.last_prompt().contains(ANY_NOTE));
    let dropped = tokio::spawn(open.steer(2, "Dropped steer", "Note C"));
    settle().await;
    assert!(last().contains(&tag("Note C")));
    gates[1].succeed(());
    assert!(soon(dropped).await.unwrap().is_err());
    open.terminal().await;

    open.start_noted(3, "Start native turn 3", "Note C").await;
    settle().await;
    assert!(open.last_prompt().contains(&tag("Note C")));
    let injected = tokio::spawn(open.steer(3, "Injected steer", "Note D"));
    settle().await;
    open.emit_update(in_session(json!({
        "sessionUpdate": "session_info_update",
        "_meta": { "injectedSteerId": "steer-injected-1" },
    })))
    .await;
    soon(injected).await.unwrap().unwrap();
    assert!(last().contains(&tag("Note D")));
    gates[2].succeed(());
    open.terminal().await;

    let (prompt, _) = open.run_noted(4, "Start native turn 4", "Note D").await;
    assert!(!prompt.contains(ANY_NOTE));
}
