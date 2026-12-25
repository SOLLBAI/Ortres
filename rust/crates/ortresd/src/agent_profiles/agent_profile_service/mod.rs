#![allow(dead_code)]

//! Agent profiles, one JSON file each in a watched directory, ported from
//! `apps/server/src/agentProfiles/AgentProfileService.ts`.

pub mod delete_profile;
pub mod rpc;

use std::collections::{BTreeSet, HashSet};
use std::fmt;
use std::io::{ErrorKind, Write as _};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures::StreamExt;
use futures::stream::{self, BoxStream};
use ortres_shared::js_text::js_trim;
use serde::{Serialize, Serializer};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::{Mutex, watch};
use unicode_normalization::UnicodeNormalization;

use crate::auth_utils::base64_url_encode;
use crate::environment_theme::read_theme_file_guarded;
use crate::managed_settings::RuntimeMode;
use crate::mcp::mcp_invocation_context::ProviderInteractionMode;
use crate::node_calls::NodeCalls;
use crate::owned_tables::now_millis;
use crate::shared_file_turn::{SharedFiles, StillHeld, take_turn};
use crate::watch_directory_replacements::{
    AbortOnDrop, identity_of, watch_directory_contents, watch_directory_path,
};

const PROFILE_FILE_SUFFIX: &str = ".json";
/// Ids deleted for good. Its name is not a valid id, so the profile scan skips it.
const RETIRED_IDS_FILE: &str = ".retired-ids.json";
/// Fits the longest instructions in any JSON encoding, at up to 6 bytes per character.
const MAX_PROFILE_FILE_BYTES: u64 = 6 * AGENT_PROFILE_INSTRUCTIONS_MAX_LENGTH as u64 + 16 * 1024;
const MAX_RETIRED_IDS_BYTES: u64 = 1024 * 1024;
/// A save emits several events, and a watch can fire before content is flushed.
const WATCH_DEBOUNCE: Duration = Duration::from_millis(100);

// From `packages/contracts/src/agentProfiles.ts`.
const AGENT_PROFILE_ID_MAX_LENGTH: usize = 48;
const AGENT_PROFILE_NAME_MAX_LENGTH: usize = 64;
const AGENT_PROFILE_DESCRIPTION_MAX_LENGTH: usize = 280;
const AGENT_PROFILE_INSTRUCTIONS_MAX_LENGTH: usize = 16_000;
/// Counts every file in the profiles directory, archived and unreadable ones included.
const AGENT_PROFILE_MAX_COUNT: usize = 100;

fn js_length(text: &str) -> usize {
    text.encode_utf16().count()
}

/// `isAgentProfileId`. Ids are file names, so they are lowercase and never a Windows device name.
pub fn is_agent_profile_id(id: &str) -> bool {
    let plain = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
    let device = matches!(id, "con" | "prn" | "aux" | "nul")
        || id
            .strip_prefix("com")
            .or_else(|| id.strip_prefix("lpt"))
            .is_some_and(|port| port.len() == 1 && port.as_bytes()[0].is_ascii_digit());
    !device
        && id.len() <= AGENT_PROFILE_ID_MAX_LENGTH
        && id.bytes().next().is_some_and(plain)
        && id.bytes().all(|byte| plain(byte) || byte == b'-')
}

/// `agentProfileIdFromName`: the slug a new profile's id starts from; the server adds a suffix when
/// it is taken.
pub fn agent_profile_id_from_name(name: &str) -> String {
    let folded = name
        .nfkd()
        .filter(|character| !('\u{300}'..='\u{36f}').contains(character))
        .map(|character| match character {
            'đ' | 'Đ' => 'd',
            other => other,
        })
        .collect::<String>()
        .to_lowercase();
    let slug = folded
        .split(|character: char| !(character.is_ascii_lowercase() || character.is_ascii_digit()))
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    let slug = slug
        .get(..AGENT_PROFILE_ID_MAX_LENGTH - 4)
        .unwrap_or(&slug)
        .trim_end_matches('-');
    let candidate = if slug.is_empty() { "agent" } else { slug };
    if is_agent_profile_id(candidate) {
        candidate.to_string()
    } else {
        format!("agent-{candidate}")
    }
}

fn runtime_mode_name<S: Serializer>(
    mode: &Option<RuntimeMode>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    mode.map(RuntimeMode::as_str).serialize(serializer)
}

fn interaction_mode_name<S: Serializer>(
    mode: &Option<ProviderInteractionMode>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    mode.map(ProviderInteractionMode::as_str)
        .serialize(serializer)
}

/// `AgentProfileFields`: what a user edits. Omitted defaults fall back to the composer's own choice.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentProfileFields {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accent_color: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub instructions: String,
    /// A `ModelSelection`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_selection: Option<Value>,
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "runtime_mode_name"
    )]
    pub runtime_mode: Option<RuntimeMode>,
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "interaction_mode_name"
    )]
    pub interaction_mode: Option<ProviderInteractionMode>,
}

/// `AgentProfileFile`: one profile file on disk, `<id>.json`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentProfileFile {
    #[serde(flatten)]
    pub fields: AgentProfileFields,
    pub created_at: String,
    pub updated_at: String,
    pub archived_at: Option<String>,
}

/// `AgentProfile`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentProfile {
    #[serde(flatten)]
    pub file: AgentProfileFile,
    pub id: String,
    /// Changes whenever the file does, including edits made outside the app.
    pub revision: String,
    /// False when this client may not read instructions; `instructions` is then empty.
    pub instructions_visible: bool,
    pub instructions_length: usize,
}

/// `AgentProfileIssueReason`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum AgentProfileIssueReason {
    Unreadable,
    TooLarge,
    Invalid,
    RetiredId,
}

/// `AgentProfileIssue`: a file in the profiles directory that is not served as a profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AgentProfileIssue {
    pub id: String,
    pub reason: AgentProfileIssueReason,
}

/// `AgentProfileErrorReason`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum AgentProfileErrorReason {
    NotFound,
    StaleRevision,
    LimitReached,
    NotArchived,
    Unavailable,
}

