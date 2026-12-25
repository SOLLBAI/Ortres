#![allow(dead_code)]

//! Port of `packages/provider-opencode/src/server/status.ts` lines 309–638 (part 2): the model
//! lists of 1.x and 2.x, legacy releases, skills, commands, and the settling catalog loader.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures::future::BoxFuture;
use ortres_shared::date_parse::date_parse;
use ortres_shared::js_text::{js_trim, locale_compare};
use serde_json::{Map, Value, json};

use super::{default_open_code_model_capabilities, open_code_capabilities_for_model};
use crate::provider_core::server_snapshot_probe::{
    BuildServerProviderInput, ProviderProbeResult, ServerProviderPresentation, Sleep,
    build_server_provider, compact_slash_command, non_empty_trimmed, provider_models_from_settings,
    timeout_option,
};
use crate::provider_opencode::server_open_code_runtime::OpenCodeRuntimeError;
use crate::provider_opencode::server_open_code_runtime_inventory::{
    OpenCodeInventory, OpenCodeSlashCommand,
};
use crate::provider_opencode::server_open_code2_catalog::{
    OpenCode2Model, OpenCodeRelease, open_code_price,
};
use crate::provider_opencode::server_version_probe::resolve_provider_probe_timeout_ms;
use crate::provider_opencode::settings::OpenCodeSettings;

/// `OPENCODE_PRESENTATION`.
pub(super) fn presentation() -> ServerProviderPresentation {
    ServerProviderPresentation {
        display_name: "OpenCode",
        show_interaction_mode_toggle: Some(false),
        ..ServerProviderPresentation::default()
    }
}

pub(super) fn models_with_custom(models: Vec<Value>, custom_models: &[Value]) -> Vec<Value> {
    provider_models_from_settings(
        models,
        custom_models,
        &json!(default_open_code_model_capabilities()),
    )
}

/// `/^\d+(\.\d+)?[bm]$/`.
fn is_parameter_count(token: &str) -> bool {
    let is_number = |text: &str| !text.is_empty() && text.chars().all(|c| c.is_ascii_digit());
    token.strip_suffix(['b', 'm']).is_some_and(|count| {
        let (whole, fraction) = count.split_once('.').unwrap_or((count, "0"));
        is_number(whole) && is_number(fraction)
    })
}

/// `releaseLine`: `claude-opus-5` and `claude-opus-5-5` are one release line; `gemini-4-carbon` is
/// another. A parameter count such as `8b` or `70b` names a size, so it stays in the line.
fn release_line(id: &str) -> String {
    id.to_lowercase()
        .split(['-', '_'])
        .map(|token| {
            if is_parameter_count(token) {
                token.to_owned()
            } else {
                token.replace(|c: char| c.is_ascii_digit() || c == '.', "")
            }
        })
        .collect()
}

/// `markOpenCodeLegacy`: one OpenCode family can hold several model sizes, such as Gemini 4 Carbon
/// and Hydrogen. A release is legacy when deprecated, or when its family in the same sub-provider
/// has a newer active release whose id differs only in version or that is sold at the same price.
pub(super) fn mark_open_code_legacy(entries: Vec<(Value, OpenCodeRelease)>) -> Vec<Value> {
    struct Active {
        released: i64,
        line: String,
        price: Option<String>,
    }
    let family_key = |release: &OpenCodeRelease| {
        let family = release
            .family
            .as_ref()
            .filter(|family| !family.is_empty())?;
        Some(format!("{}/{family}", release.provider_id))
    };
    let mut active: HashMap<String, Vec<Active>> = HashMap::new();
    for (_, release) in &entries {
        if let (Some(key), Some(released), false) = (
            family_key(release),
            release.released,
            release.deprecated == Some(true),
        ) {
            active.entry(key).or_default().push(Active {
                released,
                line: release_line(&release.id),
                price: release.price.clone(),
            });
        }
    }
    entries
        .into_iter()
        .map(|(mut model, release)| {
            let line = release_line(&release.id);
            let newer = family_key(&release)
                .and_then(|key| active.get(&key))
                .zip(release.released);
            let superseded = newer.is_some_and(|(others, released)| {
                others.iter().any(|other| {
                    other.released > released
                        && (other.line == line
                            || (release.price.is_some() && other.price == release.price))
                })
            });
            if release.deprecated == Some(true) || superseded {
                model["isLegacy"] = json!(true);
            }
            model
        })
        .collect()
}

