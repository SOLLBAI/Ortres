#![allow(dead_code)]

//! Port of `apps/server/src/secrets/SecretRequests.ts`.
//!
//! Answers stay in the secret store behind one-use refs; orchestration records only request status.
//! Consuming tools keep values out of transcripts, projections, clients and model context.
//! A `file` request instead moves its value to an owner-only file for the agent's own shell.
//! A secret the user pasted in chat goes straight to such a file, with no card.

use std::collections::HashMap;
use std::error::Error;
use std::fmt;
use std::fs;
use std::io::{self, ErrorKind, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, UNIX_EPOCH};

use indexmap::IndexMap;
use ortres_shared::js_text::js_trim;
use ortres_store::thread_records::records::ThreadRecords;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::auth_server_secret_store::{SecretStoreError, ServerSecretStore, chmod};
use crate::payload_signer::hmac_sha256;
use crate::peer::peer_mcp_client::Sleep;
use crate::server_secret_resolver::{SecretReference, SecretResolver};
use crate::thread_management_input::{ThreadManagement, is_terminal_run_status};
use crate::watch_directory_replacements::AbortOnDrop;

const SECRET_REF_PREFIX: &str = "secret-ref:";
const STORE_NAME_PREFIX: &str = "secret-request-";
const SECRET_REF_TTL_MS: i64 = 24 * 60 * 60 * 1000;
const SWEEP_INTERVAL: Duration = Duration::from_secs(60 * 60);

/// `SecretRequestFailureReason`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecretRequestFailureReason {
    LoadFailed,
    NotFound,
    AlreadyAnswered,
    FieldsMismatch,
    AgentStopped,
    StoreFailed,
    ReferenceUnreadable,
    RecordFailed,
    InvalidRef,
    ReadFailed,
    RefUnavailable,
    RefExpired,
    ConsumeFailed,
    NotAFileRequest,
}

impl SecretRequestFailureReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::LoadFailed => "load_failed",
            Self::NotFound => "not_found",
            Self::AlreadyAnswered => "already_answered",
            Self::FieldsMismatch => "fields_mismatch",
            Self::AgentStopped => "agent_stopped",
            Self::StoreFailed => "store_failed",
            Self::ReferenceUnreadable => "reference_unreadable",
            Self::RecordFailed => "record_failed",
            Self::InvalidRef => "invalid_ref",
            Self::ReadFailed => "read_failed",
            Self::RefUnavailable => "ref_unavailable",
            Self::RefExpired => "ref_expired",
            Self::ConsumeFailed => "consume_failed",
            Self::NotAFileRequest => "not_a_file_request",
        }
    }

    /// `SECRET_REQUEST_FAILURE_MESSAGES`.
    fn message(self) -> &'static str {
        match self {
            Self::LoadFailed => "Could not load the secret request.",
            Self::NotFound => "This secret request no longer exists.",
            Self::AlreadyAnswered => "This secret request was already answered.",
            Self::FieldsMismatch => {
                "This request asks for different values. Update the app and try again."
            }
            Self::AgentStopped => "The agent that asked has stopped, so this secret can't be used.",
            Self::StoreFailed => "Could not store the secret.",
            Self::ReferenceUnreadable => "Could not read the secret from the secret provider.",
            Self::RecordFailed => "Saved the secret, but could not update the request.",
            Self::InvalidRef => "That secretRef is not valid.",
            Self::ReadFailed => "Could not read the secret.",
            Self::RefUnavailable => {
                "That secretRef was already used or does not exist. Ask the user again with request_secret."
            }
            Self::RefExpired => "That secretRef expired. Ask the user again with request_secret.",
            Self::ConsumeFailed => "Could not use that secretRef. Try again.",
            Self::NotAFileRequest => {
                "The user did not save this secret for shell use. Ask again with request_secret and delivery: \"file\"."
            }
        }
    }
}

type Cause = Box<dyn Error + Send + Sync>;

