//! `ScheduledTaskService.webhook.test.ts`: URLs, signatures, admission, the log and filters.
//! The queue, dedupe and recovery cases are in `webhook_queue.rs`.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use futures::FutureExt;
use futures::future::BoxFuture;
use hmac::{Hmac, Mac};
use sha2::Sha256;

use super::*;
use crate::webhook_template::WebhookRequest;

pub(super) const HOOK: &str = "scheduled-task:hook";
pub(super) const PULL_REQUEST_BODY: &str =
    r#"{"pull_request":{"url":"https://github.com/org/repo/pull/45"}}"#;

/// `webhookTaskInput`; a `null` `id` leaves the key out.
pub(super) fn webhook_input(overrides: Value) -> ScheduledTaskUpsertInput {
    let mut payload = json!({
        "id": HOOK,
        "title": "Review PRs",
        "prompt": "Review this PR: {{body.pull_request.url}}",
        "enabled": true,
        "schedule": {"type": "webhook"},
        "projectId": "project-webhook",
        "workspaceStrategy": {"type": "root"},
        "modelSelection": {"instanceId": "codex", "model": "gpt-5.4"},
        "runtimeMode": "full-access",
        "interactionMode": "default",
    });
    let fields = payload.as_object_mut().unwrap();
    for (key, value) in overrides.as_object().unwrap() {
        fields.insert(key.clone(), value.clone());
    }
    if fields["id"].is_null() {
        fields.remove("id");
    }
    ScheduledTaskUpsertInput::from_value(&payload).expect("a valid upsert payload")
}

pub(super) async fn save(service: &ScheduledTaskService, overrides: Value) -> ScheduledTask {
    service.upsert(webhook_input(overrides)).await.unwrap()
}

pub(super) fn token_of(task: &ScheduledTask) -> String {
    let endpoint = task.webhook.as_ref().expect("a webhook endpoint");
    endpoint.path.rsplit('/').next().unwrap().to_owned()
}

/// `requestFor`.
pub(super) fn request_for(task: &ScheduledTask) -> WebhookTriggerRequest {
    WebhookTriggerRequest {
        request: WebhookRequest {
            method: "POST".to_owned(),
            path: format!("/api/hooks/{}", task.id),
            query: String::new(),
            headers: vec![("content-type".to_owned(), "application/json".to_owned())],
            body_text: PULL_REQUEST_BODY.to_owned(),
        },
        hook_id: task.id.clone(),
        token: token_of(task),
        body: PULL_REQUEST_BODY.as_bytes().to_vec(),
        relay_delivery_id: None,
        received_at: None,
    }
}

pub(super) fn with_headers(
    mut request: WebhookTriggerRequest,
    headers: &[(&str, &str)],
) -> WebhookTriggerRequest {
    request.request.headers = headers
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect();
    request
}

pub(super) fn with_body(mut request: WebhookTriggerRequest, body: &str) -> WebhookTriggerRequest {
    request.request.body_text = body.to_owned();
    request.body = body.as_bytes().to_vec();
    request
}

pub(super) fn with_relay(mut request: WebhookTriggerRequest, id: &str) -> WebhookTriggerRequest {
    request.relay_delivery_id = Some(id.to_owned());
    request
}

pub(super) async fn trigger(
    service: &ScheduledTaskService,
    request: WebhookTriggerRequest,
) -> WebhookTriggerResult {
    service.trigger_webhook(request).await.unwrap()
}

/// The outcome of an `accepted` result, else its tag.
pub(super) fn tag(result: &WebhookTriggerResult) -> &'static str {
    match result {
        WebhookTriggerResult::Accepted { .. } => "accepted",
        WebhookTriggerResult::NotReady => "not_ready",
        WebhookTriggerResult::NotFound => "not_found",
        WebhookTriggerResult::RejectedSignature => "rejected_signature",
        WebhookTriggerResult::Disabled => "disabled",
        WebhookTriggerResult::BlockedByPolicy => "blocked_by_policy",
        WebhookTriggerResult::RateLimited { .. } => "rate_limited",
        WebhookTriggerResult::Expired => "expired",
    }
}

pub(super) fn accepted(result: &WebhookTriggerResult) -> Option<&'static str> {
    match result {
        WebhookTriggerResult::Accepted { outcome, .. } => Some(*outcome),
        _ => None,
    }
}

pub(super) fn delivery_id(result: &WebhookTriggerResult) -> String {
    match result {
        WebhookTriggerResult::Accepted { delivery_id, .. } => delivery_id.clone(),
        other => panic!("not accepted: {other:?}"),
    }
}

