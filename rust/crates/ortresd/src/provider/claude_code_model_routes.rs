#![allow(dead_code)]
//! Port of `apps/server/src/provider/ClaudeCodeModelRoutes.ts`.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures::future::BoxFuture;
use ortres_provider::claude_model_catalog::{
    ClaudeModelCatalog, ClaudeModelInfo, with_claude_code_model_routes,
};
use serde_json::{Value, json};
use tokio::sync::watch;

use crate::provider::drivers::claude_home::claude_local_settings_directory;

/// Env names that pick the backend, its region, or the model a family alias resolves to.
const MODEL_SETTINGS_ENV_PREFIXES: [&str; 5] = [
    "ANTHROPIC_",
    "CLAUDE_CODE_USE_",
    "AWS_",
    "CLOUD_ML_",
    "VERTEX_",
];

/// Leaves room for the sequential version and capability probes before falling back once.
const FIRST_PROBE_TIMEOUT: Duration = Duration::from_secs(120);

fn sorted_entries(record: Option<&Value>) -> Vec<(&String, &Value)> {
    let mut entries: Vec<_> = record
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .collect();
    entries.sort_by_key(|(name, _)| *name);
    entries
}

/// Equal keys mean Claude Code resolves model ids the same way under both settings.
fn claude_model_settings_key(settings: &Value) -> String {
    let env: Vec<_> = sorted_entries(settings.get("env"))
        .into_iter()
        .filter(|(name, _)| {
            MODEL_SETTINGS_ENV_PREFIXES
                .iter()
                .any(|prefix| name.starts_with(prefix))
        })
        .collect();
    json!([
        settings.get("availableModels"),
        sorted_entries(settings.get("modelOverrides")),
        env,
    ])
    .to_string()
}

/// `NO_MODEL_SETTINGS_KEY`.
fn no_model_settings_key() -> String {
    claude_model_settings_key(&json!({}))
}

/// Whether these settings change how Claude Code resolves model ids.
pub fn touches_model_settings(settings: &Value) -> bool {
    claude_model_settings_key(settings) != no_model_settings_key()
}

/// `ClaudeModelSettingsReadError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeModelSettingsReadError {
    pub cause: String,
}

/// The options the Agent SDK's `resolveSettings` is called with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolveSettingsOptions {
    pub cwd: Option<String>,
    pub setting_sources: Vec<String>,
    /// `serverManagedSettings`: the organization's settings, which the SDK cannot read itself.
    pub server_managed_settings: Option<Value>,
}

/// What the Agent SDK's `resolveSettings` returns.
#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
pub struct ResolvedSettings {
    pub effective: Value,
    pub sources: Vec<ResolvedSettingsSource>,
}

#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
pub struct ResolvedSettingsSource {
    pub source: String,
    pub settings: Value,
}

/// `resolveClaudeModelSettingsKey`. `resolve_settings` is the Agent SDK's.
pub async fn resolve_claude_model_settings_key<Resolved>(
    resolve_settings: impl Fn(ResolveSettingsOptions) -> Resolved,
    setting_sources: &[String],
    cwd: Option<&str>,
) -> Option<String>
where
    Resolved: Future<Output = Result<ResolvedSettings, ClaudeModelSettingsReadError>>,
{
    // The SDK reads the local file from cwd, Claude Code from the main checkout's root. No key, so
    // no routes, when that root file touches model settings.
    let local_directory = cwd.map(claude_local_settings_directory);
    if let Some(local_directory) = local_directory.filter(|local| Some(local.as_str()) != cwd) {
        let options = ResolveSettingsOptions {
            cwd: Some(local_directory),
            setting_sources: vec!["local".to_owned()],
            server_managed_settings: None,
        };
        let root_local = resolve_settings(options).await.ok().and_then(|resolved| {
            let mut sources = resolved.sources.into_iter();
            sources.find(|layer| layer.source == "local")
        });
        if root_local.is_some_and(|layer| touches_model_settings(&layer.settings)) {
            return None;
        }
    }
    let options = ResolveSettingsOptions {
        cwd: cwd.map(str::to_owned),
        setting_sources: setting_sources.to_vec(),
        server_managed_settings: None,
    };
    let resolved = resolve_settings(options).await.ok()?;
    Some(claude_model_settings_key(&resolved.effective))
}