/// `SecretRequestError`.
#[derive(Debug)]
pub struct SecretRequestError {
    pub reason: SecretRequestFailureReason,
    /// The secret provider a `reference_unreadable` answer named.
    pub provider: Option<String>,
    pub cause: Option<Cause>,
}

impl SecretRequestError {
    fn caused_by(reason: SecretRequestFailureReason, cause: impl Into<Cause>) -> Self {
        Self {
            cause: Some(cause.into()),
            ..Self::from(reason)
        }
    }
}

impl From<SecretRequestFailureReason> for SecretRequestError {
    fn from(reason: SecretRequestFailureReason) -> Self {
        Self {
            reason,
            provider: None,
            cause: None,
        }
    }
}

impl fmt::Display for SecretRequestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (&self.provider, self.reason) {
            (Some(provider), SecretRequestFailureReason::ReferenceUnreadable) => write!(
                f,
                "Could not read the secret from the secret provider \"{provider}\". Unlock it and try again, or enter the value."
            ),
            _ => f.write_str(self.reason.message()),
        }
    }
}

impl Error for SecretRequestError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        self.cause
            .as_ref()
            .map(|cause| cause.as_ref() as &(dyn Error + 'static))
    }
}

/// `SecretRequestAnswerInput["answer"]`. Its `Debug` names the kind of answer and no more.
#[derive(Clone)]
pub enum SecretRequestAnswer {
    /// `{ type: "save", secret }`.
    Secret(String),
    /// `{ type: "save", values }`: one value per field name.
    Values(HashMap<String, String>),
    Decline,
    /// Read once through a configured secret provider.
    Reference(SecretReference),
}

impl fmt::Debug for SecretRequestAnswer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Secret(_) => "Secret(<redacted>)",
            Self::Values(_) => "Values(<redacted>)",
            Self::Decline => "Decline",
            Self::Reference(_) => "Reference(<redacted>)",
        })
    }
}

#[derive(Debug, Clone)]
pub struct SecretRequestAnswerInput {
    pub thread_id: String,
    pub turn_item_id: String,
    pub answer: SecretRequestAnswer,
}

#[derive(Clone, Copy)]
pub struct SavePastedInput<'a> {
    pub thread_id: &'a str,
    /// The provider session's namespace, so two sessions' keys never share a file.
    pub request_namespace: &'a str,
    pub request_key: &'a str,
    pub value: &'a str,
}

/// What `saveToFile` gives: a file, or one per field in the order of the card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SavedFiles {
    File(PathBuf),
    Files(IndexMap<String, PathBuf>),
}

/// The members of `ServerSecretStore` that keep an answer.
pub trait SecretStore: Send + Sync {
    /// `None` when the secrets never reach the disk.
    fn directory(&self) -> Option<&Path>;
    fn get(&self, name: &str) -> Result<Option<Vec<u8>>, SecretStoreError>;
    fn create(&self, name: &str, value: &[u8]) -> Result<(), SecretStoreError>;
    fn get_or_create_random(&self, name: &str, bytes: usize) -> Result<Vec<u8>, SecretStoreError>;
    fn remove(&self, name: &str) -> Result<(), SecretStoreError>;
}

impl SecretStore for ServerSecretStore {
    fn directory(&self) -> Option<&Path> {
        Some(ServerSecretStore::directory(self)).filter(|path| !path.as_os_str().is_empty())
    }

    fn get(&self, name: &str) -> Result<Option<Vec<u8>>, SecretStoreError> {
        ServerSecretStore::get(self, name)
    }

    fn create(&self, name: &str, value: &[u8]) -> Result<(), SecretStoreError> {
        ServerSecretStore::create(self, name, value)
    }

    fn get_or_create_random(&self, name: &str, bytes: usize) -> Result<Vec<u8>, SecretStoreError> {
        ServerSecretStore::get_or_create_random(self, name, bytes)
    }

