//! What the settings are read from and written to.

use std::io;
use std::path::{Path, PathBuf};

use ortres_shared::atomic_write::write_file_string_atomically;
use rusqlite::{Connection, OpenFlags};

use crate::auth_server_secret_store::{SecretStoreError, ServerSecretStore};
use crate::server_update_settings::secrets::SecretFiles;

/// `LegacyProjectSettingsRow`.
pub struct ProjectRow {
    pub project_id: String,
    pub default_model_selection: Option<String>,
    pub default_thread_env_mode: Option<String>,
    pub auto_pull: i64,
    pub scripts: String,
}

pub trait Home: SecretFiles + Send + Sync {
    /// The settings file.
    fn path(&self) -> &Path;
    /// `None` when there is none.
    fn read_file(&self) -> io::Result<Option<Vec<u8>>>;
    fn write_file(&self, text: &str) -> io::Result<()>;
    /// The driver and instance id of each session with a driver that was once on by default.
    fn used_providers(&self) -> rusqlite::Result<Vec<(String, Option<String>)>>;
    fn projects(&self) -> rusqlite::Result<Vec<ProjectRow>>;
}

pub struct HomeFiles {
    path: PathBuf,
    secrets: ServerSecretStore,
    database: PathBuf,
}

impl HomeFiles {
    pub fn open(state_dir: &Path, database: PathBuf) -> Result<Self, SecretStoreError> {
        Ok(Self {
            path: state_dir.join("settings.json"),
            secrets: ServerSecretStore::open(state_dir.join("secrets"))?,
            database,
        })
    }

    fn database(&self) -> rusqlite::Result<Connection> {
        Connection::open_with_flags(
            &self.database,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
    }
}

impl SecretFiles for HomeFiles {
    fn get(&self, name: &str) -> Result<Option<Vec<u8>>, SecretStoreError> {
        self.secrets.get(name)
    }

    fn set(&self, name: &str, value: &[u8]) -> Result<(), SecretStoreError> {
        self.secrets.set(name, value)
    }

    fn remove(&self, name: &str) -> Result<(), SecretStoreError> {
        self.secrets.remove(name)
    }
}

impl Home for HomeFiles {
    fn path(&self) -> &Path {
        &self.path
    }

    fn read_file(&self) -> io::Result<Option<Vec<u8>>> {
        match std::fs::read(&self.path) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn write_file(&self, text: &str) -> io::Result<()> {
        write_file_string_atomically(&self.path, text)
    }

    fn used_providers(&self) -> rusqlite::Result<Vec<(String, Option<String>)>> {
        self.database()?
            .prepare(
                "SELECT DISTINCT provider_name, provider_instance_id
                 FROM projection_thread_sessions
                 WHERE provider_name IN ('cursor', 'grok', 'opencode')
                 UNION
                 SELECT DISTINCT provider_name, provider_instance_id
                 FROM provider_session_runtime
                 WHERE provider_name IN ('cursor', 'grok', 'opencode')",
            )?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect()
    }

    fn projects(&self) -> rusqlite::Result<Vec<ProjectRow>> {
        self.database()?
            .prepare(
                "SELECT project_id, default_model_selection_json, default_thread_env_mode,
                        auto_pull, scripts_json
                 FROM projection_projects
                 WHERE deleted_at IS NULL",
            )?
            .query_map([], |row| {
                Ok(ProjectRow {
                    project_id: row.get(0)?,
                    default_model_selection: row.get(1)?,
                    default_thread_env_mode: row.get(2)?,
                    auto_pull: row.get(3)?,
                    scripts: row.get(4)?,
                })
            })?
            .collect()
    }
}