/// `AgentProfileError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentProfileError {
    pub reason: AgentProfileErrorReason,
    pub profile_id: Option<String>,
    pub cause: Option<String>,
    /// The folder already changed, so nothing may run the request again.
    pub written: bool,
}

impl AgentProfileError {
    fn new(reason: AgentProfileErrorReason, profile_id: Option<&str>) -> Self {
        Self {
            reason,
            profile_id: profile_id.map(str::to_string),
            cause: None,
            written: false,
        }
    }

    fn after_write(self) -> Self {
        Self {
            written: true,
            ..self
        }
    }

    fn unavailable(profile_id: Option<&str>, cause: impl fmt::Display) -> Self {
        Self {
            cause: Some(cause.to_string()),
            ..Self::new(AgentProfileErrorReason::Unavailable, profile_id)
        }
    }
}

impl fmt::Display for AgentProfileError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.reason {
            AgentProfileErrorReason::NotFound => {
                formatter.write_str("The agent profile does not exist.")
            }
            AgentProfileErrorReason::StaleRevision => formatter
                .write_str("The agent profile was changed elsewhere. Reload it and try again."),
            AgentProfileErrorReason::LimitReached => write!(
                formatter,
                "There are already {AGENT_PROFILE_MAX_COUNT} agent profile files. Delete some first."
            ),
            AgentProfileErrorReason::NotArchived => {
                formatter.write_str("Archive the agent profile before deleting it.")
            }
            AgentProfileErrorReason::Unavailable => {
                formatter.write_str("The agent profiles could not be read or saved.")
            }
        }
    }
}

impl std::error::Error for AgentProfileError {}

/// A missing key is `Some(None)`; a value that does not decode is `None`.
fn optional<T>(
    object: &Map<String, Value>,
    key: &str,
    decode: impl Fn(&Value) -> Option<T>,
) -> Option<Option<T>> {
    match object.get(key) {
        Some(value) => decode(value).map(Some),
        None => Some(None),
    }
}

/// `TrimmedNonEmptyString`, at most `max_length` UTF-16 units long.
fn trimmed(value: &Value, max_length: usize) -> Option<String> {
    let text = js_trim(value.as_str()?);
    (!text.is_empty() && js_length(text) <= max_length).then(|| text.to_string())
}

fn text(value: &Value, max_length: usize) -> Option<String> {
    value
        .as_str()
        .filter(|text| js_length(text) <= max_length)
        .map(str::to_string)
}

/// `ProviderInstanceId`.
fn provider_instance_id(value: &Value) -> Option<String> {
    trimmed(value, 64).filter(|id| {
        id.starts_with(|first: char| first.is_ascii_alphabetic())
            && id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    })
}

/// `ProviderOptionSelections`: a list of selections, or the older object of values by id.
fn provider_option_selections(value: &Value) -> Option<Value> {
    if let Some(record) = value.as_object() {
        return Some(
            record
                .iter()
                .filter_map(|(id, value)| {
                    let id = js_trim(id);
                    let value = match value {
                        Value::String(_) => Value::String(trimmed(value, usize::MAX)?),
                        Value::Bool(_) => value.clone(),
                        _ => return None,
                    };
                    (!id.is_empty()).then(|| json!({ "id": id, "value": value }))
                })
                .collect(),
        );
    }
    value
        .as_array()?
        .iter()
        .map(|selection| {
            let id = trimmed(selection.get("id")?, usize::MAX)?;
            let value = match selection.get("value")? {
                Value::Bool(value) => Value::Bool(*value),
                value => Value::String(trimmed(value, usize::MAX)?),
            };
            Some(json!({ "id": id, "value": value }))
        })
        .collect()
}

/// `ModelSelection`, whose older form named a `provider` instead of an instance.
fn model_selection(value: &Value) -> Option<Value> {
    let raw = value.as_object()?;
    let instance_id = match raw.get("instanceId") {
        Some(instance_id) => instance_id,
        None => raw.get("provider")?,
    };
    let mut selection = Map::new();
    selection.insert(
        "instanceId".to_string(),
        Value::String(provider_instance_id(instance_id)?),
    );
    selection.insert(
        "model".to_string(),
        Value::String(trimmed(raw.get("model")?, usize::MAX)?),
    );
    if let Some(options) = raw.get("options").filter(|options| !options.is_null()) {
        selection.insert("options".to_string(), provider_option_selections(options)?);
    }
    Some(Value::Object(selection))
}

fn runtime_mode(value: &Value) -> Option<RuntimeMode> {
    [
        RuntimeMode::ApprovalRequired,
        RuntimeMode::AutoAcceptEdits,
        RuntimeMode::Auto,
        RuntimeMode::FullAccess,
    ]
    .into_iter()
    .find(|mode| value.as_str() == Some(mode.as_str()))
}

fn interaction_mode(value: &Value) -> Option<ProviderInteractionMode> {
    [
        ProviderInteractionMode::Default,
        ProviderInteractionMode::Plan,
    ]
    .into_iter()
    .find(|mode| value.as_str() == Some(mode.as_str()))
}

fn required<T>(key: &str, value: Option<T>) -> Result<T, String> {
    value.ok_or_else(|| format!("missing or invalid \"{key}\""))
}

/// `AgentProfileFields`.
fn decode_profile_fields(object: &Map<String, Value>) -> Result<AgentProfileFields, String> {
    let field = |key: &str| object.get(key);
    let trimmed_field = |key: &str, max_length: usize| {
        required(
            key,
            optional(object, key, |value| trimmed(value, max_length)),
        )
    };
    Ok(AgentProfileFields {
        name: required(
            "name",
            field("name").and_then(|name| trimmed(name, AGENT_PROFILE_NAME_MAX_LENGTH)),
        )?,
        icon: trimmed_field("icon", 16)?,
        accent_color: trimmed_field("accentColor", 32)?,
        description: required(
            "description",
            optional(object, "description", |value| {
                text(value, AGENT_PROFILE_DESCRIPTION_MAX_LENGTH)
            }),
        )?,
        instructions: required(
            "instructions",
            field("instructions")
                .and_then(|value| text(value, AGENT_PROFILE_INSTRUCTIONS_MAX_LENGTH)),
        )?,
        model_selection: required(
            "modelSelection",
            optional(object, "modelSelection", model_selection),
        )?,
        runtime_mode: required("runtimeMode", optional(object, "runtimeMode", runtime_mode))?,
        interaction_mode: required(
            "interactionMode",
            optional(object, "interactionMode", interaction_mode),
        )?,
    })
}

