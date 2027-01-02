#![allow(dead_code)]

//! Port of `apps/server/src/marketplace/MarketplaceManager.ts`. Node still answers what this
//! cannot answer like it. A file can change under a request, so one may be handed back after its
//! first write; each operation can be repeated, and Node then does the whole of it.
//!
//! Node writes the same library, so an operation holds a [`SharedFileTurn`] from its first library
//! write to its end. Secrets need none: each is its own file, replaced whole.

pub mod connection_test;
mod library;
pub mod rpc;

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime};

use futures::StreamExt;
use futures::future::BoxFuture;
use futures::stream::{self, BoxStream};
use ortres_protocol::Failure;
use ortres_shared::js_text::js_trim;
use serde_json::{Map, Value, json};
use tokio::sync::watch;

use super::stats::{FetchStats, Refresh};
use super::{INHERITED, Marketplace};
use crate::agent_profiles::agent_profile_service::{
    AgentProfileError, AgentProfileFields, AgentProfileService,
};
use crate::auth_server_secret_store::{SecretStoreError, ServerSecretStore};
use crate::methods::{Deferred, hand_back_because, is_untrimmed};
use crate::node_calls::NodeCalls;
use crate::provider::unavailable_provider_snapshot::now_iso;
use crate::shared_file_turn::{SharedFileTurn, SharedFiles, take_turn};
use crate::watch_directory_replacements::{AbortOnDrop, watch_directory_contents};
use connection_test::{Fetch, IntegrationCheck};
use library::{Library, bounded, dashed, slug_of};

// From `packages/contracts/src/agentProfile.ts`.
const AGENT_PROFILE_NAME_MAX_LENGTH: usize = 64;
const AGENT_PROFILE_DESCRIPTION_MAX_LENGTH: usize = 280;
const AGENT_PROFILE_INSTRUCTIONS_MAX_LENGTH: usize = 16_000;
/// A save emits several events, and a watch can fire before content is flushed.
const WATCH_DEBOUNCE: Duration = Duration::from_millis(150);

const NOT_INSTALLED: &str = "This resource is not installed.";
const NO_LONGER_EXISTS: &str = "This marketplace item no longer exists.";
const DISABLED: &str = "Disabled in the marketplace.";
const ADD_CREDENTIAL: &str = "Add a credential to connect this integration.";
const TEST_TO_DISCOVER: &str = "Configuration saved. Test the server to discover tools.";

/// `MarketplaceError`, or a request only Node answers as Node does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MarketplaceFailure {
    Error { detail: String },
    Deferred(Deferred),
}

impl MarketplaceFailure {
    fn detail(detail: &str) -> Self {
        Self::Error {
            detail: error_detail(detail),
        }
    }
}

/// The detail `fsEffect` gives a failure.
fn error_detail(detail: &str) -> String {
    let mut detail = bounded(detail);
    if detail.is_empty() {
        detail.push_str("Marketplace operation failed.");
    }
    detail
}

impl From<MarketplaceFailure> for Failure {
    fn from(failure: MarketplaceFailure) -> Self {
        match failure {
            MarketplaceFailure::Error { detail } => {
                Self::Fail(json!({ "_tag": "MarketplaceError", "detail": detail }))
            }
            MarketplaceFailure::Deferred(reason) => hand_back_because(reason),
        }
    }
}

type Outcome<T> = Result<T, MarketplaceFailure>;

fn error<T>(detail: impl Into<String>) -> Outcome<T> {
    Err(MarketplaceFailure::Error {
        detail: detail.into(),
    })
}

/// A key a plain JavaScript object keeps in place and as its own.
fn is_plain_key(key: &str) -> bool {
    !key.is_empty()
        && is_untrimmed(key)
        && !key.bytes().all(|byte| byte.is_ascii_digit())
        && !INHERITED.contains(&key)
}

/// `AgentProfileService`, once something needs it.
pub type GetAgentProfiles = Arc<
    dyn Fn() -> BoxFuture<'static, Result<Arc<AgentProfileService>, AgentProfileError>>
        + Send
        + Sync,
>;

pub struct MarketplaceServices {
    pub marketplace: Arc<Marketplace>,
    /// `os.homedir()` of the Node server.
    pub home_directory: String,
    pub secrets_directory: PathBuf,
    pub agent_profiles: GetAgentProfiles,
    pub fetch: Fetch,
    pub fetch_stats: FetchStats,
    /// Node, when it runs beside this server and writes the same library.
    pub node: Option<Arc<NodeCalls>>,
}

/// `MarketplaceManager`.
pub struct MarketplaceManager {
    library: Option<Library>,
    secrets_directory: PathBuf,
    agent_profiles: GetAgentProfiles,
    fetch: Fetch,
    fetch_stats: FetchStats,
    stats: Refresh,
    node: Option<Arc<NodeCalls>>,
    changes: Arc<watch::Sender<Option<Value>>>,
    watcher: OnceLock<AbortOnDrop>,
}