    fn remove(&self, name: &str) -> Result<(), SecretStoreError> {
        ServerSecretStore::remove(self, name)
    }
}

/// `StoredSecret`.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredSecret {
    project_id: String,
    value: String,
    saved_at: serde_json::Number,
}

impl StoredSecret {
    fn decode(bytes: &[u8]) -> Option<Self> {
        serde_json::from_slice(bytes).ok()
    }

    fn expired(&self, now: i64) -> bool {
        let saved_at = self.saved_at.as_f64().unwrap_or(f64::NAN);
        now as f64 - saved_at > SECRET_REF_TTL_MS as f64
    }
}

fn is_ref_id(text: &str) -> bool {
    text.len() == 32
        && text
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// The 32 hex digits of a ref; a ref only reaches the store with them checked or made here.
fn ref_id(reference: &str) -> &str {
    reference
        .strip_prefix(SECRET_REF_PREFIX)
        .unwrap_or_default()
}

fn store_name(reference: &str) -> String {
    format!("{STORE_NAME_PREFIX}{}", ref_id(reference))
}

fn text<'a>(record: &'a Value, key: &str) -> Option<&'a str> {
    record.get(key).and_then(Value::as_str)
}

/// The field names a card asks for; `None` stands for the value of a request without fields.
fn field_names(item: &Value) -> Vec<Option<&str>> {
    match item.get("fields").and_then(Value::as_array) {
        None => vec![None],
        Some(fields) => fields.iter().map(|field| text(field, "name")).collect(),
    }
}

/// The answer's value per field, or `None` when it does not answer exactly those fields.
fn answer_values<'a>(
    item: &'a Value,
    answer: &'a SecretRequestAnswer,
) -> Option<Vec<(Option<&'a str>, &'a str)>> {
    let Some(fields) = item.get("fields").and_then(Value::as_array) else {
        return match answer {
            SecretRequestAnswer::Secret(secret) => Some(vec![(None, secret)]),
            _ => None,
        };
    };
    let SecretRequestAnswer::Values(values) = answer else {
        return None;
    };
    if values.len() != fields.len() {
        return None;
    }
    fields
        .iter()
        .map(|field| {
            let name = text(field, "name")?;
            Some((Some(name), values.get(name)?.as_str()))
        })
        .collect()
}

fn only_secret_requests() -> ProjectionRecordFilter {
    ProjectionRecordFilter {
        turn_item_types: Some(vec!["secret_request".to_owned()]),
        message_roles: Some(Vec::new()),
        ..ProjectionRecordFilter::default()
    }
}

fn secret_request<'a>(records: &'a ThreadRecords, turn_item_id: &str) -> Option<&'a Value> {
    records
        .turn_items
        .iter()
        .find(|item| text(item, "id") == Some(turn_item_id))
        .filter(|item| text(item, "type") == Some("secret_request"))
}

/// `writeSecretFile`: the file appears whole, readable by its owner only.
fn write_secret_file(directory: &Path, file: &Path, value: &str) -> io::Result<()> {
    let mut partial = file.as_os_str().to_owned();
    partial.push(".partial");
    let partial = PathBuf::from(partial);
    let mut folder = fs::DirBuilder::new();
    folder.recursive(true);
    let mut options = fs::OpenOptions::new();
    // Never follows or replaces an existing path.
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
        folder.mode(0o700);
        options.mode(0o600);
    }
    folder.create(directory)?;
    chmod(directory, 0o700)?;
    match fs::remove_file(&partial) {
        Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    let mut opened = options.open(&partial)?;
    opened.write_all(value.as_bytes())?;
    drop(opened);
    fs::rename(&partial, file)
}

type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

pub struct SecretRequestsDependencies {
    pub store: Arc<dyn SecretStore>,
    pub thread_management: Arc<dyn ThreadManagement>,
    pub resolver: SecretResolver,
    /// Epoch milliseconds.
    pub now: Clock,
    pub sleep: Sleep,
}