pub(super) fn sort_by_name(rows: &mut [Value]) {
    rows.sort_by(|left, right| {
        locale_compare(
            left["name"].as_str().unwrap_or_default(),
            right["name"].as_str().unwrap_or_default(),
        )
    });
}

pub(super) fn server_provider_model(
    slug: String,
    name: &str,
    sub_provider: Option<String>,
    capabilities: Value,
) -> Value {
    let mut model = json!({ "slug": slug, "name": name });
    if let Some(sub_provider) = sub_provider {
        model["subProvider"] = json!(sub_provider);
    }
    model["isCustom"] = json!(false);
    model["capabilities"] = capabilities;
    model
}

/// `flattenOpenCodeModels`.
fn flatten_open_code_models(provider_list: &Value, agents: &[Value]) -> Vec<Value> {
    let connected: HashSet<&str> = provider_list["connected"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let mut entries = Vec::new();
    for provider in provider_list["all"].as_array().into_iter().flatten() {
        let provider_id = provider["id"].as_str().unwrap_or_default();
        if !connected.contains(provider_id) {
            continue;
        }
        let models = provider["models"].as_object();
        for model in models.into_iter().flat_map(Map::values) {
            let Some(name) = non_empty_trimmed(model["name"].as_str()) else {
                continue;
            };
            let id = model["id"].as_str().unwrap_or_default();
            let price = model["cost"]["input"]
                .as_f64()
                .zip(model["cost"]["output"].as_f64())
                .map(|(input, output)| open_code_price(input, output));
            entries.push((
                server_provider_model(
                    format!("{provider_id}/{id}"),
                    &name,
                    non_empty_trimmed(provider["name"].as_str()),
                    json!(open_code_capabilities_for_model(provider_id, model, agents)),
                ),
                OpenCodeRelease {
                    provider_id: provider_id.to_owned(),
                    id: id.to_owned(),
                    family: model["family"].as_str().map(str::to_owned),
                    released: model["release_date"].as_str().and_then(date_parse),
                    deprecated: Some(model["status"] == "deprecated"),
                    price,
                },
            ));
        }
    }
    let mut models = mark_open_code_legacy(entries);
    sort_by_name(&mut models);
    models
}

/// `openCodeProviderModels`: `None` when OpenCode lists no models, so callers can keep the catalog
/// they have.
pub fn open_code_provider_models(
    custom_models: &[Value],
    catalog: &OpenCodeInventory,
) -> Option<Vec<Value>> {
    let models = flatten_open_code_models(&catalog.provider_list, &catalog.agents);
    (!models.is_empty()).then(|| models_with_custom(models, custom_models))
}

/// `openCodeSkillsToServerProviderSkills`.
pub fn open_code_skills_to_server_provider_skills(skills: &[Value]) -> Vec<Value> {
    let mut rows: Vec<Value> = skills
        .iter()
        .filter_map(|skill| {
            let name = non_empty_trimmed(skill["name"].as_str())?;
            let path = non_empty_trimmed(skill["location"].as_str())?;
            let mut row = json!({ "name": name, "path": path, "enabled": true });
            describe_skill(&mut row, skill["description"].as_str());
            Some(row)
        })
        .collect();
    sort_by_name(&mut rows);
    rows
}

pub(super) fn describe_skill(row: &mut Value, description: Option<&str>) {
    if let Some(description) = non_empty_trimmed(description) {
        row["description"] = json!(description);
        row["shortDescription"] = json!(description);
    }
}

/// `openCodeCommandsToServerProviderSlashCommands`.
pub fn open_code_commands_to_server_provider_slash_commands(
    commands: Option<&[OpenCodeSlashCommand]>,
) -> Vec<Value> {
    slash_commands(
        commands
            .unwrap_or_default()
            .iter()
            .filter(|command| command.source.as_deref() != Some("skill"))
            .map(|command| {
                (
                    command.name.as_str(),
                    command.description.as_deref(),
                    non_empty_trimmed(Some(&command.hints.join(" "))),
                )
            }),
    )
}

/// `/compact`, then each named command once.
pub(super) fn slash_commands<'a>(
    commands: impl Iterator<Item = (&'a str, Option<&'a str>, Option<String>)>,
) -> Vec<Value> {
    let compact = compact_slash_command();
    let mut names: HashSet<String> = compact["name"]
        .as_str()
        .map(str::to_owned)
        .into_iter()
        .collect();
    let mut rows = vec![compact];
    for (name, description, hint) in commands {
        let Some(name) = non_empty_trimmed(Some(name)) else {
            continue;
        };
        if !names.insert(name.clone()) {
            continue;
        }
        let mut row = json!({ "name": name });
        if let Some(description) = non_empty_trimmed(description) {
            row["description"] = json!(description);
        }
        if let Some(hint) = hint {
            row["input"] = json!({ "hint": hint });
        }
        rows.push(row);
    }
    rows
}