pub(super) async fn deliveries(service: &ScheduledTaskService, id: &str, any: bool) -> Vec<Value> {
    service.list_webhook_deliveries(id, any).await.unwrap()["deliveries"]
        .as_array()
        .unwrap()
        .clone()
}

pub(super) async fn delivery(
    service: &ScheduledTaskService,
    delivery_id: &str,
    any: bool,
) -> Value {
    service
        .get_webhook_delivery(HOOK, delivery_id, any)
        .await
        .unwrap()["delivery"]
        .clone()
}

pub(super) fn id_of(delivery: &Value) -> &str {
    delivery["id"].as_str().unwrap()
}

pub(super) fn outcomes(deliveries: &[Value]) -> Vec<String> {
    deliveries
        .iter()
        .map(|delivery| delivery["outcome"].as_str().unwrap().to_owned())
        .collect()
}

pub(super) fn launch_text(world: &World, at: usize) -> String {
    world.launches()[at]
        .initial_message
        .as_ref()
        .expect("an initial message")
        .text
        .clone()
}

/// Waits until `count` launches have started, for runs that a gate holds.
pub(super) async fn launched(world: &World, count: usize) {
    while world.launches().len() < count {
        tokio::task::yield_now().await;
    }
}

pub(super) fn hmac_hex(secret: &str, body: &[u8]) -> String {
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(body);
    hex::encode(mac.finalize().into_bytes())
}

async fn service_with(
    world: &World,
    origin: Option<&'static str>,
    secrets: Arc<dyn ScheduledTaskSecrets>,
) -> ScheduledTaskService {
    let now = Arc::clone(&world.now);
    let clock: Clock = Arc::new(move || now.load(Ordering::SeqCst));
    ScheduledTaskService::layer(ScheduledTaskServices {
        sql: world.sql.clone(),
        threads: Arc::clone(&world.threads) as Arc<dyn ScheduledTaskThreads>,
        folders: Arc::clone(&world.folders) as Arc<dyn ScheduledTaskFolders>,
        secrets,
        scheduler: None,
        policy: world.managed_policy(),
        webhook_origin: Arc::new(move || async move { origin.map(str::to_owned) }.boxed()),
        clock,
        time_zone: world.time_zone.clone(),
    })
    .await
}

/// The fixture's secrets, refusing as `SecretRequestError` words it.
struct WordedSecrets(Arc<FakeSecrets>);

impl ScheduledTaskSecrets for WordedSecrets {
    fn consume<'a>(
        &'a self,
        reference: &'a str,
        project_id: &'a str,
    ) -> BoxFuture<'a, Result<String, String>> {
        async move {
            self.0.consume(reference, project_id).await.map_err(|_| {
                "That secretRef was already used or does not exist. Ask the user again with request_secret."
                    .to_owned()
            })
        }
        .boxed()
    }
}

#[tokio::test]
async fn dispatches_exactly_the_rendered_prompt_and_logs_the_delivery() {
    let world = World::new();
    let secrets = Arc::clone(&world.secrets) as Arc<dyn ScheduledTaskSecrets>;
    let service = service_with(&world, None, secrets).await;
    let task = save(&service, json!({})).await;
    assert_eq!(task.next_run_at, None);
    let endpoint = task.webhook.as_ref().expect("a webhook endpoint");
    assert!(
        endpoint
            .path
            .starts_with("/api/hooks/scheduled-task%3Ahook/")
    );
    assert!(endpoint.url.is_none());

    let result = trigger(&service, request_for(&task)).await;
    assert_eq!(tag(&result), "accepted");
    service.settle().await;
    assert_eq!(world.launches().len(), 1);
    let text = launch_text(&world, 0);
    let frame_of = |text: &str| -> String {
        let rest = text
            .strip_prefix("Review this PR: <webhook-data-")
            .expect("a framed prompt");
        let (frame, rest) = rest.split_at(12);
        assert!(
            frame
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        );
        assert!(rest.starts_with(&format!(
            ">https://github.com/org/repo/pull/45</webhook-data-{frame}>\n\nText between <webhook-data-{frame}> and </webhook-data-{frame}> was copied from the webhook request."
        )));
        frame.to_owned()
    };
    let frame = frame_of(&text);
    assert_eq!(
        world.launches()[0].command_id,
        format!(
            "scheduled-task:{}:webhook:{}",
            task.id,
            delivery_id(&result)
        )
    );

    let logged = deliveries(&service, &task.id, true).await;
    assert_eq!(logged.len(), 1);
    assert_eq!(logged[0]["outcome"], "accepted");
    let detail = delivery(&service, id_of(&logged[0]), false).await;
    assert_eq!(detail["body"], PULL_REQUEST_BODY);
    assert_eq!(detail["renderedPrompt"], text.as_str());

    trigger(&service, request_for(&task)).await;
    service.settle().await;
    let next = frame_of(&launch_text(&world, 1));
    assert_ne!(next, frame);
}