fn decode_profile_file_value(object: &Map<String, Value>) -> Result<AgentProfileFile, String> {
    let field = |key: &str| object.get(key);
    let date = |key: &str| required(key, field(key).and_then(Value::as_str).map(str::to_string));
    Ok(AgentProfileFile {
        fields: decode_profile_fields(object)?,
        created_at: date("createdAt")?,
        updated_at: date("updatedAt")?,
        archived_at: match field("archivedAt") {
            Some(Value::Null) => None,
            _ => Some(date("archivedAt")?),
        },
    })
}

/// `decodeProfileFileExit`.
fn decode_profile_file(json: &str) -> Result<AgentProfileFile, String> {
    let value: Value = serde_json::from_str(json).map_err(|error| error.to_string())?;
    decode_profile_file_value(value.as_object().ok_or("expected an object")?)
}

/// `encodeProfileFile`: fails for a file that would not decode again.
fn encode_profile_file(file: &AgentProfileFile) -> Result<String, String> {
    let json = serde_json::to_string(file).map_err(|error| error.to_string())?;
    serde_json::to_string_pretty(&decode_profile_file(&json)?).map_err(|error| error.to_string())
}

/// `decodeRetiredIdsExit`.
fn decode_retired_ids(json: &str) -> Result<BTreeSet<String>, String> {
    serde_json::from_str(json).map_err(|error| error.to_string())
}

/// `encodeRetiredIds`.
fn encode_retired_ids(ids: &BTreeSet<String>) -> Result<String, String> {
    serde_json::to_string_pretty(ids).map_err(|error| error.to_string())
}

/// `StoredAgentProfile`.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredAgentProfile {
    pub id: String,
    pub revision: String,
    pub file: AgentProfileFile,
}

/// `AgentProfileSnapshot`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AgentProfileSnapshot {
    pub profiles: Vec<StoredAgentProfile>,
    pub issues: Vec<AgentProfileIssue>,
    pub directory: String,
}

impl AgentProfileSnapshot {
    fn profile(&self, id: &str) -> Option<&StoredAgentProfile> {
        self.profiles.iter().find(|profile| profile.id == id)
    }

    fn has_issue(&self, id: &str) -> bool {
        self.issues.iter().any(|issue| issue.id == id)
    }

    fn known_ids(&self) -> impl Iterator<Item = &String> {
        self.profiles
            .iter()
            .map(|profile| &profile.id)
            .chain(self.issues.iter().map(|issue| &issue.id))
    }
}

/// `PublishedSnapshot`.
#[derive(Debug, Clone, Default)]
struct PublishedSnapshot {
    seq: u64,
    snapshot: AgentProfileSnapshot,
    retired: BTreeSet<String>,
    retired_corrupt: bool,
    /// Profile and issue files, the count the cap applies to.
    file_count: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotLaunchableReason {
    Unknown,
    Archived,
    Unusable,
}

/// `AgentProfileNotLaunchableError`: a launch named a profile it cannot start as, before any thread
/// exists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentProfileNotLaunchableError {
    pub profile_id: String,
    pub reason: NotLaunchableReason,
    pub profile_name: Option<String>,
}

impl fmt::Display for AgentProfileNotLaunchableError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let id = &self.profile_id;
        match self.reason {
            NotLaunchableReason::Archived => write!(
                formatter,
                "The agent profile \"{}\" is archived, so it cannot start a thread. Restore it or pick another profile.",
                self.profile_name.as_ref().unwrap_or(id)
            ),
            NotLaunchableReason::Unusable => write!(
                formatter,
                "The agent profile \"{id}\" is unusable. Fix or delete its file, then retry."
            ),
            NotLaunchableReason::Unknown => write!(
                formatter,
                "No agent profile \"{id}\" exists. Call t3_agent_profiles to list the available profiles."
            ),
        }
    }
}

impl std::error::Error for AgentProfileNotLaunchableError {}

fn agent_profile_revision(contents: &str) -> String {
    let mut revision = base64_url_encode(Sha256::digest(contents.as_bytes()));
    revision.truncate(16);
    revision
}

/// `toWireAgentProfile`: the profile as one connection sees it; instructions stay on the server
/// without `canRead`.
pub fn to_wire_agent_profile(
    stored: &StoredAgentProfile,
    instructions_visible: bool,
) -> AgentProfile {
    let mut file = stored.file.clone();
    let instructions_length = js_length(&file.fields.instructions);
    if !instructions_visible {
        file.fields.instructions.clear();
    }
    AgentProfile {
        file,
        id: stored.id.clone(),
        revision: stored.revision.clone(),
        instructions_visible,
        instructions_length,
    }
}

fn file_size(file_path: &str) -> Option<u64> {
    std::fs::symlink_metadata(file_path)
        .ok()
        .filter(std::fs::Metadata::is_file)
        .map(|info| info.len())
}

fn read_guarded(path: &str, max_bytes: u64) -> Option<String> {
    read_theme_file_guarded(path, max_bytes, &mut || {})
}

/// The retired ids, and whether their file is there but unreadable.
fn read_retired_ids(directory: &str) -> (BTreeSet<String>, bool) {
    let path = format!("{directory}/{RETIRED_IDS_FILE}");
    let Some(raw) =
        read_guarded(&path, MAX_RETIRED_IDS_BYTES).filter(|raw| !js_trim(raw).is_empty())
    else {
        return (BTreeSet::new(), false);
    };
    match decode_retired_ids(&raw) {
        Ok(retired) => (retired, false),
        Err(detail) => {
            tracing::warn!(
                path,
                detail,
                "ignoring unreadable retired agent profile ids"
            );
            (BTreeSet::new(), true)
        }
    }
}

