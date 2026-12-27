use std::path::PathBuf;
use std::sync::Mutex;

use futures::FutureExt;
use ortres_provider::provider_core::server_random_uuid::random_uuid_v4;
use ortres_store::thread_records::records::ThreadRecords;
use pretty_assertions::assert_eq;
use tokio::sync::Semaphore;

use super::*;
use crate::orchestrator::world::{World, create, message, queue};
use crate::thread_management_service::{SendDelivery, ThreadManagementSendMode};

type Answer = Result<OrchestratorV2DispatchResult, ThreadManagementFailure>;
type Answers = Box<dyn Fn(&Value) -> Answer + Send>;

/// `ThreadManagementService`, which keeps what it was sent and answers what the test says.
#[derive(Default)]
struct Threads {
    captured: Mutex<Vec<Value>>,
    /// What `dispatch` answers. Without it, a failure that may follow a commit.
    answer: Mutex<Option<Answers>>,
    receipts: Mutex<Vec<String>>,
    runtime_requests: Mutex<Vec<Value>>,
    runs: Mutex<Vec<Value>>,
    messages: Mutex<HashMap<String, Value>>,
    guest_messages: Mutex<Vec<Value>>,
    /// The real orchestrator, when it answers instead.
    world: Option<World>,
    /// Whether the pending questions cannot be read.
    unreadable: bool,
    /// Whether a dispatch never ends.
    stuck: bool,
}

fn ambiguous(command: &Value) -> ThreadManagementFailure {
    OrchestratorError::Dispatch {
        command_id: command["commandId"].as_str().unwrap().to_owned(),
        command_type: command["type"].as_str().unwrap().to_owned(),
        cause: Some("Stop after intake".into()),
    }
    .into()
}

fn rejected(command: &Value) -> ThreadManagementFailure {
    OrchestratorError::CommandPreviouslyRejected {
        command_id: command["commandId"].as_str().unwrap().to_owned(),
        command_type: command["type"].as_str().unwrap().to_owned(),
        detail: "rejected earlier".to_owned(),
    }
    .into()
}

fn accepted(events: Vec<Value>) -> OrchestratorV2DispatchResult {
    OrchestratorV2DispatchResult {
        sequence: 1,
        stored_events: events
            .into_iter()
            .map(|event| json!({"sequence": 1, "commandId": null, "event": event}))
            .collect(),
        ..OrchestratorV2DispatchResult::default()
    }
}

impl ThreadRecordReads for Threads {
    fn get_thread_records<'a>(
        &'a self,
        thread_id: &'a str,
        _fields: &'a [ProjectionRecordField],
        _filter: ProjectionRecordFilter,
    ) -> BoxFuture<'a, Result<ThreadRecords, OrchestratorError>> {
        if self.unreadable {
            let error = OrchestratorError::Projection {
                thread_id: thread_id.to_owned(),
                cause: None,
            };
            return Box::pin(async move { Err(error) });
        }
        let records = ThreadRecords {
            runs: self.runs.lock().unwrap().clone(),
            runtime_requests: self.runtime_requests.lock().unwrap().clone(),
            ..ThreadRecords::default()
        };
        Box::pin(async move { Ok(records) })
    }
}

impl ThreadDispatch for Threads {
    fn dispatch<'a>(&'a self, command: &'a Value) -> BoxFuture<'a, Answer> {
        Box::pin(async move {
            self.captured.lock().unwrap().push(command.clone());
            if self.stuck {
                std::future::pending::<()>().await;
            }
            if let Some(world) = &self.world {
                let result = world.dispatch(command).await?;
                let command_id = command["commandId"].as_str().unwrap().to_owned();
                self.receipts.lock().unwrap().push(command_id);
                return Ok(result);
            }
            match &*self.answer.lock().unwrap() {
                Some(answer) => answer(command),
                None => Err(ambiguous(command)),
            }
        })
    }
}

