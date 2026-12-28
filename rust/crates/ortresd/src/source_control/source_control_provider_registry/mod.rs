#![allow(dead_code)]
#![allow(clippy::result_large_err, clippy::type_complexity)]

//! Port of `apps/server/src/sourceControl/SourceControlProviderRegistry.ts`.
//!
//! `git.remotes` of the source control host stands for `VcsDriverRegistry.resolve`, and comparing
//! the settings before an unknown server is asked about stands for the settings subscription.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use futures::FutureExt;
use futures::future::{BoxFuture, Shared, join_all};
use indexmap::IndexMap;
use ortres_shared::js_text::js_trim;
use serde_json::Value;

use crate::forge::source_control_core::server_discovery::is_vcs_process_spawn_error::{
    HostServices, refine_unknown_remote_provider,
};
use crate::forge::source_control_core::server_discovery::{
    ProcessRun, SourceControlProviderDiscoveryItem, SourceControlProviderDiscoverySpec,
    probe_source_control_provider,
};
use crate::forge::source_control_core::shared_definition::http_url::SourceControlDefinitionRegistry;
use crate::server_source_control_host::SourceControlHost;
use crate::server_source_control_provider::{
    RepositoryIdentity, SourceControlLinkSubject, SourceControlProvider,
    SourceControlProviderContext, SourceControlProviderError,
};

mod bound_provider;
#[cfg(test)]
mod tests;

use bound_provider::{BoundProvider, UnsupportedProvider};

const PROVIDER_DETECTION_CACHE_CAPACITY: usize = 2_048;
const PROVIDER_DETECTION_CACHE_TTL: Duration = Duration::from_secs(5);
const UNKNOWN_REMOTE_CACHE_CAPACITY: usize = 512;
const UNKNOWN_REMOTE_CACHE_TTL: Duration = Duration::from_secs(60 * 60);
/// Node keeps an unclaimed server for the hour too, but drops it on a rescan. Node still answers
/// the rescan when settings name secrets, so ortresd asks again soon instead, at most once per
/// server and minute.
const UNCLAIMED_REMOTE_CACHE_TTL: Duration = Duration::from_secs(60);

type Provider = Arc<dyn SourceControlProvider>;
type Context = Option<SourceControlProviderContext>;
/// The monotonic clock the caches expire on.
type Clock = Arc<dyn Fn() -> Instant + Send + Sync>;

/// `SourceControlProviderRegistration`.
#[derive(Clone)]
pub struct SourceControlProviderRegistration {
    pub kind: String,
    pub provider: Provider,
    pub discovery: SourceControlProviderDiscoverySpec,
}

/// `SourceControlProviderHandle`.
#[derive(Clone)]
pub struct SourceControlProviderHandle {
    pub provider: Provider,
    pub context: Context,
}

struct Slot<V> {
    generation: u64,
    value: Shared<BoxFuture<'static, V>>,
    /// Unset while the lookup runs.
    expires: Option<Instant>,
}

/// `Effect.Cache`: callers of one key share the lookup in flight, and its result is kept for as
/// long as `ttl` says.
struct LookupCache<V: Clone> {
    capacity: usize,
    clock: Clock,
    slots: Mutex<(u64, IndexMap<String, Slot<V>>)>,
}

impl<V: Clone> LookupCache<V> {
    fn new(capacity: usize, clock: Clock) -> Self {
        Self {
            capacity,
            clock,
            slots: Mutex::new((0, IndexMap::new())),
        }
    }

