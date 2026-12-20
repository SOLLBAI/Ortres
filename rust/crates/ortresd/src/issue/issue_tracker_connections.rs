#![allow(dead_code)]

//! Port of `apps/server/src/issue/IssueTrackerConnections.ts`.
//!
//! Standalone issue trackers as Settings manages them: one credential per tracker account in
//! the secret store, and the per-project binding that puts an account's scope beside the
//! project's git-host issues.

use std::sync::{Arc, Mutex};

use indexmap::IndexMap;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::Mutex as AsyncMutex;

use crate::issue::issue_tracker_host_live::{
    issue_tracker_base_url_secret_name, issue_tracker_secret_name,
};
use crate::issue::issue_tracker_registry::IssueTrackerRegistry;
use crate::server_issue_tracker::{
    IssueTrackerAccountId, IssueTrackerError, IssueTrackerErrorReason, IssueTrackerKind,
    IssueTrackerScope, StandaloneIssueTrackerApi, StandaloneIssueTrackerDescriptor,
};
use ortres_store::issue_tracker_bindings::{
    AccountRow, BindingRow, IssueTrackerBindingsRepository,
};

const DEFAULT_DETAIL: &str = "The issue tracker request failed.";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueTrackerProjectBinding {
    pub tracker: IssueTrackerKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_id: Option<IssueTrackerAccountId>,
    pub scope: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub additional_scopes: Vec<String>,
}

impl IssueTrackerProjectBinding {
    fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }

    fn from_value(value: &Value) -> Option<Self> {
        serde_json::from_value(value.clone()).ok()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueTrackerConnection {
    #[serde(flatten)]
    pub descriptor: StandaloneIssueTrackerDescriptor,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_id: Option<IssueTrackerAccountId>,
    pub connected: bool,
    pub account: Option<String>,
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    pub scopes: Vec<IssueTrackerScope>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueTrackerConnectionList {
    pub trackers: Vec<IssueTrackerConnection>,
    pub accounts: Vec<IssueTrackerConnection>,
    pub bindings: IndexMap<String, IssueTrackerProjectBinding>,
    pub account_bindings: IndexMap<String, IssueTrackerProjectBinding>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueTrackerConnectInput {
    pub tracker: IssueTrackerKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<IssueTrackerAccountId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub add_account: Option<bool>,
    pub token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueTrackerBindProjectInput {
    pub project_id: String,
    pub binding: Option<IssueTrackerProjectBinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<IssueTrackerAccountId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum IssueTrackerConnectionErrorReason {
    UnknownTracker,
    Rejected,
    Failed,
}

#[derive(Debug, Clone, PartialEq)]
pub struct IssueTrackerConnectionError {
    pub tracker: IssueTrackerKind,
    pub reason: IssueTrackerConnectionErrorReason,
    pub detail: String,
    pub cause: Option<Box<Value>>,
}

impl IssueTrackerConnectionError {
    fn new(
        tracker: IssueTrackerKind,
        reason: IssueTrackerConnectionErrorReason,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            tracker,
            reason,
            detail: detail.into(),
            cause: None,
        }
    }

    fn with_cause(
        tracker: IssueTrackerKind,
        reason: IssueTrackerConnectionErrorReason,
        detail: impl Into<String>,
        cause: Value,
    ) -> Self {
        Self {
            tracker,
            reason,
            detail: detail.into(),
            cause: Some(Box::new(cause)),
        }
    }
}

impl std::fmt::Display for IssueTrackerConnectionError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "{} connection failed: {}",
            self.tracker, self.detail
        )
    }
}

impl std::error::Error for IssueTrackerConnectionError {}

impl Serialize for IssueTrackerConnectionError {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        #[derive(Serialize)]
        struct Wire<'a> {
            #[serde(rename = "_tag")]
            tag: &'static str,
            tracker: &'a IssueTrackerKind,
            reason: IssueTrackerConnectionErrorReason,
            detail: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")]
            cause: Option<&'a Value>,
        }
        Wire {
            tag: "IssueTrackerConnectionError",
            tracker: &self.tracker,
            reason: self.reason,
            detail: &self.detail,
            cause: self.cause.as_deref(),
        }
        .serialize(serializer)
    }
}

/// Credentials and base URLs, keyed by the names in `issue_tracker_host_live`.
pub trait IssueTrackerSecretStore: Send + Sync {
    fn get(&self, name: &str) -> Result<Option<Vec<u8>>, String>;
    fn set(&self, name: &str, value: &[u8]) -> Result<(), String>;
    fn remove(&self, name: &str) -> Result<(), String>;
}

/// Account rows and project bindings, backed by the persistence repository.
pub trait IssueTrackerBindingsStore: Send + Sync {
    fn list_accounts(&self) -> Result<Vec<AccountRow>, String>;
    fn add_account(&self, tracker: &str, account_id: &str, created_at: &str) -> Result<(), String>;
    fn remove_account(&self, tracker: &str, account_id: Option<&str>) -> Result<(), String>;
    fn list(&self, project_id: Option<&str>) -> Result<Vec<(String, Value)>, String>;
    fn set(
        &self,
        project_id: &str,
        binding: Option<&Value>,
        updated_at: &str,
    ) -> Result<(), String>;
}

