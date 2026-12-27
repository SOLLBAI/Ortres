#![allow(dead_code)]

//! Port of `apps/server/src/sourceControl/ServerSourceControlHost.ts`: the server's
//! `SourceControlHost`, its settings, processes and Git.
//!
//! `process` is `VcsProcess.run`; `git` carries the functions of `GitVcsDriver` the host asks
//! for. Settings writes are an injected function: Node owns the settings file, and a second
//! writer could lose its changes.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use futures::future::BoxFuture;
use serde_json::{Value, json};

use crate::forge::source_control_core::shared_definition::http_url::SourceControlDefinitionRegistry;
use crate::node_calls::NodeCalls;
use crate::server_secret_resolver::SecretResolver;
use crate::server_source_control_host::{
    SourceControlGitOutput, SourceControlGitRemoteBranch, SourceControlHost,
    SourceControlProcessInput, SourceControlProcessOutput,
};
use crate::source_control::source_control_host_secrets::{
    SourceControlHostSecretSlot, read_secret_field_values, resolve_source_control_host_secrets,
    source_control_host_secret_fields, source_control_host_secret_name, write_secret_field_values,
};
use crate::vcs_driver_registry::VcsDriverRegistry;

pub mod git;
pub mod process;
#[cfg(test)]
mod tests;

pub type SettingsAnswer = Result<Value, Value>;

/// Reads the settings file as Node's `getSettings` answers a client that keeps secret
/// references; `None` when only Node can answer.
pub type ReadSettings = Arc<dyn Fn() -> Option<Value> + Send + Sync>;
pub type UpdateSettings = Arc<dyn Fn(Value) -> BoxFuture<'static, SettingsAnswer> + Send + Sync>;
/// `ServerSecretStore.get`.
pub type ReadSecret = Arc<dyn Fn(&str) -> Result<Option<Vec<u8>>, String> + Send + Sync>;

pub struct ServerSourceControlHostServices {
    pub read_settings: ReadSettings,
    pub update_settings: UpdateSettings,
    pub read_secret: ReadSecret,
    pub secrets: Arc<SecretResolver>,
    pub definitions: Arc<SourceControlDefinitionRegistry>,
    pub processes: Arc<process::VcsProcess>,
    pub vcs: Arc<VcsDriverRegistry>,
    /// The Git executable, as `VcsState::git` names it.
    pub git: String,
}

pub struct ServerSourceControlHost {
    services: ServerSourceControlHostServices,
    git: git::HostGit,
}

fn settings_error(operation: &str, cause: Option<String>) -> Value {
    let mut error = json!({ "_tag": "ServerSettingsError", "operation": operation });
    if let Some(cause) = cause {
        error["cause"] = json!({ "name": "Error", "message": cause });
    }
    error
}

impl ServerSourceControlHost {
    pub fn new(services: ServerSourceControlHostServices) -> Self {
        let git = git::HostGit::new(services.git.clone(), Arc::clone(&services.definitions));
        Self { services, git }
    }

    /// Its Git writes take Node's locks.
    pub fn locked_by(mut self, node: Arc<NodeCalls>) -> Self {
        self.git = self.git.locked_by(node);
        self
    }

    /// The settings with the stored source control secrets filled in. Secrets no source control
    /// host reads stay redacted.
    fn settings(&self) -> SettingsAnswer {
        let mut settings =
            (self.services.read_settings)().ok_or_else(|| settings_error("read-file", None))?;
        let Some(hosts) = settings
            .get_mut("sourceControlHosts")
            .and_then(Value::as_object_mut)
        else {
            return Ok(settings);
        };
        for (kind, fields) in hosts {
            for field in source_control_host_secret_fields(kind).unwrap_or_default() {
                let Some(value) = fields.get(*field) else {
                    continue;
                };
                let values = self.stored(kind, field, value)?;
                let written = write_secret_field_values(value, &values);
                fields[*field] = written;
            }
        }
        Ok(settings)
    }

    fn stored(
        &self,
        kind: &str,
        field: &str,
        value: &Value,
    ) -> Result<Vec<(Option<String>, String)>, Value> {
        read_secret_field_values(value)
            .into_iter()
            .map(|(server_host, text)| {
                if text != crate::server_settings::SECRET_REDACTED {
                    return Ok((server_host, text));
                }
                let name = source_control_host_secret_name(&SourceControlHostSecretSlot {
                    kind: kind.to_string(),
                    field: field.to_string(),
                    server_host: server_host.clone(),
                });
                let stored = (self.services.read_secret)(&name)
                    .map_err(|cause| settings_error("read-secret", Some(cause)))?;
                let text = stored
                    .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
                    .unwrap_or_default();
                Ok((server_host, text))
            })
            .collect()
    }
}