    fn lock(&self) -> MutexGuard<'_, (u64, IndexMap<String, Slot<V>>)> {
        self.slots.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn get(
        &self,
        key: String,
        lookup: impl FnOnce() -> BoxFuture<'static, V>,
        ttl: impl FnOnce(&V) -> Duration,
    ) -> V {
        let (generation, value) = {
            let mut guard = self.lock();
            let (next, slots) = &mut *guard;
            match slots.get(&key) {
                Some(slot) if slot.expires.is_none_or(|expires| (self.clock)() < expires) => {
                    (slot.generation, slot.value.clone())
                }
                _ => {
                    *next += 1;
                    let value = lookup().shared();
                    slots.shift_remove(&key);
                    if slots.len() >= self.capacity {
                        slots.shift_remove_index(0);
                    }
                    slots.insert(
                        key.clone(),
                        Slot {
                            generation: *next,
                            value: value.clone(),
                            expires: None,
                        },
                    );
                    (*next, value)
                }
            }
        };
        let answer = value.await;
        let mut guard = self.lock();
        if let Some(slot) = guard.1.get_mut(&key)
            && slot.generation == generation
            && slot.expires.is_none()
        {
            let ttl = ttl(&answer);
            if ttl.is_zero() {
                guard.1.shift_remove(&key);
            } else {
                slot.expires = Some((self.clock)() + ttl);
            }
        }
        answer
    }

    fn invalidate_all(&self) {
        self.lock().1.clear();
    }
}

fn select_provider_context(
    definitions: &SourceControlDefinitionRegistry,
    remotes: &Value,
) -> Context {
    let candidates: Vec<SourceControlProviderContext> = remotes
        .get("remotes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|remote| {
            let name = remote.get("name")?.as_str()?;
            let url = remote.get("url")?.as_str()?;
            Some(SourceControlProviderContext {
                provider: definitions.recognize_remote(url)?,
                remote_name: name.to_owned(),
                remote_url: url.to_owned(),
                requested_host: None,
            })
        })
        .collect();
    candidates
        .iter()
        .find(|candidate| candidate.remote_name == "origin")
        .or_else(|| {
            candidates
                .iter()
                .find(|candidate| candidate.provider.kind != "unknown")
        })
        .or_else(|| candidates.first())
        .cloned()
}

/// The remote's address without its last two path segments, so every checkout of one server
/// shares a lookup. The host of a URL is never taken for a segment.
fn server_of_remote(remote_url: &str) -> &str {
    let url = js_trim(remote_url);
    let body = url.strip_suffix('/').unwrap_or(url);
    let Some((head, last)) = body.rsplit_once('/') else {
        return url;
    };
    if last.is_empty() || last.contains(':') {
        return url;
    }
    let start = head.rfind(['/', ':']).map_or(0, |at| at + 1);
    let prefix = &url[..start];
    let in_authority = prefix
        .rfind('/')
        .is_some_and(|at| prefix[..at].ends_with('/'));
    if start == head.len() || in_authority {
        return url;
    }
    prefix
}

fn unknown_remote_key(context: &SourceControlProviderContext) -> String {
    [
        context.provider.name.as_str(),
        context.provider.base_url.as_str(),
        server_of_remote(&context.remote_url),
        context.requested_host.as_deref().unwrap_or_default(),
    ]
    .join("\n")
}

fn discovery_fingerprint(items: &[SourceControlProviderDiscoveryItem]) -> String {
    let rows: Vec<_> = items
        .iter()
        .map(|item| {
            let accounts = item.auth.accounts.as_ref().map(|accounts| {
                accounts
                    .iter()
                    .map(|account| (account.host.as_str(), account.authenticated))
                    .collect::<Vec<_>>()
            });
            (
                item.kind.as_str(),
                item.status,
                item.auth.status,
                item.auth.host.as_deref(),
                accounts,
            )
        })
        .collect();
    format!("{rows:?}")
}

fn detect_failed(cwd: &str, cause: &Value) -> SourceControlProviderError {
    SourceControlProviderError {
        provider: "unknown".to_owned(),
        operation: "detectProvider".to_owned(),
        cwd: cwd.to_owned(),
        command: None,
        repository: None,
        reference: None,
        detail: "Failed to detect source control provider.".to_owned(),
        cause: Some(cause.to_string()),
    }
}

pub struct SourceControlProviderRegistryServices {
    pub cwd: String,
    pub host: Arc<dyn SourceControlHost>,
    pub definitions: Arc<SourceControlDefinitionRegistry>,
    pub host_services: Arc<dyn Fn() -> HostServices + Send + Sync>,
    pub clock: Arc<dyn Fn() -> Instant + Send + Sync>,
}