/// The stored answers and their files.
struct Vault {
    store: Arc<dyn SecretStore>,
    now: Clock,
    /// Beside the store's own files so the same owner-only directory and cleanup rules apply.
    files_dir: Option<PathBuf>,
    /// The salt's hex text, as refs saved by earlier versions were.
    ref_key: String,
    /// Serializes get and remove so concurrent consumers cannot read the same one-use ref.
    /// Nothing waits while it is held.
    consuming: Mutex<()>,
}

impl Vault {
    fn consume_lock(&self) -> MutexGuard<'_, ()> {
        self.consuming
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn ref_for(&self, thread_id: &str, turn_item_id: &str, field: Option<&str>) -> String {
        let mut signed = format!("{thread_id}\0{turn_item_id}");
        if let Some(field) = field {
            signed.push('\0');
            signed.push_str(field);
        }
        let tag = hex::encode(hmac_sha256(self.ref_key.as_bytes(), signed.as_bytes()));
        format!("{SECRET_REF_PREFIX}{}", tag.get(..32).unwrap_or(&tag))
    }

    fn remove_logged(&self, name: &str) -> bool {
        match self.store.remove(name) {
            Ok(()) => true,
            Err(error) => {
                tracing::warn!(
                    error_tag = error.tag(),
                    "Could not delete a secret request value"
                );
                false
            }
        }
    }

    fn remove_answered(&self, thread_id: &str, item: &Value) {
        let turn_item_id = text(item, "id").unwrap_or_default();
        for field in field_names(item) {
            self.remove_logged(&store_name(&self.ref_for(thread_id, turn_item_id, field)));
        }
    }

    fn store_values(
        &self,
        thread_id: &str,
        turn_item_id: &str,
        project_id: &str,
        values: &[(Option<&str>, &str)],
    ) -> Result<(), Cause> {
        let saved_at = (self.now)();
        for (field, value) in values {
            let encoded = serde_json::to_vec(&StoredSecret {
                project_id: project_id.to_owned(),
                value: (*value).to_owned(),
                saved_at: saved_at.into(),
            })?;
            let name = store_name(&self.ref_for(thread_id, turn_item_id, *field));
            match self.store.create(&name, &encoded) {
                Err(error) if !error.is_secret_already_exists() => return Err(error.into()),
                _ => {}
            }
        }
        Ok(())
    }

    /// A live ref's value, left in the store.
    fn read_ref(&self, reference: &str, project_id: &str) -> Result<String, SecretRequestError> {
        use SecretRequestFailureReason as Reason;
        if !is_ref_id(ref_id(reference)) {
            return Err(Reason::InvalidRef.into());
        }
        let stored = self
            .store
            .get(&store_name(reference))
            .map_err(|cause| SecretRequestError::caused_by(Reason::ReadFailed, cause))?
            .and_then(|bytes| StoredSecret::decode(&bytes))
            .filter(|stored| stored.project_id == project_id)
            .ok_or(Reason::RefUnavailable)?;
        if stored.expired((self.now)()) {
            self.remove_logged(&store_name(reference));
            return Err(Reason::RefExpired.into());
        }
        Ok(stored.value)
    }

    /// `deliverFile`.
    fn deliver(
        &self,
        files_dir: &Path,
        reference: &str,
        project_id: &str,
    ) -> Result<PathBuf, SecretRequestError> {
        use SecretRequestFailureReason as Reason;
        let file = files_dir.join(ref_id(reference));
        if !file.exists() {
            // The stored value goes only after the file is complete, so a failed write can retry.
            let value = self.read_ref(reference, project_id)?;
            write_secret_file(files_dir, &file, &value)
                .map_err(|cause| SecretRequestError::caused_by(Reason::StoreFailed, cause))?;
        }
        // One use: the file counts as delivered only once the stored copy is gone. A retry with the
        // same clientRequestId gets the file the first call wrote and finishes that removal.
        if self.remove_logged(&store_name(reference)) {
            Ok(file)
        } else {
            Err(Reason::ConsumeFailed.into())
        }
    }