impl MessageIntakeThreads for Threads {
    fn send_to_thread<'a>(
        &'a self,
        input: &'a ThreadManagementSendInput,
    ) -> BoxFuture<'a, Result<ThreadManagementSendResult, ThreadManagementFailure>> {
        let command = json!({"commandId": input.command_id, "type": "message.dispatch"});
        let sent = |attachments: &[Value]| {
            Ok(ThreadManagementSendResult {
                dispatch: OrchestratorV2DispatchResult::default(),
                projection: ThreadRecords::default(),
                message: json!({ "attachments": attachments }),
                run: Value::Null,
                turn_item: None,
                delivery: SendDelivery::Started,
            })
        };
        let answer = match input.thread_id.as_str() {
            "sent" => sent(&input.attachments),
            "replayed" => sent(&[]),
            "refused" => Err(rejected(&command)),
            _ => Err(ambiguous(&command)),
        };
        Box::pin(async move { answer })
    }

    fn has_receipt<'a>(&'a self, command_id: &'a str) -> BoxFuture<'a, bool> {
        let receipts = self.receipts.lock().unwrap();
        let has = receipts.iter().any(|receipt| receipt == command_id);
        Box::pin(async move { has })
    }

    fn get_messages_by_id<'a>(
        &'a self,
        _thread_id: &'a str,
        _message_ids: &'a [String],
    ) -> BoxFuture<'a, Result<HashMap<String, Value>, OrchestratorError>> {
        let messages = self.messages.lock().unwrap().clone();
        Box::pin(async move { Ok(messages) })
    }

    fn get_thread_snapshot_window<'a>(
        &'a self,
        _thread_id: &'a str,
        options: &'a SnapshotWindowOptions,
    ) -> BoxFuture<'a, Result<ThreadSnapshotWindow, OrchestratorError>> {
        assert_eq!(options.row_limit, 1);
        let messages = self.guest_messages.lock().unwrap().clone();
        let window = ThreadSnapshotWindow {
            schema_version: 1,
            snapshot_sequence: 1,
            projection: json!({"thread": {"guestShare": {"messages": messages}}}),
        };
        Box::pin(async move { Ok(window) })
    }
}

/// The real one is `provider/user_input_attachments.rs` in ortresd. This one fails for an answer
/// that is not a list.
pub(crate) struct Paths;

impl AnswerAttachmentPaths for Paths {
    fn append_user_input_attachment_paths<'a>(
        &'a self,
        mut answers: Value,
        attachments_by_question_id: &'a [(String, Vec<ChatAttachment>)],
        attachments_dir: &'a str,
    ) -> BoxFuture<'a, Result<Value, String>> {
        for (question_id, attachments) in attachments_by_question_id {
            for attachment in attachments {
                let path = resolve_attachment_path(attachments_dir, attachment);
                let Some(answer) = answers[question_id].as_array_mut() else {
                    return Box::pin(async { Err("The file is gone.".to_owned()) });
                };
                answer.push(json!(format!("Attached {}", path.unwrap())));
            }
        }
        Box::pin(async move { Ok(answers) })
    }
}

/// Answers each launch with what the test says, and then with the message it was given.
struct Launches {
    captured: Mutex<Vec<Value>>,
    answers: Mutex<Vec<Result<ThreadLaunchResult, ThreadLaunchFailure>>>,
}

impl ThreadLaunches for Launches {
    fn launch<'a>(
        &'a self,
        input: &'a Value,
    ) -> BoxFuture<'a, Result<ThreadLaunchResult, ThreadLaunchFailure>> {
        self.captured.lock().unwrap().push(input.clone());
        let mut answers = self.answers.lock().unwrap();
        let answer = if answers.is_empty() {
            Ok(ThreadLaunchResult {
                thread_id: input["threadId"].as_str().unwrap().to_owned(),
                projection: json!({"messages": [input["initialMessage"]]}),
                resumed: false,
                sequence: None,
            })
        } else {
            answers.remove(0)
        };
        Box::pin(async move { answer })
    }
}