/// An operation's turn at the library, taken at its first write.
#[derive(Default)]
struct LibraryTurn {
    turn: Option<SharedFileTurn>,
    /// Then nothing is handed back: Node would run the operation a second time.
    wrote: bool,
}

impl LibraryTurn {
    fn written<T>(&mut self, outcome: Outcome<T>) -> Outcome<T> {
        match outcome {
            Err(MarketplaceFailure::Deferred(_)) if self.wrote => {
                Err(MarketplaceFailure::detail(""))
            }
            outcome => {
                self.wrote |= outcome.is_ok();
                outcome
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Assignment {
    pub scope: String,
    pub project_ids: Vec<String>,
    pub agent_ids: Vec<String>,
}

impl Assignment {
    /// The assignment `effectiveMarketplaceScope` leaves: only MCP servers honour a narrower
    /// scope.
    fn effective(self, category: Option<&Value>) -> Self {
        let scope = match category {
            Some(category) if category != "mcp" => "global".to_owned(),
            _ => self.scope,
        };
        Self {
            project_ids: if scope == "project" {
                self.project_ids
            } else {
                Vec::new()
            },
            agent_ids: if scope == "agent" {
                self.agent_ids
            } else {
                Vec::new()
            },
            scope,
        }
    }
}

/// `MarketplaceKeyValue`s, in order.
pub type Credentials = Vec<(String, String)>;

/// `parseCredentials`.
fn parse_credentials(input: &Credentials) -> Map<String, Value> {
    (input.iter())
        .map(|(key, value)| (key.clone(), js_trim(value)))
        .filter(|(_, value)| !value.is_empty())
        .map(|(key, value)| (key, Value::from(value)))
        .collect()
}

/// The labels of the fields that are required and not given.
fn missing_labels(fields: &Value, credentials: &Map<String, Value>) -> Option<String> {
    let missing: Vec<_> = (fields.as_array().into_iter().flatten())
        .filter(|field| {
            field["required"] == true
                && !(field["key"].as_str()).is_some_and(|key| credentials.contains_key(key))
        })
        .filter_map(|field| field["label"].as_str())
        .collect();
    (!missing.is_empty()).then(|| missing.join(", "))
}

fn missing_required(fields: &Value, credentials: &Map<String, Value>) -> Outcome<()> {
    match missing_labels(fields, credentials) {
        Some(labels) => error(format!("Missing required credential: {labels}.")),
        None => Ok(()),
    }
}

fn token(credentials: Option<&Map<String, Value>>) -> Option<String> {
    Some(credentials?.get("token")?.as_str()?.to_owned())
}

fn keys(credentials: &Map<String, Value>) -> Value {
    credentials.keys().cloned().collect()
}

fn text(value: &Value) -> Option<String> {
    value.as_str().map(str::to_owned)
}

/// `{ ...stored, ...fields }`.
fn patched(stored: &Value, fields: Value) -> Value {
    let mut stored = stored.clone();
    if let (Some(stored), Value::Object(fields)) = (stored.as_object_mut(), fields) {
        stored.extend(fields);
    }
    stored
}

/// The part of `text` that `text.slice(0, max)` keeps.
fn sliced(text: &str, max: usize) -> String {
    let units: Vec<u16> = text.encode_utf16().take(max).collect();
    String::from_utf16_lossy(&units)
}

/// `installationKey`. The category is part of the key so an integration and an MCP server with
/// the same slug (integration:github, mcp:github) never overwrite each other's credential.
fn installation_key(item_id: &str) -> String {
    format!("marketplace-{}", dashed(item_id))
}

/// `legacyInstallationKey`. Earlier builds keyed every category by slug only. It is still read for
/// existing installs and cleared on uninstall once no other item with the same slug remains.
fn legacy_installation_key(item_id: &str) -> String {
    format!("marketplace-{}", slug_of(item_id))
}

struct Health {
    health: String,
    message: Option<String>,
}

impl Health {
    fn new(health: &str, message: impl Into<String>) -> Self {
        Self {
            health: health.to_owned(),
            message: Some(message.into()),
        }
    }
}

async fn blocking<T: Send + 'static>(
    operation: impl FnOnce() -> Outcome<T> + Send + 'static,
) -> Outcome<T> {
    match tokio::task::spawn_blocking(operation).await {
        Ok(outcome) => outcome,
        Err(join) => Err(MarketplaceFailure::detail(&join.to_string())),
    }
}

/// `layerWithOptions`.
pub fn layer(services: MarketplaceServices) -> Arc<MarketplaceManager> {
    let MarketplaceServices {
        marketplace,
        home_directory,
        secrets_directory,
        agent_profiles,
        fetch,
        fetch_stats,
        node,
    } = services;
    let root = PathBuf::from(&marketplace.library_dir);
    // The skill links read `<data directory>/library`.
    let data_directory = (root.parent())
        .filter(|_| root.is_absolute() && root.file_name().is_some_and(|name| name == "library"))
        .and_then(Path::to_str)
        .map(str::to_owned);
    let library = data_directory
        .filter(|_| is_untrimmed(&marketplace.library_dir))
        .map(|data_directory| Library {
            root,
            data_directory,
            agents_skills_directory: Path::new(&home_directory).join(".agents").join("skills"),
            marketplace,
        });
    Arc::new(MarketplaceManager {
        library,
        secrets_directory,
        agent_profiles,
        fetch,
        fetch_stats,
        stats: Refresh::default(),
        node,
        changes: Arc::new(watch::Sender::new(None)),
        watcher: OnceLock::new(),
    })
}

impl MarketplaceManager {
    fn library(&self) -> Outcome<&Library> {
        (self.library.as_ref()).ok_or(MarketplaceFailure::Deferred(Deferred::Unsupported))
    }

    async fn read<T: Send + 'static>(
        &self,
        read: impl FnOnce(&Library) -> Outcome<T> + Send + 'static,
    ) -> Outcome<T> {
        let library = self.library()?.clone();
        blocking(move || read(&library)).await
    }

    /// A refused turn is handed back: nothing in the library has changed then.
    async fn take_turn(&self, turn: &mut LibraryTurn) -> Outcome<()> {
        match &turn.turn {
            Some(turn) if turn.is_held() => {}
            Some(_) => return Err(MarketplaceFailure::detail("")),
            None => {
                let taken = take_turn(self.node.as_ref(), SharedFiles::Library).await;
                turn.turn = Some(taken.ok_or(MarketplaceFailure::Deferred(Deferred::Lease))?);
            }
        }
        Ok(())
    }

    /// `withLibraryWrite`.
    async fn with_library_write<T: Send + 'static>(
        &self,
        turn: &mut LibraryTurn,
        write: impl FnOnce(&Library) -> Outcome<T> + Send + 'static,
    ) -> Outcome<T> {
        self.take_turn(turn).await?;
        let written = self.read(write).await;
        turn.written(written)
    }

    /// `withLibraryWrite` of a skill folder, then `syncAgentSkills`.
    async fn with_skill_write(
        &self,
        turn: &mut LibraryTurn,
        write: impl FnOnce(&Library) -> Outcome<bool> + Send + 'static,
    ) -> Outcome<()> {
        self.take_turn(turn).await?;
        let written = self.read(write).await;
        if turn.written(written)? {
            self.library()?.sync_agent_skills().await;
        }
        Ok(())
    }

    fn find_item(&self, item_id: &str) -> Outcome<Option<Value>> {
        self.library()?.find_item(item_id)
    }

    async fn read_installation(&self, item_id: &str) -> Outcome<Option<Value>> {
        let state = self.read(Library::read_state).await?;
        Ok(state.get(item_id).cloned())
    }

    /// The item and its record, or `This resource is not installed.`
    async fn installed(&self, item_id: &str) -> Outcome<(Value, Value)> {
        let item = self.find_item(item_id)?;
        let current = self.read_installation(item_id).await?;
        match item.zip(current) {
            Some(installed) => Ok(installed),
            None => error(NOT_INSTALLED),
        }
    }

    async fn save_updated_state(
        &self,
        turn: &mut LibraryTurn,
        item_id: &str,
        update: impl FnOnce(Option<&Value>) -> Option<Value> + Send + 'static,
    ) -> Outcome<Value> {
        let item_id = item_id.to_owned();
        self.with_library_write(turn, move |library| {
            library.save_updated_state(&item_id, update)
        })
        .await
    }

    /// `saveUpdatedState` of an item that may have been uninstalled meanwhile.
    async fn patch_state(
        &self,
        turn: &mut LibraryTurn,
        item_id: &str,
        fields: Value,
    ) -> Outcome<Value> {
        self.save_updated_state(turn, item_id, |stored| {
            stored.map(|stored| patched(stored, fields))
        })
        .await
    }

    async fn with_secrets<T: Send + 'static>(
        &self,
        operation: impl FnOnce(&ServerSecretStore) -> Result<T, SecretStoreError> + Send + 'static,
        failure: &'static str,
    ) -> Outcome<T> {
        let directory = self.secrets_directory.clone();
        blocking(move || {
            ServerSecretStore::open(directory)
                .and_then(|secrets| operation(&secrets))
                .or_else(|_| error(failure))
        })
        .await
    }