type Answer<'a, T> = Pin<Box<dyn Future<Output = Result<T, Value>> + Send + 'a>>;
type Listing = Pin<Box<dyn Future<Output = Result<Value, Value>> + Send>>;

impl SourceControlHost for ServerSourceControlHost {
    fn get(&self) -> Answer<'_, Value> {
        Box::pin(std::future::ready(self.settings()))
    }

    fn get_with_secrets(&self, kind: String) -> Answer<'_, Value> {
        Box::pin(async move {
            let mut settings = self.settings()?;
            if let Some(hosts) = settings.get("sourceControlHosts") {
                let resolved = resolve_source_control_host_secrets(
                    self.services.secrets.as_ref(),
                    hosts,
                    &kind,
                )
                .await;
                settings["sourceControlHosts"] = resolved;
            }
            Ok(settings)
        })
    }

    fn update(&self, patch: Value) -> Answer<'_, Value> {
        (self.services.update_settings)(patch)
    }

    fn run(&self, input: SourceControlProcessInput) -> Answer<'_, SourceControlProcessOutput> {
        Box::pin(self.services.processes.run(input))
    }

    fn execute(
        &self,
        operation: String,
        cwd: String,
        args: Vec<String>,
        max_output_bytes: Option<usize>,
        append_truncation_marker: Option<bool>,
    ) -> Answer<'_, SourceControlGitOutput> {
        Box::pin(async move {
            self.git
                .execute(
                    &operation,
                    &cwd,
                    args,
                    max_output_bytes,
                    append_truncation_marker.unwrap_or(false),
                )
                .await
        })
    }

    fn resolve_commit(&self, cwd: String, revision: String) -> Answer<'_, String> {
        Box::pin(async move { self.git.resolve_commit(&cwd, &revision).await })
    }

    fn remotes(&self, cwd: String) -> Answer<'_, Listing> {
        Box::pin(async move {
            git::resolve_repository(&self.services.vcs, &cwd).await?;
            let processes = Arc::clone(&self.services.processes);
            let listing: Listing =
                Box::pin(async move { git::list_remotes(&processes, cwd).await });
            Ok(listing)
        })
    }

    fn read_config_value(&self, cwd: String, key: String) -> Answer<'_, Option<String>> {
        Box::pin(async move { self.git.read_config_value(&cwd, &key).await })
    }

    fn resolve_primary_remote_name(&self, cwd: String) -> Answer<'_, String> {
        Box::pin(async move { self.git.resolve_primary_remote_name(&cwd).await })
    }

    fn ensure_remote(
        &self,
        cwd: String,
        preferred_name: String,
        url: String,
    ) -> Answer<'_, String> {
        Box::pin(async move { self.git.ensure_remote(&cwd, &preferred_name, &url).await })
    }

    fn list_local_branch_names(&self, cwd: String) -> Answer<'_, Vec<String>> {
        Box::pin(async move { self.git.list_local_branch_names(&cwd).await })
    }

    fn fetch_remote_branch(
        &self,
        input: SourceControlGitRemoteBranch,
        local_branch: String,
    ) -> Answer<'_, ()> {
        Box::pin(async move { self.git.fetch_remote_branch(&input, &local_branch).await })
    }

    fn fetch_remote_tracking_branch(&self, input: SourceControlGitRemoteBranch) -> Answer<'_, ()> {
        Box::pin(async move { self.git.fetch_remote_tracking_branch(&input).await })
    }

    fn set_branch_upstream(
        &self,
        input: SourceControlGitRemoteBranch,
        branch: String,
    ) -> Answer<'_, ()> {
        Box::pin(async move { self.git.set_branch_upstream(&input, &branch).await })
    }

    fn create_branch(&self, cwd: String, branch: String, start_point: String) -> Answer<'_, ()> {
        Box::pin(async move { self.git.create_branch(&cwd, &branch, &start_point).await })
    }

    fn write_config_value(&self, cwd: String, key: String, value: String) -> Answer<'_, ()> {
        Box::pin(async move { self.git.write_config_value(&cwd, &key, &value).await })
    }

    fn switch_ref(&self, input: Value) -> Answer<'_, Value> {
        Box::pin(async move { self.git.switch_ref(&input).await })
    }
}
