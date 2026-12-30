//! The shell environment that the desktop app sends after the start: what Node wrote into its own
//! `process.env` (`makeApplyDesktopShellEnvironmentSnapshot`). This process changes what its
//! providers and programs start from instead, and `ProviderHostPathWatcher` rebuilds what was
//! missing.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_shared::host_process::{self, repaired_environment};
use ortres_shared::shell::is_command_available::apply_shell_environment;
use serde_json::Value;
use tokio::sync::watch;

use crate::policy::managed_providers::ProviderHostEnvironment;
use crate::provider::errors::ProviderDriverError;
use crate::provider::provider_instance_registry::{
    AnyProviderDriver, ProviderDriverCreateInput, ProviderInstance, Scope,
};
use crate::provider::provider_registry::ProviderRegistry;
use crate::resource_monitor::desktop_host_channel::record_desktop_host_sample_health::{
    ApplyShellEnvironment, DesktopShellEnvironmentSnapshot,
};
use crate::settings_secret_value::SecretReferenceField;
use crate::watch_directory_replacements::AbortOnDrop;

type Environment = HashMap<String, String>;
type Patch = HashMap<String, Option<String>>;
type Drivers = Vec<Arc<dyn AnyProviderDriver>>;

const EXTRA_CA_CERTS: &str = "NODE_EXTRA_CA_CERTS";

fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Default)]
struct Sent {
    /// Every snapshot so far: the providers can start after one arrived.
    patch: Patch,
    providers: Option<Arc<Mutex<Environment>>>,
}

#[derive(Clone, Default)]
pub struct ShellEnvironment(Arc<Mutex<Sent>>);

impl ShellEnvironment {
    /// What the desktop channel does with a snapshot.
    pub fn applier(&self) -> ApplyShellEnvironment {
        let shell = self.clone();
        Box::new(move |environment, snapshot| shell.apply(environment, snapshot))
    }

    fn apply(&self, environment: &mut Environment, snapshot: &DesktopShellEnvironmentSnapshot) {
        let platform = host_process::platform();
        if snapshot.platform != platform {
            return;
        }
        apply_shell_environment(environment, &snapshot.environment, platform);
        let mut sent = lock(&self.0);
        sent.patch.extend(snapshot.environment.clone());
        repaired_environment().patch(&snapshot.environment);
        if let Some(providers) = &sent.providers {
            apply_shell_environment(&mut lock(providers), &snapshot.environment, platform);
        }
        drop(sent);
        if let Some(Some(file)) = snapshot.environment.get(EXTRA_CA_CERTS)
            && !file.is_empty()
        {
            trust(file.clone());
        }
    }

    /// From now on each snapshot changes `providers` too, after what the earlier ones sent.
    pub fn follow(&self, providers: Arc<Mutex<Environment>>) {
        let mut sent = lock(&self.0);
        apply_shell_environment(&mut lock(&providers), &sent.patch, host_process::platform());
        // Reading the shell at the start replaced them.
        repaired_environment().patch(&sent.patch);
        sent.providers = Some(providers);
    }
}

/// Reads off the server's thread. As Node, a file that cannot be read changes nothing.
fn trust(file: String) {
    tokio::task::spawn_blocking(move || match std::fs::read_to_string(file) {
        Ok(certificates) => ortres_provider::outbound_client::trust(&certificates),
        Err(error) => tracing::warn!(%error, "Failed to update desktop shell TLS certificates."),
    });
}

/// The desktop's shell PATH can arrive after drivers were built and checked against a bare one.
pub fn rebuild_on_path_change(
    mut path_changes: watch::Receiver<u64>,
    providers: Arc<dyn ProviderRegistry>,
) -> AbortOnDrop {
    AbortOnDrop(tokio::spawn(async move {
        while path_changes.changed().await.is_ok() {
            providers.rebuild_missing_and_refresh().await;
        }
    }))
}

struct Built {
    from: Environment,
    drivers: Drivers,
}

struct Following {
    host: ProviderHostEnvironment,
    make: Box<dyn Fn(Environment) -> Drivers + Send + Sync>,
    built: Mutex<Built>,
}

impl Following {
    /// The drivers for the environment as it is now.
    fn driver(&self, index: usize) -> Option<Arc<dyn AnyProviderDriver>> {
        let now = self.host.variables();
        let mut built = lock(&self.built);
        if built.from != now {
            built.drivers = (self.make)(now.clone());
            built.from = now;
        }
        built.drivers.get(index).cloned()
    }
}

struct FollowingDriver {
    first: Arc<dyn AnyProviderDriver>,
    index: usize,
    following: Arc<Following>,
}

/// Drivers copy the environment they launch from. These copy the one of the time an instance is
/// made, as Node's do.
pub fn following_drivers(
    host: ProviderHostEnvironment,
    make: impl Fn(Environment) -> Drivers + Send + Sync + 'static,
) -> Drivers {
    let from = host.variables();
    let drivers = make(from.clone());
    let following = Arc::new(Following {
        host,
        make: Box::new(make),
        built: Mutex::new(Built {
            from,
            drivers: drivers.clone(),
        }),
    });
    let wrapped = drivers.into_iter().enumerate().map(|(index, first)| {
        Arc::new(FollowingDriver {
            first,
            index,
            following: Arc::clone(&following),
        }) as Arc<dyn AnyProviderDriver>
    });
    wrapped.collect()
}

impl AnyProviderDriver for FollowingDriver {
    fn driver_kind(&self) -> &str {
        self.first.driver_kind()
    }

    fn secret_reference_fields(&self) -> &[SecretReferenceField] {
        self.first.secret_reference_fields()
    }

    fn decode_config(&self, config: &Value) -> Result<Value, String> {
        self.first.decode_config(config)
    }

    fn default_config(&self) -> Value {
        self.first.default_config()
    }

    fn create(
        &self,
        input: ProviderDriverCreateInput,
        scope: Scope,
    ) -> BoxFuture<'_, Result<ProviderInstance, ProviderDriverError>> {
        let driver = self.following.driver(self.index);
        let driver = driver.unwrap_or_else(|| Arc::clone(&self.first));
        async move { driver.create(input, scope).await }.boxed()
    }
}