    async fn save_secret(&self, item_id: &str, credentials: &Map<String, Value>) -> Outcome<()> {
        let key = installation_key(item_id);
        let secret = Value::Object(credentials.clone()).to_string();
        self.with_secrets(
            move |secrets| secrets.set(&key, secret.as_bytes()),
            "Could not store the credential in the secure secret store.",
        )
        .await
    }

    async fn read_secret(&self, item_id: &str) -> Outcome<Option<Map<String, Value>>> {
        let (key, legacy) = (installation_key(item_id), legacy_installation_key(item_id));
        let secret = self.with_secrets(
            // Installs made before the key named the category still hold their credential under
            // the slug-only key, so read that until the item is reconfigured.
            move |secrets| match secrets.get(&key)? {
                None => secrets.get(&legacy),
                secret => Ok(secret),
            },
            "Could not read the integration credential from the secure secret store.",
        );
        let Some(secret) = secret.await? else {
            return Ok(None);
        };
        match serde_json::from_slice(&secret) {
            Ok(Value::Object(credentials))
                if (credentials.iter())
                    .all(|(key, value)| is_plain_key(key) && value.is_string()) =>
            {
                Ok(Some(credentials))
            }
            Ok(Value::Object(credentials)) if ortres_fs::collation::alone() => {
                Ok(Some(credentials))
            }
            Ok(Value::Object(_) | Value::Array(_)) | Err(_) if !ortres_fs::collation::alone() => {
                Err(MarketplaceFailure::Deferred(Deferred::Unsupported))
            }
            Ok(_) | Err(_) => Ok(None),
        }
    }