fn read_agent_profile(
    directory: &str,
    id: &str,
    retired: &BTreeSet<String>,
) -> Result<StoredAgentProfile, AgentProfileIssueReason> {
    if retired.contains(id) {
        return Err(AgentProfileIssueReason::RetiredId);
    }
    let file_path = format!("{directory}/{id}{PROFILE_FILE_SUFFIX}");
    if file_size(&file_path).is_some_and(|size| size > MAX_PROFILE_FILE_BYTES) {
        return Err(AgentProfileIssueReason::TooLarge);
    }
    let raw = read_guarded(&file_path, MAX_PROFILE_FILE_BYTES)
        .ok_or(AgentProfileIssueReason::Unreadable)?;
    let file = decode_profile_file(&raw).map_err(|detail| {
        tracing::warn!(path = file_path, detail, "ignoring invalid agent profile");
        AgentProfileIssueReason::Invalid
    })?;
    Ok(StoredAgentProfile {
        id: id.to_string(),
        revision: agent_profile_revision(&raw),
        file,
    })
}

/// `readAgentProfiles`. The result's `seq` is unset.
fn read_agent_profiles(directory: &str, on_path_missing: impl FnOnce()) -> PublishedSnapshot {
    let entries = std::fs::read_dir(directory).and_then(|entries| {
        entries
            .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
            .collect::<std::io::Result<Vec<_>>>()
    });
    let entries = entries.unwrap_or_else(|error| {
        if error.kind() == ErrorKind::NotFound {
            on_path_missing();
        }
        Vec::new()
    });
    let (retired, retired_corrupt) = read_retired_ids(directory);
    let mut ids: Vec<&str> = entries
        .iter()
        .filter_map(|entry| entry.strip_suffix(PROFILE_FILE_SUFFIX))
        .filter(|id| is_agent_profile_id(id))
        .collect();
    ids.sort_unstable();
    let mut snapshot = AgentProfileSnapshot {
        directory: directory.to_string(),
        ..AgentProfileSnapshot::default()
    };
    if ids.len() > AGENT_PROFILE_MAX_COUNT {
        tracing::warn!(
            path = directory,
            limit = AGENT_PROFILE_MAX_COUNT,
            "ignoring agent profile files past the limit"
        );
        ids.truncate(AGENT_PROFILE_MAX_COUNT);
    }
    for id in &ids {
        match read_agent_profile(directory, id, &retired) {
            Ok(profile) => snapshot.profiles.push(profile),
            Err(reason) => snapshot.issues.push(AgentProfileIssue {
                id: (*id).to_string(),
                reason,
            }),
        }
    }
    PublishedSnapshot {
        seq: 0,
        snapshot,
        retired,
        retired_corrupt,
        file_count: ids.len(),
    }
}

/// `fieldsOf`.
fn fields_of(input: AgentProfileFields) -> AgentProfileFields {
    AgentProfileFields {
        description: input
            .description
            .filter(|description| !js_trim(description).is_empty()),
        ..input
    }
}

fn remove_file_if_present(path: &str) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

fn now_iso() -> String {
    crate::iso::format(now_millis() as f64).unwrap_or_default()
}

/// `AgentProfileUpdateInput`.
#[derive(Debug, Clone)]
pub struct AgentProfileUpdateInput {
    pub fields: AgentProfileFields,
    pub id: String,
    /// The revision the edit started from; a different stored revision rejects the save.
    pub expected_revision: String,
}

/// `AgentProfileService`.
pub struct AgentProfileService {
    agent_profiles_dir: String,
    published: watch::Sender<PublishedSnapshot>,
    /// A read found the directory gone; the watcher then rebuilds its watches.
    path_missing: AtomicBool,
    refresh: Mutex<()>,
    /// Node, when it runs beside this server and writes the same folder.
    node: Option<Arc<NodeCalls>>,
    /// Runs between a profile's write and its next read.
    #[cfg(test)]
    after_write: std::sync::OnceLock<fn(&str)>,
}

fn check_turn(held: &StillHeld, id: &str) -> Result<(), AgentProfileError> {
    if held() {
        return Ok(());
    }
    let cause = "Node took its lock back";
    Err(AgentProfileError::unavailable(Some(id), cause))
}

/// `layer`: the service, following its directory until the returned guard is dropped.
pub async fn layer(
    agent_profiles_dir: String,
    node: Option<Arc<NodeCalls>>,
) -> Result<(Arc<AgentProfileService>, AbortOnDrop), AgentProfileError> {
    if let Err(error) = std::fs::create_dir_all(&agent_profiles_dir) {
        tracing::warn!(%error, "could not create the agent profiles directory");
    }
    let service = Arc::new(AgentProfileService::unread(agent_profiles_dir, node));
    service.refresh().await?;
    let watcher = service.follow_directory();
    Ok((service, watcher))
}

impl AgentProfileService {
    fn unread(agent_profiles_dir: String, node: Option<Arc<NodeCalls>>) -> Self {
        Self {
            published: watch::Sender::new(PublishedSnapshot {
                snapshot: AgentProfileSnapshot {
                    directory: agent_profiles_dir.clone(),
                    ..AgentProfileSnapshot::default()
                },
                ..PublishedSnapshot::default()
            }),
            agent_profiles_dir,
            path_missing: AtomicBool::new(false),
            refresh: Mutex::new(()),
            node,
            #[cfg(test)]
            after_write: std::sync::OnceLock::new(),
        }
    }

    fn follow_directory(self: &Arc<Self>) -> AbortOnDrop {
        let service = Arc::clone(self);
        let consumer = Arc::clone(self);
        let directory = Path::new(&self.agent_profiles_dir).to_path_buf();
        AbortOnDrop(tokio::spawn(async move {
            let contents = directory.clone();
            let mut events = watch_directory_path(
                &directory,
                move || watch_directory_contents(&contents),
                Arc::new(move || consumer.path_missing.swap(false, Ordering::SeqCst)),
                identity_of,
            );
            while events.next().await.is_some() {
                while let Ok(Some(_)) = tokio::time::timeout(WATCH_DEBOUNCE, events.next()).await {}
                if let Err(error) = service.refresh().await {
                    tracing::warn!(%error, cause = error.cause, "could not refresh agent profiles");
                }
            }
        }))
    }