/// What a snapshot of a disabled OpenCode says.
pub(super) fn disabled_probe(settings: &OpenCodeSettings) -> ProviderProbeResult {
    unchecked_probe(if js_trim(&settings.server_url).is_empty() {
        "OpenCode is disabled in Ortres settings."
    } else {
        "OpenCode is disabled in Ortres settings. A server URL is configured."
    })
}

fn unchecked_probe(message: &str) -> ProviderProbeResult {
    ProviderProbeResult {
        installed: false,
        version: None,
        status: "warning",
        auth: json!({ "status": "unknown" }),
        message: Some(message.to_owned()),
        usage_limits: None,
    }
}

/// `makePendingOpenCodeProvider`: a `ServerProviderDraft`.
pub fn make_pending_open_code_provider(
    settings: &OpenCodeSettings,
    checked_at: &str,
) -> Map<String, Value> {
    build_server_provider(BuildServerProviderInput {
        driver: None,
        presentation: presentation(),
        enabled: settings.enabled,
        checked_at,
        models: models_with_custom(Vec::new(), &settings.custom_models),
        slash_commands: Vec::new(),
        probe: if settings.enabled {
            unchecked_probe("OpenCode provider status has not been checked in this session yet.")
        } else {
            disabled_probe(settings)
        },
    })
}

/// `subProviderLabelFor`: sub-provider names distinguish overlapping catalog entries.
pub(super) fn sub_provider_label_for(model: &OpenCode2Model) -> Option<String> {
    let label = non_empty_trimmed(model.provider_name.as_deref())
        .unwrap_or_else(|| model.provider_id().to_owned());
    (label.to_lowercase() != "opencode").then_some(label)
}

/// `catalogFingerprint`: the same for the same models in any order.
pub(super) fn catalog_fingerprint(models: &[OpenCode2Model]) -> String {
    let mut rows: Vec<String> = models
        .iter()
        .map(|model| {
            let mut variants = model.variants.clone();
            variants.sort();
            json!([
                model.provider_id(),
                model.id(),
                model.name,
                model.provider_name,
                variants
            ])
            .to_string()
        })
        .collect();
    rows.sort();
    rows.join("\n")
}

/// The fingerprint of a catalog that lists something.
pub(super) fn listed_fingerprint(models: &[OpenCode2Model]) -> Option<String> {
    (!models.is_empty()).then(|| catalog_fingerprint(models))
}

/// One read of the 2.x catalog.
pub type ListOpenCode2ModelsFn = Arc<
    dyn Fn() -> BoxFuture<'static, Result<Vec<OpenCode2Model>, OpenCodeRuntimeError>> + Send + Sync,
>;

/// A cold OpenCode 2.2.5 503s model reads for about a minute while its location plugins activate.
const PLUGIN_ACTIVATION_DEADLINE_MS: u64 = 120_000;
const PLUGIN_ACTIVATION_RETRY: Duration = Duration::from_secs(1);
const CATALOG_SETTLE_INTERVAL: Duration = Duration::from_millis(250);
const OPENCODE_2_CATALOG_SETTLE_TIMEOUT_MS: u64 = 5_000;

/// `isActivatingPlugins`: the client's `ServiceUnavailableError` for the `plugin` service.
fn is_activating_plugins(error: &OpenCodeRuntimeError) -> bool {
    error.cause_value.as_ref().is_some_and(|cause| {
        cause["_tag"] == "ServiceUnavailableError" && cause["service"] == "plugin"
    })
}

pub(super) fn settle_timeout_ms(environment: &HashMap<String, String>) -> u64 {
    resolve_provider_probe_timeout_ms(
        "opencode",
        OPENCODE_2_CATALOG_SETTLE_TIMEOUT_MS,
        environment,
    )
}