#[test]
fn builds_the_relay_hook_url_from_the_managed_tunnels_key_never_the_environment_id() {
    let relay_url = "https://relay.example.com/";
    assert_eq!(
        relay_hook_base_url(
            relay_url,
            Some("t3coderelay-managedendpoint-dev-julius-0123456789abcdef"),
        )
        .as_deref(),
        Some("https://relay.example.com/v1/hooks/0123456789abcdef")
    );
    for tunnel_name in [
        None,
        Some("t3coderelay-managedendpoint"),
        Some("x-0123456789ABCDEF"),
    ] {
        assert_eq!(relay_hook_base_url(relay_url, tunnel_name), None);
    }
}

#[tokio::test]
async fn gives_webhook_tasks_a_relay_url_when_the_environment_has_a_managed_tunnel() {
    let world = World::new();
    let secrets = Arc::clone(&world.secrets) as Arc<dyn ScheduledTaskSecrets>;
    let service = service_with(
        &world,
        Some("https://relay.example.com/v1/hooks/0123456789abcdef"),
        secrets,
    )
    .await;
    let task = save(&service, json!({})).await;
    let expected = format!(
        "https://relay.example.com/v1/hooks/0123456789abcdef/scheduled-task%3Ahook/{}",
        token_of(&task)
    );
    assert!(task.webhook.as_ref().unwrap().url.as_deref() == Some(expected.as_str()));
}

#[tokio::test]
async fn answers_not_found_for_a_wrong_token_or_unknown_hook_without_logging() {
    let world = World::new();
    let service = world.service().await;
    let task = save(&service, json!({})).await;
    let mut wrong = request_for(&task);
    wrong.token = "nope".to_owned();
    assert_eq!(tag(&trigger(&service, wrong).await), "not_found");
    let mut unknown = request_for(&task);
    unknown.hook_id = "missing".to_owned();
    assert_eq!(tag(&trigger(&service, unknown).await), "not_found");
    assert_eq!(deliveries(&service, &task.id, true).await.len(), 0);
}

#[tokio::test]
async fn rotating_the_token_retires_the_old_url_and_saving_keeps_it() {
    let world = World::new();
    let service = world.service().await;
    let task = save(&service, json!({})).await;
    let saved = save(&service, json!({"title": "Renamed"})).await;
    assert!(token_of(&saved) == token_of(&task));

    let rotated = service.rotate_webhook_token(&task.id).await.unwrap();
    assert!(token_of(&rotated) != token_of(&task));
    assert_eq!(
        tag(&trigger(&service, request_for(&task)).await),
        "not_found"
    );
    assert_eq!(
        tag(&trigger(&service, request_for(&rotated)).await),
        "accepted"
    );
    service.settle().await;
}

#[tokio::test]
async fn checks_the_configured_signature_and_keeps_the_secret_write_only() {
    let world = World::new();
    let service = world.service().await;
    let task = save(
        &service,
        json!({"schedule": {"type": "webhook", "signature": {
            "header": "X-Hub-Signature-256",
            "encoding": "hex",
            "prefix": "sha256=",
            "secret": "s3cret",
        }}}),
    )
    .await;
    assert_eq!(
        serde_json::to_value(&task.schedule).unwrap(),
        json!({
            "type": "webhook",
            "signature": {"header": "x-hub-signature-256", "encoding": "hex", "prefix": "sha256="},
            "maxDeliveryAgeMinutes": null,
        })
    );
    assert!(task.webhook.as_ref().unwrap().has_secret);

    let unsigned = trigger(&service, request_for(&task)).await;
    assert_eq!(tag(&unsigned), "rejected_signature");

    let signature = format!(
        "sha256={}",
        hmac_hex("s3cret", PULL_REQUEST_BODY.as_bytes())
    );
    let signed = trigger(
        &service,
        with_headers(
            request_for(&task),
            &[
                ("content-type", "application/json"),
                ("x-hub-signature-256", &signature),
            ],
        ),
    )
    .await;
    assert_eq!(tag(&signed), "accepted");

    let resaved = save(
        &service,
        json!({"schedule": {"type": "webhook", "signature":
            {"header": "x-hub-signature-256", "encoding": "hex", "prefix": "sha256="}}}),
    )
    .await;
    assert!(resaved.webhook.as_ref().unwrap().has_secret);

    let mut logged: Vec<(String, bool)> = deliveries(&service, &task.id, true)
        .await
        .iter()
        .map(|delivery| {
            (
                delivery["outcome"].as_str().unwrap().to_owned(),
                delivery["signatureVerified"].as_bool().unwrap(),
            )
        })
        .collect();
    logged.sort();
    assert_eq!(
        logged,
        [
            ("accepted".to_owned(), true),
            ("rejected_signature".to_owned(), false),
        ]
    );
    service.settle().await;
}