/// Drop it after everything that uses the folder.
pub(crate) struct Folder(pub PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Harness {
    threads: Arc<Threads>,
    launches: Arc<Launches>,
    intake: ThreadMessageIntake,
    /// One permit for each copy that may happen.
    copies: Arc<Semaphore>,
    folder: Folder,
}

pub(crate) fn files(copies: Arc<Semaphore>) -> ClaimFsDeps {
    let failed = |error: std::io::Error| error.to_string();
    ClaimFsDeps {
        stat: Arc::new(move |path| {
            Box::pin(async move {
                let metadata = std::fs::metadata(path).map_err(failed)?;
                Ok(i64::try_from(metadata.len()).unwrap())
            })
        }),
        copy_file: Arc::new(move |from, to| {
            let copies = Arc::clone(&copies);
            Box::pin(async move {
                copies.acquire().await.unwrap().forget();
                std::fs::copy(from, to).map(drop).map_err(failed)
            })
        }),
        remove: Arc::new(move |path| {
            Box::pin(async move { std::fs::remove_file(path).map_err(failed) })
        }),
        exists: Arc::new(|path| {
            let exists = std::path::Path::new(path).exists();
            Box::pin(async move { exists })
        }),
    }
}

fn harness(threads: Threads) -> Harness {
    let folder = std::env::temp_dir().join(format!("ortres-intake-{}", random_uuid_v4()));
    std::fs::create_dir(&folder).unwrap();
    let copies = Arc::new(Semaphore::new(1000));
    let threads = Arc::new(threads);
    let launches = Arc::new(Launches {
        captured: Mutex::default(),
        answers: Mutex::default(),
    });
    let intake = layer(ThreadMessageIntakeServices {
        threads: threads.clone(),
        launches: launches.clone(),
        answer_paths: Arc::new(Paths),
        config: ServerConfigLike {
            attachments_dir: folder.to_str().unwrap().to_owned(),
        },
        fs: Arc::new(files(Arc::clone(&copies))),
        ensure_extracted: Arc::new(|path| {
            Box::pin(async move {
                let extracted = format!("{path}.txt");
                let has_text = path.ends_with(".pdf");
                has_text.then(|| std::fs::write(&extracted, "Text").unwrap())?;
                Some(extracted)
            })
        }),
    });
    Harness {
        threads,
        launches,
        intake,
        copies,
        folder: Folder(folder),
    }
}

fn image(id: &str, name: &str, size: usize) -> Value {
    json!({"type": "image", "id": id, "name": name, "mimeType": "image/png", "sizeBytes": size})
}

pub(crate) fn pending_id() -> String {
    format!("pending-{}", random_uuid_v4())
}

impl Harness {
    fn store(&self, id: &str, bytes: &[u8]) {
        std::fs::write(self.folder.0.join(format!("{id}.png")), bytes).unwrap();
    }

    /// An upload that no thread has claimed.
    fn upload(&self, bytes: &[u8]) -> Value {
        let id = pending_id();
        self.store(&id, bytes);
        image(&id, "screen.png", bytes.len())
    }

    /// An image with the text that was already extracted from it.
    fn upload_with_text(&self) -> Value {
        let upload = self.upload(&[1, 2, 3]);
        let id = upload["id"].as_str().unwrap();
        std::fs::write(self.folder.0.join(format!("{id}.png.txt")), "Text").unwrap();
        upload
    }

    fn upload_pdf(&self) -> Value {
        let id = format!("{}-pdf", pending_id());
        std::fs::write(self.folder.0.join(format!("{id}.pdf")), [5, 6, 7, 8]).unwrap();
        json!({
            "type": "file",
            "id": id,
            "name": "queued.pdf",
            "mimeType": "application/pdf",
            "sizeBytes": 4,
        })
    }

    fn files_of(&self, thread_id: &str) -> Vec<String> {
        let entries = std::fs::read_dir(&self.folder.0).unwrap();
        let mut names: Vec<_> = entries
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|name| name.starts_with(&format!("{thread_id}-")))
            .collect();
        names.sort();
        names
    }

    fn answers(&self, answer: impl Fn(&Value) -> Answer + Send + 'static) {
        *self.threads.answer.lock().unwrap() = Some(Box::new(answer));
    }

    fn captured(&self) -> Vec<Value> {
        self.threads.captured.lock().unwrap().clone()
    }

    async fn dispatch(
        &self,
        command: Value,
    ) -> Result<OrchestratorV2DispatchResult, ThreadMessageIntakeError> {
        self.intake.dispatch_command(command, true).await
    }

    fn assert_uploaded(&self, attachment: &Value) {
        let id = attachment["id"].as_str().unwrap();
        assert!(self.folder.0.join(format!("{id}.png")).exists());
    }
}

fn respond(thread_id: &str, answers: Value, attachments: Value) -> Value {
    json!({
        "type": "runtime-request.respond",
        "commandId": format!("answer:{thread_id}"),
        "threadId": thread_id,
        "requestId": "request",
        "answers": answers,
        "attachmentsByQuestionId": attachments,
    })
}

fn answered(attachments_by_question_id: Value) -> Value {
    json!({
        "type": "turn-item.updated",
        "payload": {
            "type": "user_input_request",
            "requestId": "request",
            "questionAnswer": {
                "requestId": "request",
                "answers": {},
                "attachmentsByQuestionId": attachments_by_question_id,
            },
        },
    })
}