/// `settleOpenCode2Catalog`: a cold server can list a partial catalog; two agreeing reads reduce
/// that startup race.
pub(super) async fn settle_open_code2_catalog(
    list: &ListOpenCode2ModelsFn,
    first: Option<&[OpenCode2Model]>,
    sleep: &Sleep,
) -> Result<Vec<OpenCode2Model>, OpenCodeRuntimeError> {
    let mut previous = first.and_then(listed_fingerprint);
    if first.is_some() {
        sleep(CATALOG_SETTLE_INTERVAL).await;
    }
    loop {
        let models = list().await?;
        let fingerprint = listed_fingerprint(&models);
        if fingerprint.is_some() && fingerprint == previous {
            return Ok(models);
        }
        previous = fingerprint;
        sleep(CATALOG_SETTLE_INTERVAL).await;
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What `makeOpenCode2ModelLoader` makes.
#[derive(Clone)]
pub struct OpenCode2ModelLoader {
    list: ListOpenCode2ModelsFn,
    environment: HashMap<String, String>,
    sleep: Sleep,
    last_loaded: Arc<Mutex<Vec<OpenCode2Model>>>,
}

/// `makeOpenCode2ModelLoader`.
pub fn make_open_code2_model_loader(
    list: ListOpenCode2ModelsFn,
    environment: HashMap<String, String>,
    sleep: Sleep,
) -> OpenCode2ModelLoader {
    OpenCode2ModelLoader {
        list,
        environment,
        sleep,
        last_loaded: Arc::default(),
    }
}

impl OpenCode2ModelLoader {
    /// The settled catalog, or the newest one that listed models.
    pub async fn load(&self) -> Result<Vec<OpenCode2Model>, OpenCodeRuntimeError> {
        let latest = Arc::new(Mutex::new(Vec::new()));
        let tracked: ListOpenCode2ModelsFn = {
            let (list, latest) = (Arc::clone(&self.list), Arc::clone(&latest));
            Arc::new(move || {
                let (read, latest) = (list(), Arc::clone(&latest));
                Box::pin(async move {
                    let models = read.await?;
                    if !models.is_empty() {
                        lock(&latest).clone_from(&models);
                    }
                    Ok(models)
                })
            })
        };
        let loaded = self.settle(&tracked).await;
        let latest = std::mem::take(&mut *lock(&latest));
        let loaded = match loaded {
            Err(error) if latest.is_empty() => return Err(error),
            Err(_) | Ok(None) => latest,
            Ok(Some(settled)) => settled,
        };
        // Fresh progress may still be partial, but a warm cache must not freeze slow catalogs.
        let mut last_loaded = lock(&self.last_loaded);
        if !loaded.is_empty() {
            *last_loaded = loaded;
        }
        Ok(last_loaded.clone())
    }

    /// The first read can include a cold server start, so only settling shares the budget. Each
    /// retry borrows the managed server, so retries well inside its idle TTL keep it alive.
    async fn settle(
        &self,
        list: &ListOpenCode2ModelsFn,
    ) -> Result<Option<Vec<OpenCode2Model>>, OpenCodeRuntimeError> {
        let first_read = async {
            loop {
                match list().await {
                    Err(error) if is_activating_plugins(&error) => {
                        (self.sleep)(PLUGIN_ACTIVATION_RETRY).await;
                    }
                    read => return read,
                }
            }
        };
        let first = timeout_option(&self.sleep, PLUGIN_ACTIVATION_DEADLINE_MS, first_read).await;
        let Some(first) = first.transpose()? else {
            return Ok(None);
        };
        timeout_option(
            &self.sleep,
            settle_timeout_ms(&self.environment),
            settle_open_code2_catalog(list, Some(&first), &self.sleep),
        )
        .await
        .transpose()
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
pub(super) mod tests {
    use pretty_assertions::assert_eq;
    use tokio::sync::oneshot;

    use super::*;
    use crate::provider_opencode::server_open_code2_catalog::{
        ListModelsFn, ListProvidersFn, client_list_models, load_open_code2_catalog,
    };
    use crate::provider_opencode::server_v2_open_code2_client::test_server::{
        ApiServer, model_info,
    };

    #[derive(Default)]
    struct Timers {
        now: Duration,
        waiting: Vec<(Duration, oneshot::Sender<()>)>,
    }

    /// `TestClock`: time moves only in [`TestClock::adjust`].
    #[derive(Clone, Default)]
    pub struct TestClock {
        timers: Arc<Mutex<Timers>>,
    }

    impl TestClock {
        pub fn sleep(&self) -> Sleep {
            let timers = Arc::clone(&self.timers);
            Arc::new(move |duration| {
                let (wake, woken) = oneshot::channel();
                let mut timers = lock(&timers);
                let deadline = timers.now + duration;
                timers.waiting.push((deadline, wake));
                Box::pin(async move {
                    let _ = woken.await;
                })
            })
        }

        /// Runs every timer due within `duration`, in order, and the tasks each one wakes.
        pub async fn adjust(&self, duration: Duration) {
            let target = lock(&self.timers).now + duration;
            loop {
                settle().await;
                let mut timers = lock(&self.timers);
                timers.waiting.retain(|(_, wake)| !wake.is_closed());
                let due = (0..timers.waiting.len())
                    .filter(|index| timers.waiting[*index].0 <= target)
                    .min_by_key(|index| timers.waiting[*index].0);
                let Some(due) = due else {
                    timers.now = target;
                    return;
                };
                let (deadline, wake) = timers.waiting.remove(due);
                timers.now = deadline;
                let _ = wake.send(());
            }
        }
    }

    /// Lets the tasks of a current-thread test runtime run until they all wait.
    pub async fn settle() {
        for _ in 0..200 {
            tokio::task::yield_now().await;
        }
    }

    pub fn model(provider_id: &str, id: &str, name: &str, variants: &[&str]) -> OpenCode2Model {
        OpenCode2Model {
            release: OpenCodeRelease {
                provider_id: provider_id.to_owned(),
                id: id.to_owned(),
                family: None,
                released: None,
                deprecated: None,
                price: None,
            },
            name: name.to_owned(),
            provider_name: None,
            variants: variants.iter().map(|id| (*id).to_owned()).collect(),
        }
    }

    type Listing = Result<Vec<OpenCode2Model>, OpenCodeRuntimeError>;

    /// Lists each of `listings` once; the last one repeats.
    fn listing(listings: Vec<Listing>) -> ListOpenCode2ModelsFn {
        let listings = Mutex::new(listings);
        Arc::new(move || {
            let mut listings = lock(&listings);
            let next = if listings.len() > 1 {
                listings.remove(0)
            } else {
                listings[0].clone()
            };
            Box::pin(std::future::ready(next))
        })
    }

    async fn load(clock: &TestClock, loader: &OpenCode2ModelLoader, seconds: u64) -> Listing {
        let loader = loader.clone();
        let load = tokio::spawn(async move { loader.load().await });
        clock.adjust(Duration::from_secs(seconds)).await;
        assert!(load.is_finished(), "still loading after {seconds} seconds");
        load.await.unwrap()
    }

    fn loader(clock: &TestClock, list: ListOpenCode2ModelsFn) -> OpenCode2ModelLoader {
        make_open_code2_model_loader(list, HashMap::new(), clock.sleep())
    }

    // status.test.ts:1290
    #[tokio::test]
    async fn lists_a_catalog_whose_cold_server_start_outlasts_the_settle_budget() {
        let clock = TestClock::default();
        let catalog = vec![model("opencode", "big-pickle", "Big Pickle", &[])];
        let reads = Mutex::new(0);
        let (sleep, listed) = (clock.sleep(), catalog.clone());
        let list: ListOpenCode2ModelsFn = Arc::new(move || {
            let mut reads = lock(&reads);
            *reads += 1;
            let start = (*reads == 1).then(|| sleep(Duration::from_secs(6)));
            let listed = listed.clone();
            Box::pin(async move {
                if let Some(start) = start {
                    start.await;
                }
                Ok(listed)
            })
        });
        let loaded = load(&clock, &loader(&clock, list), 10).await;
        assert_eq!(loaded, Ok(catalog));
    }

    #[tokio::test]
    async fn waits_for_plugins_and_keeps_the_newest_catalog_that_listed_models() {
        let clock = TestClock::default();
        let error = |cause: Value| {
            OpenCodeRuntimeError::new("model.list", "status=503").with_cause_value(Some(cause))
        };
        let activating = error(json!({ "_tag": "ServiceUnavailableError", "service": "plugin" }));
        let down = error(json!({ "_tag": "ServiceUnavailableError", "service": "database" }));
        let (one, two) = (
            vec![model("a", "one", "One", &[])],
            vec![model("a", "two", "Two", &[])],
        );

        let list = listing(vec![
            Err(activating.clone()),
            Err(activating.clone()),
            Ok(one.clone()),
        ]);
        assert_eq!(
            load(&clock, &loader(&clock, list), 3).await,
            Ok(one.clone())
        );
        let list = listing(vec![Err(down.clone())]);
        assert_eq!(
            load(&clock, &loader(&clock, list), 0).await,
            Err(down.clone())
        );

        // A failure after some progress, then nothing but activation: the progress is kept.
        let list = listing(vec![Ok(one), Ok(two.clone()), Err(down), Err(activating)]);
        let loader = loader(&clock, list);
        assert_eq!(load(&clock, &loader, 1).await, Ok(two.clone()));
        assert_eq!(load(&clock, &loader, 120).await, Ok(two));
    }

    #[tokio::test]
    async fn retries_the_models_a_cold_server_refuses_while_its_plugins_activate() {
        for (service, reads, loads) in [("plugin", 4, true), ("database", 1, false)] {
            let served = Mutex::new(0);
            let mut server = ApiServer::start(move |_, _| {
                let mut served = lock(&served);
                *served += 1;
                if *served <= 2 {
                    let error = json!({
                        "_tag": "ServiceUnavailableError",
                        "message": "Not ready",
                        "service": service,
                    });
                    return (503, error);
                }
                let models = [model_info("opencode", "big-pickle")];
                let location = json!({ "directory": "/work" });
                (200, json!({ "location": location, "data": models }))
            })
            .await;
            let list_models = client_list_models(&server.client());
            let list_providers: ListProvidersFn =
                Arc::new(|_| Box::pin(async { Ok(vec![("opencode".into(), "Zen".into())]) }));
            let list: ListOpenCode2ModelsFn = Arc::new(move || {
                let (models, providers) = (Arc::clone(&list_models), Arc::clone(&list_providers));
                Box::pin(async move { load_open_code2_catalog(&models, &providers, None).await })
            });
            let slept = Arc::<Mutex<Vec<Duration>>>::default();
            let sleeps = Arc::clone(&slept);
            // Deadlines never pass; the waits between reads end at once.
            let sleep: Sleep = Arc::new(move |duration| {
                if duration > PLUGIN_ACTIVATION_RETRY {
                    return Box::pin(std::future::pending());
                }
                lock(&sleeps).push(duration);
                Box::pin(std::future::ready(()))
            });
            let loaded = make_open_code2_model_loader(list, HashMap::new(), sleep)
                .load()
                .await;
            if loads {
                let models = loaded.unwrap();
                assert_eq!(models.len(), 1);
                assert_eq!(models[0].provider_name.as_deref(), Some("Zen"));
                assert_eq!(
                    *lock(&slept),
                    [
                        PLUGIN_ACTIVATION_RETRY,
                        PLUGIN_ACTIVATION_RETRY,
                        CATALOG_SETTLE_INTERVAL
                    ]
                );
            } else {
                let error = loaded.unwrap_err();
                assert_eq!(error.cause.as_deref(), Some("Not ready"));
            }
            let mut requests = 0;
            while server.requests.try_recv().is_ok() {
                requests += 1;
            }
            assert_eq!(requests, reads, "{service}");
        }
    }

    /// One model list and one refusal, read from a server through the real client.
    async fn answers() -> (Vec<Value>, OpenCodeRuntimeError) {
        let served = Mutex::new(0);
        let server = ApiServer::start(move |_, _| {
            let mut served = lock(&served);
            *served += 1;
            if *served == 1 {
                let models = [
                    model_info("opencode-go", "step-5-preview-free"),
                    model_info("opencode", "step-5-preview-free"),
                ];
                let location = json!({ "directory": "/project" });
                return (200, json!({ "location": location, "data": models }));
            }
            let error = json!({
                "_tag": "ServiceUnavailableError",
                "message": "Location plugins did not finish activating",
                "service": "plugin",
            });
            (503, error)
        })
        .await;
        let list = client_list_models(&server.client());
        let models = list(None).await.unwrap();
        let refused = list(None).await.unwrap_err();
        (models, refused)
    }

    fn catalog_list(list_models: ListModelsFn) -> ListOpenCode2ModelsFn {
        let list_providers: ListProvidersFn = Arc::new(|_| {
            Box::pin(async {
                Ok(vec![
                    ("opencode-go".into(), "OpenCode Go".into()),
                    ("opencode".into(), "OpenCode Zen".into()),
                ])
            })
        });
        Arc::new(move || {
            let (models, providers) = (Arc::clone(&list_models), Arc::clone(&list_providers));
            Box::pin(
                async move { load_open_code2_catalog(&models, &providers, Some("/project")).await },
            )
        })
    }

    // openCode2Catalog.test.ts:112
    #[tokio::test]
    async fn lists_models_once_open_code_2_finishes_activating_its_plugins() {
        let (models, refused) = answers().await;
        let clock = TestClock::default();
        let timed = clock.clone();
        // Timings measured from OpenCode 2.2.7 on a CPU-throttled cold start.
        let list_models: ListModelsFn = Arc::new(move |_| {
            let activated = lock(&timed.timers).now >= Duration::from_secs(60);
            let sleep = timed.sleep()(Duration::from_secs(if activated { 9 } else { 14 }));
            let reply = if activated {
                Ok(models.clone())
            } else {
                Err(refused.clone())
            };
            Box::pin(async move {
                sleep.await;
                reply
            })
        });
        let loaded = load(&clock, &loader(&clock, catalog_list(list_models)), 120).await;
        assert_eq!(loaded.unwrap().len(), 2);
    }

    // openCode2Catalog.test.ts:133
    #[tokio::test]
    async fn lists_no_models_once_a_model_list_that_never_answers_reaches_the_deadline() {
        let clock = TestClock::default();
        let list_models: ListModelsFn = Arc::new(|_| Box::pin(std::future::pending()));
        let loaded = load(&clock, &loader(&clock, catalog_list(list_models)), 120).await;
        assert_eq!(loaded, Ok(Vec::new()));
    }

    #[test]
    fn a_release_line_drops_versions_and_keeps_sizes() {
        for (id, line) in [
            ("claude-opus-5", "claudeopus"),
            ("Claude_Opus-5.5", "claudeopus"),
            ("gemini-4-carbon", "geminicarbon"),
            ("llama-3.1-8b", "llama8b"),
            ("x-1.5m", "x1.5m"),
            ("gpt4o-8bit", "gptobit"),
        ] {
            assert_eq!(release_line(id), line, "{id}");
        }
    }

    #[test]
    fn lists_commands_once_with_their_hints() {
        let command =
            |name: &str, description: &str, source: &str, hints: &[&str]| OpenCodeSlashCommand {
                name: name.to_owned(),
                description: Some(description.to_owned()),
                source: Some(source.to_owned()),
                hints: hints.iter().map(|hint| (*hint).to_owned()).collect(),
                hint_count: hints.len(),
            };
        let commands = [
            command(" review ", "Review", "command", &["$1", "$2"]),
            command("review", "Again", "command", &[]),
            command("compact", "Mine", "command", &[]),
            command("greet", "A skill", "skill", &[]),
            command("init", " ", "command", &[]),
        ];
        assert_eq!(
            open_code_commands_to_server_provider_slash_commands(Some(&commands)),
            [
                compact_slash_command(),
                json!({ "name": "review", "description": "Review", "input": { "hint": "$1 $2" } }),
                json!({ "name": "init" }),
            ]
        );
        assert_eq!(
            open_code_commands_to_server_provider_slash_commands(None),
            [compact_slash_command()]
        );
    }

    #[test]
    fn an_unchecked_provider_says_why() {
        let pending = |enabled, server_url: &str| {
            let settings = OpenCodeSettings {
                enabled,
                server_url: server_url.to_owned(),
                ..OpenCodeSettings::default()
            };
            let snapshot = make_pending_open_code_provider(&settings, "2026-01-01T00:00:00.000Z");
            assert_eq!(snapshot["installed"], false);
            (snapshot["status"].clone(), snapshot["message"].clone())
        };
        for (enabled, url, status, message) in [
            (
                true,
                "",
                "warning",
                "OpenCode provider status has not been checked in this session yet.",
            ),
            (
                false,
                " ",
                "disabled",
                "OpenCode is disabled in Ortres settings.",
            ),
            (
                false,
                "http://x",
                "disabled",
                "OpenCode is disabled in Ortres settings. A server URL is configured.",
            ),
        ] {
            assert_eq!(pending(enabled, url), (json!(status), json!(message)));
        }
    }
}
