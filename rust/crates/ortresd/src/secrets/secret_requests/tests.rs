#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_orchestration::orchestrator::{OrchestratorError, OrchestratorV2DispatchResult};
use ortres_orchestration::thread_management_service::ThreadManagementFailure;
use pretty_assertions::assert_eq;
use tempfile::TempDir;
use tokio::sync::Notify;

use super::SecretRequestFailureReason as Reason;
use super::*;
use crate::device::device_service::test_hosts::Logged;
use crate::server_secret_resolver::{self, SecretProviderDriver, SecretProviderSettings};

const THREAD: &str = "thread-orchestrator";
const ITEM: &str = "turn-item:secret-request:1";
const PROJECT: &str = "project-1";
const DAY_MS: i64 = 24 * 60 * 60 * 1000;

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap()
}

/// Reads `fake://` references while unlocked, as a password manager would.
struct FakeVault {
    unlocked: Arc<AtomicBool>,
}

impl SecretProviderDriver for FakeVault {
    fn kind(&self) -> &str {
        "fake"
    }

    fn decode_config(&self, config: &Value) -> Option<Value> {
        config.is_object().then(|| json!({}))
    }

    fn is_reference(&self, reference: &str) -> bool {
        reference.starts_with("fake://")
    }

    fn read<'a>(
        &'a self,
        _config: &'a Value,
        references: &'a [String],
    ) -> Pin<Box<dyn Future<Output = Vec<Option<String>>> + Send + 'a>> {
        let read = |reference: &String| {
            (self.unlocked.load(Ordering::SeqCst) && reference == "fake://github/token")
                .then(|| "ghp_from_vault".to_owned())
        };
        let values: Vec<_> = references.iter().map(read).collect();
        std::future::ready(values).boxed()
    }
}

#[derive(Default)]
struct Stored {
    values: Mutex<HashMap<String, Vec<u8>>>,
    directory: Option<PathBuf>,
    remove_fails: AtomicBool,
    /// How many more values the disk takes; `None` takes them all.
    room: Option<AtomicUsize>,
}

impl SecretStore for Stored {
    fn directory(&self) -> Option<&Path> {
        self.directory.as_deref()
    }

    fn get(&self, name: &str) -> Result<Option<Vec<u8>>, SecretStoreError> {
        Ok(locked(&self.values).get(name).cloned())
    }

    fn create(&self, name: &str, value: &[u8]) -> Result<(), SecretStoreError> {
        let refused = |already_exists| SecretStoreError::Persist {
            resource: name.to_owned(),
            cause: "refused".to_owned(),
            already_exists,
        };
        if locked(&self.values).contains_key(name) {
            return Err(refused(true));
        }
        if let Some(room) = &self.room {
            room.try_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                left.checked_sub(1)
            })
            .map_err(|_| refused(false))?;
        }
        locked(&self.values).insert(name.to_owned(), value.to_owned());
        Ok(())
    }

    fn get_or_create_random(&self, name: &str, bytes: usize) -> Result<Vec<u8>, SecretStoreError> {
        let made = locked(&self.values)
            .entry(name.to_owned())
            .or_insert_with(|| vec![7; bytes])
            .clone();
        Ok(made)
    }

    fn remove(&self, name: &str) -> Result<(), SecretStoreError> {
        if self.remove_fails.load(Ordering::SeqCst) {
            return Err(SecretStoreError::Persist {
                resource: name.to_owned(),
                cause: "read-only".to_owned(),
                already_exists: false,
            });
        }
        locked(&self.values).remove(name);
        Ok(())
    }
}

/// One card in a thread, as the orchestrator keeps it.
struct Thread {
    id: String,
    card: Mutex<Value>,
    run_status: &'static str,
    closed_first: bool,
    failed_records: AtomicUsize,
    dispatched: Mutex<Vec<Value>>,
}

fn unavailable() -> OrchestratorError {
    OrchestratorError::Projection {
        thread_id: THREAD.to_owned(),
        cause: Some("orchestrator unavailable".into()),
    }
}

