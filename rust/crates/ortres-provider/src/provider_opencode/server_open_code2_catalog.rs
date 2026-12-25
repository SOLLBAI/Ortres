#![allow(dead_code)]

//! Port of `packages/provider-opencode/src/server/openCode2Catalog.ts`
//! (73 lines). Slice 25 of #1432 (C8). OpenCode 2 catalog reads: model list
//! joined with provider names (3 s bounded; optional for `loadOpenCode2Catalog`,
//! required for directory catalogs), variant projection, base-cost pricing.
//! `openCodePrice`/`OpenCode2Model` are carried locally from `status.ts`
//! (next slice) exactly as defined there; client calls run over injected
//! slices reusing the merged runtime error type.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use ortres_shared::js_json::number_text;
use serde_json::Value;

use crate::provider_opencode::server_open_code_runtime::OpenCodeRuntimeError;
use crate::provider_opencode::server_v2_open_code2_client::{OpenCodeClient, OpenCodeClientError};

/// `PROVIDER_NAME_TIMEOUT` (line 8): cold catalogs take seconds; model reads
/// already retry empty catalogs, so provider names must not stall them.
pub const PROVIDER_NAME_TIMEOUT: Duration = Duration::from_secs(3);

/// `openCodePrice` (`status.ts` lines 319–320): `` `${input}/${output}` ``.
pub fn open_code_price(input: f64, output: f64) -> String {
    format!("{}/{}", number_text(input), number_text(output))
}

/// `OpenCodeRelease` (`status.ts` lines 309–317), carried locally.
#[derive(Debug, Clone, PartialEq)]
pub struct OpenCodeRelease {
    pub provider_id: String,
    pub id: String,
    pub family: Option<String>,
    pub released: Option<i64>,
    pub deprecated: Option<bool>,
    /// Base input and output price, which a model size keeps when it is renamed.
    pub price: Option<String>,
}

/// `OpenCode2Model` (`status.ts` lines 530–534).
#[derive(Debug, Clone, PartialEq)]
pub struct OpenCode2Model {
    pub release: OpenCodeRelease,
    pub name: String,
    pub provider_name: Option<String>,
    pub variants: Vec<String>,
}

impl OpenCode2Model {
    pub fn provider_id(&self) -> &str {
        &self.release.provider_id
    }

    pub fn id(&self) -> &str {
        &self.release.id
    }
}

/// Client model-list slice (`client.model.list`): directory → model rows JSON.
pub type ListModelsFn = Arc<
    dyn Fn(
            Option<String>,
        )
            -> Pin<Box<dyn Future<Output = Result<Vec<Value>, OpenCodeRuntimeError>> + Send>>
        + Send
        + Sync,
>;

/// `client.model.list` of a connected 2.x client. The error the server declared is kept as the
/// cause, so a reader can tell plugins that are still activating from a failure.
pub fn client_list_models(client: &OpenCodeClient) -> ListModelsFn {
    let client = client.clone();
    Arc::new(move |directory| {
        let client = client.clone();
        Box::pin(async move {
            client
                .model_list(directory.as_deref())
                .await
                .map_err(|error| list_error("model.list", error))
        })
    })
}

fn list_error(operation: &str, error: OpenCodeClientError) -> OpenCodeRuntimeError {
    let detail = error.to_string();
    let cause = match error {
        OpenCodeClientError::Declared { error, .. } => Some(error),
        OpenCodeClientError::Client(_) => None,
    };
    OpenCodeRuntimeError::new(operation, detail).with_cause_value(cause)
}

/// Client provider-list slice (`client.provider.list`): `{id, name}` rows.
pub type ListProvidersFn = Arc<
    dyn Fn(
            Option<String>,
        ) -> Pin<
            Box<dyn Future<Output = Result<Vec<(String, String)>, OpenCodeRuntimeError>> + Send>,
        > + Send
        + Sync,
>;

/// `client.provider.list` of a connected 2.x client.
pub fn client_list_providers(client: &OpenCodeClient) -> ListProvidersFn {
    let client = client.clone();
    Arc::new(move |directory| {
        let client = client.clone();
        Box::pin(async move {
            let providers = client
                .provider_list(directory.as_deref())
                .await
                .map_err(|error| list_error("provider.list", error))?;
            let field =
                |provider: &Value, key| provider[key].as_str().unwrap_or_default().to_string();
            Ok(providers
                .iter()
                .map(|provider| (field(provider, "id"), field(provider, "name")))
                .collect())
        })
    })
}

