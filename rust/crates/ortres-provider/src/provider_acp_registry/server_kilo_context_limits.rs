//! Port of `packages/provider-acp-registry/src/server/kiloContextLimits.ts`. The span annotations
//! are not ported.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures::future::BoxFuture;
use futures::{FutureExt, StreamExt};
use ortres_shared::atomic_write::write_file_string_atomically;
use ortres_shared::js_text::js_trim;
use ortres_shared::shell::resolve_command_path::{SpawnCommandOptions, resolve_spawn_command};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::node_child_process::{ChildCommand, chunks, spawn_child};
use crate::provider_acp_registry::server_acp_registry_support::with_cline_thinking::AcpSpawnInput;
use crate::provider_acp_registry::server_adapter::acp_registry_adapter::KiloContextLimits;
use crate::provider_core::server_collect_stream_text::{
    CollectUint8StreamTextInput, collect_uint8_stream_text,
};

/// Kilo merges this JSON over its own config files (`kilo.jsonc`), deeper keys winning, so Ortres
/// can fill in what a user's config leaves out without writing to it.
pub const KILO_CONFIG_CONTENT_ENV: &str = "KILO_CONFIG_CONTENT";

/// Kilo compacts a session on its own only for a model whose context window it knows. A model a
/// user adds to `kilo.jsonc` without `limit.context` never compacts: its session grows until the
/// provider refuses it. Such a model gets the window another provider lists for it, or this one,
/// until a refusal names the real one.
pub const KILO_DEFAULT_CONTEXT_TOKENS: u64 = 128_000;
/// The most Ortres assumes from another provider's listing. Gateways often serve a million-token
/// model with less, and every step resends the whole session, so a wrong guess stays cheap.
pub const KILO_MAX_ASSUMED_CONTEXT_TOKENS: u64 = 256_000;
/// The reply budget Kilo asks for by default, kept for models it gets a limit from Ortres.
pub const KILO_DEFAULT_OUTPUT_TOKENS: u64 = 32_000;

const MAX_LISTING_BYTES: usize = 32 * 1024 * 1024;
const LISTING_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

/// The text before and after the number in each refusal that names a context window.
const CONTEXT_WINDOW_PATTERNS: [(&[&str], &str); 3] = [
    // "exceeds the model's context window of 1048576 tokens"
    (&["context window of ", "context window is "], " tokens"),
    // "This model's maximum context length is 131072 tokens"
    (
        &["maximum context length is ", "maximum context length of "],
        " tokens",
    ),
    // "prompt is too long: 210000 tokens > 200000 maximum"
    (&["tokens > "], " maximum"),
];

/// The first number in `text` between one of `prefixes` and `suffix`.
fn number_between(text: &str, prefixes: &[&str], suffix: &str) -> Option<String> {
    text.char_indices().find_map(|(at, _)| {
        let rest = prefixes
            .iter()
            .find_map(|prefix| text[at..].strip_prefix(prefix))?;
        let end = rest
            .find(|next: char| !next.is_ascii_digit() && next != ',')
            .unwrap_or(rest.len());
        (end > 0 && rest[end..].starts_with(suffix)).then(|| rest[..end].replace(',', ""))
    })
}

/// `contextWindowFromError`: the context window a provider's refusal names, in tokens.
pub fn context_window_from_error(message: &str) -> Option<u64> {
    let message = message.to_ascii_lowercase();
    CONTEXT_WINDOW_PATTERNS
        .iter()
        .find_map(|(prefixes, suffix)| {
            let value: u64 = number_between(&message, prefixes, suffix)?.parse().ok()?;
            (1024..=MAX_SAFE_INTEGER).contains(&value).then_some(value)
        })
}