#[tokio::test]
async fn a_policy_without_webhook_tasks_keeps_existing_ones_but_refuses_saves_and_requests() {
    let world = World::new();
    let open = world.service().await;
    let task = save(&open, json!({})).await;
    let timer = || {
        webhook_input(json!({
            "id": "scheduled-task:timer",
            "schedule": {"type": "interval", "everyMs": 3_600_000},
        }))
    };
    let mut managed = world.clone();
    managed.policy = Some(json!({
        "schemaVersion": 1,
        "organization": "Example Corp",
        "limits": {"webhookTasks": false},
    }));
    let service = managed.service().await;

    let blocked = "Example Corp's policy does not allow webhook tasks.";
    let listed = service
        .list()
        .await
        .unwrap()
        .tasks
        .into_iter()
        .find(|listed| listed.id == task.id)
        .unwrap();
    assert_eq!(listed.blocked_by_policy.as_deref(), Some(blocked));
    assert!(listed.enabled);

    let refused = service.upsert(webhook_input(json!({}))).await.unwrap_err();
    assert_eq!(refused.message, blocked);
    let created = service
        .upsert(webhook_input(json!({"id": "scheduled-task:new-hook"})))
        .await
        .unwrap_err();
    assert_eq!(created.message, blocked);

    // Turned off, it can still be edited, but not turned back on.
    service.set_enabled(&task.id, false).await.unwrap();
    save(&service, json!({"enabled": false})).await;
    let reenabled = service.set_enabled(&task.id, true).await.unwrap_err();
    assert_eq!(reenabled.message, blocked);

    let result = trigger(&service, request_for(&task)).await;
    assert_eq!(tag(&result), "blocked_by_policy");
    assert_eq!(world.launches().len(), 0);
    assert_eq!(
        world
            .value("SELECT COUNT(*) FROM scheduled_task_webhook_deliveries")
            .await,
        0
    );

    // Timer tasks are unaffected, including a webhook task switched to a timer.
    assert_eq!(
        service.upsert(timer()).await.unwrap().blocked_by_policy,
        None
    );
    let switched = save(
        &service,
        json!({"schedule": {"type": "interval", "everyMs": 3_600_000}}),
    )
    .await;
    assert_eq!(switched.blocked_by_policy, None);
}

#[tokio::test]
async fn logs_but_does_not_run_deliveries_to_a_disabled_task_and_refuses_run_now() {
    let world = World::new();
    let service = world.service().await;
    let task = save(&service, json!({"enabled": false})).await;
    assert_eq!(
        tag(&trigger(&service, request_for(&task)).await),
        "disabled"
    );
    service.settle().await;
    assert_eq!(world.launches().len(), 0);
    let run_now = service.run_now(&task.id).await.unwrap_err();
    assert_eq!(
        run_now.message,
        "Webhook tasks run when their URL receives a request."
    );
}

#[tokio::test]
async fn a_save_carrying_a_stale_token_cannot_undo_a_rotation() {
    let world = World::new();
    let service = world.service().await;
    let task = save(&service, json!({})).await;
    let rotated = service.rotate_webhook_token(&task.id).await.unwrap();
    let saved = save(&service, json!({"title": "Edited"})).await;
    assert!(token_of(&saved) == token_of(&rotated));
    assert_eq!(
        tag(&trigger(&service, request_for(&task)).await),
        "not_found"
    );
}

#[tokio::test]
async fn keeps_credential_headers_and_query_values_out_of_the_delivery_log() {
    let world = World::new();
    let service = world.service().await;
    let task = save(&service, json!({"enabled": false})).await;
    let mut request = with_headers(
        request_for(&task),
        &[
            ("content-type", "application/json"),
            ("authorization", "Bearer sender-token"),
            ("x-webhook-key", "k"),
            ("x-github-event", "push"),
        ],
    );
    request.request.query = "page=2&api_key=k".to_owned();
    trigger(&service, request).await;
    let logged = deliveries(&service, &task.id, true).await;
    let detail = delivery(&service, id_of(&logged[0]), false).await;
    assert_eq!(detail["query"], "page=2&api_key=[redacted]");
    assert_eq!(detail["headers"]["authorization"], "[redacted]");
    assert_eq!(detail["headers"]["x-webhook-key"], "[redacted]");
    assert_eq!(detail["headers"]["x-github-event"], "push");
}

