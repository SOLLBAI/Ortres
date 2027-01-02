//! The attachment tools over the composed runtime on a database in memory. Sends go to the thread
//! service without claiming files: `ThreadMessageIntake` has its own tests for that.

use std::sync::atomic::{AtomicBool, Ordering};

use ortres_orchestration::attachment_claims::AttachmentClaimError;
use pretty_assertions::assert_eq;

use super::*;
use crate::mcp::mcp_invocation_context::McpClientCaller;
use crate::mcp::orchestrator_mcp_service::tests::{World, scope};

struct Sends {
    threads: Arc<ThreadManagementService>,
    claim_fails: AtomicBool,
}

impl AttachmentSends for Sends {
    fn send_to_thread<'a>(
        &'a self,
        input: &'a ThreadManagementSendInput,
    ) -> BoxFuture<'a, Result<ThreadManagementSendResult, ThreadMessageIntakeError>> {
        async move {
            if self.claim_fails.load(Ordering::SeqCst) {
                return Err(AttachmentClaimError::new("The upload is gone.").into());
            }
            Ok(self.threads.management().send_to_thread(input).await?)
        }
        .boxed()
    }
}

struct Teams(Option<String>);

impl TeamWorkspaceState for Teams {
    fn get<'a>(
        &'a self,
        _project_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, Box<dyn std::error::Error + Send + Sync>>> {
        async { Ok(self.0.clone()) }.boxed()
    }
}

struct Fixture {
    world: World,
    home: tempfile::TempDir,
}

impl Fixture {
    async fn new() -> Self {
        let world = World::new().await;
        world.thread("parent", "Parent", "full-access").await;
        world.start_run("parent", "go").await;
        world.thread("other", "Other", "full-access").await;
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(home.path().join("attachments")).unwrap();
        std::fs::create_dir_all(home.path().join("secrets")).unwrap();
        std::fs::write(
            home.path().join("secrets/asset-access-signing-key.bin"),
            [7u8; 32],
        )
        .unwrap();
        Self { world, home }
    }

    fn tools(&self) -> AttachmentTools {
        AttachmentTools {
            threads: Arc::clone(&self.world.runtime.threads),
            intake: Arc::new(Sends {
                threads: Arc::clone(&self.world.runtime.threads),
                claim_fails: AtomicBool::new(false),
            }),
            teams: Arc::new(Teams(None)),
            state_dir: self.home.path().to_owned(),
            secrets_dir: self.home.path().join("secrets"),
        }
    }
}

async fn call(
    services: AttachmentTools,
    scope: McpInvocationScope,
    tool: &'static str,
    arguments: Value,
) -> ToolOutcome {
    let Value::Object(arguments) = arguments else {
        panic!("arguments are an object");
    };
    run(services, tool, Arc::new(scope), arguments).await
}

fn succeeded(outcome: ToolOutcome) -> Value {
    match outcome {
        ToolOutcome::Success(value) => value,
        ToolOutcome::Failure(value) => panic!("refused: {value}"),
        ToolOutcome::DeferredTool => panic!("handed to Node"),
        _ => panic!("no result"),
    }
}

fn refusal(outcome: ToolOutcome) -> (String, String) {
    match outcome {
        ToolOutcome::Failure(value) => (
            value["code"].as_str().unwrap().to_owned(),
            value["message"].as_str().unwrap().to_owned(),
        ),
        ToolOutcome::Success(value) => panic!("succeeded: {value}"),
        _ => panic!("no refusal"),
    }
}

fn read_only_client() -> McpInvocationScope {
    let mut caller = scope(None);
    caller.client = Some(McpClientCaller {
        session_id: "client-1".to_owned(),
        label: "CLI".to_owned(),
        access: crate::auth::pairing_grant_store::AuthMcpClientAccess::ReadOnly,
        linked: false,
        hosted_app_url: None,
        link_expires_at: None,
        narrowed_to: None,
        sender_thread: None,
    });
    caller
}