    async fn refresh(&self) -> Result<PublishedSnapshot, AgentProfileError> {
        if self.agent_profiles_dir.is_empty() {
            return Ok(self.published.borrow().clone());
        }
        let _guard = self.refresh.lock().await;
        let mut next = read_agent_profiles(&self.agent_profiles_dir, || {
            self.path_missing.store(true, Ordering::SeqCst);
        });
        // Detect profiles whose files were deleted outside the service (manual file delete,
        // OS cleanup, etc.). Their ids must be retired so a later create cannot reuse them.
        let manually_deleted: Vec<String> = {
            let known: HashSet<&String> = next.snapshot.known_ids().collect();
            self.published
                .borrow()
                .snapshot
                .known_ids()
                .filter(|id| !known.contains(id) && !next.retired.contains(*id))
                .cloned()
                .collect()
        };
        if !manually_deleted.is_empty() && !next.retired_corrupt {
            next.retired.extend(manually_deleted);
            // Node retires them too, and before it gives its lock. A write from here, outside a
            // turn, could undo one of Node's.
            if self.node.is_none() {
                self.write_retired_ids(&next.retired, None)?;
            }
        }
        self.published.send_if_modified(|published| {
            next.seq = published.seq;
            if published.snapshot == next.snapshot
                && published.retired == next.retired
                && published.file_count == next.file_count
            {
                return false;
            }
            next.seq += 1;
            *published = next.clone();
            true
        });
        Ok(next)
    }

    fn path_for(&self, id: &str) -> String {
        format!("{}/{id}{PROFILE_FILE_SUFFIX}", self.agent_profiles_dir)
    }

    fn retired_ids_path(&self) -> String {
        format!("{}/{RETIRED_IDS_FILE}", self.agent_profiles_dir)
    }