#[tokio::test]
async fn drops_a_character_split_by_the_delivery_logs_body_limit() {
    let world = World::new();
    let service = world.service().await;
    let task = save(&service, json!({"enabled": false})).await;
    let limit = 64 * 1024;
    let text = format!("{}€", "a".repeat(limit - 1));
    let body_bytes = text.len();
    trigger(&service, with_body(request_for(&task), &text)).await;
    let logged = deliveries(&service, &task.id, true).await;
    let detail = delivery(&service, id_of(&logged[0]), false).await;
    assert_eq!(detail["bodyTruncated"], true);
    assert_eq!(detail["bodyBytes"], body_bytes);
    let body = detail["body"].as_str().unwrap();
    assert!(body.ends_with("aaa"));
    assert_eq!(body.encode_utf16().count(), limit - 1);
}

#[tokio::test]
async fn drops_an_emoji_split_by_the_delivery_logs_prompt_limit() {
    let world = World::new();
    let service = world.service().await;
    let task = save(&service, json!({"prompt": "{{body.text}}"})).await;
    let limit = 64 * 1024;
    let frame_open = "<webhook-data-000000000000>".len();
    // The emoji's high surrogate is the last code unit the log keeps.
    let body = json!({"text": format!("{}😀 tail", "a".repeat(limit - 1 - frame_open))});
    trigger(&service, with_body(request_for(&task), &body.to_string())).await;
    service.settle().await;
    let logged = deliveries(&service, &task.id, false).await;
    let detail = delivery(&service, id_of(&logged[0]), false).await;
    let prompt = detail["renderedPrompt"].as_str().unwrap();
    assert!(prompt.ends_with("aaa"));
    assert_eq!(prompt.encode_utf16().count(), limit - 1);
}

#[tokio::test]
async fn a_delivery_queued_behind_a_run_does_not_start_once_the_task_is_change() {
    for (paused, reason) in [
        (true, "The task was paused before this delivery ran."),
        (
            false,
            "The task's trigger changed before this delivery ran.",
        ),
    ] {
        let world = World::new();
        let gate = Arc::new(Semaphore::new(0));
        *world.threads.launch_gate.lock().unwrap() = Some(Arc::clone(&gate));
        let service = world.service().await;
        let task = save(&service, json!({})).await;
        trigger(&service, request_for(&task)).await;
        let queued = trigger(&service, request_for(&task)).await;
        launched(&world, 1).await;
        if paused {
            service.set_enabled(&task.id, false).await.unwrap();
        } else {
            save(
                &service,
                json!({"schedule": {"type": "interval", "everyMs": 3_600_000}}),
            )
            .await;
        }
        gate.add_permits(1);
        service.settle().await;
        let detail = delivery(&service, &delivery_id(&queued), false).await;
        assert_eq!(detail["outcome"], "dispatch_failed");
        assert_eq!(detail["error"], reason);
        assert_eq!(world.launches().len(), 1);
    }
}

#[tokio::test]
async fn a_save_without_a_secret_keeps_a_secret_changed_after_it_was_read() {
    let world = World::new();
    let service = world.service().await;
    let signature = |secret: Option<&str>| {
        let mut signature =
            json!({"header": "x-hub-signature-256", "encoding": "hex", "prefix": "sha256="});
        if let Some(secret) = secret {
            signature["secret"] = json!(secret);
        }
        json!({"type": "webhook", "signature": signature})
    };
    let task = save(&service, json!({"schedule": signature(Some("old"))})).await;
    save(&service, json!({"schedule": signature(Some("new"))})).await;
    save(
        &service,
        json!({"title": "Edited", "schedule": signature(None)}),
    )
    .await;
    let with_signature = |secret: &str| {
        let value = format!("sha256={}", hmac_hex(secret, PULL_REQUEST_BODY.as_bytes()));
        with_headers(
            request_for(&task),
            &[
                ("content-type", "application/json"),
                ("x-hub-signature-256", &value),
            ],
        )
    };
    assert_eq!(
        tag(&trigger(&service, with_signature("old")).await),
        "rejected_signature"
    );
    assert_eq!(
        tag(&trigger(&service, with_signature("new")).await),
        "accepted"
    );
    service.settle().await;
}

#[tokio::test]
async fn a_held_request_already_delivered_directly_runs_only_once() {
    let world = World::new();
    let service = world.service().await;
    let task = save(&service, json!({})).await;
    let direct = trigger(&service, with_relay(request_for(&task), "relay-1")).await;
    let mut held = with_relay(request_for(&task), "relay-1");
    held.received_at = Some("2026-10-04T10:00:00.000Z".to_owned());
    let replayed = trigger(&service, held).await;
    assert_eq!(tag(&direct), "accepted");
    assert_eq!(
        replayed,
        WebhookTriggerResult::Accepted {
            delivery_id: delivery_id(&direct),
            outcome: "duplicate",
        }
    );
    service.settle().await;
    assert_eq!(world.launches().len(), 1);
    assert_eq!(deliveries(&service, &task.id, true).await.len(), 1);
}