fn upload() -> Value {
    json!({ "upload": { "name": "a.txt", "type": "file", "mimeType": "text/plain",
        "sizeBytes": 1 } })
}

#[tokio::test]
async fn an_upload_is_prepared_and_only_its_caller_discards_it() {
    let fixture = Fixture::new().await;
    let mut caller = scope(Some("parent"));
    caller.origin = Some("https://tunnel.example".to_owned());
    let tool = "t3_attachment_prepare_upload";
    let prepared = succeeded(call(fixture.tools(), caller, tool, upload()).await);
    let id = prepared["attachmentId"].as_str().unwrap().to_owned();
    let relative = prepared["relativeUrl"].as_str().unwrap();
    assert_eq!(
        prepared["uploadUrl"],
        format!("https://tunnel.example{relative}")
    );
    assert!(prepared["expiresAt"].is_u64(), "{prepared}");

    let file = fixture.home.path().join(format!("attachments/{id}.txt"));
    std::fs::write(&file, "x").unwrap();
    let discard = json!({ "attachmentId": id });
    let tool = "t3_attachment_discard";
    fixture.world.start_run("other", "go").await;
    let other = scope(Some("other"));
    let refused = call(fixture.tools(), other, tool, discard.clone()).await;
    assert_eq!(
        refusal(refused).1,
        "Only the caller that prepared a pending upload can discard it."
    );
    assert!(file.exists());
    let parent = scope(Some("parent"));
    let discarded = call(fixture.tools(), parent, tool, discard.clone()).await;
    assert_eq!(succeeded(discarded), json!({}));
    assert!(!file.exists());
    // Unknown now.
    let parent = scope(Some("parent"));
    let again = call(fixture.tools(), parent, tool, discard).await;
    assert_eq!(
        refusal(again).1,
        "Only the caller that prepared a pending upload can discard it."
    );
}

#[tokio::test]
async fn a_read_only_client_uploads_nothing() {
    let fixture = Fixture::new().await;
    let tool = "t3_attachment_prepare_upload";
    let refused = call(fixture.tools(), read_only_client(), tool, upload()).await;
    assert_eq!(refusal(refused).0, "capability_denied");
}

fn send(id: &str) -> Value {
    json!({
        "threadId": "other",
        "message": "see",
        "attachments": [{ "type": "file", "id": id, "name": "a.txt",
            "mimeType": "text/plain", "sizeBytes": 1 }],
    })
}

const PENDING: &str = "pending-00000000-0000-4000-8000-000000000000";

#[tokio::test]
async fn attachments_are_sent_to_a_thread() {
    let fixture = Fixture::new().await;
    let tool = "t3_thread_send_attachments";
    let parent = scope(Some("parent"));
    let sent = succeeded(call(fixture.tools(), parent, tool, send(PENDING)).await);
    assert_eq!(sent["threadId"], "other");
    assert!(sent["messageId"].as_str().unwrap().starts_with("mcp:"));
    assert!(sent["runId"].is_string(), "{sent}");
    assert!(sent["status"].is_string(), "{sent}");
}

#[tokio::test]
async fn a_retry_with_the_same_client_request_id_replays_the_first_send() {
    let fixture = Fixture::new().await;
    let tool = "t3_thread_send_attachments";
    let parent = || scope(Some("parent"));
    let mut arguments = send(PENDING);
    arguments["clientRequestId"] = json!("retry-1");
    let first = succeeded(call(fixture.tools(), parent(), tool, arguments.clone()).await);
    assert!(
        first["messageId"]
            .as_str()
            .unwrap()
            .starts_with("message:mcp:attachments:")
    );

    let again = succeeded(call(fixture.tools(), parent(), tool, arguments.clone()).await);
    assert_eq!(again, first);
    let messages = fixture
        .world
        .runtime
        .threads
        .get_thread_records(
            "other",
            &[ProjectionRecordField::Messages],
            ProjectionRecordFilter::default(),
        )
        .await
        .unwrap()
        .messages;
    assert_eq!(messages.len(), 1);

    let mut different = arguments;
    different["message"] = json!("another message");
    assert_eq!(
        refusal(call(fixture.tools(), parent(), tool, different).await),
        (
            "invalid_request".to_owned(),
            "This clientRequestId was already used for another send. Use a new key for a new message."
                .to_owned()
        )
    );
}