/// What the lookups need, shared with the futures the caches keep.
struct Lookups {
    services: SourceControlProviderRegistryServices,
    discovery_specs: Vec<SourceControlProviderDiscoverySpec>,
    unknown_remotes: LookupCache<(
        Option<crate::server_source_control_provider::SourceControlProviderInfo>,
        bool,
    )>,
    /// A hash of the settings last read, which hold secrets.
    settings_seen: Mutex<Option<u64>>,
}

impl Lookups {
    /// Forgets what unknown servers answered once the settings differ from the last read. Settings
    /// that cannot be read leave the answers standing.
    async fn compare_settings(&self) {
        let Ok(settings) = self.services.host.get().await else {
            return;
        };
        let mut hasher = DefaultHasher::new();
        settings.to_string().hash(&mut hasher);
        let now = hasher.finish();
        let mut seen = self
            .settings_seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if seen.replace(now).is_some_and(|before| before != now) {
            self.settings_changed();
        }
    }

    /// A settings change can change what an unknown server answers.
    fn settings_changed(&self) {
        self.unknown_remotes.invalidate_all();
    }

    fn process(&self) -> ProcessRun {
        let host = Arc::clone(&self.services.host);
        Arc::new(move |input| {
            let host = Arc::clone(&host);
            Box::pin(async move { host.run(input).await })
        })
    }

    async fn refine_context(self: &Arc<Self>, cwd: &str, context: Context) -> Context {
        let Some(context) = context.clone().filter(|c| c.provider.kind == "unknown") else {
            return context;
        };
        self.compare_settings().await;
        let lookups = Arc::clone(self);
        let asked = context.clone();
        let cwd = cwd.to_owned();
        let (provider, _) = self
            .unknown_remotes
            .get(
                unknown_remote_key(&context),
                move || {
                    async move {
                        let environment = (lookups.services.host_services)().environment;
                        let verdict = refine_unknown_remote_provider(
                            &lookups.discovery_specs,
                            &lookups.process(),
                            &environment,
                            &cwd,
                            &asked,
                        )
                        .await;
                        (verdict.provider, verdict.settled)
                    }
                    .boxed()
                },
                |(provider, settled)| match (settled, provider) {
                    (false, _) => Duration::ZERO,
                    (true, None) => UNCLAIMED_REMOTE_CACHE_TTL,
                    (true, Some(_)) => UNKNOWN_REMOTE_CACHE_TTL,
                },
            )
            .await;
        Some(match provider {
            Some(provider) => SourceControlProviderContext {
                provider,
                ..context
            },
            None => context,
        })
    }

    async fn detect_provider_context(
        self: Arc<Self>,
        cwd: String,
    ) -> Result<Context, SourceControlProviderError> {
        let remotes = self
            .services
            .host
            .remotes(cwd.clone())
            .await
            .map_err(|cause| detect_failed(&cwd, &cause))?
            .await
            .map_err(|cause| detect_failed(&cwd, &cause))?;
        let selected = select_provider_context(&self.services.definitions, &remotes);
        Ok(self.refine_context(&cwd, selected).await)
    }
}

/// `SourceControlProviderRegistry`.
pub struct SourceControlProviderRegistry {
    lookups: Arc<Lookups>,
    /// The providers in registration order.
    order: Vec<Provider>,
    providers: HashMap<String, Provider>,
    provider_contexts: LookupCache<Result<Context, SourceControlProviderError>>,
    last_discovery: Mutex<Option<String>>,
}

impl SourceControlProviderRegistry {
    /// `makeWithProviders`.
    pub fn with_providers(
        services: SourceControlProviderRegistryServices,
        registrations: Vec<SourceControlProviderRegistration>,
    ) -> Self {
        let discovery_specs = registrations
            .iter()
            .map(|registration| registration.discovery.clone())
            .collect();
        let clock = Arc::clone(&services.clock);
        Self {
            lookups: Arc::new(Lookups {
                services,
                discovery_specs,
                unknown_remotes: LookupCache::new(
                    UNKNOWN_REMOTE_CACHE_CAPACITY,
                    Arc::clone(&clock),
                ),
                settings_seen: Mutex::new(None),
            }),
            order: registrations
                .iter()
                .map(|registration| Arc::clone(&registration.provider))
                .collect(),
            providers: registrations
                .into_iter()
                .map(|registration| (registration.kind, registration.provider))
                .collect(),
            provider_contexts: LookupCache::new(PROVIDER_DETECTION_CACHE_CAPACITY, clock),
            last_discovery: Mutex::new(None),
        }
    }

