#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! "guards a scheduled usage-limit continuation against %s". The commands that
//! `limitRecoveryCommand` of the recovery worker builds are written out.

use ortres_store::payload_scalars::format_iso_millis;
use serde_json::{Value, json};

use crate::orchestrator::AutoArmLimitRecovery;
use crate::orchestrator::helpers::{list, spread};
use crate::orchestrator::world::{World, create, on};

struct Limited {
    world: World,
    run: Value,
    reset_at: String,
}

fn message(id: &str, mode: &str, fields: Value) -> Value {
    let command = json!({
        "type": "message.dispatch",
        "commandId": id,
        "threadId": "a",
        "messageId": id,
        "text": "Continue where you left off.",
        "attachments": [],
        "dispatchMode": {"type": mode},
        "createdBy": "user",
        "creationSource": "web",
    });
    spread(&command, fields)
}

fn update(id: &str, recovery: Value) -> Value {
    let fields = json!({"commandId": id, "limitRecovery": recovery});
    on("a", "thread.metadata.update", fields)
}

impl Limited {
    /// Thread `a` whose first run failed on a usage limit that resets in a minute.
    async fn new(reset: Option<&str>) -> Self {
        let world = World::new().await;
        world.dispatch(&create("a", json!({}))).await.unwrap();
        let first = json!({
            "type": "message.dispatch",
            "commandId": "work",
            "threadId": "a",
            "messageId": "work",
            "text": "Work",
            "attachments": [],
            "dispatchMode": {"type": "defer_start"},
            "createdBy": "user",
            "creationSource": "web",
        });
        world.dispatch(&first).await.unwrap();
        let run = world.run("a", 1).await;
        let now = world.iso();
        let reset_at = reset.map_or_else(
            || format_iso_millis(world.clock_millis() + 60_000),
            str::to_owned,
        );
        let failed = spread(&run, json!({"status": "failed", "completedAt": now}));
        let item = json!({
            "id": "item:error",
            "type": "error",
            "threadId": "a",
            "runId": run["id"],
            "nodeId": run["rootNodeId"],
            "providerThreadId": null,
            "providerTurnId": null,
            "nativeItemRef": null,
            "parentItemId": null,
            "ordinal": 2,
            "status": "failed",
            "title": "Usage limit reached",
            "startedAt": now,
            "completedAt": now,
            "updatedAt": now,
            "failure": {
                "class": "usage_limit",
                "message": "Plan limit reached.",
                "code": "usageLimitExceeded",
                "retryable": null,
                "resetAt": reset_at,
            },
        });
        world
            .write(vec![
                json!({"type": "run.updated", "threadId": "a", "payload": failed}),
                json!({"type": "turn-item.updated", "threadId": "a", "payload": item}),
            ])
            .await;
        Self {
            run,
            reset_at,
            world,
        }
    }

    fn recovery(&self, fields: Value) -> Value {
        let recovery = json!({"runId": self.run["id"], "resetAt": self.reset_at});
        spread(&recovery, fields)
    }

    async fn update(&self, id: &str, fields: Value) {
        let command = update(id, self.recovery(fields));
        self.world.dispatch(&command).await.unwrap();
    }

    /// The sweep's first step, under the command id the worker gives it.
    async fn arm(&self, auto_resume: bool, snooze: bool) {
        let fields = json!({"autoResume": auto_resume, "snooze": snooze});
        let input = AutoArmLimitRecovery {
            command_id: "limit-arm".to_owned(),
            thread_id: "a".to_owned(),
            limit_recovery: self.recovery(fields),
        };
        self.world
            .orchestrator
            .auto_arm_limit_recovery(&input)
            .await
            .unwrap();
    }

    /// The sweep's second step: the continuation, as the armed thread asks for it now.
    async fn resume(&self) -> Value {
        let request = self.world.thread("a").await["limitRecovery"]["requestId"].clone();
        let id = format!("limit-resume:{}", request.as_str().unwrap_or("legacy"));
        let fields = json!({
            "usageLimitContinuationOfRunId": self.run["id"],
            "usageLimitRecoveryRequestId": request,
            "createdBy": "agent",
            "creationSource": "server",
        });
        message(&id, "start_immediately", fields)
    }

    async fn runs(&self) -> usize {
        list(&self.world.projection("a").await, "runs").len()
    }

    /// Dispatches the continuation twice and answers how many runs it added.
    async fn resumed_by(&self, resume: &Value) -> usize {
        let before = self.runs().await;
        for _ in 0..2 {
            self.world.dispatch(resume).await.unwrap();
        }
        self.runs().await - before
    }