/// SQLite-backed bindings store reusing `ortres_store::issue_tracker_bindings`.
pub struct SqliteIssueTrackerBindings {
    connection: Mutex<Connection>,
}

impl SqliteIssueTrackerBindings {
    pub fn new(connection: Connection) -> Self {
        Self {
            connection: Mutex::new(connection),
        }
    }
}

impl IssueTrackerBindingsStore for SqliteIssueTrackerBindings {
    fn list_accounts(&self) -> Result<Vec<AccountRow>, String> {
        let connection = self.connection.lock().map_err(|error| error.to_string())?;
        IssueTrackerBindingsRepository::new(&connection)
            .list_accounts()
            .map_err(|error| error.to_string())
    }

    fn add_account(&self, tracker: &str, account_id: &str, created_at: &str) -> Result<(), String> {
        let connection = self.connection.lock().map_err(|error| error.to_string())?;
        IssueTrackerBindingsRepository::new(&connection)
            .add_account(tracker, account_id, created_at)
            .map_err(|error| error.to_string())
    }

    fn remove_account(&self, tracker: &str, account_id: Option<&str>) -> Result<(), String> {
        let connection = self.connection.lock().map_err(|error| error.to_string())?;
        let mut repository = IssueTrackerBindingsRepository::new(&connection);
        repository
            .remove_account(tracker, account_id)
            .map_err(|error| error.to_string())
    }

    fn list(&self, project_id: Option<&str>) -> Result<Vec<(String, Value)>, String> {
        let connection = self.connection.lock().map_err(|error| error.to_string())?;
        IssueTrackerBindingsRepository::new(&connection)
            .list(project_id)
            .map_err(|error| error.to_string())
    }

    fn set(
        &self,
        project_id: &str,
        binding: Option<&Value>,
        updated_at: &str,
    ) -> Result<(), String> {
        let connection = self.connection.lock().map_err(|error| error.to_string())?;
        IssueTrackerBindingsRepository::new(&connection)
            .set(project_id, binding, updated_at)
            .map_err(|error| error.to_string())
    }
}

pub struct IssueTrackerConnections {
    registry: Arc<IssueTrackerRegistry>,
    secrets: Arc<dyn IssueTrackerSecretStore>,
    bindings: Arc<dyn IssueTrackerBindingsStore>,
    // Account checks, credential writes, and removals run one at a time, so a removal cannot
    // land between a check and the write that relied on it.
    account_lock: AsyncMutex<()>,
}