    /// The server's repository identity refinement: the first provider, in registration order,
    /// that changes `identity`.
    pub async fn refine_repository_identity(
        self: Arc<Self>,
        identity: RepositoryIdentity,
    ) -> Result<RepositoryIdentity, SourceControlProviderError> {
        for provider in &self.order {
            let registry = Arc::clone(&self);
            let refined = provider
                .refine_repository_identity(
                    identity.clone(),
                    Arc::new(move |cwd: &str, context: &SourceControlProviderContext| {
                        let registry = Arc::clone(&registry);
                        let (cwd, context) = (cwd.to_owned(), context.clone());
                        async move {
                            Ok(registry.resolve_handle(&cwd, Some(context)).await?.context)
                        }
                        .boxed()
                    }),
                )
                .await?;
            if refined != identity {
                return Ok(refined);
            }
        }
        Ok(identity)
    }

    /// The registered kinds, in registration order.
    pub fn kinds(&self) -> Vec<&str> {
        self.order.iter().map(|provider| provider.kind()).collect()
    }

    pub fn get(&self, kind: &str) -> Provider {
        self.providers
            .get(kind)
            .map(Arc::clone)
            .unwrap_or_else(|| Arc::new(UnsupportedProvider(kind.to_owned())))
    }

    /// None for an address no provider reads.
    pub fn resolve_link(
        &self,
        cwd: &str,
        url: &reqwest::Url,
    ) -> Option<BoxFuture<'static, Result<SourceControlLinkSubject, SourceControlProviderError>>>
    {
        if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
            return None;
        }
        let kind = self
            .lookups
            .services
            .definitions
            .recognize_remote(url.as_str())?
            .kind;
        self.providers.get(&kind)?.resolve_link(cwd, url)
    }

    pub async fn resolve_handle(
        &self,
        cwd: &str,
        context: Context,
    ) -> Result<SourceControlProviderHandle, SourceControlProviderError> {
        let context = match context {
            Some(context) => self.lookups.refine_context(cwd, Some(context)).await,
            None => {
                let lookups = Arc::clone(&self.lookups);
                let asked = cwd.to_owned();
                self.provider_contexts
                    .get(
                        cwd.to_owned(),
                        move || lookups.detect_provider_context(asked).boxed(),
                        |answer| {
                            if answer.is_ok() {
                                PROVIDER_DETECTION_CACHE_TTL
                            } else {
                                Duration::ZERO
                            }
                        },
                    )
                    .await?
            }
        };
        let kind = context
            .as_ref()
            .map_or("unknown", |context| context.provider.kind.as_str());
        let provider = self.get(kind);
        Ok(SourceControlProviderHandle {
            provider: match &context {
                Some(context) => Arc::new(BoundProvider {
                    provider,
                    context: context.clone(),
                }),
                None => provider,
            },
            context,
        })
    }

    pub async fn resolve(&self, cwd: &str) -> Result<Provider, SourceControlProviderError> {
        Ok(self.resolve_handle(cwd, None).await?.provider)
    }

    /// Every host, and whether the answer changed since the last one: which forge claims a remote
    /// may have changed with it.
    pub async fn discover(&self) -> (Vec<SourceControlProviderDiscoveryItem>, bool) {
        let process = self.lookups.process();
        let host = (self.lookups.services.host_services)();
        let items = join_all(self.lookups.discovery_specs.iter().map(|spec| {
            probe_source_control_provider(spec, &process, &host, &self.lookups.services.cwd)
        }))
        .await;
        // A CLI installed or signed in since the last check may claim a remote no forge claimed.
        let fingerprint = discovery_fingerprint(&items);
        let mut last = self
            .last_discovery
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let changed = last.as_ref() != Some(&fingerprint) && last.replace(fingerprint).is_some();
        if changed {
            self.lookups.unknown_remotes.invalidate_all();
        }
        (items, changed)
    }
}
