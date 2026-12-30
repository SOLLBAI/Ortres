//! `ServerSettingsService` (apps/server/src/serverSettings.ts) for a home no Node server writes to:
//! the one owner of `settings.json` and of the secrets it names. A managed policy never applies
//! here, because `--without-node` refuses to start with one.
//!
//! One lock covers each read and write, so a read during a write waits for its end. A write also
//! waits for those that hold the settings as they are, and a read does not.

pub mod answers;
pub mod clients;
mod home;
mod load;
mod providers;
mod view;

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures::StreamExt as _;
use futures::stream::BoxStream;
use ortres_shared::symlink::resolve_symlink_target;
use serde_json::{Map, Value};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};
use tokio::time::Instant;

use self::home::{Home, HomeFiles};
use self::load::Loaded;
use crate::managed_settings::make_managed_settings::SettingsWriteVerdict;
use crate::policy::managed_policy::ManagedPolicy;
use crate::policy::managed_providers::{ProviderWriteVerdict, disallowed_provider_message};
use crate::server_update_settings::Update;
use crate::server_update_settings::plan::{self, Refused, file_text};
use crate::server_update_settings::secrets::{self, NotApplied, SecretChange};
use crate::watch_directory_replacements::{
    AbortOnDrop, watch_directory_entry, watch_directory_replacements,
};

/// A save makes several events, the first perhaps before its text is written.
pub(super) const DEBOUNCE: Duration = Duration::from_millis(100);
const OPEN_WAIT: Duration = Duration::from_secs(1);

/// `ServerSettingsError`. Holds no secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsError {
    pub operation: &'static str,
    pub provider_instance_id: Option<String>,
    pub environment_variable: Option<String>,
    pub cause: String,
}

impl SettingsError {
    fn new(operation: &'static str, cause: impl Into<String>) -> Self {
        Self {
            operation,
            provider_instance_id: None,
            environment_variable: None,
            cause: cause.into(),
        }
    }
}

impl fmt::Display for SettingsError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "Server settings {} failed", self.operation)?;
        if let Some(id) = &self.provider_instance_id {
            write!(formatter, " for provider {id}")?;
        }
        if let Some(name) = &self.environment_variable {
            write!(formatter, " and environment variable {name}")?;
        }
        write!(formatter, ": {}", self.cause)
    }
}

impl std::error::Error for SettingsError {}

/// The settings in force, secrets included. No `Debug`, which could print them.
pub type Settings = Arc<Value>;

struct Cached {
    /// As the file holds them.
    stored: Value,
    in_force: Option<Settings>,
}

struct Owner {
    home: Box<dyn Home>,
    policy: Option<Arc<ManagedPolicy>>,
    /// Empty before the first read and after one that failed.
    cached: Mutex<Option<Cached>>,
    changes: watch::Sender<Option<Settings>>,
    /// `writeSemaphore`.
    writes: Arc<Semaphore>,
}

impl Owner {
    fn cached(&self) -> MutexGuard<'_, Option<Cached>> {
        self.cached.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn read_again(&self, cached: &mut Option<Cached>) -> Result<Loaded, SettingsError> {
        *cached = None;
        let loaded = load::load_with_policy(&*self.home, self.policy.as_deref())?;
        *cached = Some(Cached {
            stored: loaded.settings.clone(),
            in_force: None,
        });
        Ok(loaded)
    }

    fn get(&self) -> Result<Settings, SettingsError> {
        let mut cached = self.cached();
        if cached.is_none() {
            self.read_again(&mut cached)?;
        }
        let Some(cached) = cached.as_mut() else {
            return Err(SettingsError::new("read-file", "nothing was read"));
        };
        if let Some(settings) = &cached.in_force {
            return Ok(Arc::clone(settings));
        }
        let settings = Arc::new(view::in_force_with_policy(
            &cached.stored,
            &*self.home,
            self.policy.as_deref(),
        )?);
        cached.in_force = Some(Arc::clone(&settings));
        Ok(settings)
    }