/// `ReportedModel`: only `value` and `resolved_model` are read.
pub type ReportedModel = ClaudeModelInfo;

/// Reads the model settings key of a cwd.
pub type SettingsKey =
    Arc<dyn Fn(Option<String>) -> BoxFuture<'static, Option<String>> + Send + Sync>;

#[derive(Default)]
struct Reported {
    models: Vec<ReportedModel>,
    settings_key: Option<String>,
}

/// Claude Code's reported model ids, applied to a turn only where its cwd resolves model settings
/// as the probe's cwd did.
pub struct ClaudeCodeModelRoutes {
    settings_key: SettingsKey,
    probe_cwd: String,
    first_probe_settled: watch::Sender<bool>,
    first_probe_timeout: Duration,
    reported: Mutex<Reported>,
}

/// `makeClaudeCodeModelRoutes`.
pub fn make_claude_code_model_routes(
    settings_key: SettingsKey,
    probe_cwd: String,
) -> ClaudeCodeModelRoutes {
    ClaudeCodeModelRoutes {
        settings_key,
        probe_cwd,
        first_probe_settled: watch::Sender::new(false),
        first_probe_timeout: FIRST_PROBE_TIMEOUT,
        reported: Mutex::default(),
    }
}

impl ClaudeCodeModelRoutes {
    pub async fn record(&self, models: Vec<ReportedModel>) {
        let settings_key = (self.settings_key)(Some(self.probe_cwd.clone())).await;
        *self.reported.lock().unwrap_or_else(PoisonError::into_inner) = Reported {
            models,
            settings_key,
        };
    }

    /// Releases turns waiting for the first probe, whatever its outcome.
    pub fn settle(&self) {
        self.first_probe_settled.send_replace(true);
    }

    async fn settled(&self) {
        let mut settled = self.first_probe_settled.subscribe();
        let wait = async { settled.wait_for(|settled| *settled).await.is_ok() };
        if tokio::time::timeout(self.first_probe_timeout, wait)
            .await
            .is_err()
        {
            // An expired wait counts as settled so later calls do not wait again.
            self.settle();
        }
    }

    /// `reportedFor`: the reported models that [`Self::route`] applies in `cwd`.
    pub async fn reported_for(&self, cwd: Option<String>) -> Vec<ReportedModel> {
        self.settled().await;
        let (models, probe_key) = {
            let reported = self.reported.lock().unwrap_or_else(PoisonError::into_inner);
            (reported.models.clone(), reported.settings_key.clone())
        };
        if models.is_empty() || probe_key.is_none() {
            return Vec::new();
        }
        if (self.settings_key)(cwd).await == probe_key {
            models
        } else {
            Vec::new()
        }
    }