/// `promptErrorText`: the text of an ACP prompt failure, wherever the agent put it.
pub fn prompt_error_text(error: &Value) -> String {
    if let Some(text) = error.as_str() {
        return text.to_owned();
    }
    let data = &error["data"];
    [
        &error["errorMessage"],
        &error["message"],
        &data["details"],
        &data["message"],
    ]
    .into_iter()
    .filter_map(Value::as_str)
    .collect::<Vec<_>>()
    .join("\n")
}

/// Whether `key` is `provider/model` with no whitespace, the id Kilo lists a model by.
fn is_model_key(key: &str) -> bool {
    split_model_key(key).is_some() && !key.starts_with('/') && !key.contains(char::is_whitespace)
}

/// `kiloModelWindows`: the context window of every model `kilo models --verbose` lists, `None`
/// for one Kilo has none for, in listing order. Each model is a `provider/model` line followed by
/// its JSON, which closes with a `}` line of its own.
pub fn kilo_model_windows(listing: &str) -> Vec<(String, Option<u64>)> {
    let lines: Vec<&str> = listing
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect();
    let mut windows: Vec<(String, Option<u64>)> = Vec::new();
    let mut at: HashMap<&str, usize> = HashMap::new();
    let mut index = 0;
    while index < lines.len() {
        let key = js_trim(lines[index]);
        if lines.get(index + 1) != Some(&"{") || !is_model_key(key) {
            index += 1;
            continue;
        }
        let Some(length) = lines[index + 1..].iter().position(|line| *line == "}") else {
            break;
        };
        let end = index + 1 + length;
        let json = lines[index + 1..=end].join("\n");
        index = end + 1;
        // A model Ortres cannot read keeps whatever Kilo knows of it.
        let Ok(model) = serde_json::from_str::<Value>(&json) else {
            continue;
        };
        let context = token_count(&model["limit"]["context"]);
        match at.get(key) {
            Some(&position) => windows[position].1 = context,
            None => {
                at.insert(key, windows.len());
                windows.push((key.to_owned(), context));
            }
        }
    }
    windows
}

fn token_count(value: &Value) -> Option<u64> {
    value.as_u64().filter(|count| *count > 0)
}

/// A model's name without its gateway, vendor and free tier: they do not change the model.
fn model_name(key: &str) -> String {
    let name = key.rsplit('/').next().unwrap_or(key).to_lowercase();
    let name = [":free", "_free", "-free"]
        .iter()
        .find_map(|tier| name.strip_suffix(tier))
        .unwrap_or(&name);
    name.replace('_', ".")
}

/// `assumedKiloWindows`: a window for each model Kilo has none for, the smallest one listed for
/// the same model at another provider, up to `KILO_MAX_ASSUMED_CONTEXT_TOKENS`, or the default
/// for a model listed nowhere else.
pub fn assumed_kilo_windows(windows: &[(String, Option<u64>)]) -> Vec<(String, u64)> {
    let mut listed: HashMap<String, u64> = HashMap::new();
    for (key, context) in windows {
        let Some(context) = context else { continue };
        let smallest = listed
            .entry(model_name(key))
            .or_insert(KILO_MAX_ASSUMED_CONTEXT_TOKENS);
        *smallest = (*smallest).min(*context);
    }
    (windows.iter())
        .filter(|(_, context)| context.is_none())
        .map(|(key, _)| {
            let assumed = listed.get(&model_name(key)).copied();
            (key.clone(), assumed.unwrap_or(KILO_DEFAULT_CONTEXT_TOKENS))
        })
        .collect()
}

fn split_model_key(key: &str) -> Option<(&str, &str)> {
    key.split_once('/')
        .filter(|(provider, model)| !provider.is_empty() && !model.is_empty())
}