#[tokio::test]
async fn claims_question_uploads_and_passes_readable_paths_through_the_request_command() {
    let harness = harness(Threads::default());
    let upload = harness.upload(&[1, 2, 3]);
    let command = respond(
        "thread-answer",
        json!({"q": ["Selected option"]}),
        json!({"q": [upload]}),
    );
    harness.dispatch(command).await.unwrap_err();
    let captured = harness.captured();
    assert_eq!(captured.len(), 1);
    let claimed = &captured[0]["attachmentsByQuestionId"]["q"][0];
    assert_ne!(claimed["id"], upload["id"]);
    let path = harness
        .folder
        .0
        .join(format!("{}.png", claimed["id"].as_str().unwrap()));
    assert_eq!(std::fs::read(&path).unwrap(), [1, 2, 3]);
    let expected = json!(["Selected option", format!("Attached {}", path.display())]);
    assert_eq!(captured[0]["answers"]["q"], expected);
}

#[tokio::test]
async fn leaves_an_async_answers_text_alone_so_its_files_travel_as_message_attachments() {
    let harness = harness(Threads::default());
    let request = json!({
        "id": "request",
        "status": "pending",
        "responseCapability": {"type": "message"},
    });
    harness
        .threads
        .runtime_requests
        .lock()
        .unwrap()
        .push(request);
    let upload = harness.upload(&[1, 2, 3]);
    let command = respond("thread-async", json!({"q": ""}), json!({"q": [upload]}));
    harness.dispatch(command).await.unwrap_err();
    let captured = harness.captured();
    assert_eq!(captured[0]["answers"], json!({"q": ""}));
    let attachments = captured[0]["attachmentsByQuestionId"]["q"].as_array();
    assert_eq!(attachments.unwrap().len(), 1);
}

#[tokio::test]
async fn retains_claimed_copies_when_dispatch_failure_may_have_been_accepted() {
    let harness = harness(Threads::default());
    let upload = harness.upload(&[1, 2, 3]);
    let command = respond(
        "thread-ambiguous",
        json!({"q": ["one"]}),
        json!({"q": [upload]}),
    );
    harness.dispatch(command).await.unwrap_err();
    assert_eq!(harness.captured().len(), 1);
    assert_eq!(harness.files_of("thread-ambiguous").len(), 1);
    harness.assert_uploaded(&upload);
}

#[tokio::test]
async fn releases_claimed_copies_when_the_command_was_already_rejected() {
    let harness = harness(Threads::default());
    harness.answers(|command| Err(rejected(command)));
    let upload = harness.upload(&[1, 2, 3]);
    let command = respond(
        "thread-rejected",
        json!({"q": ["one"]}),
        json!({"q": [upload]}),
    );
    let error = harness.dispatch(command).await.unwrap_err();
    assert_eq!(error.tag(), "OrchestratorCommandPreviouslyRejectedError");
    assert!(harness.files_of("thread-rejected").is_empty());
    harness.assert_uploaded(&upload);
}

#[tokio::test]
async fn releases_claimed_copies_when_dispatch_replays_an_earlier_accepted_response() {
    let harness = harness(Threads::default());
    let earlier_id = "thread-replay-00000000-0000-4000-8000-0000000000aa";
    harness.store(earlier_id, &[4, 4, 4]);
    let earlier = image(earlier_id, "screen.png", 3);
    harness.answers(move |_| Ok(accepted(vec![answered(json!({"q": [earlier]}))])));
    let upload = harness.upload(&[1, 2, 3]);
    let command = respond(
        "thread-replay",
        json!({"q": ["one"]}),
        json!({"q": [upload]}),
    );
    harness.dispatch(command).await.unwrap();
    let name = format!("{earlier_id}.png");
    assert_eq!(
        harness.files_of("thread-replay"),
        std::slice::from_ref(&name)
    );
    let earlier = std::fs::read(harness.folder.0.join(name)).unwrap();
    assert_eq!(earlier, [4, 4, 4]);
    harness.assert_uploaded(&upload);
}

#[tokio::test]
async fn a_retried_response_reclaims_the_preserved_pending_uploads() {
    let harness = harness(Threads::default());
    let first = harness.upload(&[1, 2, 3]);
    let late = image(&pending_id(), "late.png", 2);
    let command = respond(
        "thread-retry",
        json!({"q1": ["one"], "q2": ["two"]}),
        json!({"q1": [first], "q2": [late]}),
    );
    let error = harness.dispatch(command.clone()).await.unwrap_err();
    assert_eq!(error.tag(), "AttachmentClaimError");
    assert!(harness.captured().is_empty());
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    assert!(harness.files_of("thread-retry").is_empty());

    harness.store(late["id"].as_str().unwrap(), &[7, 7]);
    harness.answers(|_| Ok(accepted(Vec::new())));
    harness.dispatch(command).await.unwrap();
    let captured = harness.captured();
    let mut names = Vec::new();
    for question in ["q1", "q2"] {
        let claimed = &captured[0]["attachmentsByQuestionId"][question][0];
        names.push(format!("{}.png", claimed["id"].as_str().unwrap()));
    }
    names.sort();
    // Nothing says whether the answer was delivered, so its files stay.
    assert_eq!(harness.files_of("thread-retry"), names);
}