    /// `updateAndPersistSettings`.
    fn update(&self, update: &Update) -> Result<Settings, SettingsError> {
        let mut cached = self.cached();
        let loaded = self.read_again(&mut cached)?;
        if loaded.broken {
            return Err(SettingsError::new("read-file", load::BROKEN));
        }
        let (mut next, changes) =
            plan::updated(&loaded.settings, update).map_err(|refused| match refused {
                Refused::SecretProvider => SettingsError::new(
                    "write-secret-provider",
                    "an unsupported kind or an invalid config",
                ),
                Refused::Instance(id) => SettingsError {
                    provider_instance_id: Some(id),
                    ..SettingsError::new("create-provider-instance", "the id is taken")
                },
                Refused::Invalid => SettingsError::new("normalize", "the settings are not valid"),
            })?;
        if let Some(policy) = &self.policy {
            let patch = Value::Object(update.patch.clone());
            let vetted = policy
                .settings
                .vet_write(&loaded.settings, &next, &patch)
                .map_err(|cause| SettingsError::new("normalize", cause))?;
            let vetted = match vetted {
                SettingsWriteVerdict::Allowed { settings } => settings,
                SettingsWriteVerdict::Locked { path } => {
                    return Err(SettingsError::new(
                        "write-managed-setting",
                        format!("{path} is locked by the managed policy"),
                    ));
                }
            };
            next = match policy.providers.vet_write(&loaded.settings, &vetted) {
                ProviderWriteVerdict::Allowed { settings } => settings,
                ProviderWriteVerdict::Locked { path } => {
                    return Err(SettingsError::new(
                        "write-managed-setting",
                        format!("{path} is locked by the managed policy"),
                    ));
                }
                ProviderWriteVerdict::Disallowed { instance_id, label } => {
                    let organization = policy
                        .summary
                        .as_ref()
                        .and_then(|summary| summary.get("organization"))
                        .and_then(Value::as_str);
                    return Err(SettingsError {
                        operation: "use-disallowed-provider",
                        provider_instance_id: Some(instance_id),
                        environment_variable: None,
                        cause: disallowed_provider_message(organization, &label),
                    });
                }
            };
        }
        let written = secrets::apply(&*self.home, &changes, || true).map_err(not_applied)?;
        let saved = view::in_force_with_policy(&next, &*self.home, self.policy.as_deref())
            .and_then(|settings| {
                write(&*self.home, &next, &loaded.unknown)?;
                Ok(Arc::new(settings))
            });
        let settings = match saved {
            Ok(settings) => settings,
            Err(error) => {
                written.roll_back(&*self.home);
                return Err(error);
            }
        };
        *cached = Some(Cached {
            stored: next,
            in_force: Some(Arc::clone(&settings)),
        });
        self.changes.send_replace(Some(Arc::clone(&settings)));
        Ok(settings)
    }

    /// `revalidateInTurn`: a secret can change while the file stays the same, so this always tells.
    fn read_outside_edit(&self) {
        let mut cached = self.cached();
        let loaded = match self.read_again(&mut cached) {
            Ok(loaded) => loaded,
            Err(error) => {
                tracing::warn!(%error, "failed to read the edited settings");
                return;
            }
        };
        let settings =
            view::in_force_with_policy(&loaded.settings, &*self.home, self.policy.as_deref())
                .map(Arc::new);
        if let (Ok(settings), Some(cached)) = (&settings, cached.as_mut()) {
            cached.in_force = Some(Arc::clone(settings));
        }
        let settings = settings.unwrap_or_else(|error| {
            tracing::warn!(%error, "failed to materialize settings secrets");
            Arc::new(view::with_text_generation(loaded.settings))
        });
        self.changes.send_replace(Some(settings));
    }
}

fn write(
    home: &dyn Home,
    settings: &Value,
    unknown: &Map<String, Value>,
) -> Result<(), SettingsError> {
    let failed = |cause: String| SettingsError::new("write-file", cause);
    let text =
        file_text(settings, unknown).ok_or_else(|| failed("the settings do not encode".into()))?;
    home.write_file(&text)
        .map_err(|error| failed(error.to_string()))
}