    fn sweep_expired(&self) -> io::Result<()> {
        let Some(directory) = self.store.directory() else {
            return Ok(());
        };
        let now = (self.now)();
        for entry in fs::read_dir(directory)? {
            let file = entry?.file_name();
            let Some(name) = file.to_str().and_then(|file| file.strip_suffix(".bin")) else {
                continue;
            };
            if !name.strip_prefix(STORE_NAME_PREFIX).is_some_and(is_ref_id) {
                continue;
            }
            let stored = self.store.get(name).ok().flatten();
            let live = stored
                .and_then(|bytes| StoredSecret::decode(&bytes))
                .is_some_and(|stored| !stored.expired(now));
            if !live {
                self.remove_logged(name);
            }
        }
        Ok(())
    }

    fn sweep_expired_files(&self) -> io::Result<()> {
        let Some(files_dir) = &self.files_dir else {
            return Ok(());
        };
        if !files_dir.try_exists()? {
            return Ok(());
        }
        let now = (self.now)();
        for entry in fs::read_dir(files_dir)? {
            let entry = entry?;
            let name = entry.file_name();
            let is_ours = name
                .to_str()
                .is_some_and(|name| is_ref_id(name.strip_suffix(".partial").unwrap_or(name)));
            if !is_ours {
                continue;
            }
            let written = fs::metadata(entry.path())?.modified()?;
            let written = written
                .duration_since(UNIX_EPOCH)
                .ok()
                .and_then(|elapsed| i64::try_from(elapsed.as_millis()).ok())
                .unwrap_or(0);
            if now - written > SECRET_REF_TTL_MS {
                fs::remove_file(entry.path())?;
            }
        }
        Ok(())
    }

    fn sweep(&self) {
        if let Err(cause) = self.sweep_expired() {
            tracing::warn!(%cause, "Could not sweep expired secret refs");
        }
        if let Err(cause) = self.sweep_expired_files() {
            tracing::warn!(%cause, "Could not sweep expired secret files");
        }
    }
}

/// `SecretRequests`.
pub struct SecretRequests {
    vault: Arc<Vault>,
    thread_management: Arc<dyn ThreadManagement>,
    resolver: SecretResolver,
    /// One answer at a time: fields are stored one by one, so two racing answers could otherwise
    /// each keep some of their values on one card.
    answering: tokio::sync::Mutex<()>,
    _sweeping: AbortOnDrop,
}

/// Removes what earlier runs left, then sweeps every hour until the service is dropped.
pub fn make(dependencies: SecretRequestsDependencies) -> Result<SecretRequests, SecretStoreError> {
    let SecretRequestsDependencies {
        store,
        thread_management,
        resolver,
        now,
        sleep,
    } = dependencies;
    let ref_key = hex::encode(store.get_or_create_random("secret-request-salt", 32)?);
    let vault = Arc::new(Vault {
        files_dir: store.directory().map(|directory| directory.join("files")),
        store,
        now,
        ref_key,
        consuming: Mutex::new(()),
    });
    vault.sweep();
    let swept = Arc::clone(&vault);
    let sweeping = AbortOnDrop(tokio::spawn(async move {
        loop {
            sleep(SWEEP_INTERVAL).await;
            swept.sweep();
        }
    }));
    Ok(SecretRequests {
        vault,
        thread_management,
        resolver,
        answering: tokio::sync::Mutex::new(()),
        _sweeping: sweeping,
    })
}

impl SecretRequests {
    async fn read_reference(
        &self,
        reference: &SecretReference,
    ) -> Result<String, SecretRequestError> {
        let wanted = std::slice::from_ref(reference);
        // The resolver keeps failed reads for the server's life; a retry after unlocking must
        // re-read.
        self.resolver.invalidate(Some(wanted)).await;
        let value = self.resolver.read(wanted, false).await.pop().flatten();
        value
            .filter(|value| !js_trim(value).is_empty())
            .ok_or_else(|| SecretRequestError {
                provider: Some(self.resolver.label(&reference.provider)),
                ..SecretRequestFailureReason::ReferenceUnreadable.into()
            })
    }

