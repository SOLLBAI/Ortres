#![allow(dead_code)]

//! Port of `packages/secret-provider-core/src/server/SecretResolver.ts`.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};

use serde_json::Value;
use tokio::sync::Semaphore;

/// `SecretReference` from `@ortres/contracts` (not generated in `ortres-types`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SecretReference {
    pub provider: String,
    pub reference: String,
}

/// One `ServerSettings["secretProviders"]` entry.
#[derive(Debug, Clone, PartialEq)]
pub struct SecretProviderSettings {
    pub kind: String,
    pub label: String,
    pub config: Value,
}

/// The parts of `SecretProviderDriver` used by the resolver.
pub trait SecretProviderDriver: Send + Sync {
    fn kind(&self) -> &str;
    /// `decodeConfigWith(driver.definition.configSchema)`.
    fn decode_config(&self, config: &Value) -> Option<Value>;
    /// `driver.definition.isReference`.
    fn is_reference(&self, reference: &str) -> bool;
    /// `driver.read(config, references)`.
    fn read<'a>(
        &'a self,
        config: &'a Value,
        references: &'a [String],
    ) -> Pin<Box<dyn Future<Output = Vec<Option<String>>> + Send + 'a>>;
}

/// A driver as `defineSecretProviderDriver` builds it, as the resolver reads it.
impl SecretProviderDriver for crate::server_driver::SecretProviderDriver {
    fn kind(&self) -> &str {
        &self.kind
    }

    fn decode_config(&self, config: &Value) -> Option<Value> {
        (self.definition.config_schema)(config)
    }

    fn is_reference(&self, reference: &str) -> bool {
        (self.definition.is_reference)(reference)
    }

    fn read<'a>(
        &'a self,
        config: &'a Value,
        references: &'a [String],
    ) -> Pin<Box<dyn Future<Output = Vec<Option<String>>> + Send + 'a>> {
        (self.read)(config, references)
    }
}

/// `settings.secretProviders`; none when the settings cannot be read.
fn providers_in(settings: Option<Value>) -> HashMap<String, SecretProviderSettings> {
    let text = |entry: &Value, key: &str| entry.get(key)?.as_str().map(str::to_owned);
    settings
        .as_ref()
        .and_then(|settings| settings.get("secretProviders")?.as_object())
        .into_iter()
        .flatten()
        .filter_map(|(id, entry)| {
            let provider = SecretProviderSettings {
                kind: text(entry, "kind")?,
                label: text(entry, "label")?,
                config: entry.get("config").cloned().unwrap_or(Value::Null),
            };
            Some((id.clone(), provider))
        })
        .collect()
}

/// The server's resolver over `drivers`, reading the providers from the settings on every use.
pub fn over_settings(
    drivers: Vec<Arc<dyn SecretProviderDriver>>,
    read_settings: Arc<dyn Fn() -> Option<Value> + Send + Sync>,
) -> SecretResolver {
    make(drivers, move || providers_in(read_settings()))
}

/// `BUILT_IN_SECRET_PROVIDER_DRIVER_LIST` (`apps/server/src/secrets/secretProviderDefinitions.ts`),
/// in the shared registry's order. `runner` spawns `op` from `PATH`.
pub fn built_in_secret_provider_driver_list(
    runner: Arc<crate::process_runner::ProcessRunner>,
) -> Vec<crate::server_driver::SecretProviderDriver> {
    use crate::forge::secret_provider_onepassword::server_driver as one_password;
    let spawn = one_password::process_spawn(runner, one_password::ONE_PASSWORD_BINARY.to_owned());
    vec![one_password::driver(spawn, std::env::temp_dir())]
}