/// `kiloLimitsConfig`: the config Ortres hands Kilo, a context window for every model without
/// one, and the window a provider refusal named for a model, which wins over a guess and over a
/// window Kilo had wrong.
pub fn kilo_limits_config(assumed: &[(String, u64)], learned: &[(String, u64)]) -> Option<String> {
    let mut providers = Map::new();
    for (key, context) in assumed.iter().chain(learned) {
        let Some((provider_id, model_id)) = split_model_key(key) else {
            continue;
        };
        let provider = providers
            .entry(provider_id)
            .or_insert_with(|| json!({ "models": {} }));
        provider["models"][model_id] = json!({
            "limit": {
                "context": context,
                // A reply must leave room for some input.
                "output": KILO_DEFAULT_OUTPUT_TOKENS.min(context / 4),
            },
        });
    }
    (!providers.is_empty()).then(|| json!({ "provider": providers }).to_string())
}

/// `kiloModelListingArgs`: `kilo acp` with `models --verbose` in place of `acp`, or `None` for
/// another command line.
pub fn kilo_model_listing_args(args: &[String]) -> Option<Vec<String>> {
    let acp = args.iter().rposition(|arg| arg == "acp")?;
    let mut listing = args[..acp].to_vec();
    listing.extend(["models".to_owned(), "--verbose".to_owned()]);
    listing.extend_from_slice(&args[acp + 1..]);
    Some(listing)
}

async fn read_listing(spawn: &AcpSpawnInput) -> Option<String> {
    let args = kilo_model_listing_args(&spawn.args)?;
    let env = spawn.env.clone();
    let resolved = resolve_spawn_command(
        &spawn.command,
        &args,
        &SpawnCommandOptions {
            env: env.clone(),
            extend_env: None,
            bypass_npm_shim: None,
        },
    );
    let child = spawn_child(&ChildCommand {
        command: resolved.command,
        args: resolved.args,
        shell: resolved.shell,
        cwd: (!spawn.cwd.is_empty()).then(|| spawn.cwd.clone()),
        env: env.map(|env| env.into_iter().collect()),
        ..ChildCommand::default()
    })
    .ok()?;
    let (stdout, exit, ()) = futures::join!(
        collect_uint8_stream_text(CollectUint8StreamTextInput {
            stream: chunks(child.stdout),
            max_bytes: Some(MAX_LISTING_BYTES),
            truncated_marker: None,
        }),
        child.scope.exit_code(),
        chunks(child.stderr).for_each(|_| std::future::ready(())),
    );
    child.scope.close().await;
    (exit == Ok(0) && !stdout.truncated).then_some(stdout.text)
}

#[derive(Deserialize)]
struct StoredLimits {
    models: Map<String, Value>,
}

#[derive(Default)]
struct Learned {
    models: Vec<(String, u64)>,
    unsaved: bool,
    revision: u64,
}

struct Inner {
    cache_dir: PathBuf,
    file_path: PathBuf,
    learned: Mutex<Learned>,
    assumed: Mutex<Option<Vec<(String, u64)>>>,
}

impl Inner {
    fn learned(&self) -> std::sync::MutexGuard<'_, Learned> {
        self.learned.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Writes what was learned since the last write. A failed write is not reported.
    fn persist(&self) {
        // Held across the write, so an older set of windows cannot land after a newer one.
        let mut learned = self.learned();
        if !learned.unsaved {
            return;
        }
        learned.unsaved = false;
        let models: Map<String, Value> = (learned.models.iter())
            .map(|(model, context)| (model.clone(), json!(context)))
            .collect();
        if std::fs::create_dir_all(&self.cache_dir).is_ok() {
            let contents = json!({ "models": models }).to_string();
            let _ = write_file_string_atomically(&self.file_path, &contents);
        }
    }