fn not_applied(error: NotApplied<'_>) -> SettingsError {
    let about = |operation, change: &SecretChange, cause: String| SettingsError {
        operation,
        provider_instance_id: change.provider_instance_id.clone(),
        environment_variable: change.environment_variable.clone(),
        cause,
    };
    match error {
        NotApplied::LockLost => SettingsError::new("write-secret", "the write lock was lost"),
        NotApplied::Read(change, error) => about("read-secret", change, error.message()),
        NotApplied::Write(change, error) => {
            let operation = match change {
                SecretChange { value: Some(_), .. } => "write-secret",
                SecretChange { stale: true, .. } => "remove-stale-secret",
                _ => "remove-secret",
            };
            about(operation, change, error.message())
        }
    }
}

#[derive(Clone)]
pub struct SettingsService(Arc<Owner>);

impl SettingsService {
    /// The settings of a home whose folders and database are there.
    pub fn open(state_dir: &Path, database: PathBuf) -> anyhow::Result<Self> {
        Self::open_with_policy(state_dir, database, None)
    }

    #[allow(dead_code)]
    pub fn open_with_policy(
        state_dir: &Path,
        database: PathBuf,
        policy: Option<Arc<ManagedPolicy>>,
    ) -> anyhow::Result<Self> {
        Ok(Self::of_with_policy(
            Box::new(HomeFiles::open(state_dir, database)?),
            policy,
        ))
    }

    #[cfg(test)]
    fn of(home: Box<dyn Home>) -> Self {
        Self::of_with_policy(home, None)
    }

    fn of_with_policy(home: Box<dyn Home>, policy: Option<Arc<ManagedPolicy>>) -> Self {
        Self(Arc::new(Owner {
            home,
            policy,
            cached: Mutex::default(),
            changes: watch::Sender::new(None),
            writes: Arc::new(Semaphore::new(1)),
        }))
    }

    /// The policy in force, when there is one.
    #[allow(dead_code)]
    pub fn managed_policy(&self) -> Option<Arc<ManagedPolicy>> {
        self.0.policy.clone()
    }

    /// `ServerSettingsService.managedPolicy`: what clients see of the policy.
    pub fn managed_policy_summary(&self) -> Option<Value> {
        self.0
            .policy
            .as_ref()
            .and_then(|policy| policy.summary.clone())
    }