    pub async fn answer(&self, input: SecretRequestAnswerInput) -> Result<(), SecretRequestError> {
        use SecretRequestFailureReason as Reason;
        let _answering = self.answering.lock().await;
        let SecretRequestAnswerInput {
            thread_id,
            turn_item_id,
            answer,
        } = &input;
        let records = self
            .thread_management
            .get_thread_records(
                thread_id,
                &[
                    ProjectionRecordField::Runs,
                    ProjectionRecordField::TurnItems,
                ],
                only_secret_requests(),
            )
            .await
            .map_err(|cause| SecretRequestError::caused_by(Reason::LoadFailed, cause))?;
        let item = secret_request(&records, turn_item_id).ok_or(Reason::NotFound)?;
        let (Some(run_id), Some(node_id)) = (text(item, "runId"), text(item, "nodeId")) else {
            return Err(Reason::NotFound.into());
        };
        if text(item, "secretStatus") != Some("pending") {
            return Err(Reason::AlreadyAnswered.into());
        }
        let run = records
            .runs
            .iter()
            .find(|run| text(run, "id") == Some(run_id));
        if run
            .and_then(|run| text(run, "status"))
            .is_none_or(is_terminal_run_status)
        {
            return Err(Reason::AgentStopped.into());
        }
        let referenced;
        let values = match answer {
            SecretRequestAnswer::Decline => None,
            SecretRequestAnswer::Reference(reference) if item.get("fields").is_none() => {
                referenced = self.read_reference(reference).await?;
                Some(vec![(None, referenced.as_str())])
            }
            _ => Some(answer_values(item, answer).ok_or(Reason::FieldsMismatch)?),
        };
        // Stored before recording so racing answers cannot overwrite values or show saved before
        // storage. Existing values on pending cards finish earlier saves whose recording failed.
        if let Some(values) = &values {
            let project_id = text(&records.thread, "projectId").unwrap_or_default();
            // Nothing waits between two values, so an interrupted answer never leaves only some.
            if let Err(cause) = self
                .vault
                .store_values(thread_id, turn_item_id, project_id, values)
            {
                self.vault.remove_answered(thread_id, item);
                return Err(SecretRequestError::caused_by(Reason::StoreFailed, cause));
            }
        }
        let saved = values.is_some();
        let secret_status = if saved { "saved" } else { "declined" };
        let mut command = Map::from_iter([
            ("type".to_owned(), json!("secret_request.record")),
            (
                "commandId".to_owned(),
                json!(format!("secret-request:{turn_item_id}:{secret_status}")),
            ),
            ("threadId".to_owned(), json!(thread_id)),
            ("runId".to_owned(), json!(run_id)),
            ("nodeId".to_owned(), json!(node_id)),
            ("turnItemId".to_owned(), json!(turn_item_id)),
        ]);
        for key in [
            "label",
            "reason",
            "url",
            "placeholder",
            "delivery",
            "fields",
        ] {
            if let Some(value) = item.get(key) {
                command.insert(key.to_owned(), value.clone());
            }
        }
        command.insert("secretStatus".to_owned(), json!(secret_status));
        if let Err(cause) = self
            .thread_management
            .dispatch(&Value::Object(command))
            .await
        {
            // Clear failed saves so the pending card can be answered again.
            if saved {
                self.vault.remove_answered(thread_id, item);
            }
            return Err(SecretRequestError::caused_by(Reason::RecordFailed, cause));
        }
        if !saved {
            return Ok(());
        }
        // The wait may have closed the card; delete unrecorded answers because no one receives
        // their refs.
        let recorded = self
            .thread_management
            .get_thread_records(
                thread_id,
                &[ProjectionRecordField::TurnItems],
                only_secret_requests(),
            )
            .await
            .map_err(|cause| SecretRequestError::caused_by(Reason::RecordFailed, cause))?;
        if secret_request(&recorded, turn_item_id)
            .is_some_and(|card| text(card, "secretStatus") != Some("saved"))
        {
            self.vault.remove_answered(thread_id, item);
            return Err(Reason::AgentStopped.into());
        }
        Ok(())
    }