/// `SecretResolver.layer` of `apps/server/src/secrets`, over every built-in driver.
pub fn server_layer(
    read_settings: Arc<dyn Fn() -> Option<Value> + Send + Sync>,
    runner: Arc<crate::process_runner::ProcessRunner>,
) -> SecretResolver {
    let drivers = built_in_secret_provider_driver_list(runner)
        .into_iter()
        .map(|driver| Arc::new(driver) as Arc<dyn SecretProviderDriver>)
        .collect();
    over_settings(drivers, read_settings)
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// `cacheKey`.
fn cache_key(reference: &SecretReference) -> String {
    format!("{}\u{0000}{}", reference.provider, reference.reference)
}

/// `CachedSecret`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CachedSecret {
    config: String,
    value: Option<String>,
}

/// `decodeConfigWith`.
fn decode_config_with(driver: &dyn SecretProviderDriver, config: &Value) -> Option<Value> {
    driver.decode_config(config)
}

/// `ReadablePlan`.
struct ReadablePlan {
    driver: Arc<dyn SecretProviderDriver>,
    config: Value,
    config_key: String,
}

struct WantedGroup {
    plan: ReadablePlan,
    by_reference: Vec<(String, Vec<SecretReference>)>,
}

struct Inner {
    drivers_by_kind: HashMap<String, Arc<dyn SecretProviderDriver>>,
    secret_providers: Box<dyn Fn() -> HashMap<String, SecretProviderSettings> + Send + Sync>,
    cache: Mutex<HashMap<String, CachedSecret>>,
    semaphore: Arc<Semaphore>,
}

/// `SecretResolver` service.
#[derive(Clone)]
pub struct SecretResolver {
    inner: Arc<Inner>,
}

/// `make`.
pub fn make(
    drivers: Vec<Arc<dyn SecretProviderDriver>>,
    secret_providers: impl Fn() -> HashMap<String, SecretProviderSettings> + Send + Sync + 'static,
) -> SecretResolver {
    let mut drivers_by_kind: HashMap<String, Arc<dyn SecretProviderDriver>> = HashMap::new();
    for driver in drivers {
        drivers_by_kind.insert(driver.kind().to_string(), driver);
    }
    SecretResolver {
        inner: Arc::new(Inner {
            drivers_by_kind,
            secret_providers: Box::new(secret_providers),
            cache: Mutex::new(HashMap::new()),
            semaphore: Arc::new(Semaphore::new(1)),
        }),
    }
}

/// `layer`.
pub fn layer(
    drivers: Vec<Arc<dyn SecretProviderDriver>>,
    secret_providers: impl Fn() -> HashMap<String, SecretProviderSettings> + Send + Sync + 'static,
) -> SecretResolver {
    make(drivers, secret_providers)
}

impl SecretResolver {
    fn plan_for(
        &self,
        providers: &HashMap<String, SecretProviderSettings>,
        reference: &SecretReference,
    ) -> Option<ReadablePlan> {
        let provider = providers.get(&reference.provider)?;
        let driver = self.inner.drivers_by_kind.get(&provider.kind)?.clone();
        if !driver.is_reference(&reference.reference) {
            return None;
        }
        let config = decode_config_with(driver.as_ref(), &provider.config)?;
        let config_key = serde_json::to_string(&config).unwrap_or_default();
        Some(ReadablePlan {
            driver,
            config,
            config_key,
        })
    }

    fn is_cached(&self, reference: &SecretReference, plan: &ReadablePlan) -> bool {
        lock(&self.inner.cache)
            .get(&cache_key(reference))
            .is_some_and(|cached| cached.config == plan.config_key)
    }

    fn answer(
        &self,
        references: &[SecretReference],
        plans: &[Option<ReadablePlan>],
    ) -> Vec<Option<String>> {
        references
            .iter()
            .enumerate()
            .map(|(index, reference)| {
                let plan = plans.get(index).and_then(|plan| plan.as_ref())?;
                if !self.is_cached(reference, plan) {
                    return None;
                }
                lock(&self.inner.cache)
                    .get(&cache_key(reference))
                    .and_then(|cached| cached.value.clone())
            })
            .collect()
    }