    async fn remove_secret(&self, item_id: &str) {
        let key = installation_key(item_id);
        let removed = self
            .with_secrets(move |secrets| secrets.remove(&key), "")
            .await;
        let Ok(state) = self.read(Library::read_state).await else {
            return;
        };
        // The legacy key was shared by every item with the same slug; keep it while another
        // installed item still reads through it.
        let shared =
            (state.keys()).any(|other| other != item_id && slug_of(other) == slug_of(item_id));
        if removed.is_ok() && !shared {
            let legacy = legacy_installation_key(item_id);
            let _ = (self.with_secrets(move |secrets| secrets.remove(&legacy), "")).await;
        }
    }

    async fn run_integration_test(&self, item_id: &str, token: &str) -> Outcome<IntegrationCheck> {
        (connection_test::test_integration(&self.fetch, item_id, token).await)
            .map_err(|detail| MarketplaceFailure::detail(&detail))
    }

    pub async fn list(&self) -> Outcome<Value> {
        self.read(|library| library.snapshot(&library.read_state()?))
            .await
    }

    /// `installAgentProfile`. Uninstalling keeps the profile, and a later install reuses it, so
    /// user edits survive both. The template files are on disk even when the profile cannot be
    /// created, so report the failure in health instead of calling the install a success.
    async fn install_agent_profile(&self, item: &Value) -> Health {
        match self.create_agent_profile(item).await {
            Ok(message) => Health::new("ready", message),
            Err(error) => Health::new(
                "error",
                format!("Template installed, but its agent profile was not created: {error}"),
            ),
        }
    }