    /// Before the reset: the sweep's command adds no run.
    async fn too_early(&self) {
        let fields = json!({
            "usageLimitContinuationOfRunId": self.run["id"],
            "creationSource": "server",
        });
        let early = message("early", "start_immediately", fields);
        self.world.dispatch(&early).await.unwrap();
        assert_eq!(self.runs().await, 1);
    }

    async fn snoozed_until(&self) -> Value {
        self.world.thread("a").await["snoozedUntil"].clone()
    }
}

/// An armed thread whose reset has passed.
async fn armed() -> Limited {
    let limited = Limited::new(None).await;
    limited.arm(true, false).await;
    limited.too_early().await;
    limited.world.advance(60_000);
    limited
}

#[tokio::test]
async fn resume() {
    let limited = armed().await;
    let resume = limited.resume().await;
    assert_eq!(limited.resumed_by(&resume).await, 1);
    let projection = limited.world.projection("a").await;
    let sent = list(&projection, "messages").last().unwrap();
    assert_eq!(sent["createdBy"], "agent");
    assert_eq!(sent["creationSource"], "server");
    assert_eq!(list(&projection, "runs")[1]["status"], "starting");
}

#[tokio::test]
async fn rearm() {
    let limited = armed().await;
    limited.update("cancel", json!({"autoResume": false})).await;
    let cancelled = limited.resume().await;
    limited
        .update("cancel-again", json!({"autoResume": false}))
        .await;
    assert_eq!(limited.resumed_by(&cancelled).await, 0);
    limited.update("rearm", json!({"autoResume": true})).await;
    assert_eq!(limited.resumed_by(&cancelled).await, 0);
    let fresh = limited.resume().await;
    assert_ne!(fresh["commandId"], cancelled["commandId"]);
    assert_eq!(limited.resumed_by(&fresh).await, 1);
}

#[tokio::test]
async fn snooze_race() {
    let limited = armed().await;
    let stale = limited.resume().await;
    let wake = format_iso_millis(limited.world.clock_millis() + 60_000);
    let snooze = on("a", "thread.snooze", json!({"snoozedUntil": wake}));
    limited.world.dispatch(&snooze).await.unwrap();
    assert_eq!(limited.resumed_by(&stale).await, 0);
    limited.world.advance(60_000);
    // The refusal asked for the recovery again, so the worker's next command has another identity.
    let fresh = limited.resume().await;
    assert_ne!(fresh["commandId"], stale["commandId"]);
    assert_eq!(limited.resumed_by(&fresh).await, 1);
}

#[tokio::test]
async fn archive() {
    let limited = armed().await;
    let resume = limited.resume().await;
    let archive = on("a", "thread.archive", json!({}));
    limited.world.dispatch(&archive).await.unwrap();
    assert_eq!(limited.resumed_by(&resume).await, 0);
}

#[tokio::test]
async fn replacement() {
    let limited = armed().await;
    let resume = limited.resume().await;
    let projection = limited.world.projection("a").await;
    let error = list(&projection, "turnItems")
        .iter()
        .find(|item| item["type"] == "error")
        .unwrap();
    let failure = json!({"class": "provider_error", "message": "A replacement failure."});
    let failure = spread(&error["failure"], failure);
    let payload = spread(error, json!({"failure": failure}));
    let event = json!({"type": "turn-item.updated", "threadId": "a", "payload": payload});
    limited.world.write(vec![event]).await;
    assert_eq!(limited.resumed_by(&resume).await, 0);
}

#[tokio::test]
async fn arms_once_for_a_failure() {
    let limited = Limited::new(None).await;
    limited.arm(true, false).await;
    let recovery = limited.world.thread("a").await["limitRecovery"].clone();
    let expected = json!({"autoResume": true, "snooze": false, "requestId": "limit-arm"});
    assert_eq!(recovery, limited.recovery(expected));
    // A later sweep finds the same failure already armed, so the owner's choice stands.
    limited.update("cancel", json!({"autoResume": false})).await;
    limited.arm(true, false).await;
    let recovery = limited.world.thread("a").await["limitRecovery"].clone();
    assert_eq!(recovery["autoResume"], false);
}