impl ThreadManagement for Thread {
    /// Reads yield like a real store, so two answers can both see a pending card.
    fn get_thread_records<'a>(
        &'a self,
        thread_id: &'a str,
        _fields: &'a [ProjectionRecordField],
        filter: ProjectionRecordFilter,
    ) -> BoxFuture<'a, Result<ThreadRecords, OrchestratorError>> {
        async move {
            assert_eq!(thread_id, self.id);
            assert_eq!(filter, only_secret_requests());
            tokio::task::yield_now().await;
            Ok(ThreadRecords {
                thread: json!({ "projectId": PROJECT }),
                runs: vec![json!({ "id": "run-1", "status": self.run_status })],
                turn_items: vec![locked(&self.card).clone()],
                ..ThreadRecords::default()
            })
        }
        .boxed()
    }

    fn dispatch<'a>(
        &'a self,
        command: &'a Value,
    ) -> BoxFuture<'a, Result<OrchestratorV2DispatchResult, ThreadManagementFailure>> {
        async move {
            let fails =
                self.failed_records
                    .try_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                        left.checked_sub(1)
                    });
            if fails.is_ok() {
                return Err(unavailable().into());
            }
            locked(&self.dispatched).push(command.clone());
            let mut card = locked(&self.card);
            if self.closed_first {
                card["secretStatus"] = json!("cancelled");
            } else if card["secretStatus"] == "pending" {
                card["secretStatus"] = command["secretStatus"].clone();
            }
            Ok(OrchestratorV2DispatchResult::default())
        }
        .boxed()
    }
}

struct Options {
    thread_id: String,
    delivery: Option<&'static str>,
    fields: Option<Value>,
    directory: Option<PathBuf>,
    run_status: &'static str,
    remove_fails: bool,
    closed_first: bool,
    failed_records: usize,
    room: Option<usize>,
    unlocked: bool,
    now: i64,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            thread_id: THREAD.to_owned(),
            delivery: None,
            fields: None,
            directory: None,
            run_status: "running",
            remove_fails: false,
            closed_first: false,
            failed_records: 0,
            room: None,
            unlocked: true,
            now: 1_700_000_000_000,
        }
    }
}

struct World {
    service: SecretRequests,
    store: Arc<Stored>,
    thread: Arc<Thread>,
    unlocked: Arc<AtomicBool>,
    now: Arc<AtomicI64>,
}

fn world(options: Options) -> World {
    let store = Arc::new(Stored {
        directory: options.directory,
        remove_fails: options.remove_fails.into(),
        room: options.room.map(AtomicUsize::new),
        ..Stored::default()
    });
    let mut card = json!({
        "id": ITEM,
        "threadId": options.thread_id,
        "runId": "run-1",
        "nodeId": "node-root",
        "type": "secret_request",
        "label": "GitHub token",
        "reason": "Used as GH_TOKEN.",
        "url": "https://github.com/settings/tokens",
        "secretStatus": "pending",
    });
    if let Some(delivery) = options.delivery {
        card["delivery"] = json!(delivery);
    }
    if let Some(fields) = options.fields {
        card["fields"] = fields;
    }
    let thread = Arc::new(Thread {
        id: options.thread_id,
        card: Mutex::new(card),
        run_status: options.run_status,
        closed_first: options.closed_first,
        failed_records: options.failed_records.into(),
        dispatched: Mutex::default(),
    });
    let unlocked = Arc::new(AtomicBool::new(options.unlocked));
    let driver: Arc<dyn SecretProviderDriver> = Arc::new(FakeVault {
        unlocked: Arc::clone(&unlocked),
    });
    let now = Arc::new(AtomicI64::new(options.now));
    let clock = Arc::clone(&now);
    let service = make(SecretRequestsDependencies {
        store: Arc::clone(&store) as Arc<dyn SecretStore>,
        thread_management: Arc::clone(&thread) as Arc<dyn ThreadManagement>,
        resolver: server_secret_resolver::make(vec![driver], || {
            let vault = SecretProviderSettings {
                kind: "fake".to_owned(),
                label: "Vault".to_owned(),
                config: json!({}),
            };
            HashMap::from([("vault".to_owned(), vault)])
        }),
        now: Arc::new(move || clock.load(Ordering::SeqCst)),
        sleep: Arc::new(|_| std::future::pending().boxed()),
    })
    .expect("made");
    World {
        service,
        store,
        thread,
        unlocked,
        now,
    }
}

impl World {
    async fn answer(&self, answer: SecretRequestAnswer) -> Result<(), SecretRequestError> {
        self.service
            .answer(SecretRequestAnswerInput {
                thread_id: self.thread.id.clone(),
                turn_item_id: ITEM.to_owned(),
                answer,
            })
            .await
    }

    async fn save(&self, secret: &str) -> Result<(), SecretRequestError> {
        self.answer(SecretRequestAnswer::Secret(secret.to_owned()))
            .await
    }

    async fn refused(&self, answer: SecretRequestAnswer) -> SecretRequestError {
        self.answer(answer).await.expect_err("refused")
    }

    fn saved_ref(&self) -> String {
        self.service
            .saved_ref(&self.thread.id, ITEM)
            .expect("a ref")
    }