    async fn create_agent_profile(&self, item: &Value) -> Result<&'static str, AgentProfileError> {
        let field = |value: &Value, max| sliced(value.as_str().unwrap_or_default(), max);
        let name = field(&item["name"], AGENT_PROFILE_NAME_MAX_LENGTH);
        let name = js_trim(&name).to_owned();
        let profiles = (self.agent_profiles)().await?;
        let snapshot = profiles.list().await?;
        if (snapshot.profiles.iter()).any(|profile| profile.file.fields.name == name) {
            return Ok(
                "Template installed. Its agent profile is in Settings; assign its recommended capabilities.",
            );
        }
        let fields = AgentProfileFields {
            name,
            description: Some(field(
                &item["summary"],
                AGENT_PROFILE_DESCRIPTION_MAX_LENGTH,
            )),
            instructions: field(
                &item["agentTemplate"]["instructions"],
                AGENT_PROFILE_INSTRUCTIONS_MAX_LENGTH,
            ),
            ..AgentProfileFields::default()
        };
        profiles.create(fields).await?;
        Ok(
            "Template installed as an agent profile. Assign its recommended capabilities before use.",
        )
    }

    pub async fn install(
        &self,
        item_id: &str,
        assignment: Assignment,
        credentials: &Credentials,
    ) -> Outcome<Value> {
        let mut turn = LibraryTurn::default();
        let Some(item) = self.find_item(item_id)? else {
            return error(NO_LONGER_EXISTS);
        };
        if self.read_installation(item_id).await?.is_none() {
            let installing = item.clone();
            let conflict = self.read(move |library| library.foreign_entry(&installing));
            if let Some(conflict) = conflict.await? {
                return error(conflict);
            }
        }
        let mut credentials = parse_credentials(credentials);
        let mut account_label = None;
        let writing = item.clone();
        let health = match item["category"].as_str() {
            Some("integration") => {
                missing_required(&item["integration"]["credentials"], &credentials)?;
                let token = token(Some(&credentials))
                    .ok_or(MarketplaceFailure::Deferred(Deferred::Unsupported))?;
                let checked = self.run_integration_test(item_id, &token).await?;
                self.save_secret(item_id, &credentials).await?;
                account_label = Some(checked.account_label);
                Health {
                    health: "connected".to_owned(),
                    message: checked.message,
                }
            }
            Some("mcp") => {
                // Keep a stored token when the form supplies none, instead of rewriting mcp.json
                // without env and leaving a previously connected server broken.
                let mut given = self.read_secret(item_id).await?.unwrap_or_default();
                given.extend(credentials);
                credentials = given;
                missing_required(&item["mcp"]["requiredEnv"], &credentials)?;
                if !credentials.is_empty() {
                    self.save_secret(item_id, &credentials).await?;
                }
                let env = credentials.clone();
                self.with_library_write(&mut turn, move |library| {
                    library.write_mcp_server(&writing, &env, true)
                })
                .await?;
                Health::new("ready", TEST_TO_DISCOVER)
            }
            Some("skill") => {
                self.with_skill_write(&mut turn, move |library| {
                    library.write_skill(&writing, true).map(|()| true)
                })
                .await?;
                Health::new("ready", "Installed in the shared app skill library.")
            }
            Some("agent-template") => {
                self.with_library_write(&mut turn, move |library| library.write_template(&writing))
                    .await?;
                self.install_agent_profile(&item).await
            }
            _ => return Err(MarketplaceFailure::Deferred(Deferred::Unsupported)),
        };
        let timestamp = now_iso();
        let assignment = assignment.effective(Some(&item["category"]));
        let connected = health.health == "connected";
        let id = item_id.to_owned();
        self.save_updated_state(&mut turn, item_id, move |current| {
            let installed_at = current.map(|current| current["installedAt"].clone());
            Some(json!({
                "itemId": id,
                "version": item["version"],
                "installedAt": installed_at.unwrap_or_else(|| Value::from(timestamp.as_str())),
                "updatedAt": timestamp,
                "enabled": true,
                "scope": assignment.scope,
                "projectIds": assignment.project_ids,
                "agentIds": assignment.agent_ids,
                "health": health.health,
                "healthMessage": health.message,
                "accountLabel": account_label,
                "configuredCredentialKeys": keys(&credentials),
                "tools": [],
                "lastCheckedAt": connected.then_some(timestamp.as_str()),
            }))
        })
        .await
    }

    pub async fn configure(&self, item_id: &str, input: &Credentials) -> Outcome<Value> {
        let mut turn = LibraryTurn::default();
        let Some(item) = self.find_item(item_id)? else {
            return error(NO_LONGER_EXISTS);
        };
        let Some(current) = self.read_installation(item_id).await? else {
            return error("Install this resource before configuring it.");
        };
        // A credential submitted with an empty value means "remove the saved secret for this key",
        // not "leave it alone".
        let set = parse_credentials(input);
        let cleared = |key: &str| {
            (input.iter()).any(|(given, value)| given == key && js_trim(value).is_empty())
        };
        let mut credentials = self.read_secret(item_id).await?.unwrap_or_default();
        credentials.retain(|key, _| !cleared(key));
        credentials.extend(set.clone());
        let enabled = current["enabled"] == true;
        let mut account_label = current["accountLabel"].clone();
        let mut last_checked_at = current["lastCheckedAt"].clone();
        let when_enabled = |message: &str| {
            if enabled {
                Health::new("ready", message)
            } else {
                Health::new("disabled", DISABLED)
            }
        };
        let writing = item.clone();
        let health = match item["category"].as_str() {
            Some("integration") => {
                let health = match token(Some(&set)) {
                    None if !cleared("token") => {
                        return error("Enter a new credential to reconnect this integration.");
                    }
                    Some(token) => {
                        let checked = self.run_integration_test(item_id, &token).await?;
                        account_label = Value::from(checked.account_label);
                        last_checked_at = Value::from(now_iso());
                        Health {
                            health: "connected".to_owned(),
                            message: checked.message,
                        }
                    }
                    None => {
                        account_label = Value::Null;
                        Health::new("needs-setup", ADD_CREDENTIAL)
                    }
                };
                self.save_secret(item_id, &credentials).await?;
                health
            }
            Some("mcp") => {
                self.save_secret(item_id, &credentials).await?;
                let env = credentials.clone();
                self.with_library_write(&mut turn, move |library| {
                    library.write_mcp_server(&writing, &env, enabled)
                })
                .await?;
                match missing_labels(&item["mcp"]["requiredEnv"], &credentials) {
                    Some(labels) if enabled => {
                        Health::new("needs-setup", format!("Missing {labels}."))
                    }
                    _ => when_enabled(TEST_TO_DISCOVER),
                }
            }
            Some("skill") => {
                self.with_skill_write(&mut turn, move |library| {
                    library.write_skill(&writing, enabled).map(|()| true)
                })
                .await?;
                when_enabled("Skill files refreshed.")
            }
            _ => {
                self.with_library_write(&mut turn, move |library| library.write_template(&writing))
                    .await?;
                when_enabled("Template configuration refreshed.")
            }
        };
        let fields = json!({
            "updatedAt": now_iso(),
            "health": health.health,
            "healthMessage": health.message,
            "accountLabel": account_label,
            "configuredCredentialKeys": keys(&credentials),
            "lastCheckedAt": last_checked_at,
        });
        self.patch_state(&mut turn, item_id, fields).await
    }

    pub async fn assign(&self, item_id: &str, assignment: Assignment) -> Outcome<Value> {
        let mut turn = LibraryTurn::default();
        if self.read_installation(item_id).await?.is_none() {
            return error(NOT_INSTALLED);
        }
        let item = self.find_item(item_id)?;
        let assignment = assignment.effective(item.as_ref().map(|item| &item["category"]));
        if assignment.scope == "project" && assignment.project_ids.is_empty() {
            return error("Select at least one project for this scope.");
        }
        if assignment.scope == "agent" && assignment.agent_ids.is_empty() {
            return error("Select at least one agent for this scope.");
        }
        let fields = json!({
            "updatedAt": now_iso(),
            "scope": assignment.scope,
            "projectIds": assignment.project_ids,
            "agentIds": assignment.agent_ids,
        });
        self.patch_state(&mut turn, item_id, fields).await
    }

    pub async fn set_enabled(&self, item_id: &str, enabled: bool) -> Outcome<Value> {
        let mut turn = LibraryTurn::default();
        let (item, current) = self.installed(item_id).await?;
        let connected = || Health {
            health: "connected".to_owned(),
            message: text(&current["healthMessage"]).or_else(|| Some("Connected.".to_owned())),
        };
        let was_connected = current["health"] == "connected";
        let when_enabled = match item["category"].as_str() {
            Some("mcp") => {
                let credentials = self.read_secret(item_id).await?.unwrap_or_default();
                let missing = missing_labels(&item["mcp"]["requiredEnv"], &credentials);
                self.with_library_write(&mut turn, move |library| {
                    library.write_mcp_server(&item, &credentials, enabled)
                })
                .await?;
                match missing {
                    Some(labels) => Health::new("needs-setup", format!("Missing {labels}.")),
                    None if was_connected => connected(),
                    None => Health::new("ready", TEST_TO_DISCOVER),
                }
            }
            Some("integration") => {
                let credentials = self.read_secret(item_id).await?;
                if token(credentials.as_ref()).is_none() {
                    Health::new("needs-setup", ADD_CREDENTIAL)
                } else if was_connected {
                    connected()
                } else {
                    Health::new(
                        "ready",
                        "Test the integration to verify the saved credential.",
                    )
                }
            }
            category => {
                if category == Some("skill") {
                    let id = item_id.to_owned();
                    self.with_skill_write(&mut turn, move |library| {
                        library.set_skill_enabled(&id, enabled).map(|()| true)
                    })
                    .await?;
                }
                Health::new("ready", "Enabled in the marketplace.")
            }
        };
        let health = if enabled {
            when_enabled
        } else {
            Health::new("disabled", DISABLED)
        };
        let fields = json!({
            "updatedAt": now_iso(),
            "enabled": enabled,
            "health": health.health,
            "healthMessage": health.message,
        });
        self.patch_state(&mut turn, item_id, fields).await
    }

    pub async fn set_tool(&self, item_id: &str, tool: &str, enabled: bool) -> Outcome<Value> {
        let mut turn = LibraryTurn::default();
        let Some(current) = self.read_installation(item_id).await? else {
            return error("This MCP server is not installed.");
        };
        let named = |tools: &Value, name: &str| {
            (tools.as_array().into_iter().flatten()).any(|tool| tool["name"] == name)
        };
        if !named(&current["tools"], tool) {
            return error("The server did not discover that tool.");
        }
        let tool = tool.to_owned();
        self.save_updated_state(&mut turn, item_id, move |stored| {
            let stored = stored?;
            let tools: Vec<_> = (stored["tools"].as_array().into_iter().flatten())
                .map(|stored| {
                    if stored["name"] == tool.as_str() {
                        patched(stored, json!({ "enabled": enabled }))
                    } else {
                        stored.clone()
                    }
                })
                .collect();
            let fields = json!({ "updatedAt": now_iso(), "tools": tools });
            Some(patched(stored, fields))
        })
        .await
    }

    /// `discoverMcpTools`.
    async fn discover_mcp_tools(
        &self,
        mcp: &Value,
        credentials: &Map<String, Value>,
    ) -> Result<Vec<Value>, String> {
        if !mcp.is_object() {
            return Err("This resource has no MCP configuration.".to_owned());
        }
        if mcp["transport"] == "stdio" {
            let command =
                (mcp["command"].as_str()).ok_or("The MCP server has no command to start.")?;
            let args: Vec<_> = (mcp["args"].as_array().into_iter().flatten())
                .filter_map(text)
                .collect();
            let env = (credentials.iter())
                .filter_map(|(key, value)| Some((key.clone(), text(value)?)))
                .collect();
            return connection_test::run_stdio_handshake(command, &args, env).await;
        }
        let url = (mcp["url"].as_str()).ok_or("The remote MCP server has no URL.")?;
        let headers = connection_test::mcp_request_headers(mcp.get("headers"), credentials);
        connection_test::run_http_initialize(&self.fetch, url, &headers).await?;
        // This build validates the HTTP handshake but only lists tools over stdio; seed the
        // catalog's declared tools so the user can still turn them off.
        Ok(mcp["tools"].as_array().cloned().unwrap_or_default())
    }

    async fn test_mcp(&self, item: &Value, current: &Value) -> Outcome<Value> {
        let id = item["id"].as_str().unwrap_or_default();
        let credentials = self.read_secret(id).await?.unwrap_or_default();
        let mcp = &item["mcp"];
        let discovered = match self.discover_mcp_tools(mcp, &credentials).await {
            Ok(discovered) => discovered,
            // A failed test is recorded, so the card stops showing an earlier "connected".
            Err(detail) => {
                let detail = error_detail(&detail);
                return Ok(test_result(
                    "error",
                    &detail,
                    None,
                    current["tools"].clone(),
                ));
            }
        };
        let count = discovered.len();
        let plural = if count == 1 { "" } else { "s" };
        let message = if count == 0 {
            "Connected, but the server reported no tools.".to_owned()
        } else if mcp["transport"] == "http" {
            format!(
                "Connected. Seeded {count} catalog tool{plural}; live discovery over HTTP is not available yet."
            )
        } else {
            format!("Connected. Discovered {count} tool{plural}.")
        };
        let previous = |name: &Value| {
            let tools = current["tools"].as_array()?;
            // As in a `Map` of them, the last one named so counts.
            let tool = tools.iter().rev().find(|tool| tool["name"] == *name)?;
            Some(tool["enabled"].clone())
        };
        let tools: Vec<_> = (discovered.iter())
            .map(|tool| {
                let enabled = previous(&tool["name"]).unwrap_or(Value::Bool(true));
                patched(tool, json!({ "enabled": enabled }))
            })
            .collect();
        Ok(test_result("connected", &message, None, tools.into()))
    }

    pub async fn test(&self, item_id: &str) -> Outcome<Value> {
        let mut turn = LibraryTurn::default();
        let (item, current) = self.installed(item_id).await?;
        if current["enabled"] != true {
            let mut result = test_result(
                "disabled",
                "Enable this resource before testing it.",
                None,
                current["tools"].clone(),
            );
            result["accountLabel"] = current["accountLabel"].clone();
            return Ok(encode_test_result(result));
        }
        let none = || Value::Array(Vec::new());
        let id = item_id.to_owned();
        let result = match item["category"].as_str() {
            Some("integration") => match token(self.read_secret(item_id).await?.as_ref()) {
                None => test_result("needs-setup", ADD_CREDENTIAL, None, none()),
                Some(token) => {
                    let checked = self.run_integration_test(item_id, &token).await?;
                    let message = checked.message.unwrap_or_default();
                    test_result("connected", &message, Some(checked.account_label), none())
                }
            },
            Some("mcp") => self.test_mcp(&item, &current).await?,
            Some("skill") => {
                if self.read(move |library| Ok(library.has_skill(&id))).await? {
                    let message = "Skill files are present in the app library.";
                    test_result("ready", message, None, none())
                } else {
                    let message = "The skill folder is missing. Reinstall or update it.";
                    test_result("error", message, None, none())
                }
            }
            _ => {
                let exists = self.read(move |library| Ok(library.template(&id).exists()));
                if exists.await? {
                    test_result("ready", "Agent template is installed.", None, none())
                } else {
                    let message = "The agent template file is missing. Reinstall it.";
                    test_result("error", message, None, none())
                }
            }
        };
        let fields = json!({
            "updatedAt": now_iso(),
            "health": result["health"],
            "healthMessage": result["message"],
            "accountLabel": result["accountLabel"],
            "tools": result["tools"],
            "lastCheckedAt": result["checkedAt"],
        });
        self.patch_state(&mut turn, item_id, fields).await?;
        Ok(encode_test_result(result))
    }

    pub async fn update(&self, item_id: &str) -> Outcome<Value> {
        let mut turn = LibraryTurn::default();
        let (item, current) = self.installed(item_id).await?;
        let enabled = current["enabled"] == true;
        let health = if current["health"] == "connected" {
            "connected"
        } else {
            "ready"
        };
        let updated = |health: &str| Health::new(health, "Updated to the current catalog version.");
        let writing = item.clone();
        let health = match item["category"].as_str() {
            Some("mcp") => {
                let credentials = self.read_secret(item_id).await?.unwrap_or_default();
                let missing = missing_labels(&item["mcp"]["requiredEnv"], &credentials);
                self.with_library_write(&mut turn, move |library| {
                    library.write_mcp_server(&writing, &credentials, enabled)
                })
                .await?;
                match missing {
                    Some(labels) => Health::new("needs-setup", format!("Missing {labels}.")),
                    None => updated(health),
                }
            }
            Some("skill") => {
                self.with_skill_write(&mut turn, move |library| {
                    library.write_skill(&writing, enabled).map(|()| true)
                })
                .await?;
                updated("ready")
            }
            Some("agent-template") => {
                self.with_library_write(&mut turn, move |library| library.write_template(&writing))
                    .await?;
                updated("ready")
            }
            _ if enabled => {
                let credentials = self.read_secret(item_id).await?;
                if token(credentials.as_ref()).is_none() {
                    Health::new("needs-setup", ADD_CREDENTIAL)
                } else {
                    updated(health)
                }
            }
            _ => updated("ready"),
        };
        // Rewriting files must not make a disabled resource look live again.
        let health = if enabled {
            health
        } else {
            Health::new("disabled", DISABLED)
        };
        let fields = json!({
            "version": item["version"],
            "updatedAt": now_iso(),
            "health": health.health,
            "healthMessage": health.message,
        });
        self.patch_state(&mut turn, item_id, fields).await
    }

    pub async fn uninstall(&self, item_id: &str) -> Outcome<Value> {
        let mut turn = LibraryTurn::default();
        let Some(item) = self.find_item(item_id)? else {
            return error(NO_LONGER_EXISTS);
        };
        // Nothing to remove, and a same-named library entry is not Marketplace's to delete.
        if self.read_installation(item_id).await?.is_none() {
            return self.list().await;
        }
        let id = item_id.to_owned();
        match item["category"].as_str() {
            Some("mcp") => {
                self.with_library_write(&mut turn, move |library| library.remove_mcp_server(&id))
                    .await?;
            }
            Some("skill") => {
                self.with_skill_write(&mut turn, move |library| library.remove_skill(&item))
                    .await?;
            }
            Some("agent-template") => {
                self.with_library_write(&mut turn, move |library| library.remove_template(&id))
                    .await?;
            }
            _ => {}
        }
        // Every category may hold a credential; leaving one behind lets a reinstall without a
        // token keep testing as Connected against the old secret.
        self.remove_secret(item_id).await;
        self.save_updated_state(&mut turn, item_id, |_| None).await
    }

    /// The marketplace state and library can change outside this server (CLI, another client), so
    /// watch the disk and publish a fresh snapshot to subscribed clients.
    fn watch_library(&self, library: &Library) {
        self.watcher.get_or_init(|| {
            if let Err(error) = std::fs::create_dir_all(&library.root) {
                tracing::warn!(%error, "could not create the marketplace library");
            }
            // Registered here, so no change slips between a first snapshot and the first event.
            let mut events = watch_directory_contents(&library.root);
            let (library, changes) = (library.clone(), Arc::clone(&self.changes));
            AbortOnDrop(tokio::spawn(async move {
                // The first event says the watch is ready.
                events.next().await;
                while events.next().await.is_some() {
                    while let Ok(Some(_)) =
                        tokio::time::timeout(WATCH_DEBOUNCE, events.next()).await
                    {
                    }
                    let library = library.clone();
                    let read = move || library.snapshot(&library.read_state()?);
                    match blocking(read).await {
                        Ok(snapshot) => {
                            changes.send_replace(Some(snapshot));
                        }
                        Err(error) => {
                            tracing::warn!(?error, "could not read the changed marketplace");
                        }
                    }
                }
            }))
        });
    }

    /// Brings the star counts up to date in the background, and shows them to who is subscribed.
    fn refresh_stats(self: &Arc<Self>) {
        let manager = Arc::clone(self);
        tokio::spawn(async move {
            let Ok(file) = manager.library().map(Library::stats_file) else {
                return;
            };
            let fetch = Arc::clone(&manager.fetch_stats);
            if manager.stats.run(file, fetch, SystemTime::now()).await
                && let Ok(snapshot) = manager.list().await
            {
                manager.changes.send_replace(Some(snapshot));
            }
        });
    }

    /// `streamChanges`: the current snapshot, then one per change to the state file or library.
    pub fn stream_changes(self: &Arc<Self>) -> BoxStream<'static, Outcome<Value>> {
        let manager = Arc::clone(self);
        stream::once(async move {
            let library = manager.library()?;
            manager.watch_library(library);
            let mut changes = manager.changes.subscribe();
            changes.mark_unchanged();
            manager.refresh_stats();
            let first = manager.read(|library| {
                library.snapshot(&match library.read_state() {
                    Err(MarketplaceFailure::Deferred(Deferred::Io)) => Map::new(),
                    Err(_) if ortres_fs::collation::alone() => Map::new(),
                    state => state?,
                })
            });
            let first = first.await?;
            // Holding the manager keeps its watcher.
            let later = stream::unfold((changes, manager), |(mut changes, manager)| async move {
                changes.changed().await.ok()?;
                let snapshot = changes.borrow_and_update().clone()?;
                Some((Ok(snapshot), (changes, manager)))
            });
            Ok::<_, MarketplaceFailure>(stream::once(async move { Ok(first) }).chain(later).boxed())
        })
        .map(|started| match started {
            Ok(changes) => changes,
            Err(failure) => stream::once(async move { Err(failure) }).boxed(),
        })
        .flatten()
        .boxed()
    }
}

fn test_result(health: &str, message: &str, account_label: Option<String>, tools: Value) -> Value {
    json!({
        "health": health,
        "message": message,
        "accountLabel": account_label,
        "tools": tools,
        "checkedAt": now_iso(),
    })
}

/// `MarketplaceTestResult` as the RPC encodes it: a tool's own fields only.
fn encode_test_result(mut result: Value) -> Value {
    let tools: Vec<_> = (result["tools"].as_array().into_iter().flatten())
        .map(|tool| {
            json!({
                "name": tool["name"],
                "description": tool["description"],
                "enabled": tool["enabled"],
            })
        })
        .collect();
    result["tools"] = tools.into();
    result
}

#[cfg(test)]
#[path = "manager_tests.rs"]
mod manager_tests;
