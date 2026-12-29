//! The home that a command works on, found as `resolveBaseDir` (apps/server/src/os-jank.ts) does.

use std::path::{Path, PathBuf};

use ortres_db::Database;
use ortres_paths::expand_home_path;
use ortres_shared::host_process;
use ortres_shared::ortres_env::{EnvList, apply_ortres_env_aliases};
use ortres_store::migrations::LATEST_MIGRATION_ID;

use super::{Failure, taken};
use crate::cli::invocation::{HostProcess, resolve_host_cli_command};
use crate::os_jank::resolve_base_dir;
use crate::server_ownership::{
    AcquireServerOwnershipError, ServerOwnership, is_server_ownership_held,
};
use crate::without_node::legacy_home::LEGACY_HOME;
use crate::without_node::{self, facts, new_database};

/// What a command reads of its process.
pub struct Host {
    environment: EnvList,
    pub home_directory: String,
    pub working_directory: PathBuf,
}

impl Host {
    pub fn new(
        mut environment: EnvList,
        home_directory: String,
        working_directory: PathBuf,
    ) -> Self {
        apply_ortres_env_aliases(&mut environment, &mut |warning| eprintln!("{warning}"));
        Self {
            environment,
            home_directory,
            working_directory,
        }
    }

    pub fn of_process() -> Self {
        Self::new(
            host_process::environment(),
            host_process::home_directory(),
            PathBuf::from(host_process::working_directory()),
        )
    }

    /// Also one that is empty.
    pub fn variable(&self, name: &str) -> Option<&str> {
        let mut variables = self.environment.iter();
        let (_, value) = variables.find(|(key, _)| key == name)?;
        value.as_deref()
    }

    /// The `t3` command as this install is run.
    pub fn command(&self, subcommand: &str, args: &[&str]) -> String {
        let mut process = self.process();
        if process
            .arguments
            .iter()
            .skip(1)
            .any(|argument| argument == without_node::ARGUMENT)
        {
            // In the server without Node this binary is not an installed `t3`; Node's CLI names
            // the `t3` command in hints.
            process.is_executable = false;
        }
        let found = resolve_host_cli_command(&process, subcommand, args);
        // By its own path this program runs a command only behind the option, unless it is `t3`.
        let is_own = found.launcher && found.command.contains(&process.executable_path);
        let first = subcommand.split(' ').next().unwrap_or(subcommand);
        if !is_own || taken(&[first.to_owned()], &process.executable_path).is_some() {
            return found.command;
        }
        let (first, subcommand) = match subcommand {
            "" => ("start", "start"),
            _ => (first, subcommand),
        };
        let words = [without_node::ARGUMENT, first].map(str::to_owned);
        if taken(&words, "").is_some() {
            let behind = format!("{} {subcommand}", without_node::ARGUMENT);
            return resolve_host_cli_command(&process, &behind, args).command;
        }
        found.command
    }

    pub fn process(&self) -> HostProcess {
        let variables = self.environment.iter();
        HostProcess {
            environment: variables
                .filter_map(|(name, value)| Some((name.clone(), value.clone()?)))
                .collect(),
            platform: host_process::platform().to_owned(),
            executable_path: host_process::executable_path(),
            arguments: host_process::arguments(),
            is_executable: true,
            invoked_as: host_process::invoked_as(),
            working_directory: self.working_directory.to_string_lossy().into_owned(),
            home_directory: self.home_directory.clone(),
            version: version(),
        }
    }

    /// `path.resolve` of what `expandHomePath` makes of it.
    pub fn resolve(&self, path: &str) -> String {
        self.absolute(&expand_home_path(path, &self.home_directory))
    }

    /// `path.resolve`.
    pub fn absolute(&self, path: &str) -> String {
        let absolute = self.working_directory.join(path);
        ortres_fs::read_file::resolve_absolute(&absolute.to_string_lossy())
    }
}

pub fn version() -> String {
    facts::app_version().unwrap_or_default()
}

pub struct Home {
    pub base_dir: PathBuf,
    pub state_dir: PathBuf,
}

impl Home {
    pub fn at(base_dir: &Path) -> Self {
        Self {
            base_dir: base_dir.to_owned(),
            state_dir: base_dir.join("userdata"),
        }
    }

    /// `given` hides the variable also when it is blank.
    pub fn find(host: &Host, given: Option<&str>) -> Result<Self, Failure> {
        let named = given
            .or_else(|| host.variable("ORTRES_HOME"))
            .filter(|folder| !folder.trim().is_empty());
        if let Some(folder) = named {
            return Ok(Self::at(Path::new(&host.resolve(folder.trim()))));
        }
        let kept = host.variable("ORTRES_LEGACY_HOME");
        let usual = PathBuf::from(resolve_base_dir(None, kept, &host.home_directory));
        // Only a server that starts moves the folder, so an empty new home must not hide it.
        let legacy = Path::new(&host.home_directory).join(LEGACY_HOME);
        if !usual.exists() && legacy.exists() {
            let kept = Self::at(&legacy);
            if is_server_ownership_held(&kept.runtime_state()) {
                return Ok(kept);
            }
            return Err(Failure::from(format!(
                "{} was not moved to {} yet. The server moves it when it starts. Pass --base-dir to say which folder to use until then.",
                legacy.display(),
                usual.display()
            )));
        }
        Ok(Self::at(&usual))
    }

    pub fn database(&self) -> PathBuf {
        self.state_dir.join("statev2.sqlite")
    }

    pub fn secrets_dir(&self) -> PathBuf {
        self.state_dir.join("secrets")
    }

    pub fn runtime_state(&self) -> PathBuf {
        self.state_dir.join("server-runtime.json")
    }

    /// Keeps every server out of this home while what it returns lives.
    pub async fn own(&self) -> Result<ServerOwnership, AcquireServerOwnershipError> {
        without_node::own_home(&self.state_dir).await
    }

    pub async fn make_folders(&self) -> Result<(), Failure> {
        std::fs::create_dir_all(&self.state_dir).map_err(|error| {
            format!(
                "Could not make the folder {}: {error}",
                self.state_dir.display()
            )
        })?;
        without_node::make_directories(&self.base_dir, &self.state_dir, &self.database())
            .await
            .map_err(|error| Failure::from(format!("{error:#}")))
    }

    /// Makes the database, or brings it to this version, unless it is ready. The caller must not
    /// hold the sign-in lock.
    pub async fn prepare_database(&self) -> Result<(), Failure> {
        if Database::open(&self.database(), LATEST_MIGRATION_ID).is_ok() {
            return Ok(());
        }
        let _held = self.own().await?;
        new_database::ensure(&self.database(), &mut |_| {})
            .map_err(|error| Failure::from(format!("{error:#}")))
    }
}

/// Node enforces a policy, and only a part of that is here.
pub async fn refuse_managed_policy() -> Result<(), Failure> {
    without_node::refuse_managed_policy(host_process::platform())
        .await
        .map_err(|error| Failure::from(format!("{error:#}")))
}