#[tokio::test]
async fn what_may_not_be_sent_is_refused() {
    let fixture = Fixture::new().await;
    let tool = "t3_thread_send_attachments";
    let parent = || scope(Some("parent"));

    let refused = call(fixture.tools(), parent(), tool, send("thread-x-1")).await;
    assert_eq!(
        refusal(refused).1,
        "Attachments must be pending uploads or already belong to the target thread."
    );

    let mut team = fixture.tools();
    let member = |id: &str, name: &str, thread: &str| {
        json!({ "id": id, "name": name, "role": "dev", "providerInstanceId": "codex",
            "harness": "Codex", "model": "gpt-5.4", "skills": [], "status": "idle",
            "currentTask": "", "progress": 0, "parentId": null, "groupId": "g",
            "threadId": thread, "instructions": "", "maxDelegationDepth": 1,
            "executionMode": "auto", "x": 0, "y": 0 })
    };
    let doc = json!({
        "groups": [{ "id": "g", "name": "Team" }],
        "agents": [member("a", "Ann", "parent"), member("b", "Bo", "other")],
        "edges": [],
        "tasks": [],
        "updatedAt": "2026-12-01T00:00:00.000Z",
    });
    team.teams = Arc::new(Teams(Some(doc.to_string())));
    let refused = call(team, parent(), tool, send(PENDING)).await;
    let (code, message) = refusal(refused);
    assert_eq!(code, "invalid_request");
    assert!(
        message.starts_with("Not sent: Bo is on your team"),
        "{message}"
    );

    let mut gone = fixture.tools();
    gone.intake = Arc::new(Sends {
        threads: Arc::clone(&fixture.world.runtime.threads),
        claim_fails: AtomicBool::new(true),
    });
    assert_eq!(
        refusal(call(gone, parent(), tool, send(PENDING)).await),
        (
            "orchestration_error".to_owned(),
            "The upload is gone.".to_owned()
        )
    );

    fixture
        .world
        .dispatch(
            json!({ "type": "thread.archive", "commandId": "archive:other",
            "threadId": "other" }),
        )
        .await;
    let refused = call(fixture.tools(), parent(), tool, send(PENDING)).await;
    assert_eq!(
        refusal(refused).1,
        "Unarchive the target thread before sending attachments."
    );

    let refused = call(fixture.tools(), read_only_client(), tool, send(PENDING)).await;
    assert_eq!(refusal(refused).0, "capability_denied");
}

#[tokio::test]
async fn a_team_document_that_only_node_reads_is_left_to_node() {
    let fixture = Fixture::new().await;
    let mut tools = fixture.tools();
    // No `skills`, `x` or the rest that this server requires of an agent.
    let doc = json!({
        "groups": [{ "id": "g", "name": "Team" }],
        "agents": [{ "id": "a", "name": "Ann", "groupId": "g", "threadId": "parent" }],
        "edges": [],
        "tasks": [],
    });
    tools.teams = Arc::new(Teams(Some(doc.to_string())));
    let tool = "t3_thread_send_attachments";
    let outcome = call(tools, scope(Some("parent")), tool, send(PENDING)).await;
    assert!(matches!(outcome, ToolOutcome::DeferredTool));
    let mut tools = fixture.tools();
    // Not a document for Node either.
    tools.teams = Arc::new(Teams(Some("{}".to_owned())));
    succeeded(call(tools, scope(Some("parent")), tool, send(PENDING)).await);
}