fn location_of(directory: Option<&str>) -> Option<String> {
    directory.map(str::to_string)
}

/// `listProviders` (lines 13–17): 3 s timeout, data only.
pub async fn list_providers(
    call: &ListProvidersFn,
    directory: Option<&str>,
) -> Result<Vec<(String, String)>, OpenCodeRuntimeError> {
    let future = call(location_of(directory));
    match tokio::time::timeout(PROVIDER_NAME_TIMEOUT, future).await {
        Ok(result) => result,
        Err(_elapsed) => Err(OpenCodeRuntimeError::new(
            "provider.list",
            "Timed out while listing OpenCode providers.".to_string(),
        )),
    }
}

fn base_cost(model: &Value) -> Option<(f64, f64)> {
    let costs = model.get("cost")?.as_array()?;
    let base = costs
        .iter()
        .find(|cost| cost.get("tier").is_none_or(|tier| tier.is_null()))?;
    let input = base.get("input")?.as_f64()?;
    let output = base.get("output")?.as_f64()?;
    Some((input, output))
}

fn project_model(model: &Value, provider_names: &HashMap<String, String>) -> OpenCode2Model {
    let provider_id = model
        .get("providerID")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let variants: Vec<String> = model
        .get("variants")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|variant| variant.get("id").and_then(Value::as_str))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let price = base_cost(model).map(|(input, output)| open_code_price(input, output));
    OpenCode2Model {
        release: OpenCodeRelease {
            provider_id: provider_id.clone(),
            id: model
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            family: model
                .get("family")
                .and_then(Value::as_str)
                .map(str::to_string),
            released: model
                .get("time")
                .and_then(|time| time.get("released"))
                .and_then(Value::as_i64),
            deprecated: Some(model.get("status").and_then(Value::as_str) == Some("deprecated")),
            price,
        },
        name: model
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        provider_name: (provider_names.get(&provider_id))
            .filter(|name| !name.is_empty())
            .cloned(),
        variants,
    }
}

/// `openCode2ModelFromCatalog` projection used by status (status.ts); the
/// catalog-map join itself is `readCatalog` below.
pub fn open_code2_models_from_catalog(
    models: &[Value],
    providers: &[(String, String)],
) -> Vec<OpenCode2Model> {
    let provider_names: HashMap<String, String> = providers.iter().cloned().collect();
    models
        .iter()
        .map(|model| project_model(model, &provider_names))
        .collect()
}

/// `readCatalog` error mapping (lines 50–58): any failure becomes the fixed
/// model.list detail with the cause preserved.
fn catalog_error(cause: OpenCodeRuntimeError) -> OpenCodeRuntimeError {
    OpenCodeRuntimeError::with_cause(
        "model.list",
        "The OpenCode server could not list its models.".to_string(),
        cause.detail.clone(),
    )
    .with_cause_value(cause.cause_value.map(|value| *value))
}

/// `readCatalog` core (lines 19–58) over injected client slices.
pub async fn read_catalog(
    list_models: &ListModelsFn,
    providers: Vec<(String, String)>,
    directory: Option<&str>,
) -> Result<Vec<OpenCode2Model>, OpenCodeRuntimeError> {
    let models = list_models(location_of(directory))
        .await
        .map_err(catalog_error)?;
    Ok(open_code2_models_from_catalog(&models, &providers))
}

/// `loadOpenCode2Catalog` (lines 60–66): provider names are optional
/// decoration; bound their read so models cannot stall.
pub async fn load_open_code2_catalog(
    list_models: &ListModelsFn,
    list_providers_call: &ListProvidersFn,
    directory: Option<&str>,
) -> Result<Vec<OpenCode2Model>, OpenCodeRuntimeError> {
    let (models, providers) = futures::try_join!(list_models(location_of(directory)), async {
        let providers = list_providers(list_providers_call, directory).await;
        Ok(providers.unwrap_or_default())
    })
    .map_err(catalog_error)?;
    Ok(open_code2_models_from_catalog(&models, &providers))
}