#[tokio::test]
async fn sends_a_guest_message_with_the_guests_files_never_ones_the_client_names() {
    let harness = harness(Threads::default());
    let guest_id = format!("thread-guest-{}", random_uuid_v4());
    harness.store(&guest_id, &[1, 2, 3]);
    let guest_file = image(&guest_id, "screen.png", 3);
    *harness.threads.guest_messages.lock().unwrap() = vec![
        json!({"id": "waiting", "status": "pending", "attachments": [guest_file]}),
        json!({"id": "sent", "status": "sent", "attachments": [guest_file]}),
    ];
    for guest_message_id in ["waiting", "sent"] {
        let command = message(
            "thread-guest",
            guest_message_id,
            json!({
                "guestMessageId": guest_message_id,
                "attachments": [image("thread-guest-owner-file", "screen.png", 3)],
            }),
        );
        harness.dispatch(command).await.unwrap_err();
    }
    let captured = harness.captured();
    assert_eq!(captured[0]["attachments"], json!([guest_file]));
    assert_eq!(captured[1]["attachments"], json!([]));
}

#[tokio::test]
async fn refuses_a_queued_edit_that_keeps_a_file_another_edit_already_deleted() {
    let harness = harness(Threads::default());
    let stored = |name: &str| {
        let id = format!("thread-queued-edit-{}", random_uuid_v4());
        image(&id, name, 3)
    };
    let kept = stored("kept.png");
    let deleted = stored("deleted.png");
    let kept_id = kept["id"].as_str().unwrap();
    harness.store(kept_id, &[1, 2, 3]);
    let edit = |attachments: Value| {
        json!({
            "type": "queued-run.edit",
            "commandId": format!("edit:{}", attachments.as_array().unwrap().len()),
            "threadId": "thread-queued-edit",
            "runId": "run",
            "text": "Edited from a stale view.",
            "attachments": attachments,
        })
    };
    harness.dispatch(edit(json!([kept]))).await.unwrap_err();
    assert_eq!(harness.captured().len(), 1);
    let refused = harness.dispatch(edit(json!([kept, deleted]))).await;
    assert_eq!(
        refused.unwrap_err().to_string(),
        "Attachment 'deleted.png' cannot be sent: attachment not found."
    );
    assert_eq!(harness.captured().len(), 1);
    // A retry of the accepted edit replays its receipt even after a later cleanup removed its file.
    std::fs::remove_file(harness.folder.0.join(format!("{kept_id}.png"))).unwrap();
    *harness.threads.receipts.lock().unwrap() = vec!["edit:1".to_owned()];
    harness.dispatch(edit(json!([kept]))).await.unwrap_err();
    assert_eq!(harness.captured().len(), 2);
}

#[tokio::test]
async fn a_queued_logout_edit_without_provider_management_must_keep_an_attachment() {
    let harness = harness(Threads::default());
    let id = format!("thread-sign-out-edit-{}", random_uuid_v4());
    harness.store(&id, &[1, 2, 3]);
    let shot = image(&id, "shot.png", 3);
    let queued = |id: &str| json!({"id": id, "status": "queued", "userMessageId": id});
    *harness.threads.runs.lock().unwrap() = vec![
        queued("attached"),
        queued("bare"),
        json!({"id": "started", "status": "running", "userMessageId": "attached"}),
    ];
    *harness.threads.messages.lock().unwrap() = HashMap::from([
        ("attached".to_owned(), json!({"attachments": [shot]})),
        ("bare".to_owned(), json!({"attachments": []})),
    ]);
    let receipts = vec!["edit:replayed".to_owned()];
    *harness.threads.receipts.lock().unwrap() = receipts;
    // The edit omits `attachments`, as an older client's does, so the queued ones stay.
    let edit = async |run: &str, manages_providers: bool| {
        let command = json!({
            "type": "queued-run.edit",
            "commandId": format!("edit:{run}"),
            "threadId": "thread-sign-out-edit",
            "runId": run,
            "text": " /LOGOUT ",
        });
        let edited = harness.intake.dispatch_command(command, manages_providers);
        edited.await.unwrap_err()
    };
    for run in ["bare", "started"] {
        let error = edit(run, false).await;
        assert_eq!(error.tag(), "EnvironmentAuthorizationError");
        assert_eq!(
            error.to_string(),
            "The authenticated token is missing required scope: providers:manage."
        );
    }
    assert!(harness.captured().is_empty());
    edit("attached", false).await;
    edit("bare", true).await;
    // A retry of an accepted edit reaches its receipt after its run left the queue.
    edit("replayed", false).await;
    let captured = harness.captured();
    let runs: Vec<_> = captured.iter().map(|command| &command["runId"]).collect();
    assert_eq!(runs, ["attached", "bare", "replayed"]);
    // The kept files are pinned, so an edit racing this one cannot strip them afterwards.
    assert_eq!(captured[0]["attachments"], json!([shot]));
    assert_eq!(captured[1].get("attachments"), None);
    assert_eq!(captured[2].get("attachments"), None);
}