    /// `read(references, { fresh })`.
    pub async fn read(&self, references: &[SecretReference], fresh: bool) -> Vec<Option<String>> {
        let providers = (self.inner.secret_providers)();
        let plans: Vec<Option<ReadablePlan>> = references
            .iter()
            .map(|reference| self.plan_for(&providers, reference))
            .collect();
        let is_missing = |reference: &SecretReference, index: usize| {
            plans
                .get(index)
                .and_then(|plan| plan.as_ref())
                .is_some_and(|plan| fresh || !self.is_cached(reference, plan))
        };
        if !references
            .iter()
            .enumerate()
            .any(|(index, reference)| is_missing(reference, index))
        {
            return self.answer(references, &plans);
        }

        let _permit = match self.inner.semaphore.acquire().await {
            Ok(permit) => permit,
            Err(_) => return self.answer(references, &plans),
        };

        let mut wanted: Vec<(String, WantedGroup)> = Vec::new();
        for (index, reference) in references.iter().enumerate() {
            let Some(plan) = plans.get(index).and_then(|plan| plan.as_ref()) else {
                continue;
            };
            if !is_missing(reference, index) {
                continue;
            }
            let group_index = match wanted
                .iter()
                .position(|(provider, _)| provider == &reference.provider)
            {
                Some(index) => index,
                None => {
                    wanted.push((
                        reference.provider.clone(),
                        WantedGroup {
                            plan: ReadablePlan {
                                driver: plan.driver.clone(),
                                config: plan.config.clone(),
                                config_key: plan.config_key.clone(),
                            },
                            by_reference: Vec::new(),
                        },
                    ));
                    wanted.len() - 1
                }
            };
            if let Some((_, group)) = wanted.get_mut(group_index) {
                if let Some((_, same_reference)) = group
                    .by_reference
                    .iter_mut()
                    .find(|(key, _)| key == &reference.reference)
                {
                    same_reference.push(reference.clone());
                } else {
                    group
                        .by_reference
                        .push((reference.reference.clone(), vec![reference.clone()]));
                }
            }
        }

        let mut answered: HashMap<String, Option<String>> = HashMap::new();
        for (_, group) in &wanted {
            let reference_keys: Vec<String> = group
                .by_reference
                .iter()
                .map(|(reference, _)| reference.clone())
                .collect();
            let values = group
                .plan
                .driver
                .read(&group.plan.config, &reference_keys)
                .await;
            for (index, (_, same_reference)) in group.by_reference.iter().enumerate() {
                let value = values.get(index).cloned().flatten();
                let readable = value
                    .as_deref()
                    .is_some_and(|value| !value.trim().is_empty());
                for reference in same_reference {
                    answered.insert(cache_key(reference), value.clone());
                    if !fresh || readable || !self.is_cached(reference, &group.plan) {
                        lock(&self.inner.cache).insert(
                            cache_key(reference),
                            CachedSecret {
                                config: group.plan.config_key.clone(),
                                value: value.clone(),
                            },
                        );
                    }
                }
            }
        }
        if fresh {
            references
                .iter()
                .map(|reference| answered.get(&cache_key(reference)).cloned().flatten())
                .collect()
        } else {
            self.answer(references, &plans)
        }
    }

    /// `invalidate(references?)`.
    pub async fn invalidate(&self, references: Option<&[SecretReference]>) {
        let Ok(_permit) = self.inner.semaphore.acquire().await else {
            return;
        };
        match references {
            None => lock(&self.inner.cache).clear(),
            Some(references) => {
                let mut cache = lock(&self.inner.cache);
                for reference in references {
                    cache.remove(&cache_key(reference));
                }
            }
        }
    }