/// `loadOpenCode2DirectoryCatalog` (lines 68–73): missing provider names
/// would relabel every model, so a read nothing settles needs them.
pub async fn load_open_code2_directory_catalog(
    list_models: &ListModelsFn,
    list_providers_call: &ListProvidersFn,
    directory: Option<&str>,
) -> Result<Vec<OpenCode2Model>, OpenCodeRuntimeError> {
    // The first failure ends the read: the other call may never answer.
    let (models, providers) = futures::try_join!(
        list_models(location_of(directory)),
        list_providers(list_providers_call, directory)
    )
    .map_err(catalog_error)?;
    Ok(open_code2_models_from_catalog(&models, &providers))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::provider_opencode::server_v2_open_code2_client::test_server::{
        ApiServer, model_info, provider_info,
    };
    use serde_json::json;

    fn models_body() -> Vec<Value> {
        vec![
            json!({
                "id": "step-5-preview-free",
                "providerID": "opencode-go",
                "name": "Step 5 Preview Free",
                "variants": [{"id": "low"}, {"id": "medium"}, {"id": "high"}],
                "time": {"released": 1789516800000_i64},
                "cost": [{"input": 0, "output": 0}],
                "status": "active",
                "family": "step",
            }),
            json!({
                "id": "step-5-preview-free",
                "providerID": "opencode",
                "name": "Step 5 Preview Free",
                "variants": [{"id": "low"}],
                "time": {"released": 1789516800000_i64},
                "cost": [{"input": 1.5, "output": 7.5, "tier": "large"}],
                "status": "deprecated",
            }),
        ]
    }

    fn providers_ok() -> ListProvidersFn {
        Arc::new(|_dir| {
            Box::pin(async {
                Ok(vec![
                    ("opencode-go".to_string(), "OpenCode Go".to_string()),
                    ("opencode".to_string(), "OpenCode Zen".to_string()),
                ])
            })
        })
    }

    fn models_ok() -> ListModelsFn {
        Arc::new(|_dir| Box::pin(async { Ok(models_body()) }))
    }

    // TS: "names the provider each listed model came from" (test lines 67-82).
    #[tokio::test]
    async fn names_providers() {
        let models = load_open_code2_catalog(&models_ok(), &providers_ok(), Some("/project"))
            .await
            .expect("catalog");
        let pairs: Vec<(String, Option<String>)> = models
            .iter()
            .map(|model| {
                (
                    format!("{}/{}", model.provider_id(), model.id()),
                    model.provider_name.clone(),
                )
            })
            .collect();
        assert_eq!(
            pairs,
            [
                (
                    "opencode-go/step-5-preview-free".into(),
                    Some("OpenCode Go".into())
                ),
                (
                    "opencode/step-5-preview-free".into(),
                    Some("OpenCode Zen".into())
                ),
            ]
        );
        assert_eq!(models[0].variants, ["low", "medium", "high"]);
        assert_eq!(models[0].release.released, Some(1789516800000));
        assert_eq!(models[0].release.deprecated, Some(false));
        assert_eq!(
            models[0].release.price.as_deref(),
            Some("0/0"),
            "base (untiered) cost"
        );
        assert_eq!(models[1].release.deprecated, Some(true));
        assert_eq!(
            models[1].release.price, None,
            "tiered-only cost has no base price"
        );
    }

    #[tokio::test]
    async fn reads_models_and_provider_names_from_a_server() {
        let server = ApiServer::start(|request, _| {
            let data = if request.target.starts_with("/api/provider?") {
                json!([provider_info("opencode", "OpenCode Zen")])
            } else {
                json!([
                    model_info("opencode", "big-pickle"),
                    model_info("other", "m")
                ])
            };
            let location = json!({ "directory": "/work" });
            (200, json!({ "location": location, "data": data }))
        })
        .await;
        let client = server.client();
        let (models, providers) = (client_list_models(&client), client_list_providers(&client));
        let listed = load_open_code2_directory_catalog(&models, &providers, Some("/work"))
            .await
            .expect("catalog");
        let names: Vec<_> = listed
            .iter()
            .map(|model| (model.provider_id(), model.provider_name.as_deref()))
            .collect();
        assert_eq!(names, [("opencode", Some("OpenCode Zen")), ("other", None)]);
    }

    #[tokio::test]
    async fn only_the_directory_catalog_needs_the_servers_provider_names() {
        let refusal = json!({
            "_tag": "ServiceUnavailableError",
            "message": "Plugins are activating",
            "service": "plugin",
        });
        let refused = refusal.clone();
        let server = ApiServer::start(move |request, _| {
            if request.target.starts_with("/api/provider") {
                return (503, refused.clone());
            }
            let models = [model_info("opencode", "big-pickle")];
            let location = json!({ "directory": "/work" });
            (200, json!({ "location": location, "data": models }))
        })
        .await;
        let client = server.client();
        let (models, providers) = (client_list_models(&client), client_list_providers(&client));

        let error = providers(None).await.expect_err("refused");
        assert_eq!(error.operation, "provider.list");
        assert_eq!(error.cause_value.as_deref(), Some(&refusal));

        let listed = load_open_code2_catalog(&models, &providers, None)
            .await
            .expect("models without provider names");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].provider_name, None);
        load_open_code2_directory_catalog(&models, &providers, None)
            .await
            .expect_err("the directory catalog needs the names");
    }

    // TS: "leaves a model unnamed when the provider list fails" (lines 84-96).
    #[tokio::test]
    async fn unnamed_when_providers_fail() {
        let failing: ListProvidersFn = Arc::new(|_dir| {
            Box::pin(async {
                Err(OpenCodeRuntimeError::new(
                    "provider.list",
                    "down".to_string(),
                ))
            })
        });
        let models = load_open_code2_catalog(&models_ok(), &failing, Some("/project"))
            .await
            .expect("catalog degrades");
        assert!(models.iter().all(|model| model.provider_name.is_none()));
    }

    // TS: slow providers degrade to unnamed within the 3s bound (lines 60-66).
    #[tokio::test]
    async fn slow_providers_degrade() {
        let hanging: ListProvidersFn = Arc::new(|_dir| {
            Box::pin(async {
                tokio::time::sleep(Duration::from_secs(5)).await;
                Ok(vec![("opencode-go".to_string(), "OpenCode Go".to_string())])
            })
        });
        let started = std::time::Instant::now();
        let models = load_open_code2_catalog(&models_ok(), &hanging, None)
            .await
            .expect("catalog");
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "bounded by provider timeout: {:?}",
            started.elapsed()
        );
        assert!(models.iter().all(|model| model.provider_name.is_none()));
    }

    // TS: "fails the read when the model list fails" (lines 98-109).
    #[tokio::test]
    async fn model_failure_fails_read() {
        let failing_models: ListModelsFn = Arc::new(|_dir| {
            Box::pin(async {
                Err(OpenCodeRuntimeError::new(
                    "model.list",
                    "catalog unavailable".to_string(),
                ))
            })
        });
        let error = load_open_code2_catalog(&failing_models, &providers_ok(), None)
            .await
            .expect_err("model failure");
        assert_eq!(error.operation, "model.list");
        assert!(
            error.detail.contains("could not list its models"),
            "{}",
            error.detail
        );
    }

    // TS: directory catalog requires provider names (lines 68-73).
    #[tokio::test]
    async fn directory_catalog_requires_providers() {
        let failing: ListProvidersFn = Arc::new(|_dir| {
            Box::pin(async {
                Err(OpenCodeRuntimeError::new(
                    "provider.list",
                    "down".to_string(),
                ))
            })
        });
        let error = load_open_code2_directory_catalog(&models_ok(), &failing, None)
            .await
            .expect_err("providers required");
        assert_eq!(error.operation, "model.list");
        let ok = load_open_code2_directory_catalog(&models_ok(), &providers_ok(), None)
            .await
            .expect("ok");
        assert_eq!(ok[0].provider_name.as_deref(), Some("OpenCode Go"));
    }

    #[tokio::test]
    async fn the_first_failed_read_ends_the_directory_catalog() {
        let pending: ListModelsFn = Arc::new(|_dir| Box::pin(std::future::pending()));
        let failing: ListProvidersFn = Arc::new(|_dir| {
            Box::pin(async {
                Err(OpenCodeRuntimeError::new(
                    "provider.list",
                    "down".to_string(),
                ))
            })
        });
        let read = load_open_code2_directory_catalog(&pending, &failing, None);
        tokio::time::timeout(Duration::from_secs(2), read)
            .await
            .expect("ends without the model list")
            .expect_err("providers required");
    }

    #[test]
    fn an_empty_provider_name_is_left_out() {
        let providers = [("opencode".to_string(), String::new())];
        let listed = open_code2_models_from_catalog(&models_body(), &providers);
        assert_eq!(listed[1].provider_name, None);
    }

    #[test]
    fn small_and_large_prices_print_as_javascript_prints_them() {
        assert_eq!(open_code_price(1e-7, 0.000001), "1e-7/0.000001");
        assert_eq!(open_code_price(1e21, 0.1), "1e+21/0.1");
    }

    // TS-adjacent: openCodePrice (status.ts lines 319-320).
    #[test]
    fn price_formatting() {
        assert_eq!(open_code_price(0.0, 0.0), "0/0");
        assert_eq!(open_code_price(1.5, 7.5), "1.5/7.5");
        assert_eq!(PROVIDER_NAME_TIMEOUT, Duration::from_secs(3));
    }
}