fn decode(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn tracker_detail(error: &IssueTrackerError) -> String {
    let trimmed = error.detail.trim();
    if trimmed.is_empty() {
        DEFAULT_DETAIL.to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn now_iso() -> String {
    jiff::Timestamp::now().to_string()
}

fn binding_row_to_binding(row: BindingRow) -> IssueTrackerProjectBinding {
    IssueTrackerProjectBinding {
        tracker: IssueTrackerKind(row.tracker),
        account_id: row.account_id.map(IssueTrackerAccountId),
        scope: row.scope,
        additional_scopes: row.additional_scopes,
    }
}

impl IssueTrackerConnections {
    pub fn new(
        registry: Arc<IssueTrackerRegistry>,
        secrets: Arc<dyn IssueTrackerSecretStore>,
        bindings: Arc<dyn IssueTrackerBindingsStore>,
    ) -> Self {
        Self {
            registry,
            secrets,
            bindings,
            account_lock: AsyncMutex::new(()),
        }
    }

    fn require_tracker(
        &self,
        tracker: &IssueTrackerKind,
    ) -> Result<Arc<dyn StandaloneIssueTrackerApi>, IssueTrackerConnectionError> {
        self.registry
            .standalone_for(tracker)
            .cloned()
            .ok_or_else(|| {
                IssueTrackerConnectionError::new(
                    tracker.clone(),
                    IssueTrackerConnectionErrorReason::UnknownTracker,
                    "This server has no such issue tracker.",
                )
            })
    }

    /// The kind an error about no tracker in particular is filed under.
    fn any_tracker(&self) -> IssueTrackerKind {
        self.registry
            .standalone()
            .first()
            .map(|api| api.kind().clone())
            .unwrap_or_else(|| IssueTrackerKind("none".to_owned()))
    }

    fn secret_failure(
        &self,
        tracker: &IssueTrackerKind,
        detail: &str,
    ) -> IssueTrackerConnectionError {
        IssueTrackerConnectionError::new(
            tracker.clone(),
            IssueTrackerConnectionErrorReason::Failed,
            detail,
        )
    }

    fn disconnected(
        &self,
        api: &Arc<dyn StandaloneIssueTrackerApi>,
        account_id: Option<&IssueTrackerAccountId>,
    ) -> IssueTrackerConnection {
        let Some(descriptor) = api.standalone().cloned() else {
            unreachable!("standalone registry only holds standalone trackers");
        };
        IssueTrackerConnection {
            descriptor,
            account_id: account_id.cloned(),
            connected: false,
            account: None,
            detail: None,
            base_url: None,
            workspace: None,
            scopes: Vec::new(),
        }
    }

    fn require_account(
        &self,
        tracker: &IssueTrackerKind,
        account_id: Option<&IssueTrackerAccountId>,
    ) -> Result<Option<IssueTrackerAccountId>, IssueTrackerConnectionError> {
        let Some(account_id) = account_id else {
            return Ok(None);
        };
        let saved = self
            .bindings
            .list_accounts()
            .map_err(|_| self.secret_failure(tracker, "The saved accounts could not be read."))?;
        if saved.iter().any(|account| {
            account.tracker == tracker.as_str() && account.account_id == account_id.as_str()
        }) {
            return Ok(Some(account_id.clone()));
        }
        Err(IssueTrackerConnectionError::new(
            tracker.clone(),
            IssueTrackerConnectionErrorReason::Failed,
            "This account is not saved on the server.",
        ))
    }

    async fn status(
        &self,
        api: &Arc<dyn StandaloneIssueTrackerApi>,
        account_id: Option<&IssueTrackerAccountId>,
        token: String,
        base_url: Option<String>,
    ) -> IssueTrackerConnection {
        let Some(mut descriptor) = api.standalone().cloned() else {
            unreachable!("standalone registry only holds standalone trackers");
        };
        match api.probe_credential(&token, base_url.as_deref()).await {
            Ok(probe) => {
                if let Some(host) = probe.host {
                    descriptor.host = host;
                }
                IssueTrackerConnection {
                    descriptor,
                    account_id: account_id.cloned(),
                    connected: true,
                    account: Some(probe.account),
                    detail: None,
                    base_url: probe.base_url.or(base_url),
                    workspace: probe.workspace,
                    scopes: probe.scopes,
                }
            }
            Err(error) => IssueTrackerConnection {
                descriptor,
                account_id: account_id.cloned(),
                connected: true,
                account: None,
                detail: Some(tracker_detail(&error)),
                base_url,
                workspace: None,
                scopes: Vec::new(),
            },
        }
    }

    async fn current(
        &self,
        api: &Arc<dyn StandaloneIssueTrackerApi>,
        account_id: Option<&IssueTrackerAccountId>,
    ) -> Result<IssueTrackerConnection, IssueTrackerConnectionError> {
        let kind = api.kind();
        let stored_token = self
            .secrets
            .get(&issue_tracker_secret_name(
                kind.as_str(),
                account_id.map(IssueTrackerAccountId::as_str),
            ))
            .map_err(|_| self.secret_failure(kind, "The stored credential could not be read."))?;
        let requires_base_url = api
            .standalone()
            .and_then(|descriptor| descriptor.requires_base_url)
            .unwrap_or(false);
        let stored_base_url = if requires_base_url {
            self.secrets
                .get(&issue_tracker_base_url_secret_name(
                    kind.as_str(),
                    account_id.map(IssueTrackerAccountId::as_str),
                ))
                .map_err(|_| {
                    self.secret_failure(kind, "The stored credential could not be read.")
                })?
        } else {
            None
        };
        let base_url = stored_base_url.as_deref().map(decode);
        let Some(stored_token) = stored_token else {
            let mut connection = self.disconnected(api, account_id);
            connection.base_url = base_url;
            return Ok(connection);
        };
        Ok(self
            .status(api, account_id, decode(&stored_token), base_url)
            .await)
    }

    pub async fn list(&self) -> Result<IssueTrackerConnectionList, IssueTrackerConnectionError> {
        let mut trackers = Vec::new();
        for api in self.registry.standalone() {
            trackers.push(self.current(api, None).await?);
        }

        let saved_accounts = self.bindings.list_accounts().map_err(|_| {
            self.secret_failure(&self.any_tracker(), "The saved accounts could not be read.")
        })?;
        let mut accounts = Vec::new();
        for account in saved_accounts {
            let tracker = IssueTrackerKind(account.tracker);
            let Some(api) = self.registry.standalone_for(&tracker) else {
                continue;
            };
            let account_id = IssueTrackerAccountId(account.account_id);
            accounts.push(self.current(api, Some(&account_id)).await?);
        }

        let rows = self.bindings.list(None).map_err(|_| {
            self.secret_failure(
                &self.any_tracker(),
                "The project bindings could not be read.",
            )
        })?;
        let mut bindings = IndexMap::new();
        let mut account_bindings = IndexMap::new();
        for (project_id, value) in rows {
            let Some(binding) = IssueTrackerProjectBinding::from_value(&value) else {
                continue;
            };
            if binding.account_id.is_none() {
                bindings.insert(project_id, binding);
            } else {
                account_bindings.insert(project_id, binding);
            }
        }
        Ok(IssueTrackerConnectionList {
            trackers,
            accounts,
            bindings,
            account_bindings,
        })
    }

    async fn disconnect(
        &self,
        api: &Arc<dyn StandaloneIssueTrackerApi>,
        account_id: Option<IssueTrackerAccountId>,
    ) -> Result<IssueTrackerConnection, IssueTrackerConnectionError> {
        let kind = api.kind();
        self.secrets
            .remove(&issue_tracker_secret_name(
                kind.as_str(),
                account_id.as_ref().map(IssueTrackerAccountId::as_str),
            ))
            .map_err(|_| self.secret_failure(kind, "The credential could not be removed."))?;
        if api
            .standalone()
            .and_then(|descriptor| descriptor.requires_base_url)
            .unwrap_or(false)
        {
            self.secrets
                .remove(&issue_tracker_base_url_secret_name(
                    kind.as_str(),
                    account_id.as_ref().map(IssueTrackerAccountId::as_str),
                ))
                .map_err(|_| self.secret_failure(kind, "The server URL could not be removed."))?;
        }
        // Bindings to an account nobody is signed into would only produce errors in every listing.
        self.bindings
            .remove_account(
                kind.as_str(),
                account_id.as_ref().map(IssueTrackerAccountId::as_str),
            )
            .map_err(|_| self.secret_failure(kind, "The project bindings could not be cleared."))?;
        Ok(self.disconnected(api, account_id.as_ref()))
    }

    async fn held_elsewhere(
        &self,
        api: &Arc<dyn StandaloneIssueTrackerApi>,
        account_id: Option<&IssueTrackerAccountId>,
        token: &str,
        base_url: Option<&str>,
    ) -> Result<bool, IssueTrackerConnectionError> {
        let kind = api.kind();
        let saved = self
            .bindings
            .list_accounts()
            .map_err(|_| self.secret_failure(kind, "The saved accounts could not be read."))?;
        let mut others: Vec<Option<String>> = vec![None];
        others.extend(
            saved
                .into_iter()
                .filter(|account| account.tracker == kind.as_str())
                .map(|account| Some(account.account_id)),
        );
        let current_id = account_id
            .map(IssueTrackerAccountId::as_str)
            .map(str::to_owned);
        for other in others {
            if other == current_id {
                continue;
            }
            let other_ref = other.as_deref();
            let stored = self
                .secrets
                .get(&issue_tracker_secret_name(kind.as_str(), other_ref))
                .map_err(|_| {
                    self.secret_failure(kind, "The stored credential could not be read.")
                })?;
            let Some(stored) = stored else {
                continue;
            };
            if decode(&stored) != token {
                continue;
            }
            let requires_base_url = api
                .standalone()
                .and_then(|descriptor| descriptor.requires_base_url)
                .unwrap_or(false);
            if !requires_base_url {
                return Ok(true);
            }
            let stored_base_url = self
                .secrets
                .get(&issue_tracker_base_url_secret_name(
                    kind.as_str(),
                    other_ref,
                ))
                .map_err(|_| {
                    self.secret_failure(kind, "The stored server URL could not be read.")
                })?;
            let other_base_url = stored_base_url.as_deref().map(decode);
            if other_base_url.as_deref() == base_url {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub async fn connect(
        &self,
        input: IssueTrackerConnectInput,
    ) -> Result<IssueTrackerConnection, IssueTrackerConnectionError> {
        let api = self.require_tracker(&input.tracker)?;
        let kind = input.tracker.clone();
        let add_account = input.add_account == Some(true);
        let Some(token) = input.token.clone() else {
            if add_account {
                return Err(IssueTrackerConnectionError::new(
                    kind,
                    IssueTrackerConnectionErrorReason::Failed,
                    "A new account needs a credential.",
                ));
            }
            let _guard = self.account_lock.lock().await;
            let existing = self.require_account(&api.kind().clone(), input.account_id.as_ref())?;
            return self.disconnect(&api, existing).await;
        };

        let requires_base_url = api
            .standalone()
            .and_then(|descriptor| descriptor.requires_base_url)
            .unwrap_or(false);
        let mut base_url = input.base_url.clone();
        if requires_base_url && base_url.is_none() && !add_account {
            let stored = self
                .secrets
                .get(&issue_tracker_base_url_secret_name(
                    kind.as_str(),
                    input.account_id.as_ref().map(IssueTrackerAccountId::as_str),
                ))
                .map_err(|_| {
                    self.secret_failure(&kind, "The stored server URL could not be read.")
                })?;
            if let Some(stored) = stored {
                base_url = Some(decode(&stored));
            }
        }

        // The tracker is asked before the lock, so a slow probe never holds up other settings.
        let probed = api
            .probe_credential(&token, base_url.as_deref())
            .await
            .map_err(|error| {
                let reason = if error.reason == IssueTrackerErrorReason::Unauthenticated {
                    IssueTrackerConnectionErrorReason::Rejected
                } else {
                    IssueTrackerConnectionErrorReason::Failed
                };
                let cause = serde_json::to_value(&error).unwrap_or(Value::Null);
                IssueTrackerConnectionError::with_cause(
                    kind.clone(),
                    reason,
                    tracker_detail(&error),
                    cause,
                )
            })?;
        let resolved_base_url = probed.base_url.clone().or(base_url);

        let account_id = {
            let _guard = self.account_lock.lock().await;
            let account_id = if add_account {
                Some(
                    IssueTrackerAccountId::new(&uuid::Uuid::new_v4().to_string()).ok_or_else(
                        || self.secret_failure(&kind, "The account could not be created."),
                    )?,
                )
            } else {
                self.require_account(&kind, input.account_id.as_ref())?
            };
            if self
                .held_elsewhere(
                    &api,
                    account_id.as_ref(),
                    &token,
                    resolved_base_url.as_deref(),
                )
                .await?
            {
                return Err(IssueTrackerConnectionError::new(
                    kind.clone(),
                    IssueTrackerConnectionErrorReason::Failed,
                    "This credential is already connected as another account.",
                ));
            }
            let token_name = issue_tracker_secret_name(
                kind.as_str(),
                account_id.as_ref().map(IssueTrackerAccountId::as_str),
            );
            self.secrets
                .set(&token_name, token.as_bytes())
                .map_err(|_| self.secret_failure(&kind, "The credential could not be stored."))?;
            if requires_base_url && let Some(resolved) = &resolved_base_url {
                let base_url_name = issue_tracker_base_url_secret_name(
                    kind.as_str(),
                    account_id.as_ref().map(IssueTrackerAccountId::as_str),
                );
                if self
                    .secrets
                    .set(&base_url_name, resolved.as_bytes())
                    .is_err()
                {
                    if add_account {
                        let _ = self.secrets.remove(&token_name);
                    }
                    return Err(self.secret_failure(&kind, "The server URL could not be stored."));
                }
            }
            if add_account && let Some(account_id_value) = &account_id {
                let created_at = now_iso();
                if self
                    .bindings
                    .add_account(kind.as_str(), account_id_value.as_str(), &created_at)
                    .is_err()
                {
                    let _ = self.secrets.remove(&token_name);
                    if requires_base_url {
                        let _ = self.secrets.remove(&issue_tracker_base_url_secret_name(
                            kind.as_str(),
                            Some(account_id_value.as_str()),
                        ));
                    }
                    return Err(self.secret_failure(&kind, "The account could not be saved."));
                }
            }
            account_id
        };

        let Some(mut descriptor) = api.standalone().cloned() else {
            unreachable!("standalone registry only holds standalone trackers");
        };
        if let Some(host) = probed.host {
            descriptor.host = host;
        }
        Ok(IssueTrackerConnection {
            descriptor,
            account_id,
            connected: true,
            account: Some(probed.account),
            detail: None,
            base_url: resolved_base_url,
            workspace: probed.workspace,
            scopes: probed.scopes,
        })
    }

    pub async fn bind_project(
        &self,
        input: IssueTrackerBindProjectInput,
    ) -> Result<(), IssueTrackerConnectionError> {
        let _guard = self.account_lock.lock().await;
        if let Some(binding) = &input.binding {
            let api = self.require_tracker(&binding.tracker)?;
            self.require_account(api.kind(), binding.account_id.as_ref())?;
        } else {
            // Older clients cannot see a project bound with an added account and offer it as
            // unbound; an unbind that does not name the binding's account leaves it alone.
            let rows = self.bindings.list(Some(&input.project_id)).map_err(|_| {
                self.secret_failure(
                    &self.any_tracker(),
                    "The project bindings could not be read.",
                )
            })?;
            if let Some((_, value)) = rows.first()
                && let Some(current) = IssueTrackerProjectBinding::from_value(value)
                && current.account_id != input.account_id
            {
                return Ok(());
            }
        }
        let tracker = input
            .binding
            .as_ref()
            .map(|binding| binding.tracker.clone())
            .unwrap_or_else(|| self.any_tracker());
        let updated_at = now_iso();
        let value = input
            .binding
            .as_ref()
            .map(IssueTrackerProjectBinding::to_value);
        self.bindings
            .set(&input.project_id, value.as_ref(), &updated_at)
            .map_err(|_| self.secret_failure(&tracker, "The project binding could not be saved."))
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::server_issue_tracker::{
        BoxFuture, IssueCapabilities, IssueCommentsPage, IssueCommentsQuery, IssueListQuery,
        IssueTarget, IssueTrackerApi, IssueTrackerProbeResult, TrackerIssueDetail,
        TrackerIssuePage,
    };
    use std::collections::HashMap;

    fn tracker_kind(value: &str) -> IssueTrackerKind {
        IssueTrackerKind::new(value).unwrap()
    }

    fn descriptor(kind: &str, requires_base_url: bool) -> StandaloneIssueTrackerDescriptor {
        StandaloneIssueTrackerDescriptor {
            tracker: tracker_kind(kind),
            display_name: kind.to_owned(),
            host: format!("{kind}.example.com"),
            scope_noun: "team".to_owned(),
            requires_base_url: requires_base_url.then_some(true),
            base_url_placeholder: None,
            credential: crate::server_issue_tracker::StandaloneIssueTrackerCredential {
                label: "Token".to_owned(),
                help_url: None,
            },
        }
    }

    type ProbeFn = Box<
        dyn Fn(&str, Option<&str>) -> Result<IssueTrackerProbeResult, IssueTrackerError>
            + Send
            + Sync,
    >;

    struct FakeTracker {
        kind: IssueTrackerKind,
        capabilities: IssueCapabilities,
        descriptor: StandaloneIssueTrackerDescriptor,
        probe: ProbeFn,
    }

    fn test_error(
        kind: &IssueTrackerKind,
        reason: IssueTrackerErrorReason,
        detail: &str,
    ) -> IssueTrackerError {
        IssueTrackerError {
            tracker: kind.clone(),
            operation: "probeCredential".to_owned(),
            reason,
            detail: detail.to_owned(),
            retry_at: None,
            cause: None,
        }
    }

    impl IssueTrackerApi for FakeTracker {
        fn kind(&self) -> &IssueTrackerKind {
            &self.kind
        }

        fn capabilities(&self) -> &IssueCapabilities {
            &self.capabilities
        }

        fn standalone(&self) -> Option<&StandaloneIssueTrackerDescriptor> {
            Some(&self.descriptor)
        }

        fn get_viewer<'a>(
            &'a self,
            _cwd: &'a str,
            _host: &'a str,
        ) -> BoxFuture<'a, Result<String, IssueTrackerError>> {
            let error = test_error(&self.kind, IssueTrackerErrorReason::Failed, "unused");
            Box::pin(async move { Err(error) })
        }

        fn list_issues<'a>(
            &'a self,
            _input: &'a IssueListQuery,
        ) -> BoxFuture<'a, Result<TrackerIssuePage, IssueTrackerError>> {
            let error = test_error(&self.kind, IssueTrackerErrorReason::Failed, "unused");
            Box::pin(async move { Err(error) })
        }

        fn get_issue<'a>(
            &'a self,
            _input: &'a IssueTarget,
        ) -> BoxFuture<'a, Result<TrackerIssueDetail, IssueTrackerError>> {
            let error = test_error(&self.kind, IssueTrackerErrorReason::Failed, "unused");
            Box::pin(async move { Err(error) })
        }

        fn get_comments<'a>(
            &'a self,
            _input: &'a IssueCommentsQuery,
        ) -> BoxFuture<'a, Result<IssueCommentsPage, IssueTrackerError>> {
            let error = test_error(&self.kind, IssueTrackerErrorReason::Failed, "unused");
            Box::pin(async move { Err(error) })
        }
    }

    impl StandaloneIssueTrackerApi for FakeTracker {
        fn parse_issue_url(
            &self,
            _url: &str,
            _base_url: Option<&str>,
        ) -> Option<crate::server_issue_tracker::ParsedIssueUrl> {
            None
        }

        fn probe_credential<'a>(
            &'a self,
            token: &'a str,
            base_url: Option<&'a str>,
        ) -> BoxFuture<'a, Result<IssueTrackerProbeResult, IssueTrackerError>> {
            let result = (self.probe)(token, base_url);
            Box::pin(async move { result })
        }
    }

    fn fake_standalone(
        kind: &str,
        requires_base_url: bool,
        probe: impl Fn(&str, Option<&str>) -> Result<IssueTrackerProbeResult, IssueTrackerError>
        + Send
        + Sync
        + 'static,
    ) -> Arc<dyn StandaloneIssueTrackerApi> {
        Arc::new(FakeTracker {
            kind: tracker_kind(kind),
            capabilities: IssueCapabilities::default(),
            descriptor: descriptor(kind, requires_base_url),
            probe: Box::new(probe),
        })
    }

    struct MemorySecrets {
        values: Mutex<HashMap<String, Vec<u8>>>,
    }

    impl IssueTrackerSecretStore for MemorySecrets {
        fn get(&self, name: &str) -> Result<Option<Vec<u8>>, String> {
            Ok(self.values.lock().unwrap().get(name).cloned())
        }

        fn set(&self, name: &str, value: &[u8]) -> Result<(), String> {
            self.values
                .lock()
                .unwrap()
                .insert(name.to_owned(), value.to_owned());
            Ok(())
        }

        fn remove(&self, name: &str) -> Result<(), String> {
            self.values.lock().unwrap().remove(name);
            Ok(())
        }
    }

    fn sqlite_bindings() -> Arc<dyn IssueTrackerBindingsStore> {
        let connection = Connection::open_in_memory().unwrap();
        connection
            .execute_batch(
                r#"
                CREATE TABLE issue_tracker_bindings (
                  project_id TEXT PRIMARY KEY,
                  tracker TEXT NOT NULL,
                  account_id TEXT,
                  scope TEXT NOT NULL,
                  additional_scopes TEXT NOT NULL,
                  updated_at TEXT NOT NULL
                );
                CREATE TABLE issue_tracker_accounts (
                  tracker TEXT NOT NULL,
                  account_id TEXT NOT NULL,
                  created_at TEXT NOT NULL,
                  PRIMARY KEY (tracker, account_id)
                );
                "#,
            )
            .unwrap();
        Arc::new(SqliteIssueTrackerBindings::new(connection))
    }

    #[tokio::test]
    async fn connects_lists_and_disconnects_accounts() {
        let api = fake_standalone("linear", false, |token, _| {
            if token == "good" {
                Ok(IssueTrackerProbeResult {
                    account: "octo@example.com".to_owned(),
                    host: None,
                    base_url: None,
                    workspace: Some("acme".to_owned()),
                    scopes: vec![IssueTrackerScope {
                        key: "ENG".to_owned(),
                        name: "Engineering".to_owned(),
                    }],
                })
            } else {
                Err(test_error(
                    &tracker_kind("linear"),
                    IssueTrackerErrorReason::Unauthenticated,
                    "bad token",
                ))
            }
        });
        let secrets = Arc::new(MemorySecrets {
            values: Mutex::new(HashMap::new()),
        });
        let bindings = sqlite_bindings();
        let registry = Arc::new(IssueTrackerRegistry::from_standalone(vec![api]));
        let service = IssueTrackerConnections::new(registry, secrets.clone(), bindings.clone());

        let initial = service.list().await.unwrap();
        assert_eq!(initial.trackers.len(), 1);
        assert!(!initial.trackers[0].connected);
        assert!(initial.accounts.is_empty());

        let connected = service
            .connect(IssueTrackerConnectInput {
                tracker: tracker_kind("linear"),
                account_id: None,
                add_account: None,
                token: Some("good".to_owned()),
                base_url: None,
            })
            .await
            .unwrap();
        assert!(connected.connected);
        assert_eq!(connected.account.as_deref(), Some("octo@example.com"));
        assert_eq!(connected.workspace.as_deref(), Some("acme"));
        assert_eq!(connected.scopes.len(), 1);
        assert!(
            secrets
                .get("issue-tracker-bGluZWFy-token")
                .unwrap()
                .is_some()
        );

        let added = service
            .connect(IssueTrackerConnectInput {
                tracker: tracker_kind("linear"),
                account_id: None,
                add_account: Some(true),
                token: Some("good".to_owned()),
                base_url: None,
            })
            .await;
        assert_eq!(
            added.unwrap_err().detail,
            "This credential is already connected as another account."
        );

        let listed = service.list().await.unwrap();
        assert!(listed.trackers[0].connected);
        assert_eq!(
            listed.trackers[0].account.as_deref(),
            Some("octo@example.com")
        );

        service
            .bind_project(IssueTrackerBindProjectInput {
                project_id: "p1".to_owned(),
                binding: Some(IssueTrackerProjectBinding {
                    tracker: tracker_kind("linear"),
                    account_id: None,
                    scope: "ENG".to_owned(),
                    additional_scopes: vec!["OPS".to_owned()],
                }),
                account_id: None,
            })
            .await
            .unwrap();
        let listed = service.list().await.unwrap();
        assert_eq!(listed.bindings["p1"].scope, "ENG");
        assert_eq!(listed.bindings["p1"].additional_scopes, vec!["OPS"]);

        let rejected = service
            .connect(IssueTrackerConnectInput {
                tracker: tracker_kind("linear"),
                account_id: None,
                add_account: None,
                token: Some("bad".to_owned()),
                base_url: None,
            })
            .await
            .unwrap_err();
        assert_eq!(rejected.reason, IssueTrackerConnectionErrorReason::Rejected);

        let disconnected = service
            .connect(IssueTrackerConnectInput {
                tracker: tracker_kind("linear"),
                account_id: None,
                add_account: None,
                token: None,
                base_url: None,
            })
            .await
            .unwrap();
        assert!(!disconnected.connected);
        assert!(
            secrets
                .get("issue-tracker-bGluZWFy-token")
                .unwrap()
                .is_none()
        );
        assert!(service.bindings.list(None).unwrap().is_empty());
    }

    struct FailingAddBindings {
        inner: Arc<dyn IssueTrackerBindingsStore>,
    }

    impl IssueTrackerBindingsStore for FailingAddBindings {
        fn list_accounts(&self) -> Result<Vec<AccountRow>, String> {
            self.inner.list_accounts()
        }

        fn add_account(
            &self,
            _tracker: &str,
            _account_id: &str,
            _created_at: &str,
        ) -> Result<(), String> {
            Err("disk full".to_owned())
        }

        fn remove_account(&self, tracker: &str, account_id: Option<&str>) -> Result<(), String> {
            self.inner.remove_account(tracker, account_id)
        }

        fn list(&self, project_id: Option<&str>) -> Result<Vec<(String, Value)>, String> {
            self.inner.list(project_id)
        }

        fn set(
            &self,
            project_id: &str,
            binding: Option<&Value>,
            updated_at: &str,
        ) -> Result<(), String> {
            self.inner.set(project_id, binding, updated_at)
        }
    }

    fn ok_probe(account: &str) -> IssueTrackerProbeResult {
        IssueTrackerProbeResult {
            account: account.to_owned(),
            host: None,
            base_url: None,
            workspace: None,
            scopes: Vec::new(),
        }
    }

    #[tokio::test]
    async fn keeps_added_accounts_and_their_bindings_apart() {
        let api = fake_standalone("linear", false, |token, _| match token {
            "first" => Ok(ok_probe("first@example.com")),
            "second" => Ok(ok_probe("second@example.com")),
            _ => Err(test_error(
                &tracker_kind("linear"),
                IssueTrackerErrorReason::Unauthenticated,
                "bad token",
            )),
        });
        let secrets = Arc::new(MemorySecrets {
            values: Mutex::new(HashMap::new()),
        });
        let bindings = sqlite_bindings();
        let registry = Arc::new(IssueTrackerRegistry::from_standalone(vec![api]));
        let service = IssueTrackerConnections::new(registry, secrets, bindings);

        service
            .connect(IssueTrackerConnectInput {
                tracker: tracker_kind("linear"),
                account_id: None,
                add_account: None,
                token: Some("first".to_owned()),
                base_url: None,
            })
            .await
            .unwrap();
        let second = service
            .connect(IssueTrackerConnectInput {
                tracker: tracker_kind("linear"),
                account_id: None,
                add_account: Some(true),
                token: Some("second".to_owned()),
                base_url: None,
            })
            .await
            .unwrap();
        let second_id = second.account_id.clone().unwrap();
        assert_eq!(second.account.as_deref(), Some("second@example.com"));

        service
            .bind_project(IssueTrackerBindProjectInput {
                project_id: "p2".to_owned(),
                binding: Some(IssueTrackerProjectBinding {
                    tracker: tracker_kind("linear"),
                    account_id: Some(second_id.clone()),
                    scope: "SECOND".to_owned(),
                    additional_scopes: Vec::new(),
                }),
                account_id: None,
            })
            .await
            .unwrap();

        let listed = service.list().await.unwrap();
        assert_eq!(listed.accounts.len(), 1);
        assert!(listed.bindings.is_empty());
        assert_eq!(listed.account_bindings["p2"].scope, "SECOND");

        service
            .bind_project(IssueTrackerBindProjectInput {
                project_id: "p2".to_owned(),
                binding: None,
                account_id: None,
            })
            .await
            .unwrap();
        assert_eq!(service.list().await.unwrap().account_bindings.len(), 1);

        service
            .bind_project(IssueTrackerBindProjectInput {
                project_id: "p2".to_owned(),
                binding: None,
                account_id: Some(second_id.clone()),
            })
            .await
            .unwrap();
        assert!(service.list().await.unwrap().account_bindings.is_empty());

        let disconnected = service
            .connect(IssueTrackerConnectInput {
                tracker: tracker_kind("linear"),
                account_id: Some(second_id),
                add_account: None,
                token: None,
                base_url: None,
            })
            .await
            .unwrap();
        assert!(!disconnected.connected);
        assert!(service.list().await.unwrap().accounts.is_empty());
    }

    #[tokio::test]
    async fn rolls_back_a_new_account_when_saving_the_account_fails() {
        let api = fake_standalone("linear", false, |_, _| Ok(ok_probe("octo")));
        let secrets = Arc::new(MemorySecrets {
            values: Mutex::new(HashMap::new()),
        });
        let registry = Arc::new(IssueTrackerRegistry::from_standalone(vec![api]));
        let service = IssueTrackerConnections::new(
            registry,
            secrets.clone(),
            Arc::new(FailingAddBindings {
                inner: sqlite_bindings(),
            }),
        );
        let error = service
            .connect(IssueTrackerConnectInput {
                tracker: tracker_kind("linear"),
                account_id: None,
                add_account: Some(true),
                token: Some("good".to_owned()),
                base_url: None,
            })
            .await
            .unwrap_err();
        assert_eq!(error.detail, "The account could not be saved.");
        assert!(secrets.values.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn probes_rejected_credentials_as_status() {
        let api = fake_standalone("vikunja", true, |_, _| {
            Err(test_error(
                &tracker_kind("vikunja"),
                IssueTrackerErrorReason::Unauthenticated,
                "  rejected by tracker  ",
            ))
        });
        let secrets = Arc::new(MemorySecrets {
            values: Mutex::new(HashMap::new()),
        });
        let bindings = sqlite_bindings();
        let registry = Arc::new(IssueTrackerRegistry::from_standalone(vec![api]));
        let service = IssueTrackerConnections::new(registry, secrets.clone(), bindings);
        let connected = service
            .connect(IssueTrackerConnectInput {
                tracker: tracker_kind("vikunja"),
                account_id: None,
                add_account: None,
                token: Some("stale".to_owned()),
                base_url: Some("https://tasks.example.com".to_owned()),
            })
            .await
            .unwrap_err();
        assert_eq!(
            connected.reason,
            IssueTrackerConnectionErrorReason::Rejected
        );
        assert_eq!(connected.detail, "rejected by tracker");

        secrets
            .set(
                "issue-tracker-dmlrdW5qYQ-base-url",
                b"https://tasks.example.com",
            )
            .unwrap();
        secrets
            .set("issue-tracker-dmlrdW5qYQ-token", b"stale")
            .unwrap();
        let listed = service.list().await.unwrap();
        assert!(listed.trackers[0].connected);
        assert_eq!(listed.trackers[0].account, None);
        assert_eq!(
            listed.trackers[0].detail.as_deref(),
            Some("rejected by tracker")
        );
        assert_eq!(
            listed.trackers[0].base_url.as_deref(),
            Some("https://tasks.example.com")
        );
    }

    #[tokio::test]
    async fn unknown_tracker_is_reported() {
        let registry = Arc::new(IssueTrackerRegistry::from_standalone(vec![
            fake_standalone("linear", false, |_, _| {
                Ok(IssueTrackerProbeResult {
                    account: "a".to_owned(),
                    host: None,
                    base_url: None,
                    workspace: None,
                    scopes: Vec::new(),
                })
            }),
        ]));
        let service = IssueTrackerConnections::new(
            registry,
            Arc::new(MemorySecrets {
                values: Mutex::new(HashMap::new()),
            }),
            sqlite_bindings(),
        );
        let error = service
            .connect(IssueTrackerConnectInput {
                tracker: tracker_kind("jira"),
                account_id: None,
                add_account: None,
                token: Some("t".to_owned()),
                base_url: None,
            })
            .await
            .unwrap_err();
        assert_eq!(
            error.reason,
            IssueTrackerConnectionErrorReason::UnknownTracker
        );
        assert_eq!(error.detail, "This server has no such issue tracker.");
        let json = serde_json::to_value(&error).unwrap();
        assert_eq!(json["_tag"], "IssueTrackerConnectionError");
    }
}