#[tokio::test]
async fn a_message_sent_twice_is_taken_in_once_with_one_copy_of_its_file() {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    let harness = harness(Threads {
        world: Some(world),
        ..Threads::default()
    });
    let upload = harness.upload(&[1, 2, 3]);
    let context = json!({
        "version": 1,
        "records": [{"kind": "image", "attachmentId": upload["id"]}],
    });
    let mut command = message("a", "1", json!({"attachments": [upload]}));
    harness.dispatch(command.clone()).await.unwrap();
    let files = harness.files_of("a");
    assert_eq!(files.len(), 1);
    let again = harness.dispatch(command.clone()).await.unwrap();
    assert!(again.replayed);
    assert_eq!(harness.files_of("a"), files);
    let world = harness.threads.world.as_ref().unwrap();
    let projection = world.projection("a").await;
    let messages = projection["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 1);
    let stored = messages[0]["attachments"][0]["id"].as_str().unwrap();
    assert_eq!(files, [format!("{stored}.png")]);

    // What the text refers to follows the file to its new id.
    command["context"] = context;
    let (claimed, _claims) = harness
        .intake
        .claim("a", decode(&command["attachments"]).unwrap())
        .await
        .unwrap();
    let message = with_claimed_attachments(&command, &claimed);
    assert_eq!(
        message["context"]["records"][0]["attachmentId"],
        message["attachments"][0]["id"]
    );
}

#[tokio::test]
async fn a_send_to_a_thread_keeps_only_the_files_of_the_message_it_answers_with() {
    let harness = harness(Threads::default());
    let upload = harness.upload(&[1, 2, 3]);
    for (thread_id, files) in [("sent", 1), ("replayed", 0), ("refused", 0), ("unclear", 1)] {
        let input = ThreadManagementSendInput {
            project_id: "p".to_owned(),
            command_id: "send".to_owned(),
            thread_id: thread_id.to_owned(),
            message_id: "message".to_owned(),
            scheduled_task_id: None,
            sender_thread_id: None,
            linked_sender: None,
            text: "Hello".to_owned(),
            attachments: vec![upload.clone()],
            model_selection: None,
            mode: ThreadManagementSendMode::Auto,
            fresh_context: false,
            output_schema: None,
            created_by: "agent".to_owned(),
            creation_source: "mcp".to_owned(),
        };
        let sent = harness.intake.send_to_thread(&input).await;
        assert_eq!(sent.is_ok(), ["sent", "replayed"].contains(&thread_id));
        assert_eq!(harness.files_of(thread_id).len(), files, "{thread_id}");
    }
}

#[tokio::test]
async fn a_launch_keeps_the_files_of_a_message_that_may_have_been_sent() {
    let harness = harness(Threads::default());
    let upload = harness.upload(&[1, 2, 3]);
    let input = |thread_id: &str| {
        json!({
            "commandId": "launch",
            "projectId": "p",
            "threadId": thread_id,
            "initialMessage": {"text": "Hello", "attachments": [upload]},
        })
    };
    let failed = |operation: &'static str, cause: WriteCause| ThreadLaunchFailure::Launch {
        operation,
        command_id: "launch".to_owned(),
        project_id: "p".to_owned(),
        thread_id: None,
        cause,
    };
    let projection = || -> WriteCause {
        Box::new(OrchestratorError::Projection {
            thread_id: "a".to_owned(),
            cause: None,
        })
    };
    let command = json!({"commandId": "launch", "type": "thread.create"});
    let cases = [
        (failed("resolve-project", "gone".into()), 0),
        (failed("read-receipt", "locked".into()), 0),
        (failed("create-thread", Box::new(rejected(&command))), 0),
        (failed("create-thread", Box::new(ambiguous(&command))), 1),
        (failed("create-thread", projection()), 1),
        (failed("dispatch-message", projection()), 0),
        (failed("dispatch-message", "other".into()), 1),
        (
            failed("provision-worktree", Box::new(rejected(&command))),
            1,
        ),
        (
            ThreadLaunchFailure::ProviderInstanceDisabled("off".into()),
            0,
        ),
    ];
    for (index, (failure, files)) in cases.into_iter().enumerate() {
        let described = format!("{failure:?}");
        harness.launches.answers.lock().unwrap().push(Err(failure));
        let thread_id = format!("launch-{index}");
        let launched = harness.intake.launch_thread(&input(&thread_id)).await;
        launched.unwrap_err();
        assert_eq!(harness.files_of(&thread_id).len(), files, "{described}");
    }

    let replayed = ThreadLaunchResult {
        thread_id: "launch-replayed".to_owned(),
        projection: json!({"messages": [{"attachments": []}]}),
        resumed: true,
        sequence: None,
    };
    harness.launches.answers.lock().unwrap().push(Ok(replayed));
    let replaying = input("launch-replayed");
    let launched = harness.intake.launch_thread(&replaying).await;
    assert!(launched.unwrap().resumed);
    assert!(harness.files_of("launch-replayed").is_empty());

    let mut nameless = input("a");
    nameless.as_object_mut().unwrap().remove("threadId");
    let refused = harness.intake.launch_thread(&nameless).await.unwrap_err();
    assert_eq!(
        refused.to_string(),
        "Uploaded attachments need a thread id at launch."
    );
    assert_eq!(harness.launches.captured.lock().unwrap().len(), 10);
}