    /// On a thread of its own, where a caller that goes away does not end a write halfway.
    async fn run<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Owner) -> Result<T, SettingsError> + Send + 'static,
    ) -> Result<T, SettingsError> {
        let owner = Arc::clone(&self.0);
        tokio::task::spawn_blocking(move || work(&owner))
            .await
            .unwrap_or_else(|error| Err(SettingsError::new("read-file", error.to_string())))
    }

    fn path(&self) -> &Path {
        self.0.home.path()
    }

    pub async fn get(&self) -> Result<Settings, SettingsError> {
        self.run(Owner::get).await
    }

    /// For a caller that cannot wait. Once the settings were read this only waits for a write.
    pub fn now(&self) -> Result<Settings, SettingsError> {
        let told = self.0.changes.borrow().clone();
        told.map_or_else(|| self.0.get(), Ok)
    }

    async fn write_turn(&self) -> Option<OwnedSemaphorePermit> {
        // Never closed.
        Arc::clone(&self.0.writes).acquire_owned().await.ok()
    }

    /// `withSettingsSnapshot`: nothing changes the settings until the second part is dropped.
    pub async fn hold(&self) -> Result<(Settings, impl Send + use<>), SettingsError> {
        let turn = self.write_turn().await;
        Ok((self.get().await?, turn))
    }

    pub async fn update(&self, update: Update) -> Result<Settings, SettingsError> {
        let turn = self.write_turn().await;
        // The turn ends with the write, also when the caller went away.
        self.run(move |owner| {
            let _turn = turn;
            owner.update(&update)
        })
        .await
    }

    /// For a caller that cannot wait: on its thread, until the settings are saved. It passes those
    /// that [`Self::hold`] the settings, so it is not for a change of the provider instances.
    pub fn update_now(&self, update: &Update) -> Result<Settings, SettingsError> {
        self.0.update(update)
    }

    /// Changes from now on. Of several in quick succession only the last is seen.
    pub fn changes(&self) -> watch::Receiver<Option<Settings>> {
        self.0.changes.subscribe()
    }

    /// `start`: reads the settings, and again after each edit from outside until the watch is
    /// dropped. An edit made once this returns is seen.
    pub async fn start(&self) -> Result<AbortOnDrop, SettingsError> {
        let path = self.0.home.path().to_path_buf();
        let own = watched(&path).await;
        let linked = match link_target(&path) {
            Some(target) => Some((target.clone(), watched_target(target).await)),
            None => None,
        };
        self.run(|owner| owner.read_again(&mut owner.cached()).map(drop))
            .await?;
        let service = self.clone();
        Ok(AbortOnDrop(tokio::spawn(async move {
            service.follow_edits(&path, own, linked).await;
        })))
    }

    async fn follow_edits(
        &self,
        path: &Path,
        mut own: Events,
        mut linked: Option<(PathBuf, Events)>,
    ) {
        let mut due: Option<Instant> = None;
        loop {
            let link_event = async {
                match &mut linked {
                    Some((_, events)) => events.next().await,
                    None => std::future::pending().await,
                }
            };
            let settled = async {
                match due {
                    Some(due) => tokio::time::sleep_until(due).await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                event = own.next() => {
                    if event.is_none() {
                        tracing::warn!("edits of the settings file are no longer seen");
                        return;
                    }
                    // The link may lead elsewhere now.
                    let target = link_target(path);
                    if target.as_ref() != linked.as_ref().map(|(target, _)| target) {
                        linked = match target {
                            Some(target) => Some((target.clone(), watched_target(target).await)),
                            None => None,
                        };
                    }
                    due = Some(Instant::now() + DEBOUNCE);
                }
                event = link_event => {
                    if event.is_none() {
                        linked = None;
                    }
                    due = Some(Instant::now() + DEBOUNCE);
                }
                () = settled => {
                    due = None;
                    let turn = self.write_turn().await;
                    let read = self.run(move |owner| {
                        let _turn = turn;
                        owner.read_outside_edit();
                        Ok(())
                    });
                    if let Err(error) = read.await {
                        tracing::warn!(%error, "failed to read the edited settings");
                    }
                }
            }
        }
    }
}

pub(super) type Events = BoxStream<'static, ()>;

/// Resolves once the watch is there, or cannot be.
pub(super) async fn watched(path: &Path) -> Events {
    let (ready, mut is_ready) = watch::channel(false);
    let events = watch_directory_entry(path, ready);
    let _ = is_ready.wait_for(|ready| *ready).await;
    events.filter_map(|event| async { event.ok() }).boxed()
}

/// Also sees the folder of `target` replaced by another of its name.
async fn watched_target(target: PathBuf) -> Events {
    let Some(folder) = target.parent().map(Path::to_path_buf) else {
        return futures::stream::pending().boxed();
    };
    if let Err(error) = std::fs::create_dir_all(&folder) {
        tracing::warn!(%error, "could not make the folder the settings link to");
    }
    let (opened, mut is_open) = watch::channel(false);
    let mut events = watch_directory_replacements(
        move |ready| watch_directory_entry(&folder, ready),
        move || watch_directory_entry(&target, opened.clone()),
    );
    // The inner watch only opens while the stream is read, and never if the folder is gone.
    let mut first = None;
    let open = async {
        let _ = is_open.wait_for(|open| *open).await;
    };
    tokio::select! {
        () = open => {}
        event = events.next() => first = event,
        () = tokio::time::sleep(OPEN_WAIT) => {}
    }
    futures::stream::iter(first)
        .chain(events)
        .filter_map(|event| async { event.ok() })
        .boxed()
}

/// Where a `settings.json` that is a link leads.
fn link_target(path: &Path) -> Option<PathBuf> {
    std::fs::symlink_metadata(path)
        .is_ok_and(|metadata| metadata.is_symlink())
        .then(|| resolve_symlink_target(path).ok())
        .flatten()
}

#[cfg(test)]
mod tests;