    pub async fn route(
        &self,
        base: Arc<ClaudeModelCatalog>,
        cwd: Option<&str>,
        launch_settings: Option<&Value>,
    ) -> Arc<ClaudeModelCatalog> {
        self.settled().await;
        if launch_settings.is_some_and(touches_model_settings) {
            return base;
        }
        let (routed, probe_key) = {
            let reported = self.reported.lock().unwrap_or_else(PoisonError::into_inner);
            let routed = with_claude_code_model_routes(&base, &reported.models);
            (routed, reported.settings_key.clone())
        };
        // Project settings can point an alias at another model, so routes hold only where the cwd
        // resolves the same model settings as the probe's.
        if probe_key.is_none() || routed == *base {
            return base;
        }
        if (self.settings_key)(cwd.map(str::to_owned)).await == probe_key {
            Arc::new(routed)
        } else {
            base
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use futures::FutureExt;
    use ortres_provider::claude_model_catalog::resolve_claude_catalog_model;
    use pretty_assertions::assert_eq;

    use super::*;

    /// Two entries of `BUNDLED_CLAUDE_MODEL_CATALOG`.
    fn catalog() -> Arc<ClaudeModelCatalog> {
        let catalog = json!({ "models": [
            {
                "model": {
                    "slug": "claude-haiku-5-5", "name": "Claude Haiku 5.5",
                    "aliases": ["haiku", "haiku-5.5", "claude-haiku-5.5"], "isCustom": false,
                    "capabilities": { "optionDescriptors": [] },
                },
                "runtime": { "fixedContextWindowTokens": 1000000 },
                "compatibility": { "minVersion": "2.1.293" },
            },
            {
                "model": {
                    "slug": "claude-haiku-4-5", "name": "Claude Haiku 4.5",
                    "aliases": ["haiku-4.5", "claude-haiku-4.5", "claude-haiku-4-5-20251001"],
                    "isLegacy": true, "isCustom": false,
                    "capabilities": { "optionDescriptors": [] },
                },
                "runtime": { "fixedContextWindowTokens": 200000 },
                "compatibility": {},
            },
        ] });
        Arc::new(serde_json::from_value(catalog).unwrap())
    }

    fn haiku() -> Vec<ReportedModel> {
        vec![ReportedModel {
            value: "haiku".to_owned(),
            resolved_model: Some("us.anthropic.claude-haiku-4-5-20251001-v1:0".to_owned()),
            ..ReportedModel::default()
        }]
    }

    fn routes(
        key: impl Fn(Option<String>) -> Option<String> + Send + Sync + 'static,
    ) -> ClaudeCodeModelRoutes {
        let key: SettingsKey = Arc::new(move |cwd| futures::future::ready(key(cwd)).boxed());
        make_claude_code_model_routes(key, "/state".to_owned())
    }

    fn same_settings() -> ClaudeCodeModelRoutes {
        routes(|_| Some("same settings".to_owned()))
    }

    fn api_model(catalog: &ClaudeModelCatalog) -> Option<String> {
        let entry = resolve_claude_catalog_model(catalog, Some("claude-haiku-4-5")).unwrap();
        entry.api_model.clone()
    }

    #[tokio::test]
    async fn a_turn_that_starts_before_the_first_probe_settles_waits_and_then_gets_its_routes() {
        let base = catalog();
        let project = Some("/project");
        let routes = same_settings();
        let early = routes.route(base.clone(), project, None);
        tokio::pin!(early);
        assert!(futures::poll!(&mut early).is_pending());
        routes.record(haiku()).await;
        assert!(futures::poll!(&mut early).is_pending());
        routes.settle();
        let routed = early.await;
        assert_eq!(api_model(&routed).as_deref(), Some("haiku"));

        // A first check that never reaches the probe still releases waiting turns.
        let unprobed = same_settings();
        let waiting = unprobed.route(base.clone(), project, None);
        tokio::pin!(waiting);
        assert!(futures::poll!(&mut waiting).is_pending());
        unprobed.settle();
        assert!(Arc::ptr_eq(&waiting.await, &base));

        let mut stuck = same_settings();
        assert_eq!(stuck.first_probe_timeout, Duration::from_secs(2 * 60));
        stuck.first_probe_timeout = Duration::from_millis(10);
        let fallback = stuck.route(base.clone(), project, None).await;
        assert!(Arc::ptr_eq(&fallback, &base));
        // Later turns, steers and effort changes do not wait for the stuck probe again.
        let later = stuck.route(base.clone(), project, None).now_or_never();
        assert!(Arc::ptr_eq(&later.unwrap(), &base));
    }

    #[tokio::test]
    async fn routes_only_where_the_model_settings_match_the_probes() {
        let base = catalog();
        let routes = routes(|cwd| match cwd.as_deref() {
            Some("/unreadable") => None,
            Some("/other") => Some("other settings".to_owned()),
            _ => Some("same settings".to_owned()),
        });
        routes.record(haiku()).await;
        routes.settle();
        for cwd in ["/unreadable", "/other"] {
            let routed = routes.route(base.clone(), Some(cwd), None).await;
            assert!(Arc::ptr_eq(&routed, &base), "{cwd}");
        }
        let launch = json!({ "env": { "ANTHROPIC_MODEL": "x" } });
        let routed = routes.route(base.clone(), None, Some(&launch)).await;
        assert!(Arc::ptr_eq(&routed, &base));
        let unrelated = json!({ "env": { "PATH": "x" }, "theme": "dark" });
        let routed = routes.route(base.clone(), None, Some(&unrelated)).await;
        assert_eq!(api_model(&routed).as_deref(), Some("haiku"));
    }

    #[test]
    fn keys_only_the_settings_that_change_model_resolution() {
        let key = claude_model_settings_key(&json!({
            "env": { "PATH": "x", "VERTEX_B": "2", "AWS_REGION": "1" },
            "modelOverrides": { "b": "2", "a": "1" },
            "availableModels": ["opus"],
            "theme": "dark",
        }));
        assert_eq!(
            key,
            r#"[["opus"],[["a","1"],["b","2"]],[["AWS_REGION","1"],["VERTEX_B","2"]]]"#
        );
        assert_eq!(no_model_settings_key(), "[null,[],[]]");
    }

    #[tokio::test]
    async fn reads_the_key_from_the_given_sources() {
        // A checkout of its own, so nothing above the temp folder counts as its root.
        let checkout = tempfile::tempdir().unwrap();
        std::fs::create_dir(checkout.path().join(".git")).unwrap();
        let cwd = checkout.path().to_str().unwrap();
        let sources = ["user".to_owned(), "project".to_owned()];
        let seen = Mutex::new(Vec::new());
        let effective = json!({ "availableModels": ["opus"] });
        let resolve = |options: ResolveSettingsOptions| {
            seen.lock().unwrap().push(options);
            let effective = effective.clone();
            async move {
                Ok(ResolvedSettings {
                    effective,
                    sources: Vec::new(),
                })
            }
        };
        let key = resolve_claude_model_settings_key(resolve, &sources, Some(cwd)).await;
        assert_eq!(key.as_deref(), Some(r#"[["opus"],[],[]]"#));
        let expected = ResolveSettingsOptions {
            cwd: Some(cwd.to_owned()),
            setting_sources: sources.to_vec(),
            server_managed_settings: None,
        };
        assert_eq!(*seen.lock().unwrap(), [expected]);

        let fails = |_| async {
            Err(ClaudeModelSettingsReadError {
                cause: "unreadable".to_owned(),
            })
        };
        let key = resolve_claude_model_settings_key(fails, &sources, None).await;
        assert_eq!(key, None);
    }

    // On Windows Claude Code reads the local file from cwd too.
    #[cfg(unix)]
    #[tokio::test]
    async fn has_no_key_when_the_checkout_roots_local_file_touches_model_settings() {
        let checkout = tempfile::tempdir().unwrap();
        std::fs::create_dir(checkout.path().join(".git")).unwrap();
        let nested = checkout.path().join("nested");
        std::fs::create_dir(&nested).unwrap();
        let root = checkout.path().to_str().unwrap();
        for (env, expected) in [("AWS_REGION", None), ("PATH", Some("[null,[],[]]"))] {
            let resolve = |options: ResolveSettingsOptions| async move {
                let is_root = options.cwd.as_deref() == Some(root);
                let settings = json!({ "env": { env: "x" } });
                let local = ResolvedSettingsSource {
                    source: "local".to_owned(),
                    settings,
                };
                Ok(ResolvedSettings {
                    effective: json!({}),
                    sources: is_root.then_some(local).into_iter().collect(),
                })
            };
            let key = resolve_claude_model_settings_key(resolve, &[], nested.to_str()).await;
            assert_eq!(key.as_deref(), expected);
        }
    }
}