    /// `label(provider)`.
    pub fn label(&self, provider: &str) -> String {
        let providers = (self.inner.secret_providers)();
        match providers.get(provider) {
            Some(settings) => {
                let label = settings.label.trim();
                if label.is_empty() {
                    provider.to_string()
                } else {
                    label.to_string()
                }
            }
            None => provider.to_string(),
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    use serde_json::json;
    use tokio::sync::Notify;

    type Reads = Arc<Mutex<Vec<(String, Vec<String>)>>>;

    #[allow(clippy::type_complexity)]
    struct FakeDriver {
        answer: Box<dyn Fn(&str, &str) -> Option<String> + Send + Sync>,
        wait: Box<dyn Fn(&[String]) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>,
        reads: Reads,
    }

    impl SecretProviderDriver for FakeDriver {
        fn kind(&self) -> &str {
            "fake"
        }

        fn decode_config(&self, config: &Value) -> Option<Value> {
            config.get("account").and_then(Value::as_str)?;
            Some(config.clone())
        }

        fn is_reference(&self, reference: &str) -> bool {
            reference.starts_with("fake://")
        }

        fn read<'a>(
            &'a self,
            config: &'a Value,
            references: &'a [String],
        ) -> Pin<Box<dyn Future<Output = Vec<Option<String>>> + Send + 'a>> {
            Box::pin(async move {
                (self.wait)(references).await;
                let account = config
                    .get("account")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                lock(&self.reads).push((account.clone(), references.to_vec()));
                references
                    .iter()
                    .map(|reference| (self.answer)(&account, reference))
                    .collect()
            })
        }
    }

    fn fake(account: &str) -> SecretProviderSettings {
        SecretProviderSettings {
            kind: "fake".to_string(),
            label: account.to_string(),
            config: json!({ "account": account }),
        }
    }

    fn reference(reference: &str) -> SecretReference {
        SecretReference {
            provider: "personal".to_string(),
            reference: reference.to_string(),
        }
    }

    fn reference_with_provider(reference: &str, provider: &str) -> SecretReference {
        SecretReference {
            provider: provider.to_string(),
            reference: reference.to_string(),
        }
    }

    fn fake_driver(
        answer: impl Fn(&str, &str) -> Option<String> + Send + Sync + 'static,
        wait: impl Fn(&[String]) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync + 'static,
    ) -> (Arc<dyn SecretProviderDriver>, Reads) {
        let reads: Reads = Arc::new(Mutex::new(Vec::new()));
        let driver = Arc::new(FakeDriver {
            answer: Box::new(answer),
            wait: Box::new(wait),
            reads: reads.clone(),
        });
        (driver, reads)
    }