    /// The ref of a card without fields, while its value is stored.
    pub fn saved_ref(&self, thread_id: &str, turn_item_id: &str) -> Option<String> {
        let reference = self.vault.ref_for(thread_id, turn_item_id, None);
        let stored = self.vault.store.get(&store_name(&reference)).ok().flatten();
        stored.map(|_| reference)
    }

    pub fn consume(&self, reference: &str, project_id: &str) -> Result<String, SecretRequestError> {
        let _consuming = self.vault.consume_lock();
        let value = self.vault.read_ref(reference, project_id)?;
        // One use: the value moves into whatever consumed it. If it cannot be deleted, it is not
        // handed out, so a ref is never used twice.
        if self.vault.remove_logged(&store_name(reference)) {
            Ok(value)
        } else {
            Err(SecretRequestFailureReason::ConsumeFailed.into())
        }
    }

    /// Moves a saved `file` request's values to owner-only files, one per field.
    pub async fn save_to_file(
        &self,
        thread_id: &str,
        turn_item_id: &str,
    ) -> Result<SavedFiles, SecretRequestError> {
        use SecretRequestFailureReason as Reason;
        let records = self
            .thread_management
            .get_thread_records(
                thread_id,
                &[ProjectionRecordField::TurnItems],
                only_secret_requests(),
            )
            .await
            .map_err(|cause| SecretRequestError::caused_by(Reason::LoadFailed, cause))?;
        // Only a card that told the user the agent's commands can read the value may write it out.
        let item = secret_request(&records, turn_item_id)
            .filter(|item| text(item, "secretStatus") == Some("saved"))
            .filter(|item| text(item, "delivery") == Some("file"))
            .ok_or(Reason::NotAFileRequest)?;
        let files_dir = self.vault.files_dir.as_deref().ok_or(Reason::StoreFailed)?;
        let project_id = text(&records.thread, "projectId").unwrap_or_default();
        let deliver = |field: Option<&str>| {
            let reference = self.vault.ref_for(thread_id, turn_item_id, field);
            self.vault.deliver(files_dir, &reference, project_id)
        };
        let _consuming = self.vault.consume_lock();
        let Some(fields) = item.get("fields").and_then(Value::as_array) else {
            return Ok(SavedFiles::File(deliver(None)?));
        };
        let mut files = IndexMap::new();
        for name in fields.iter().filter_map(|field| text(field, "name")) {
            files.insert(name.to_owned(), deliver(Some(name))?);
        }
        Ok(SavedFiles::Files(files))
    }

    /// Writes a secret the user pasted in chat to an owner-only file and returns its path.
    pub fn save_pasted(&self, input: SavePastedInput<'_>) -> Result<PathBuf, SecretRequestError> {
        use SecretRequestFailureReason as Reason;
        let files_dir = self.vault.files_dir.as_deref().ok_or(Reason::StoreFailed)?;
        let request = format!("pasted\0{}\0{}", input.request_namespace, input.request_key);
        let reference = self.vault.ref_for(input.thread_id, &request, None);
        let file = files_dir.join(ref_id(&reference));
        let _consuming = self.vault.consume_lock();
        // A retry with the same clientRequestId gets the file the first call wrote, unchanged, so a
        // command already holding that path never reads another value.
        if !file.exists() {
            write_secret_file(files_dir, &file, input.value)
                .map_err(|cause| SecretRequestError::caused_by(Reason::StoreFailed, cause))?;
        }
        Ok(file)
    }
}

#[cfg(test)]
mod tests;