    async fn environment_for(&self, spawn: AcpSpawnInput) -> HashMap<String, String> {
        self.persist();
        if spawn
            .env
            .as_ref()
            .is_some_and(|env| env.contains_key(KILO_CONFIG_CONTENT_ENV))
        {
            return HashMap::new();
        }
        let known = || {
            self.assumed
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        };
        if known().is_none() {
            let listing = tokio::time::timeout(LISTING_TIMEOUT, read_listing(&spawn)).await;
            if let Ok(Some(listing)) = listing {
                let windows = assumed_kilo_windows(&kilo_model_windows(&listing));
                *self.assumed.lock().unwrap_or_else(PoisonError::into_inner) = Some(windows);
            }
        }
        let assumed = known().unwrap_or_default();
        let content = kilo_limits_config(&assumed, &self.learned().models);
        content
            .map(|content| (KILO_CONFIG_CONTENT_ENV.to_owned(), content))
            .into_iter()
            .collect()
    }
}

/// Context windows for Kilo, kept per provider instance: the models it lists without one, read
/// once per process, and the windows provider refusals named, kept on disk.
pub struct KiloLimits {
    inner: Arc<Inner>,
}

impl KiloLimits {
    pub fn new(cache_dir: &str, instance_id: &str) -> Self {
        // One `_` for each UTF-16 unit, as the TS pattern replaces them.
        let id: String = instance_id
            .chars()
            .map(|next| {
                if next.is_ascii_alphanumeric() || matches!(next, '.' | '_' | '-') {
                    next.to_string()
                } else {
                    "_".repeat(next.len_utf16())
                }
            })
            .collect();
        let cache_dir = PathBuf::from(cache_dir);
        let file_path = cache_dir.join(format!("kilo-context-limits-{id}.json"));
        let stored = std::fs::read_to_string(&file_path)
            .ok()
            .and_then(|text| serde_json::from_str::<StoredLimits>(&text).ok());
        // A file holding anything but numbers is not read at all.
        let models = stored
            .and_then(|stored| {
                (stored.models.into_iter())
                    .map(|(model, context)| Some((model, context.as_u64()?)))
                    .collect::<Option<Vec<_>>>()
            })
            .unwrap_or_default();
        Self {
            inner: Arc::new(Inner {
                cache_dir,
                file_path,
                learned: Mutex::new(Learned {
                    models,
                    ..Learned::default()
                }),
                assumed: Mutex::new(None),
            }),
        }
    }

    /// Changes with every window learned, so an idle shared server restarts with it.
    pub fn key(&self) -> String {
        self.inner.learned().revision.to_string()
    }
}

impl KiloContextLimits for KiloLimits {
    /// Records the window a provider refusal named for `model`. True when it is news, so the
    /// next Kilo process gets it.
    fn learn(&self, model: &str, context: u64) -> bool {
        if split_model_key(model).is_none() {
            return false;
        }
        let mut learned = self.inner.learned();
        match learned.models.iter_mut().find(|(known, _)| known == model) {
            Some((_, known)) if *known == context => return false,
            Some((_, known)) => *known = context,
            None => learned.models.push((model.to_owned(), context)),
        }
        learned.unsaved = true;
        learned.revision += 1;
        true
    }

    /// The environment a new Kilo process starts with; empty when the user set the variable.
    fn environment_for(&self, spawn: AcpSpawnInput) -> BoxFuture<'static, HashMap<String, String>> {
        let inner = Arc::clone(&self.inner);
        async move { inner.environment_for(spawn).await }.boxed()
    }
}