#[tokio::test]
async fn relay_retries_recover_failed_acceptance_without_releasing_another_requests_claim() {
    let world = World::new();
    let service = world.service().await;
    let task = save(&service, json!({})).await;
    let request = with_relay(request_for(&task), "retry-after-log-failure");
    world
        .execute(
            "CREATE TRIGGER fail_webhook_delivery_log
             BEFORE INSERT ON scheduled_task_webhook_deliveries
             BEGIN SELECT RAISE(FAIL, 'injected delivery log failure'); END",
        )
        .await;
    let error = service.trigger_webhook(request.clone()).await.unwrap_err();
    assert_eq!(error.message, "Could not record webhook delivery.");
    service.settle().await;
    assert_eq!(world.launches().len(), 0);
    assert!(deliveries(&service, &task.id, true).await.is_empty());
    world
        .execute("DROP TRIGGER fail_webhook_delivery_log")
        .await;

    let (first, second) = futures::join!(
        service.trigger_webhook(request.clone()),
        service.trigger_webhook(request.clone())
    );
    let mut retried = [first.unwrap(), second.unwrap()]
        .map(|result| accepted(&result).unwrap_or_else(|| tag(&result)));
    retried.sort_unstable();
    assert_eq!(retried, ["accepted", "duplicate"]);
    service.settle().await;
    assert_eq!(world.launches().len(), 1);
    assert!(
        world.launches()[0]
            .command_id
            .contains("retry-after-log-failure")
    );

    world
        .execute(
            "CREATE TRIGGER fail_webhook_claim
             BEFORE INSERT ON scheduled_task_webhook_relay_deliveries
             BEGIN SELECT RAISE(FAIL, 'injected claim failure'); END",
        )
        .await;
    let retry_error = service.trigger_webhook(request.clone()).await.unwrap_err();
    assert_eq!(retry_error.message, "Could not record webhook delivery.");
    world.execute("DROP TRIGGER fail_webhook_claim").await;
    let replayed = trigger(&service, request).await;
    assert_eq!(accepted(&replayed), Some("duplicate"));
    service.settle().await;
    assert_eq!(world.launches().len(), 1);
    assert_eq!(deliveries(&service, &task.id, true).await.len(), 1);
}

#[tokio::test]
async fn a_held_request_whose_sender_hung_up_mid_request_still_runs() {
    let world = World::new();
    let service = Arc::new(world.service().await);
    let task = save(&service, json!({})).await;
    for step in 0..60 {
        let request = with_relay(request_for(&task), &format!("hung-up-{step}"));
        let call = {
            let service = Arc::clone(&service);
            let request = request.clone();
            tokio::spawn(async move { service.trigger_webhook(request).await })
        };
        for _ in 0..step {
            tokio::task::yield_now().await;
        }
        call.abort();
        let _ = call.await;
        // What the dropped request started is not interrupted.
        service.settle().await;
        let retried = trigger(&service, request).await;
        assert_eq!(tag(&retried), "accepted");
        delivery(&service, &delivery_id(&retried), false).await;
        service.settle().await;
        assert_eq!(world.launches().len(), step + 1);
        assert!(
            world.launches()[step]
                .command_id
                .contains(&format!("hung-up-{step}"))
        );
        world.adjust(61_000);
    }
}

#[tokio::test]
async fn a_held_request_runs_once_even_after_the_log_has_trimmed_it() {
    let world = World::new();
    let service = world.service().await;
    let task = save(&service, json!({})).await;
    let first = trigger(&service, with_relay(request_for(&task), "kept")).await;
    assert_eq!(tag(&first), "accepted");
    service.settle().await;
    assert_eq!(world.launches().len(), 1);
    let paused = save(&service, json!({"enabled": false})).await;
    for _ in 0..55 {
        trigger(&service, request_for(&paused)).await;
    }
    save(&service, json!({})).await;
    let replay = trigger(&service, with_relay(request_for(&task), "kept")).await;
    assert_eq!(tag(&replay), "accepted");
    service.settle().await;
    assert_eq!(world.launches().len(), 1);
}