    /// Atomic replace: the watcher reads only `.json` names, so it never sees a half-written file.
    fn write_atomically(&self, destination: &str, contents: &str) -> std::io::Result<()> {
        if self.agent_profiles_dir.is_empty() {
            return Err(ErrorKind::Unsupported.into());
        }
        let staging = format!("{destination}.staging-{}", std::process::id());
        let result = std::fs::create_dir_all(&self.agent_profiles_dir)
            .and_then(|()| remove_file_if_present(&staging))
            .and_then(|()| {
                // Exclusive create: a link left at the staging path is removed, never written
                // through.
                std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&staging)?
                    .write_all(contents.as_bytes())
            })
            .and_then(|()| std::fs::rename(&staging, destination));
        if result.is_err() {
            let _ = remove_file_if_present(&staging);
        }
        result
    }

    fn write_retired_ids(
        &self,
        ids: &BTreeSet<String>,
        profile_id: Option<&str>,
    ) -> Result<(), AgentProfileError> {
        let contents = encode_retired_ids(ids)
            .map_err(|cause| AgentProfileError::unavailable(profile_id, cause))?;
        self.write_atomically(&self.retired_ids_path(), &contents)
            .map_err(|cause| AgentProfileError::unavailable(profile_id, cause))
    }

    /// Writes share a staging path and check the count and ids they read, so they go one at a
    /// time. Node reads the folder before its lock is back, so it knows the result when this
    /// returns.
    async fn in_turn<T, W: Future<Output = Result<T, AgentProfileError>>>(
        &self,
        id: Option<&str>,
        write: impl FnOnce(StillHeld) -> W,
    ) -> Result<T, AgentProfileError> {
        let turn = take_turn(self.node.as_ref(), SharedFiles::AgentProfiles)
            .await
            .ok_or_else(|| AgentProfileError::unavailable(id, "Node did not give its lock"))?;
        let written = write(turn.still_held()).await;
        turn.release().await;
        written
    }

    async fn write_profile(
        &self,
        id: &str,
        file: &AgentProfileFile,
        held: &StillHeld,
    ) -> Result<StoredAgentProfile, AgentProfileError> {
        let contents = encode_profile_file(file)
            .map_err(|cause| AgentProfileError::unavailable(Some(id), cause))?;
        check_turn(held, id)?;
        self.write_atomically(&self.path_for(id), &contents)
            .map_err(|cause| AgentProfileError::unavailable(Some(id), cause))?;
        #[cfg(test)]
        if let Some(after_write) = self.after_write.get() {
            after_write(&self.path_for(id));
        }
        let read = self.refresh().await;
        let stored = read.map(|next| next.snapshot.profile(id).cloned());
        stored
            .and_then(|stored| {
                let reason = AgentProfileErrorReason::Unavailable;
                stored.ok_or_else(|| AgentProfileError::new(reason, Some(id)))
            })
            .map_err(AgentProfileError::after_write)
    }

    async fn require_profile(&self, id: &str) -> Result<StoredAgentProfile, AgentProfileError> {
        self.refresh()
            .await?
            .snapshot
            .profile(id)
            .cloned()
            .ok_or_else(|| AgentProfileError::new(AgentProfileErrorReason::NotFound, Some(id)))
    }

    pub async fn list(&self) -> Result<AgentProfileSnapshot, AgentProfileError> {
        Ok(self.refresh().await?.snapshot)
    }

    /// The last published profile, archived ones included; no disk read.
    pub fn find(&self, id: &str) -> Option<StoredAgentProfile> {
        self.published.borrow().snapshot.profile(id).cloned()
    }

    pub async fn create(
        &self,
        input: AgentProfileFields,
    ) -> Result<StoredAgentProfile, AgentProfileError> {
        self.in_turn(None, |held| async move {
            let current = self.refresh().await?;
            if current.file_count >= AGENT_PROFILE_MAX_COUNT {
                return Err(AgentProfileError::new(
                    AgentProfileErrorReason::LimitReached,
                    None,
                ));
            }
            let mut taken = current.retired;
            taken.extend(current.snapshot.known_ids().cloned());
            let base = agent_profile_id_from_name(&input.name);
            let mut candidate = base.clone();
            let mut suffix = 2;
            while taken.contains(&candidate) || file_size(&self.path_for(&candidate)).is_some() {
                candidate = format!("{base}-{suffix}");
                suffix += 1;
            }
            if !is_agent_profile_id(&candidate) {
                return Err(AgentProfileError::new(
                    AgentProfileErrorReason::Unavailable,
                    None,
                ));
            }
            let now = now_iso();
            let file = AgentProfileFile {
                fields: fields_of(input),
                created_at: now.clone(),
                updated_at: now,
                archived_at: None,
            };
            self.write_profile(&candidate, &file, &held).await
        })
        .await
    }

    pub async fn update(
        &self,
        input: AgentProfileUpdateInput,
    ) -> Result<StoredAgentProfile, AgentProfileError> {
        let id = input.id.clone();
        self.in_turn(Some(&id), |held| async move {
            let stored = self.require_profile(&input.id).await?;
            if stored.revision != input.expected_revision {
                return Err(AgentProfileError::new(
                    AgentProfileErrorReason::StaleRevision,
                    Some(&input.id),
                ));
            }
            let file = AgentProfileFile {
                fields: fields_of(input.fields),
                updated_at: now_iso(),
                ..stored.file
            };
            self.write_profile(&input.id, &file, &held).await
        })
        .await
    }

    pub async fn set_archived(
        &self,
        id: &str,
        archived: bool,
    ) -> Result<StoredAgentProfile, AgentProfileError> {
        self.in_turn(Some(id), |held| async move {
            let stored = self.require_profile(id).await?;
            if stored.file.archived_at.is_some() == archived {
                return Ok(stored);
            }
            let file = AgentProfileFile {
                archived_at: archived.then(now_iso),
                ..stored.file
            };
            self.write_profile(id, &file, &held).await
        })
        .await
    }

    /// `streamChanges`: the published snapshot, then every later one. Subscribes before reading to
    /// retain changes during connection, and does not rescan the folder.
    pub fn stream_changes(&self) -> BoxStream<'static, AgentProfileSnapshot> {
        let mut receiver = self.published.subscribe();
        receiver.mark_changed();
        stream::unfold(receiver, |mut receiver| async move {
            receiver.changed().await.ok()?;
            let snapshot = receiver.borrow_and_update().snapshot.clone();
            Some((snapshot, receiver))
        })
        .boxed()
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::path::PathBuf;

    use pretty_assertions::assert_eq;

    use super::delete_profile::{
        AGENT_PROFILE_CONTEXT_KEY, AgentProfileModelContext, agent_profile_model_context,
    };
    use super::*;
    use crate::shared_file_turn::tests::FakeNode;

    struct Setup {
        profiles: Arc<AgentProfileService>,
        directory: PathBuf,
        _watcher: AbortOnDrop,
        _home: tempfile::TempDir,
    }

    async fn setup(seeds: &[(&str, &str)]) -> Setup {
        setup_beside(None, seeds).await
    }

    async fn setup_beside(node: Option<Arc<NodeCalls>>, seeds: &[(&str, &str)]) -> Setup {
        let home = tempfile::tempdir().unwrap();
        let directory = home.path().join("agent-profiles");
        std::fs::create_dir_all(&directory).unwrap();
        for (name, contents) in seeds {
            std::fs::write(directory.join(name), contents).unwrap();
        }
        let (profiles, watcher) = layer(directory.to_string_lossy().into_owned(), node)
            .await
            .unwrap();
        Setup {
            profiles,
            directory,
            _watcher: watcher,
            _home: home,
        }
    }

    fn reviewer() -> AgentProfileFields {
        AgentProfileFields {
            name: "Người review".to_string(),
            instructions: "Review the diff for bugs.".to_string(),
            ..AgentProfileFields::default()
        }
    }

    fn ids(snapshot: &AgentProfileSnapshot) -> Vec<&str> {
        snapshot
            .profiles
            .iter()
            .map(|profile| profile.id.as_str())
            .collect()
    }

    fn reason<T: fmt::Debug>(result: Result<T, AgentProfileError>) -> AgentProfileErrorReason {
        result.unwrap_err().reason
    }

    const GOOD: &str = r#"{"name":"Good","instructions":"ok","createdAt":"2026-01-01T00:00:00.000Z","updatedAt":"2026-01-01T00:00:00.000Z","archivedAt":null}"#;

    #[tokio::test]
    async fn slugs_ids_from_names_and_never_hands_out_a_taken_one() {
        let setup = setup(&[]).await;
        let first = setup.profiles.create(reviewer()).await.unwrap();
        let second = setup.profiles.create(reviewer()).await.unwrap();
        assert_eq!(first.id, "nguoi-review");
        assert_eq!(second.id, "nguoi-review-2");
        assert_eq!(
            ids(&setup.profiles.list().await.unwrap()),
            ["nguoi-review", "nguoi-review-2"]
        );
    }

    #[tokio::test]
    async fn rejects_an_edit_started_from_an_older_revision() {
        let setup = setup(&[]).await;
        let created = setup.profiles.create(reviewer()).await.unwrap();
        let updated = setup
            .profiles
            .update(AgentProfileUpdateInput {
                fields: AgentProfileFields {
                    instructions: "Only flag real bugs.".to_string(),
                    ..reviewer()
                },
                id: created.id.clone(),
                expected_revision: created.revision.clone(),
            })
            .await
            .unwrap();
        assert_eq!(updated.file.created_at, created.file.created_at);
        assert_ne!(updated.revision, created.revision);

        let stale = setup
            .profiles
            .update(AgentProfileUpdateInput {
                fields: reviewer(),
                id: created.id,
                expected_revision: created.revision,
            })
            .await;
        assert_eq!(reason(stale), AgentProfileErrorReason::StaleRevision);
    }

    #[tokio::test]
    async fn deletes_only_archived_profiles_and_retires_their_ids() {
        let setup = setup(&[]).await;
        let profiles = &setup.profiles;
        let id = profiles.create(reviewer()).await.unwrap().id;
        assert_eq!(
            reason(profiles.delete(&id).await),
            AgentProfileErrorReason::NotArchived
        );

        let archived = profiles.set_archived(&id, true).await.unwrap();
        assert!(archived.file.archived_at.is_some());
        let restored = profiles.set_archived(&id, false).await.unwrap();
        assert_eq!(restored.file.archived_at, None);

        profiles.set_archived(&id, true).await.unwrap();
        profiles.delete(&id).await.unwrap();
        assert_eq!(profiles.find(&id), None);

        let recreated = profiles.create(reviewer()).await.unwrap();
        assert_eq!(recreated.id, "nguoi-review-2");
    }

    #[tokio::test]
    async fn reports_unusable_files_and_lets_them_be_deleted() {
        let setup = setup(&[("broken.json", "{ not json"), ("notes.txt", "ignored")]).await;
        assert_eq!(
            setup.profiles.list().await.unwrap().issues,
            [AgentProfileIssue {
                id: "broken".to_string(),
                reason: AgentProfileIssueReason::Invalid,
            }]
        );
        setup.profiles.delete("broken").await.unwrap();
        assert_eq!(setup.profiles.list().await.unwrap().issues, []);
    }

    #[tokio::test]
    async fn sends_archived_profiles_instructions_and_nothing_for_a_missing_one() {
        let setup = setup(&[]).await;
        let profiles = &setup.profiles;
        let id = profiles.create(reviewer()).await.unwrap().id;
        profiles.set_archived(&id, true).await.unwrap();

        assert_eq!(
            agent_profile_model_context(profiles, Some(&id)),
            Some(AgentProfileModelContext {
                key: AGENT_PROFILE_CONTEXT_KEY,
                trusted: true,
                text: "The user runs this thread as the agent \"Người review\". Follow these instructions for the whole thread:\n\nReview the diff for bugs.".to_string(),
            })
        );
        assert_eq!(agent_profile_model_context(profiles, Some("gone")), None);
        assert_eq!(agent_profile_model_context(profiles, None), None);
    }

    #[tokio::test]
    async fn requires_a_known_unarchived_profile_before_a_thread_can_start() {
        let setup = setup(&[]).await;
        let profiles = &setup.profiles;
        let id = profiles.create(reviewer()).await.unwrap().id;
        let launchable = profiles.require_launchable(&id).await.unwrap().unwrap();
        assert_eq!(launchable.id, id);

        let unknown = profiles.require_launchable("missing").await.unwrap();
        assert_eq!(unknown.unwrap_err().reason, NotLaunchableReason::Unknown);

        profiles.set_archived(&id, true).await.unwrap();
        let archived = profiles.require_launchable(&id).await.unwrap().unwrap_err();
        assert_eq!(archived.reason, NotLaunchableReason::Archived);
        assert_eq!(archived.profile_name.as_deref(), Some("Người review"));
    }

    #[tokio::test]
    async fn refuses_an_unusable_profile_file_before_a_thread_can_start() {
        let setup = setup(&[("broken.json", "{ not json")]).await;
        let unusable = setup.profiles.require_launchable("broken").await.unwrap();
        assert_eq!(unusable.unwrap_err().reason, NotLaunchableReason::Unusable);
    }

    // The TS case removes files the service had already deleted, which its refresh cannot notice;
    // this one removes the file of a profile that is still served.
    #[tokio::test]
    async fn retires_an_id_when_its_file_is_manually_deleted_preventing_reuse() {
        let setup = setup(&[]).await;
        let created = setup.profiles.create(reviewer()).await.unwrap();
        std::fs::remove_file(setup.directory.join(format!("{}.json", created.id))).unwrap();

        // A refresh must detect the missing profile and retire its id.
        setup.profiles.list().await.unwrap();
        assert_eq!(
            std::fs::read_to_string(setup.directory.join(RETIRED_IDS_FILE)).unwrap(),
            "[\n  \"nguoi-review\"\n]"
        );

        let recreated = setup.profiles.create(reviewer()).await.unwrap();
        assert_eq!(recreated.id, "nguoi-review-2");
    }

    // The TS case seeds `good.json` without its dates, which the file schema requires.
    #[tokio::test]
    async fn preserves_a_corrupt_retired_ids_file_instead_of_wiping_it() {
        let setup = setup(&[(RETIRED_IDS_FILE, "{ not valid json"), ("good.json", GOOD)]).await;
        let profiles = &setup.profiles;
        // The corrupt retired file is read as empty but preserved on disk.
        assert_eq!(ids(&profiles.list().await.unwrap()), ["good"]);

        // Deleting a profile must not overwrite the corrupt retired file.
        profiles.set_archived("good", true).await.unwrap();
        profiles.delete("good").await.unwrap();
        assert_eq!(
            std::fs::read_to_string(setup.directory.join(RETIRED_IDS_FILE)).unwrap(),
            "{ not valid json"
        );
    }

    #[tokio::test]
    async fn does_not_block_stream_changes_on_a_synchronous_folder_rescan() {
        let setup = setup(&[]).await;
        let mut changes = setup.profiles.stream_changes();
        assert_eq!(changes.next().await.unwrap().profiles, []);

        setup.profiles.create(reviewer()).await.unwrap();
        assert_eq!(ids(&changes.next().await.unwrap()), ["nguoi-review"]);
    }

    #[tokio::test]
    async fn notices_a_profile_written_outside_the_service() {
        let setup = setup(&[]).await;
        let mut changes = setup.profiles.stream_changes();
        assert_eq!(changes.next().await.unwrap().profiles, []);
        std::fs::write(setup.directory.join("good.json"), GOOD).unwrap();
        let served = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let snapshot = changes.next().await.unwrap();
                if !snapshot.profiles.is_empty() {
                    return snapshot;
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(ids(&served), ["good"]);
    }

    #[test]
    fn ids_are_safe_file_names() {
        let longest = "a".repeat(48);
        for id in ["a", "0-", "com10", "console", longest.as_str()] {
            assert!(is_agent_profile_id(id), "{id}");
        }
        let too_long = "a".repeat(49);
        for id in [
            "",
            "-a",
            "A",
            "con",
            "com1",
            "lpt9",
            "a.b",
            too_long.as_str(),
        ] {
            assert!(!is_agent_profile_id(id), "{id}");
        }
        for (name, id) in [
            ("Đội  QA!", "doi-qa"),
            ("日本", "agent"),
            ("CON", "agent-con"),
        ] {
            assert_eq!(agent_profile_id_from_name(name), id);
        }
        assert_eq!(
            agent_profile_id_from_name(&format!("{} b", "a".repeat(43))),
            "a".repeat(43)
        );
    }

    #[test]
    fn decodes_a_profile_file_as_the_schema_does() {
        let base: Value = serde_json::from_str(GOOD).unwrap();
        let with = |key: &str, value: Value| {
            let mut file = base.clone();
            file[key] = value;
            decode_profile_file(&file.to_string())
        };
        let selection = |value: Value| with("modelSelection", value).ok()?.fields.model_selection;
        assert_eq!(with("name", json!(" Good ")).unwrap().fields.name, "Good");
        assert_eq!(
            selection(
                json!({ "provider": "codex", "model": " gpt ", "options": { " effort ": " high ", "fast": true, "n": 1 } })
            ),
            Some(json!({
                "instanceId": "codex",
                "model": "gpt",
                "options": [{ "id": "effort", "value": "high" }, { "id": "fast", "value": true }],
            }))
        );
        assert_eq!(
            selection(json!({ "instanceId": "codex", "model": "gpt", "options": null })),
            Some(json!({ "instanceId": "codex", "model": "gpt" }))
        );
        for (key, value) in [
            ("name", json!(" ")),
            ("name", json!("a".repeat(65))),
            ("icon", Value::Null),
            ("description", json!("a".repeat(281))),
            ("instructions", json!("a".repeat(16_001))),
            ("runtimeMode", json!("root")),
            ("interactionMode", json!("chat")),
            ("createdAt", Value::Null),
            ("archivedAt", json!(1)),
            (
                "modelSelection",
                json!({ "instanceId": "1x", "model": "gpt" }),
            ),
            (
                "modelSelection",
                json!({ "instanceId": null, "provider": "codex", "model": "gpt" }),
            ),
        ] {
            assert!(with(key, value.clone()).is_err(), "{key} {value}");
        }
        assert!(decode_profile_file(r#"{"name":"Good","instructions":"ok"}"#).is_err());
    }

    #[test]
    fn writes_the_file_and_the_wire_profile_with_the_contracts_field_names() {
        let file = AgentProfileFile {
            fields: AgentProfileFields {
                accent_color: Some("#fff".to_string()),
                runtime_mode: Some(RuntimeMode::Auto),
                interaction_mode: Some(ProviderInteractionMode::Plan),
                ..reviewer()
            },
            created_at: "2026-01-01T00:00:00.000Z".to_string(),
            updated_at: "2026-01-02T00:00:00.000Z".to_string(),
            archived_at: None,
        };
        let contents = encode_profile_file(&file).unwrap();
        assert_eq!(
            contents,
            "{\n  \"name\": \"Người review\",\n  \"accentColor\": \"#fff\",\n  \"instructions\": \"Review the diff for bugs.\",\n  \"runtimeMode\": \"auto\",\n  \"interactionMode\": \"plan\",\n  \"createdAt\": \"2026-01-01T00:00:00.000Z\",\n  \"updatedAt\": \"2026-01-02T00:00:00.000Z\",\n  \"archivedAt\": null\n}"
        );
        let stored = StoredAgentProfile {
            id: "nguoi-review".to_string(),
            revision: agent_profile_revision(&contents),
            file,
        };
        assert_eq!(stored.revision.len(), 16);
        let hidden = serde_json::to_value(to_wire_agent_profile(&stored, false)).unwrap();
        assert_eq!(hidden["instructions"], "");
        assert_eq!(hidden["instructionsVisible"], false);
        assert_eq!(hidden["instructionsLength"], 25);
        assert_eq!(hidden["name"], "Người review");
        let visible = to_wire_agent_profile(&stored, true);
        assert_eq!(visible.file, stored.file);
    }

    #[tokio::test]
    async fn a_create_and_a_create_of_node_at_the_same_time_keep_both_profiles() {
        let mut node = FakeNode::new();
        let setup = setup_beside(Some(Arc::clone(&node.calls)), &[]).await;
        let nodes_turn = Arc::clone(&node.agent_profiles).lock_owned().await;
        let mut creating = Box::pin(setup.profiles.create(reviewer()));
        tokio::select! {
            _ = &mut creating => panic!("created during Node's write"),
            () = node.saw("vcsWriteLease agentProfiles") => {}
        }
        std::fs::write(setup.directory.join("nguoi-review.json"), GOOD).unwrap();
        drop(nodes_turn);
        assert_eq!(creating.await.unwrap().id, "nguoi-review-2");
        // The answer waits for the give-back, after which Node knows the new profile.
        assert!(node.agent_profiles.try_lock().is_ok());
        let snapshot = setup.profiles.list().await.unwrap();
        assert_eq!(ids(&snapshot), ["nguoi-review", "nguoi-review-2"]);
        assert_eq!(snapshot.profiles[0].file.fields.name, "Good");
    }

    #[tokio::test]
    async fn leaves_ids_of_files_deleted_by_hand_for_node_to_retire() {
        let node = FakeNode::new();
        let setup = setup_beside(Some(Arc::clone(&node.calls)), &[("good.json", GOOD)]).await;
        std::fs::remove_file(setup.directory.join("good.json")).unwrap();
        assert!(ids(&setup.profiles.list().await.unwrap()).is_empty());
        assert!(!setup.directory.join(RETIRED_IDS_FILE).exists());
        node.refuse(true);
        assert_eq!(
            reason(setup.profiles.create(reviewer()).await),
            AgentProfileErrorReason::Unavailable
        );
        assert!(!setup.directory.join("nguoi-review.json").exists());
    }
}