    async fn to_file(&self) -> Result<SavedFiles, SecretRequestError> {
        self.service.save_to_file(&self.thread.id, ITEM).await
    }

    async fn to_single_file(&self) -> PathBuf {
        match self.to_file().await.expect("saved") {
            SavedFiles::File(file) => file,
            SavedFiles::Files(_) => panic!("expected a single file"),
        }
    }

    fn dispatched(&self) -> Vec<Value> {
        locked(&self.thread.dispatched).clone()
    }

    fn values(&self) -> Vec<String> {
        locked(&self.store.values)
            .iter()
            .filter(|(name, _)| *name != "secret-request-salt")
            .map(|(_, bytes)| String::from_utf8(bytes.clone()).unwrap())
            .collect()
    }
}

fn reference(provider: &str) -> SecretRequestAnswer {
    SecretRequestAnswer::Reference(SecretReference {
        provider: provider.to_owned(),
        reference: "fake://github/token".to_owned(),
    })
}

fn values(entries: &[(&str, &str)]) -> SecretRequestAnswer {
    SecretRequestAnswer::Values(
        entries
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect(),
    )
}

fn email_and_password() -> Option<Value> {
    Some(json!([
        { "name": "email", "label": "Email" },
        { "name": "password", "label": "Password" },
    ]))
}

fn temp_dir() -> TempDir {
    tempfile::Builder::new()
        .prefix("secret-files-test-")
        .tempdir()
        .unwrap()
}

fn in_directory(directory: &TempDir) -> Options {
    Options {
        directory: Some(directory.path().to_owned()),
        ..Options::default()
    }
}

fn file_name(file: &Path) -> &str {
    file.file_name().unwrap().to_str().unwrap()
}

fn mtime(file: &Path) -> i64 {
    let written = fs::metadata(file).unwrap().modified().unwrap();
    let elapsed = written.duration_since(UNIX_EPOCH).unwrap();
    i64::try_from(elapsed.as_millis()).unwrap()
}

/// Windows has no owner, group and other bits.
fn assert_owner_only(file: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(file), 0o600);
        assert_eq!(mode(file.parent().unwrap()), 0o700);
    }
    #[cfg(not(unix))]
    let _ = file;
}

/// A server that starts at `now` over the same directory.
fn start_at(directory: &TempDir, now: i64) {
    drop(world(Options {
        now,
        ..in_directory(directory)
    }));
}

#[tokio::test]
async fn a_saved_answer_becomes_a_one_use_ref_and_the_thread_only_learns_it_was_saved() {
    let world = world(Options::default());
    world.save("ghp_secret").await.expect("saved");
    assert_eq!(
        world.dispatched(),
        [json!({
            "type": "secret_request.record",
            "commandId": "secret-request:turn-item:secret-request:1:saved",
            "threadId": THREAD,
            "runId": "run-1",
            "nodeId": "node-root",
            "turnItemId": ITEM,
            "label": "GitHub token",
            "reason": "Used as GH_TOKEN.",
            "url": "https://github.com/settings/tokens",
            "secretStatus": "saved",
        })]
    );

    let saved = world.saved_ref();
    assert_eq!(
        world.service.consume(&saved, PROJECT).expect("used"),
        "ghp_secret"
    );
    assert_eq!(world.values(), Vec::<String>::new());
    let again = world.service.consume(&saved, PROJECT).expect_err("used");
    assert!(again.to_string().contains("already used"));
}