#[tokio::test]
async fn manual_snooze() {
    // The reset has passed in `armed`, so the owner's own snooze is set before it.
    let limited = Limited::new(None).await;
    limited.arm(true, false).await;
    let fields = json!({"snoozedUntil": limited.reset_at});
    let snooze = on("a", "thread.snooze", fields);
    limited.world.dispatch(&snooze).await.unwrap();
    let cancel = json!({"autoResume": false, "snooze": false});
    limited.update("manual-cancel", cancel).await;
    assert_eq!(limited.snoozed_until().await, limited.reset_at);
    let wake = on("a", "thread.unsnooze", json!({"reason": "user"}));
    limited.world.dispatch(&wake).await.unwrap();
    assert_eq!(limited.snoozed_until().await, Value::Null);
}

#[tokio::test]
async fn wake() {
    let limited = Limited::new(None).await;
    limited.arm(false, true).await;
    assert_eq!(limited.snoozed_until().await, limited.reset_at);
    let cancel = json!({"autoResume": false, "snooze": false});
    limited.update("wake", cancel).await;
    assert_eq!(limited.snoozed_until().await, Value::Null);
}

#[tokio::test]
async fn cancel_resume_keep_snooze() {
    let limited = Limited::new(None).await;
    limited.arm(true, true).await;
    limited.world.advance(10_000);
    let choice = json!({"autoResume": false, "snooze": true});
    limited.update("independent-choice", choice).await;
    let thread = limited.world.thread("a").await;
    assert_eq!(thread["snoozedUntil"], limited.reset_at);
    assert_eq!(thread["snoozedAt"], thread["updatedAt"]);
    assert_eq!(thread["limitRecovery"]["autoResume"], false);
    limited.too_early().await;
}

#[tokio::test]
async fn independent_patches() {
    let limited = Limited::new(None).await;
    limited.arm(true, false).await;
    for (id, patch, resume, snooze) in [
        ("patch-snooze", json!({"snooze": true}), true, true),
        (
            "patch-cancel-resume",
            json!({"autoResume": false}),
            false,
            true,
        ),
        ("patch-resume", json!({"autoResume": true}), true, true),
    ] {
        limited.world.advance(10_000);
        limited.update(id, patch).await;
        let thread = limited.world.thread("a").await;
        assert_eq!(thread["limitRecovery"]["autoResume"], resume, "{id}");
        assert_eq!(thread["limitRecovery"]["snooze"], snooze, "{id}");
        assert_eq!(thread["snoozedUntil"], limited.reset_at, "{id}");
    }
    limited.world.advance(60_000);
    let resume = limited.resume().await;
    assert_eq!(limited.resumed_by(&resume).await, 1);
}

#[tokio::test]
async fn expired_snooze() {
    let limited = Limited::new(None).await;
    limited.arm(true, false).await;
    limited.world.advance(60_000);
    let stale = update("expired-snooze", limited.recovery(json!({"snooze": true})));
    let refused = limited.world.refused(&stale).await;
    assert_eq!(
        refused.cause().map(ToString::to_string),
        Some("The reset time has passed. Retry the thread manually.".to_owned())
    );
    let thread = limited.world.thread("a").await;
    assert_eq!(thread["snoozedUntil"], Value::Null);
    assert_eq!(thread["limitRecovery"]["snooze"], false);
    assert_eq!(thread["limitRecovery"]["autoResume"], true);
    let resume = limited.resume().await;
    assert_eq!(limited.resumed_by(&resume).await, 1);
}

#[tokio::test]
async fn invalid_snooze() {
    let limited = Limited::new(Some("not-a-date")).await;
    let command = update("invalid-snooze", limited.recovery(json!({"snooze": true})));
    limited.world.refused(&command).await;
    let thread = limited.world.thread("a").await;
    assert!(thread["limitRecovery"].is_null());
    assert!(thread["snoozedUntil"].is_null());
}

#[tokio::test]
async fn settled() {
    let limited = Limited::new(None).await;
    let both = json!({"autoResume": true, "snooze": true});
    limited.update("arm-before-settle", both).await;
    let settle = on("a", "thread.settle", json!({}));
    limited.world.dispatch(&settle).await.unwrap();
    let command = update("arm", limited.recovery(json!({"autoResume": true})));
    let refused = limited.world.refused(&command).await;
    assert_eq!(
        refused.cause().map(ToString::to_string),
        Some("The thread is settled. Un-settle it to resume at the reset.".to_owned())
    );
    let recovery = limited.world.thread("a").await["limitRecovery"].clone();
    assert_eq!(recovery["runId"], limited.run["id"]);
    assert_eq!(recovery["autoResume"], false);
    assert_eq!(recovery["snooze"], false);
}