#[tokio::test]
async fn skips_a_held_request_older_than_the_tasks_max_age() {
    let world = World::new();
    let service = world.service().await;
    let task = save(
        &service,
        json!({"schedule": {"type": "webhook", "maxDeliveryAgeMinutes": 30}}),
    )
    .await;
    let held = |relay: &str, received_at: &str| {
        let mut request = with_relay(request_for(&task), relay);
        request.received_at = Some(received_at.to_owned());
        request
    };
    let too_old = trigger(&service, held("old", "2026-12-28T11:29:00.000Z")).await;
    assert_eq!(tag(&too_old), "expired");
    service.settle().await;
    assert_eq!(world.launches().len(), 0);
    let ok = trigger(&service, held("fresh", "2026-12-28T11:55:00.000Z")).await;
    assert_eq!(tag(&ok), "accepted");
    service.settle().await;
    let logged = outcomes(&deliveries(&service, &task.id, true).await);
    assert!(logged.iter().any(|outcome| outcome == "expired"));
    assert!(logged.iter().any(|outcome| outcome == "accepted"));
}

fn github_schedule(secret_ref: &str, secret: Option<&str>) -> Value {
    let mut signature = json!({
        "header": "x-hub-signature-256",
        "encoding": "hex",
        "prefix": "sha256=",
        "secretRef": secret_ref,
    });
    if let Some(secret) = secret {
        signature["secret"] = json!(secret);
    }
    json!({"type": "webhook", "signature": signature})
}

fn github_signed(task: &ScheduledTask, secret: &str) -> WebhookTriggerRequest {
    let value = format!("sha256={}", hmac_hex(secret, PULL_REQUEST_BODY.as_bytes()));
    with_headers(
        request_for(task),
        &[
            ("content-type", "application/json"),
            ("x-hub-signature-256", &value),
        ],
    )
}

fn hold_secret(world: &World, reference: &str) {
    world.secrets.0.lock().unwrap().insert(
        (reference.to_owned(), "project-webhook".to_owned()),
        "github-secret".to_owned(),
    );
}

#[tokio::test]
async fn a_signature_can_take_the_users_secret_by_ref_which_works_only_once() {
    let world = World::new();
    let secrets = Arc::new(WordedSecrets(Arc::clone(&world.secrets)));
    let service = service_with(&world, None, secrets).await;
    let reference = "secret-ref:00000000000000000000000000000001";
    hold_secret(&world, reference);
    let task = save(
        &service,
        json!({"schedule": github_schedule(reference, None)}),
    )
    .await;
    assert!(task.webhook.as_ref().unwrap().has_secret);
    let signed = trigger(&service, github_signed(&task, "github-secret")).await;
    assert_eq!(tag(&signed), "accepted");
    service.settle().await;
    assert_eq!(world.launches().len(), 1);

    let reused = service
        .upsert(webhook_input(json!({
            "id": "scheduled-task:other",
            "schedule": github_schedule(reference, None),
        })))
        .await
        .unwrap_err();
    assert!(reused.message.contains("already used"));
}

#[tokio::test]
async fn a_retried_save_with_an_already_used_secret_ref_keeps_the_stored_secret() {
    let world = World::new();
    let secrets = Arc::new(WordedSecrets(Arc::clone(&world.secrets)));
    let service = service_with(&world, None, secrets).await;
    let reference = "secret-ref:00000000000000000000000000000002";
    hold_secret(&world, reference);
    let changes = |secret: Option<&str>| {
        json!({
            "id": null,
            "commandId": "command:mcp:schedule-task:release-hook",
            "schedule": github_schedule(reference, secret),
        })
    };
    let first = save(&service, changes(None)).await;
    let retried = save(&service, changes(Some("made-up-secret"))).await;
    assert_eq!(retried.id, first.id);
    let signed = trigger(&service, github_signed(&retried, "github-secret")).await;
    assert_eq!(tag(&signed), "accepted");
    service.settle().await;
    assert_eq!(world.launches().len(), 1);
}

#[tokio::test]
async fn a_signature_without_any_secret_is_refused() {
    let world = World::new();
    let service = world.service().await;
    let failure = service
        .upsert(webhook_input(
            json!({"schedule": {"type": "webhook", "signature":
            {"header": "x-hub-signature-256", "encoding": "hex", "prefix": "sha256="}}}),
        ))
        .await
        .unwrap_err();
    assert!(failure.message.contains("needs a signing secret"));
}