/// The ref and the stored text are what Node makes for the same salt, so either server can use
/// what the other saved.
#[tokio::test]
async fn a_ref_and_its_stored_value_are_those_of_node() {
    let world = world(Options::default());
    world.save("ghp_\"secret\"\n").await.expect("saved");
    assert_eq!(
        world.saved_ref(),
        "secret-ref:bcbb58505c087c53b78f4cca0c191f4e"
    );
    assert_eq!(
        world.values(),
        [r#"{"projectId":"project-1","value":"ghp_\"secret\"\n","savedAt":1700000000000}"#]
    );
    let vault = &world.service.vault;
    assert_eq!(
        vault.ref_for(THREAD, ITEM, Some("email")),
        "secret-ref:09de43a45a0b0503d8d4f20790a12ef7"
    );
}

#[tokio::test]
async fn a_secret_provider_reference_is_read_once_and_saved_like_a_typed_value() {
    let world = world(Options::default());
    world.answer(reference("vault")).await.expect("saved");
    assert_eq!(world.dispatched()[0]["secretStatus"], "saved");
    assert!(!json!(world.dispatched()).to_string().contains("fake://"));
    let used = world.service.consume(&world.saved_ref(), PROJECT);
    assert_eq!(used.expect("used"), "ghp_from_vault");
}

#[tokio::test]
async fn an_unreadable_reference_leaves_the_request_pending_and_a_retry_after_unlocking_works() {
    let world = world(Options {
        unlocked: false,
        ..Options::default()
    });
    let refused = world.refused(reference("vault")).await;
    assert_eq!(refused.reason, Reason::ReferenceUnreadable);
    assert_eq!(
        refused.to_string(),
        "Could not read the secret from the secret provider \"Vault\". Unlock it and try again, or enter the value."
    );
    assert!(world.dispatched().is_empty());
    assert!(world.values().is_empty());

    world.unlocked.store(true, Ordering::SeqCst);
    world.answer(reference("vault")).await.expect("saved");
    let used = world.service.consume(&world.saved_ref(), PROJECT);
    assert_eq!(used.expect("used"), "ghp_from_vault");
}

#[tokio::test]
async fn a_reference_to_a_secret_provider_that_is_not_configured_fails() {
    let world = world(Options::default());
    let refused = world.refused(reference("constructor")).await;
    assert_eq!(refused.reason, Reason::ReferenceUnreadable);
    assert!(refused.to_string().contains("\"constructor\""));
    assert!(world.dispatched().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_concurrent_uses_of_one_ref_hand_the_value_out_once() {
    let world = world(Options::default());
    world.save("ghp_secret").await.expect("saved");
    let saved = world.saved_ref();
    let service = &world.service;
    let results = std::thread::scope(|scope| {
        let uses = [(); 8].map(|()| scope.spawn(|| service.consume(&saved, PROJECT)));
        uses.map(|used| used.join().unwrap().is_ok())
    });
    assert_eq!(results.iter().filter(|used| **used).count(), 1);
}

#[tokio::test]
async fn a_save_that_loses_to_the_card_closing_deletes_the_value_and_says_so() {
    let world = world(Options {
        closed_first: true,
        ..Options::default()
    });
    let refused = world.save("ghp_secret").await.expect_err("closed");
    assert_eq!(refused.reason, Reason::AgentStopped);
    assert!(world.values().is_empty());
}

#[tokio::test]
async fn a_save_whose_record_failed_can_be_saved_again() {
    let world = world(Options {
        failed_records: 1,
        ..Options::default()
    });
    let failed = world.save("ghp_secret").await.expect_err("not recorded");
    assert_eq!(failed.reason, Reason::RecordFailed);
    assert!(world.values().is_empty());
    world.save("ghp_other").await.expect("saved");
    let used = world.service.consume(&world.saved_ref(), PROJECT);
    assert_eq!(used.expect("used"), "ghp_other");
}

#[tokio::test]
async fn a_ref_only_works_in_the_project_it_was_entered_for() {
    let world = world(Options::default());
    world.save("ghp_secret").await.expect("saved");
    let saved = world.saved_ref();
    let elsewhere = world.service.consume(&saved, "project-other");
    let elsewhere = elsewhere.expect_err("another project");
    assert!(elsewhere.to_string().contains("does not exist"));
    let used = world.service.consume(&saved, PROJECT);
    assert_eq!(used.expect("used"), "ghp_secret");
}

#[tokio::test]
async fn declining_stores_nothing_and_a_request_is_answered_once() {
    let world = world(Options::default());
    let decline = SecretRequestAnswer::Decline;
    world.answer(decline).await.expect("declined");
    assert!(world.values().is_empty());
    assert_eq!(world.service.saved_ref(THREAD, ITEM), None);
    let late = world.save("ghp_secret").await.expect_err("late");
    assert!(late.to_string().contains("already answered"));
    assert_eq!(world.dispatched().len(), 1);
    assert_eq!(world.dispatched()[0]["secretStatus"], "declined");
    assert!(world.values().is_empty());
}

/// Node counts used refs in its spans; this server has neither, so what is left is that nothing
/// that is written down holds the value.
#[tokio::test]
async fn never_records_the_value_of_an_answer() {
    let logged = Logged::default();
    let _logging = tracing::subscriber::set_default(logged.clone());
    let directory = temp_dir();
    let world = world(Options {
        remove_fails: true,
        closed_first: true,
        ..in_directory(&directory)
    });
    let input = SecretRequestAnswerInput {
        thread_id: THREAD.to_owned(),
        turn_item_id: ITEM.to_owned(),
        answer: SecretRequestAnswer::Secret("ghp_secret".to_owned()),
    };
    let mut said = format!("{input:?} {:?}", values(&[("email", "ghp_secret")]));
    said += &format!("{:?}", reference("ghp_secret"));
    let refused = world.service.answer(input).await.expect_err("closed");
    said += &format!("{refused:?} {refused}");
    let failed = world.service.consume(&world.saved_ref(), PROJECT);
    said += &format!("{:?}", failed.expect_err("cannot be deleted"));
    // A file where the folder goes makes the write fail.
    fs::write(directory.path().join("files"), "").unwrap();
    let failed = world.service.save_pasted(SavePastedInput {
        thread_id: THREAD,
        request_namespace: "session-a",
        request_key: "key-1",
        value: "ghp_secret",
    });
    said += &format!("{:?}", failed.expect_err("no folder"));
    let logged = locked(&logged.0).clone();
    assert!(logged.contains("Could not delete a secret request value"));
    assert!(logged.contains("SecretStorePersistError"));
    assert!(!logged.contains("ghp_secret"), "{logged}");
    assert!(!said.contains("ghp_secret"), "{said}");
    assert!(!json!(world.dispatched()).to_string().contains("ghp_secret"));
}

#[tokio::test]
async fn works_in_threads_with_long_ids_such_as_a_delegated_subagents() {
    let world = world(Options {
        thread_id: format!(
            "thread:delegated-task:command%3Amcp%3A{}%3Adelegate-task%3Arelease-notes-v0.2.0-{}",
            "a".repeat(36),
            "b".repeat(40)
        ),
        ..Options::default()
    });
    world.save("ghp_secret").await.expect("saved");
    assert!(
        locked(&world.store.values)
            .keys()
            .all(|name| name.len() < 100)
    );
    let used = world.service.consume(&world.saved_ref(), PROJECT);
    assert_eq!(used.expect("used"), "ghp_secret");
}

#[tokio::test]
async fn refuses_an_answer_once_the_agent_that_asked_has_stopped() {
    for run_status in [
        "completed",
        "failed",
        "cancelled",
        "interrupted",
        "rolled_back",
    ] {
        let world = world(Options {
            run_status,
            ..Options::default()
        });
        let late = world.save("ghp_secret").await.expect_err("late");
        assert!(late.to_string().contains("has stopped"));
        assert!(world.values().is_empty());
        assert!(world.dispatched().is_empty());
    }
}

#[tokio::test]
async fn a_card_that_is_not_there_is_not_found() {
    let world = world(Options::default());
    for (key, value) in [
        ("type", json!("link_request")),
        ("runId", Value::Null),
        ("nodeId", Value::Null),
        ("id", json!("turn-item:other")),
    ] {
        let before = locked(&world.thread.card).clone();
        locked(&world.thread.card)[key] = value;
        let missing = world.save("ghp_secret").await.expect_err("missing");
        assert_eq!(missing.reason, Reason::NotFound, "{key}");
        *locked(&world.thread.card) = before;
    }
    assert!(world.values().is_empty());
}

#[tokio::test]
async fn a_used_value_that_cannot_be_deleted_is_not_handed_out() {
    let world = world(Options {
        remove_fails: true,
        ..Options::default()
    });
    world.save("ghp_secret").await.expect("saved");
    let failed = world.service.consume(&world.saved_ref(), PROJECT);
    let failed = failed.expect_err("not handed out");
    assert!(failed.to_string().contains("Could not use"));
}

#[tokio::test]
async fn a_ref_works_for_a_day_and_not_longer() {
    let world = world(Options::default());
    world.save("ghp_secret").await.expect("saved");
    let saved = world.saved_ref();
    world.now.fetch_add(DAY_MS + 1, Ordering::SeqCst);
    let late = world.service.consume(&saved, PROJECT).expect_err("late");
    assert_eq!(late.reason, Reason::RefExpired);
    assert!(world.values().is_empty());

    *locked(&world.thread.card).get_mut("secretStatus").unwrap() = json!("pending");
    world.save("ghp_secret").await.expect("saved");
    world.now.fetch_add(DAY_MS, Ordering::SeqCst);
    let used = world.service.consume(&saved, PROJECT);
    assert_eq!(used.expect("in time"), "ghp_secret");
}

#[tokio::test]
async fn a_ref_of_another_shape_is_not_valid() {
    let world = world(Options::default());
    let id = "0123456789abcdef0123456789abcdef";
    for invalid in [
        id.to_owned(),
        format!("secret-ref:{}", id.to_uppercase()),
        format!("secret-ref:{id}0"),
        format!("secret-ref:{id}\n"),
        "secret-ref:../../../../../../etc/passwd00".to_owned(),
        String::new(),
    ] {
        let refused = world.service.consume(&invalid, PROJECT);
        assert_eq!(refused.expect_err("refused").reason, Reason::InvalidRef);
    }
}

#[tokio::test]
async fn a_file_request_moves_its_value_to_an_owner_only_file_once() {
    let directory = temp_dir();
    let world = world(Options {
        delivery: Some("file"),
        ..in_directory(&directory)
    });
    world.save("cf_token'$(id)").await.expect("saved");
    assert_eq!(world.dispatched()[0]["secretStatus"], "saved");
    assert_eq!(world.dispatched()[0]["delivery"], "file");
    let file = world.to_single_file().await;
    assert_eq!(fs::read_to_string(&file).unwrap(), "cf_token'$(id)");
    assert!(world.values().is_empty());
    assert_owner_only(&file);
    // A retried request_secret gets the same file; the value is never a ref again.
    assert_eq!(world.to_single_file().await, file);
    let reused = format!("secret-ref:{}", file_name(&file));
    let reused = world.service.consume(&reused, PROJECT).expect_err("used");
    assert_eq!(reused.reason, Reason::RefUnavailable);

    let written = mtime(&file);
    start_at(&directory, written + DAY_MS);
    assert!(file.exists());
    start_at(&directory, written + DAY_MS + 1);
    assert!(!file.exists());
}

#[tokio::test]
async fn a_fields_request_keeps_each_value_apart_and_delivers_one_file_per_field() {
    let directory = temp_dir();
    let world = world(Options {
        delivery: Some("file"),
        failed_records: 1,
        fields: email_and_password(),
        ..in_directory(&directory)
    });
    // An older client answers with one secret; a partial answer is just as wrong.
    for wrong in [
        SecretRequestAnswer::Secret("pw".to_owned()),
        reference("vault"),
        values(&[("email", "qa@acme.dev")]),
        values(&[("email", "qa@acme.dev"), ("passwort", "pw")]),
        values(&[("email", "qa@acme.dev"), ("password", "pw"), ("extra", "x")]),
    ] {
        assert_eq!(world.refused(wrong).await.reason, Reason::FieldsMismatch);
    }
    assert!(world.values().is_empty());
    // A failed record removes every field's value, not just the first.
    let failed = world
        .refused(values(&[("email", "qa@acme.dev"), ("password", "pw")]))
        .await;
    assert_eq!(failed.reason, Reason::RecordFailed);
    assert!(world.values().is_empty());

    world
        .answer(values(&[("email", "qa@acme.dev"), ("password", "hunter2")]))
        .await
        .expect("saved");
    let dispatched = world.dispatched();
    assert_eq!(dispatched[0]["secretStatus"], "saved");
    assert_eq!(dispatched[0]["delivery"], "file");
    assert_eq!(
        Some(&dispatched[0]["fields"]),
        email_and_password().as_ref()
    );
    assert!(!json!(dispatched).to_string().contains("hunter2"));
    let SavedFiles::Files(files) = world.to_file().await.expect("files") else {
        panic!("expected a file per field");
    };
    assert_eq!(files.keys().collect::<Vec<_>>(), ["email", "password"]);
    assert_eq!(fs::read_to_string(&files["email"]).unwrap(), "qa@acme.dev");
    assert_eq!(fs::read_to_string(&files["password"]).unwrap(), "hunter2");
    assert!(world.values().is_empty());
}

#[tokio::test]
async fn two_racing_answers_to_a_fields_card_never_mix_their_values() {
    let directory = temp_dir();
    let world = world(Options {
        delivery: Some("file"),
        fields: email_and_password(),
        ..in_directory(&directory)
    });
    let (first, second) = futures::join!(
        world.answer(values(&[("email", "a@acme.dev"), ("password", "a-pw")])),
        world.answer(values(&[("email", "b@acme.dev"), ("password", "b-pw")])),
    );
    assert!(first.is_ok() != second.is_ok());
    let SavedFiles::Files(files) = world.to_file().await.expect("files") else {
        panic!("expected a file per field");
    };
    let email = fs::read_to_string(&files["email"]).unwrap();
    let password = fs::read_to_string(&files["password"]).unwrap();
    assert_eq!(password, format!("{}-pw", email.split('@').next().unwrap()));
}

/// Node can be interrupted between two values. Here they are stored without a wait between them,
/// so what can part them is a value the disk refuses.
#[tokio::test]
async fn a_fields_answer_that_fails_between_two_values_keeps_neither() {
    let world = world(Options {
        fields: email_and_password(),
        room: Some(1),
        ..Options::default()
    });
    let failed = world
        .refused(values(&[("email", "a@acme.dev"), ("password", "a-pw")]))
        .await;
    assert_eq!(failed.reason, Reason::StoreFailed);
    assert!(world.values().is_empty());
    assert!(world.dispatched().is_empty());
}

#[tokio::test]
async fn an_abandoned_answer_lets_the_next_one_in() {
    let world = world(Options::default());
    // Dropped while it reads the card, with nothing stored.
    assert!(world.save("ghp_first").now_or_never().is_none());
    assert!(world.values().is_empty());
    world.save("ghp_second").await.expect("saved");
    let used = world.service.consume(&world.saved_ref(), PROJECT);
    assert_eq!(used.expect("used"), "ghp_second");
}

#[tokio::test]
async fn a_failed_file_write_keeps_the_value_so_the_request_can_retry() {
    let directory = temp_dir();
    let world = world(Options {
        delivery: Some("file"),
        ..in_directory(&directory)
    });
    world.save("cf_token").await.expect("saved");
    let name = world.saved_ref().replace("secret-ref:", "");
    // A non-empty directory where the partial file goes makes the write fail.
    let partial = directory
        .path()
        .join("files")
        .join(format!("{name}.partial"));
    fs::create_dir_all(partial.join("block")).unwrap();
    let failed = world.to_file().await.expect_err("not written");
    assert_eq!(failed.reason, Reason::StoreFailed);
    fs::remove_dir_all(&partial).unwrap();
    let file = world.to_single_file().await;
    assert_eq!(fs::read_to_string(file).unwrap(), "cf_token");
}

#[tokio::test]
async fn a_file_is_not_delivered_while_its_stored_copy_cannot_be_removed() {
    let directory = temp_dir();
    let world = world(Options {
        delivery: Some("file"),
        remove_fails: true,
        ..in_directory(&directory)
    });
    world.save("cf_token").await.expect("saved");
    // A retry finds the file but still will not hand it out until the removal works.
    for _ in 0..2 {
        let failed = world.to_file().await.expect_err("not removed");
        assert_eq!(failed.reason, Reason::ConsumeFailed);
    }
    world.store.remove_fails.store(false, Ordering::SeqCst);
    world.to_single_file().await;
    assert!(world.values().is_empty());
}

#[tokio::test]
async fn a_secret_the_card_promised_to_keep_from_the_agent_is_never_written_to_a_file() {
    let directory = temp_dir();
    let world = world(in_directory(&directory));
    world.save("ghp_secret").await.expect("saved");
    let refused = world.to_file().await.expect_err("refused");
    assert_eq!(refused.reason, Reason::NotAFileRequest);
    assert!(world.values()[0].contains("ghp_secret"));
    assert!(!directory.path().join("files").exists());
}

#[tokio::test]
async fn a_file_request_without_an_answer_or_a_directory_gives_no_file() {
    let world = world(Options {
        delivery: Some("file"),
        ..Options::default()
    });
    let pending = world.to_file().await.expect_err("pending");
    assert_eq!(pending.reason, Reason::NotAFileRequest);
    world.save("cf_token").await.expect("saved");
    let nowhere = world.to_file().await.expect_err("nowhere");
    assert_eq!(nowhere.reason, Reason::StoreFailed);
    assert_eq!(world.values().len(), 1);
}

#[tokio::test]
async fn a_pasted_secret_goes_straight_to_an_owner_only_file_with_no_card() {
    let logged = Logged::default();
    let _logging = tracing::subscriber::set_default(logged.clone());
    let directory = temp_dir();
    let world = world(in_directory(&directory));
    let paste = |request_namespace, request_key, value| {
        world
            .service
            .save_pasted(SavePastedInput {
                thread_id: THREAD,
                request_namespace,
                request_key,
                value,
            })
            .expect("a file")
    };
    let pasted = "4829'$(id) 16";
    let file = paste("session-a", "key-1", pasted);
    assert_eq!(file.parent().unwrap(), directory.path().join("files"));
    assert!(is_ref_id(file_name(&file)));
    assert_eq!(fs::read_to_string(&file).unwrap(), pasted);
    assert_owner_only(&file);
    // No card and no stored copy: the thread never hears of it.
    assert!(world.dispatched().is_empty());
    assert!(world.values().is_empty());
    // A retry with the same key gets the same file, unchanged even if the value differs.
    assert_eq!(paste("session-a", "key-1", "other"), file);
    assert_eq!(fs::read_to_string(&file).unwrap(), pasted);
    // Another key, or the same key from another provider session, gets its own file.
    assert_ne!(paste("session-a", "key-2", "x"), file);
    assert_ne!(paste("session-b", "key-1", "y"), file);
    assert_eq!(fs::read_to_string(&file).unwrap(), pasted);
    // Its name is not a ref to the value.
    let reused = format!("secret-ref:{}", file_name(&file));
    let reused = world.service.consume(&reused, PROJECT).expect_err("none");
    assert_eq!(reused.reason, Reason::RefUnavailable);
    assert!(!locked(&logged.0).contains("4829"));

    let written = mtime(&file);
    start_at(&directory, written + DAY_MS);
    assert!(file.exists());
    start_at(&directory, written + DAY_MS + 1);
    assert!(!file.exists());
}

/// The tool's own decoding of its input is not part of this file.
#[tokio::test]
async fn a_pasted_secret_keeps_its_exact_bytes_from_the_tool_input_to_the_file() {
    let directory = temp_dir();
    let world = world(in_directory(&directory));
    let pasted = "  pa ss\tword\t ";
    let file = world.service.save_pasted(SavePastedInput {
        thread_id: THREAD,
        request_namespace: "session-a",
        request_key: "key-1",
        value: pasted,
    });
    assert_eq!(fs::read(file.expect("a file")).unwrap(), pasted.as_bytes());
}

#[tokio::test]
async fn a_pasted_secret_is_refused_without_a_secrets_directory() {
    let world = world(Options::default());
    let failed = world.service.save_pasted(SavePastedInput {
        thread_id: THREAD,
        request_namespace: "session-a",
        request_key: "key-1",
        value: "4829",
    });
    assert_eq!(failed.expect_err("refused").reason, Reason::StoreFailed);
}

#[tokio::test]
async fn sweeps_expired_refs_and_files_every_hour_and_leaves_the_rest() {
    let directory = temp_dir();
    let store = Arc::new(ServerSecretStore::open(directory.path()).expect("store"));
    let stored = |project: &str, saved_at: i64| {
        json!({ "projectId": project, "value": "v", "savedAt": saved_at }).to_string()
    };
    let files = directory.path().join("files");
    fs::create_dir(&files).unwrap();
    let partial = files.join(format!("{}.partial", "d".repeat(32)));
    fs::write(&partial, "half").unwrap();
    fs::write(files.join("notes.txt"), "kept").unwrap();
    let now = mtime(&partial);
    let expired = format!("secret-request-{}", "a".repeat(32));
    let live = format!("secret-request-{}", "b".repeat(32));
    let broken = format!("secret-request-{}", "c".repeat(32));
    for (name, value) in [
        (&expired, stored("p", now - DAY_MS - 1)),
        (&live, stored("p", now - DAY_MS)),
        (&broken, "{}".to_owned()),
        (&"secret-request-short".to_owned(), "{}".to_owned()),
    ] {
        store.set(name, value.as_bytes()).unwrap();
    }
    let clock = Arc::new(AtomicI64::new(now));
    let ticking = Arc::clone(&clock);
    let hour = Arc::new(Notify::new());
    let asleep = Arc::new(Notify::new());
    let (passing, sleeping) = (Arc::clone(&hour), Arc::clone(&asleep));
    let service = make(SecretRequestsDependencies {
        store: Arc::clone(&store) as Arc<dyn SecretStore>,
        thread_management: Arc::clone(&world(Options::default()).thread)
            as Arc<dyn ThreadManagement>,
        resolver: server_secret_resolver::make(Vec::new(), HashMap::new),
        now: Arc::new(move || ticking.load(Ordering::SeqCst)),
        sleep: Arc::new(move |duration| {
            assert_eq!(duration, Duration::from_secs(3600));
            let (passing, sleeping) = (Arc::clone(&passing), Arc::clone(&sleeping));
            async move {
                sleeping.notify_one();
                passing.notified().await;
            }
            .boxed()
        }),
    })
    .expect("made");
    assert_eq!(store.get(&expired).unwrap(), None);
    assert_eq!(store.get(&broken).unwrap(), None);
    assert!(store.get(&live).unwrap().is_some());
    assert!(store.get("secret-request-short").unwrap().is_some());
    assert!(store.get("secret-request-salt").unwrap().is_some());
    assert!(partial.exists());

    asleep.notified().await;
    clock.store(now + DAY_MS + 1, Ordering::SeqCst);
    hour.notify_one();
    asleep.notified().await;
    assert_eq!(store.get(&live).unwrap(), None);
    assert!(!partial.exists());
    assert!(files.join("notes.txt").exists());
    drop(service);
}