#[tokio::test]
async fn a_caller_that_goes_away_leaves_copies_only_once_the_dispatch_began() {
    let harness = harness(Threads {
        stuck: true,
        ..Threads::default()
    });
    let turns = async || {
        for _ in 0..50 {
            tokio::task::yield_now().await;
        }
    };
    // The first file is copied, and the second waits.
    harness.copies.forget_permits(999);
    let uploads = json!([harness.upload(&[1]), harness.upload(&[2, 2])]);
    let command = message("copying", "1", json!({"attachments": uploads}));
    let mut dispatching = Box::pin(harness.dispatch(command.clone()));
    assert!(dispatching.as_mut().now_or_never().is_none());
    turns().await;
    assert_eq!(harness.files_of("copying").len(), 1);
    drop(dispatching);
    harness.copies.add_permits(1000);
    turns().await;
    assert!(harness.files_of("copying").is_empty());
    assert!(harness.captured().is_empty());

    let mut dispatching = Box::pin(harness.dispatch(command));
    while harness.captured().is_empty() {
        assert!(dispatching.as_mut().now_or_never().is_none());
        tokio::task::yield_now().await;
    }
    drop(dispatching);
    turns().await;
    assert_eq!(harness.files_of("copying").len(), 2);
}

/// The files of an image with this id and of its text.
fn with_text(image: &Value) -> [String; 2] {
    let id = image["id"].as_str().unwrap();
    [format!("{id}.png"), format!("{id}.png.txt")]
}

#[tokio::test]
async fn an_accepted_answer_keeps_its_files_and_their_text() {
    let harness = harness(Threads::default());
    harness.answers(|command| {
        let attachments = command["attachmentsByQuestionId"].clone();
        Ok(accepted(vec![answered(attachments)]))
    });
    let upload = harness.upload_with_text();
    let command = respond("answered", json!({"q": ["one"]}), json!({"q": [upload]}));
    harness.dispatch(command).await.unwrap();
    let claimed = &harness.captured()[0]["attachmentsByQuestionId"]["q"][0];
    assert_eq!(harness.files_of("answered"), with_text(claimed));
}

#[tokio::test]
async fn a_successful_launch_keeps_its_files_and_their_text() {
    let harness = harness(Threads::default());
    let upload = harness.upload_with_text();
    let input = json!({
        "commandId": "launch",
        "projectId": "p",
        "threadId": "launched",
        "initialMessage": {"text": "Hello", "attachments": [upload]},
    });
    harness.intake.launch_thread(&input).await.unwrap();
    let captured = harness.launches.captured.lock().unwrap().clone();
    let claimed = &captured[0]["initialMessage"]["attachments"][0];
    assert_ne!(claimed["id"], upload["id"]);
    assert_eq!(harness.files_of("launched"), with_text(claimed));
}