#[tokio::test]
async fn checks_filters_after_the_signature_and_max_age_and_runs_only_matching_deliveries() {
    let world = World::new();
    let service = world.service().await;
    let task = save(
        &service,
        json!({"schedule": {
            "type": "webhook",
            "signature": {
                "header": "x-hub-signature-256",
                "encoding": "hex",
                "prefix": "sha256=",
                "secret": "s3cret",
            },
            "maxDeliveryAgeMinutes": 30,
            "filters": [
                {"path": "headers.x-github-event", "op": "equals", "value": "pull_request"},
                {"path": "body.action", "op": "in", "value": ["opened", "reopened"]},
            ],
        }}),
    )
    .await;
    let request = |event: &str, action: &str, signed: bool, received_at: Option<&str>| {
        let body = json!({
            "action": action,
            "pull_request": {"url": "https://github.com/org/repo/pull/45"},
        })
        .to_string();
        let signature = format!("sha256={}", hmac_hex("s3cret", body.as_bytes()));
        let mut headers = vec![
            ("content-type", "application/json"),
            ("x-github-event", event),
        ];
        if signed {
            headers.push(("x-hub-signature-256", &signature));
        }
        let mut request = with_body(with_headers(request_for(&task), &headers), &body);
        if let Some(received_at) = received_at {
            request.relay_delivery_id = Some("old".to_owned());
            request.received_at = Some(received_at.to_owned());
        }
        request
    };
    let old = "2026-12-28T11:29:00.000Z";

    // A request failing a filter is still refused first for its signature or age.
    let unsigned = trigger(&service, request("push", "opened", false, None)).await;
    assert_eq!(tag(&unsigned), "rejected_signature");
    let too_old = trigger(&service, request("push", "opened", true, Some(old))).await;
    assert_eq!(tag(&too_old), "expired");

    let wrong_event = trigger(&service, request("push", "opened", true, None)).await;
    let wrong_action = trigger(&service, request("pull_request", "closed", true, None)).await;
    assert_eq!(accepted(&wrong_event), Some("filtered"));
    assert_eq!(accepted(&wrong_action), Some("filtered"));
    service.settle().await;
    assert_eq!(world.launches().len(), 0);
    let listed = service.list().await.unwrap().tasks.remove(0);
    assert_eq!(listed.run_count, 0);
    assert_eq!(listed.last_run_status, RunStatus::Never);

    let matched = trigger(&service, request("pull_request", "opened", true, None)).await;
    assert_eq!(accepted(&matched), Some("accepted"));
    service.settle().await;
    assert!(launch_text(&world, 0).contains("pull/45"));

    let mut filtered: Vec<(bool, String)> = deliveries(&service, &task.id, true)
        .await
        .iter()
        .filter(|entry| entry["outcome"] == "filtered")
        .map(|entry| {
            (
                entry["signatureVerified"].as_bool().unwrap(),
                entry["error"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    filtered.sort();
    assert_eq!(
        filtered,
        [
            (
                true,
                "Filter 1 (headers.x-github-event) did not match.".to_owned()
            ),
            (true, "Filter 2 (body.action) did not match.".to_owned()),
        ]
    );
}

fn pull_request_filter() -> Value {
    json!({"schedule": {
        "type": "webhook",
        "filters": [{"path": "headers.x-github-event", "op": "equals", "value": "pull_request"}],
    }})
}

fn github_event(task: &ScheduledTask, event: &str) -> WebhookTriggerRequest {
    with_headers(
        request_for(task),
        &[
            ("content-type", "application/json"),
            ("x-github-event", event),
        ],
    )
}

#[tokio::test]
async fn a_filtered_relay_delivery_releases_its_claim_so_a_redelivery_is_evaluated_again() {
    let world = World::new();
    let service = world.service().await;
    let task = save(&service, pull_request_filter()).await;
    let held = |event: &str| with_relay(github_event(&task, event), "relay-filtered");
    let first = trigger(&service, held("push")).await;
    let again = trigger(&service, held("push")).await;
    assert_eq!(accepted(&first), Some("filtered"));
    assert_eq!(accepted(&again), Some("filtered"));
    let ran = trigger(&service, held("pull_request")).await;
    assert_eq!(accepted(&ran), Some("accepted"));
    service.settle().await;
    assert_eq!(world.launches().len(), 1);
    let replayed = trigger(&service, held("pull_request")).await;
    assert_eq!(accepted(&replayed), Some("duplicate"));
}

#[tokio::test]
async fn leaves_filtered_rows_out_of_the_list_for_clients_that_only_decode_older_outcomes() {
    let world = World::new();
    let service = world.service().await;
    let task = save(&service, pull_request_filter()).await;
    trigger(&service, github_event(&task, "push")).await;
    trigger(&service, github_event(&task, "pull_request")).await;
    service.settle().await;
    assert_eq!(world.launches().len(), 1);
    let legacy = outcomes(&deliveries(&service, &task.id, false).await);
    assert_eq!(legacy, ["accepted"]);
    let mut current = outcomes(&deliveries(&service, &task.id, true).await);
    current.sort();
    assert_eq!(current, ["accepted", "filtered"]);
}