    fn no_wait(_: &[String]) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        Box::pin(async {})
    }

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_string()).collect()
    }

    fn options(values: &[Option<&str>]) -> Vec<Option<String>> {
        values
            .iter()
            .map(|value| value.map(str::to_string))
            .collect()
    }

    #[tokio::test]
    async fn reads_a_reference_once_and_holds_it() {
        let (driver, reads) = fake_driver(|_, _| Some("sk-live".to_string()), no_wait);
        let resolver = make(vec![driver], || {
            HashMap::from([("personal".to_string(), fake("a"))])
        });
        let token = reference("fake://openai");

        assert_eq!(
            resolver.read(std::slice::from_ref(&token), false).await,
            options(&[Some("sk-live")])
        );
        assert_eq!(
            resolver.read(std::slice::from_ref(&token), false).await,
            options(&[Some("sk-live")])
        );
        assert_eq!(
            *lock(&reads),
            vec![("a".to_string(), strings(&["fake://openai"]))]
        );
    }

    #[tokio::test]
    async fn holds_a_failed_read_until_invalidated_then_reads_again() {
        let locked = Arc::new(AtomicBool::new(true));
        let locked_for_driver = locked.clone();
        let (driver, reads) = fake_driver(
            move |_, _| {
                if locked_for_driver.load(Ordering::SeqCst) {
                    None
                } else {
                    Some("sk-live".to_string())
                }
            },
            no_wait,
        );
        let resolver = make(vec![driver], || {
            HashMap::from([("personal".to_string(), fake("a"))])
        });
        let token = reference("fake://openai");

        assert_eq!(
            resolver.read(std::slice::from_ref(&token), false).await,
            vec![None]
        );
        locked.store(false, Ordering::SeqCst);
        assert_eq!(
            resolver.read(std::slice::from_ref(&token), false).await,
            vec![None]
        );
        assert_eq!(lock(&reads).len(), 1);

        resolver
            .invalidate(Some(std::slice::from_ref(&token)))
            .await;
        assert_eq!(
            resolver.read(std::slice::from_ref(&token), false).await,
            options(&[Some("sk-live")])
        );
        assert_eq!(lock(&reads).len(), 2);
    }

    #[tokio::test]
    async fn answers_a_cached_reference_while_another_reference_waits_on_its_provider() {
        let started = Arc::new(Notify::new());
        let unlock = Arc::new(Notify::new());
        let started_for_driver = started.clone();
        let unlock_for_driver = unlock.clone();
        let (driver, _reads) = fake_driver(
            |_, _| Some("sk-live".to_string()),
            move |references| {
                let started = started_for_driver.clone();
                let unlock = unlock_for_driver.clone();
                if references
                    .iter()
                    .any(|reference| reference == "fake://slow")
                {
                    Box::pin(async move {
                        started.notify_one();
                        unlock.notified().await;
                    })
                } else {
                    Box::pin(async {})
                }
            },
        );
        let resolver = make(vec![driver], || {
            HashMap::from([("personal".to_string(), fake("a"))])
        });
        assert_eq!(
            resolver.read(&[reference("fake://cached")], false).await,
            options(&[Some("sk-live")])
        );
        let slow_resolver = resolver.clone();
        let slow = tokio::spawn(async move {
            let slow_reference = reference("fake://slow");
            slow_resolver.read(&[slow_reference], false).await
        });
        started.notified().await;
        assert_eq!(
            resolver.read(&[reference("fake://cached")], false).await,
            options(&[Some("sk-live")])
        );
        unlock.notify_one();
        assert_eq!(slow.await.expect("slow join"), options(&[Some("sk-live")]));
    }

    #[tokio::test]
    async fn invalidates_every_reference_when_none_are_named() {
        let (driver, reads) = fake_driver(|_, _| Some("sk-live".to_string()), no_wait);
        let resolver = make(vec![driver], || {
            HashMap::from([("personal".to_string(), fake("a"))])
        });
        let token = reference("fake://openai");
        resolver.read(std::slice::from_ref(&token), false).await;
        resolver.invalidate(None).await;
        resolver.read(std::slice::from_ref(&token), false).await;
        assert_eq!(lock(&reads).len(), 2);
    }

    #[tokio::test]
    async fn reads_each_distinct_reference_of_a_provider_in_one_call_in_input_order() {
        let (driver, reads) = fake_driver(|_, reference| Some(reference.to_uppercase()), no_wait);
        let resolver = make(vec![driver], || {
            HashMap::from([("personal".to_string(), fake("a"))])
        });
        let values = resolver
            .read(
                &[
                    reference("fake://a"),
                    reference("fake://b"),
                    reference("fake://a"),
                ],
                false,
            )
            .await;
        assert_eq!(
            values,
            options(&[Some("FAKE://A"), Some("FAKE://B"), Some("FAKE://A")])
        );
        assert_eq!(
            *lock(&reads),
            vec![("a".to_string(), strings(&["fake://a", "fake://b"]))]
        );
    }

    #[tokio::test]
    async fn reads_each_provider_separately() {
        let (driver, reads) = fake_driver(
            |account, reference| Some(format!("{account}:{reference}")),
            no_wait,
        );
        let resolver = make(vec![driver], || {
            HashMap::from([
                ("personal".to_string(), fake("a")),
                ("work".to_string(), fake("b")),
            ])
        });
        let values = resolver
            .read(
                &[
                    reference("fake://a"),
                    reference_with_provider("fake://a", "work"),
                ],
                false,
            )
            .await;
        assert_eq!(values, options(&[Some("a:fake://a"), Some("b:fake://a")]));
        assert_eq!(lock(&reads).len(), 2);
    }

    #[tokio::test]
    async fn reads_again_when_the_providers_config_changes() {
        let account = Arc::new(Mutex::new("a".to_string()));
        let (driver, reads) = fake_driver(
            |account, reference| Some(format!("{account}:{reference}")),
            no_wait,
        );
        let account_for_providers = account.clone();
        let resolver = make(vec![driver], move || {
            let current = lock(&account_for_providers).clone();
            HashMap::from([("personal".to_string(), fake(&current))])
        });
        let token = reference("fake://openai");

        assert_eq!(
            resolver.read(std::slice::from_ref(&token), false).await,
            options(&[Some("a:fake://openai")])
        );
        *lock(&account) = "b".to_string();
        assert_eq!(
            resolver.read(std::slice::from_ref(&token), false).await,
            options(&[Some("b:fake://openai")])
        );
        let accounts: Vec<String> = lock(&reads)
            .iter()
            .map(|(account, _)| account.clone())
            .collect();
        assert_eq!(accounts, strings(&["a", "b"]));
    }

    #[tokio::test]
    async fn does_not_call_a_driver_for_what_it_cannot_read() {
        let (driver, reads) = fake_driver(|_, _| Some("sk-live".to_string()), no_wait);
        let providers = HashMap::from([
            ("personal".to_string(), fake("a")),
            (
                "vault".to_string(),
                SecretProviderSettings {
                    kind: "openbao".to_string(),
                    label: "Vault".to_string(),
                    config: Value::Null,
                },
            ),
            (
                "broken".to_string(),
                SecretProviderSettings {
                    kind: "fake".to_string(),
                    label: "Broken".to_string(),
                    config: json!({}),
                },
            ),
        ]);
        let resolver = make(vec![driver], move || providers.clone());
        let values = resolver
            .read(
                &[
                    reference_with_provider("fake://openai", "missing"),
                    reference_with_provider("fake://openai", "vault"),
                    reference_with_provider("fake://openai", "broken"),
                    reference("openai"),
                ],
                false,
            )
            .await;
        assert_eq!(values, vec![None, None, None, None]);
        assert_eq!(lock(&reads).len(), 0);
    }

    #[tokio::test]
    async fn reads_a_1password_reference_once_through_the_settings_it_names() {
        use crate::forge::secret_provider_onepassword::server_driver as one_password;

        let spawned = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&spawned);
        let spawn: one_password::SpawnFn = Arc::new(move |args| {
            recorded.lock().unwrap().push(args);
            Box::pin(async {
                Ok(one_password::SpawnOutput {
                    stdout: "sk-live".to_string(),
                    code: 0,
                })
            })
        });
        let account = Arc::new(Mutex::new(json!({ "account": "my.1password.com" })));
        let config = Arc::clone(&account);
        let driver = one_password::driver(spawn, std::env::temp_dir());
        let resolver = over_settings(
            vec![Arc::new(driver)],
            Arc::new(move || {
                Some(json!({ "secretProviders": { "vault": {
                    "kind": "one_password", "label": "Work", "config": *config.lock().unwrap(),
                } } }))
            }),
        );
        let reference = [SecretReference {
            provider: "vault".to_string(),
            reference: "op://Private/OpenAI/credential".to_string(),
        }];
        let read = [Some("sk-live".to_string())];
        assert_eq!(resolver.read(&reference, false).await, read);
        // A key the config schema drops is not a changed config.
        *account.lock().unwrap() = json!({ "account": "my.1password.com", "note": "x" });
        assert_eq!(resolver.read(&reference, false).await, read);
        assert_eq!(spawned.lock().unwrap().len(), 1);
        assert_eq!(resolver.label("vault"), "Work");
    }
}