#[tokio::test]
async fn an_answer_that_cannot_be_prepared_gives_its_copies_back() {
    for (unreadable, answer, message) in [
        (true, json!(["one"]), "Failed to read the question."),
        (false, json!("one"), "The file is gone."),
    ] {
        let harness = harness(Threads {
            unreadable,
            ..Threads::default()
        });
        let upload = harness.upload_with_text();
        let command = respond("unprepared", json!({"q": answer}), json!({"q": [upload]}));
        let error = harness.dispatch(command).await.unwrap_err();
        assert_eq!(error.tag(), "AttachmentClaimError");
        assert_eq!(error.to_string(), message);
        assert!(harness.captured().is_empty());
        for _ in 0..50 {
            tokio::task::yield_now().await;
        }
        assert_eq!(harness.files_of("unprepared"), Vec::<String>::new());
        harness.assert_uploaded(&upload);
    }
}

/// The edits of "shared intake preserves durable attachment bytes after a lost launch result" in
/// `ThreadLaunchService.test.ts`.
#[tokio::test]
async fn an_edit_of_a_queued_message_keeps_its_file_and_takes_a_new_one_once() {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    world.dispatch(&message("a", "1", json!({}))).await.unwrap();
    world.running("a", 1).await;
    let harness = harness(Threads {
        world: Some(world),
        ..Threads::default()
    });
    let world = harness.threads.world.as_ref().unwrap();
    let upload = harness.upload(&[1, 2, 3]);
    let queued = queue("a", "2", json!({"attachments": [upload]}));
    harness.dispatch(queued).await.unwrap();
    let run = world.run("a", 2).await;
    assert_eq!(run["status"], "queued");
    let stored = async || {
        let projection = world.projection("a").await;
        let mut messages = projection["messages"].as_array().unwrap().iter();
        let queued = messages.find(|message| message["id"] == "message:2");
        queued.unwrap()["attachments"].clone()
    };
    let kept = stored().await[0].clone();
    let file = harness.upload_pdf();
    let edit = |name: &str, text: &str, attachments: Value| {
        json!({
            "type": "queued-run.edit",
            "commandId": format!("edit:{name}"),
            "threadId": "a",
            "runId": run["id"],
            "text": text,
            "attachments": attachments,
        })
    };
    let accepted = edit("accepted", "Edited with a file", json!([kept, file]));
    harness.dispatch(accepted.clone()).await.unwrap();
    let edited = stored().await;
    assert_eq!(edited.as_array().unwrap().len(), 2);
    assert_eq!(edited[0], kept);
    assert_ne!(edited[1]["id"], file["id"]);
    let new_id = edited[1]["id"].as_str().unwrap();
    let mut files = vec![
        format!("{}.png", kept["id"].as_str().unwrap()),
        format!("{new_id}.pdf"),
        format!("{new_id}.pdf.txt"),
    ];
    files.sort();
    assert_eq!(harness.files_of("a"), files);

    assert!(harness.dispatch(accepted).await.unwrap().replayed);
    assert_eq!(stored().await, edited);
    assert_eq!(harness.files_of("a"), files);

    let rejected = harness.dispatch(edit("rejected", "", json!([file]))).await;
    let error = rejected.unwrap_err();
    assert_eq!(error.tag(), "OrchestratorCommandRejectedError");
    assert_eq!(harness.files_of("a"), files);
    let bytes = std::fs::read(harness.folder.0.join(format!("{new_id}.pdf"))).unwrap();
    assert_eq!(bytes, [5, 6, 7, 8]);
}

#[tokio::test]
async fn an_image_over_ten_megabytes_is_refused_before_anything_is_claimed() {
    let harness = harness(Threads::default());
    let upload = harness.upload(&[1, 2, 3]);
    let id = upload["id"].as_str().unwrap();
    let too_large = image(id, "screen.png", 10 * 1024 * 1024 + 1);
    let command = message("a", "1", json!({ "attachments": [too_large] }));
    let refused = harness.dispatch(command).await.unwrap_err();
    assert_eq!(refused.to_string(), "Invalid attachments.");
    assert!(harness.captured().is_empty());
    assert!(harness.files_of("a").is_empty());
    harness.assert_uploaded(&upload);
    assert!(decode(&json!([image(id, "screen.png", 10 * 1024 * 1024)])).is_ok());
}