/// `makeKiloContextLimits`, in the shape the adapter takes it.
pub fn make_kilo_context_limits(
    cache_dir: String,
    instance_id: String,
) -> BoxFuture<'static, Arc<dyn KiloContextLimits>> {
    let limits: Arc<dyn KiloContextLimits> = Arc::new(KiloLimits::new(&cache_dir, &instance_id));
    std::future::ready(limits).boxed()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::provider_acp_registry::server_adapter::acp_registry_adapter::KiloAcp;
    use crate::provider_acp_registry::server_kilo_compaction::make_kilo_compaction_normalizer;

    /// The shape `kilo models --verbose` (Kilo 7.10) prints: a key line, then the model's JSON.
    const LISTING: &str = r#"kilo/~anthropic/claude-fable-latest
{
  "id": "~anthropic/claude-fable-latest",
  "limit": {
    "context": 1000000,
    "output": 128000
  }
}
2/meta/muse-ember-1.1
{
  "id": "meta/muse-ember-1.1",
  "limit": {
    "context": 0,
    "output": 0
  },
  "options": {}
}
9/deepseek/deepseek-v4.1-flash-1214-free
{
  "id": "deepseek/deepseek-v4.1-flash-1214-free"
}"#;

    fn owned(entries: &[(&str, u64)]) -> Vec<(String, u64)> {
        (entries.iter())
            .map(|(key, context)| ((*key).to_owned(), *context))
            .collect()
    }

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|arg| (*arg).to_owned()).collect()
    }

    // kiloContextLimits.test.ts:39
    #[test]
    fn reads_each_listed_models_context_window_or_that_kilo_has_none() {
        let expected = [
            ("kilo/~anthropic/claude-fable-latest", Some(1_000_000)),
            ("2/meta/muse-ember-1.1", None),
            ("9/deepseek/deepseek-v4.1-flash-1214-free", None),
        ]
        .map(|(key, context)| (key.to_owned(), context));
        assert_eq!(kilo_model_windows(LISTING), expected);
        assert_eq!(kilo_model_windows(&LISTING.replace('\n', "\r\n")), expected);
    }

    // kiloContextLimits.test.ts:47
    #[test]
    fn assumes_the_window_another_provider_lists_for_the_same_model() {
        let windows = [
            ("kilo/deepseek/deepseek-v4.1-flash-1214", Some(1_048_576)),
            ("kilo/small/tiny-1", Some(200_000)),
            ("7/small/tiny-1", Some(64_000)),
            ("9/deepseek/deepseek-v4.1-flash-1214-free", None),
            ("3/deepseek-v4.1-flash-1214:free", None),
            ("9/other/tiny_1", None),
            ("9/nobody/knows", None),
        ]
        .map(|(key, context)| (key.to_owned(), context));
        assert_eq!(
            assumed_kilo_windows(&windows),
            owned(&[
                (
                    "9/deepseek/deepseek-v4.1-flash-1214-free",
                    KILO_MAX_ASSUMED_CONTEXT_TOKENS
                ),
                (
                    "3/deepseek-v4.1-flash-1214:free",
                    KILO_MAX_ASSUMED_CONTEXT_TOKENS
                ),
                // "tiny_1" reads as "tiny.1", a different version from "tiny-1".
                ("9/other/tiny_1", KILO_DEFAULT_CONTEXT_TOKENS),
                ("9/nobody/knows", KILO_DEFAULT_CONTEXT_TOKENS),
            ])
        );
    }

    // kiloContextLimits.test.ts:69
    #[test]
    fn reads_the_window_a_provider_refusal_names() {
        for (message, window) in [
            (
                "Internal error: The input (1017450 tokens) plus the requested output (32000 \
                 tokens) exceeds the model's context window of 1048576 tokens. Reduce the input \
                 or the maximum output tokens.",
                Some(1_048_576),
            ),
            (
                "This model's maximum context length is 131,072 tokens.",
                Some(131_072),
            ),
            (
                "prompt is too long: 210000 tokens > 200000 maximum",
                Some(200_000),
            ),
            ("Rate limit exceeded", None),
        ] {
            assert_eq!(context_window_from_error(message), window, "{message}");
        }
    }

    // kiloContextLimits.test.ts:84
    #[test]
    fn reads_the_message_of_an_acp_prompt_error() {
        let error =
            json!({ "errorMessage": "Internal error", "data": { "details": "context window" } });
        assert_eq!(prompt_error_text(&error), "Internal error\ncontext window");
    }

    // kiloContextLimits.test.ts:90
    #[test]
    fn gives_unlisted_models_a_window_and_lets_a_learned_one_win() {
        let content = kilo_limits_config(
            &owned(&[
                ("2/meta/muse-ember-1.1", KILO_DEFAULT_CONTEXT_TOKENS),
                (
                    "9/deepseek/deepseek-v4.1-flash-1214-free",
                    KILO_DEFAULT_CONTEXT_TOKENS,
                ),
            ]),
            &owned(&[
                ("2/meta/muse-ember-1.1", 1_048_576),
                ("4/z-ai/glm-5.3", 8_000),
            ]),
        );
        assert_eq!(
            serde_json::from_str::<Value>(&content.unwrap()).unwrap(),
            json!({ "provider": {
                "2": { "models": { "meta/muse-ember-1.1": {
                    "limit": { "context": 1_048_576, "output": 32_000 },
                } } },
                "9": { "models": { "deepseek/deepseek-v4.1-flash-1214-free": {
                    "limit": { "context": KILO_DEFAULT_CONTEXT_TOKENS, "output": 32_000 },
                } } },
                "4": { "models": { "z-ai/glm-5.3": {
                    "limit": { "context": 8_000, "output": 2_000 },
                } } },
            } })
        );
        assert_eq!(kilo_limits_config(&[], &[]), None);
    }

    // kiloContextLimits.test.ts:120
    #[test]
    fn lists_models_with_the_command_line_that_starts_kilos_acp_server() {
        assert_eq!(
            kilo_model_listing_args(&strings(&["acp"])),
            Some(strings(&["models", "--verbose"]))
        );
        assert_eq!(
            kilo_model_listing_args(&strings(&["-y", "@kilocode/cli", "acp"])),
            Some(strings(&["-y", "@kilocode/cli", "models", "--verbose"]))
        );
        assert_eq!(kilo_model_listing_args(&strings(&["serve"])), None);
    }

    #[tokio::test]
    async fn keeps_a_learned_window_for_the_next_process() {
        let folder = tempfile::tempdir().unwrap();
        let cache_dir = folder.path().join("cache");
        let cache_dir = cache_dir.to_str().unwrap();
        // No `acp` in the command line, so no model listing is run.
        let spawn = AcpSpawnInput {
            command: "kilo".to_owned(),
            args: Vec::new(),
            cwd: String::new(),
            env: None,
            extend_env: None,
            shell: None,
        };
        let limits = KiloLimits::new(cache_dir, "my kilo");
        assert!(limits.environment_for(spawn.clone()).await.is_empty());
        assert!(!limits.learn("no-provider", 8_000));
        assert!(limits.learn("4/z-ai/glm-5.3", 8_000));
        assert!(!limits.learn("4/z-ai/glm-5.3", 8_000));
        assert_eq!(limits.key(), "1");

        let mut set_by_the_user = spawn.clone();
        set_by_the_user
            .env
            .get_or_insert_default()
            .insert(KILO_CONFIG_CONTENT_ENV.to_owned(), "{}".to_owned());
        assert!(limits.environment_for(set_by_the_user).await.is_empty());
        let stored = folder.path().join("cache/kilo-context-limits-my_kilo.json");
        assert_eq!(
            std::fs::read_to_string(stored).unwrap(),
            r#"{"models":{"4/z-ai/glm-5.3":8000}}"#
        );

        let next = KiloLimits::new(cache_dir, "my kilo");
        let environment = next.environment_for(spawn).await;
        assert!(environment[KILO_CONFIG_CONTENT_ENV].contains("\"context\":8000"));
    }

    #[test]
    fn fills_the_adapters_kilo_inputs() {
        let kilo = KiloAcp {
            make_kilo_context_limits: Arc::new(make_kilo_context_limits),
            context_window_from_error: Arc::new(context_window_from_error),
            prompt_error_text: Arc::new(prompt_error_text),
            make_kilo_compaction_normalizer: Arc::new(make_kilo_compaction_normalizer),
        };
        assert_eq!((kilo.prompt_error_text)(&json!("refused")), "refused");
    }
}
