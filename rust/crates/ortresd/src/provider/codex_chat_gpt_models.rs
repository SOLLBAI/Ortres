#![allow(dead_code)]

//! ChatGPT-account Codex model catalog, ported from
//! `apps/server/src/provider/CodexChatGptModels.ts`.

use std::fmt;
use std::time::Duration;

use anyhow::Result;
use serde::Deserialize;
use serde_json::{Map, Value};

#[path = "../../../ortres-provider/src/codex_models.rs"]
mod codex_models;

use codex_models::{CodexModel, CodexReasoningEffortOption, map_codex_model_capabilities};

const CHAT_GPT_MODELS_URL: &str = "https://api.openai.com/v1/models";
const CHAT_GPT_MODELS_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatGptCatalogError {
    pub status: i64,
}

impl fmt::Display for ChatGptCatalogError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "ChatGptCatalogError")
    }
}

impl std::error::Error for ChatGptCatalogError {}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct Catalog {
    models: Vec<CatalogModel>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct CatalogModel {
    slug: String,
    display_name: String,
    visibility: String,
    #[serde(default)]
    default_reasoning_level: Option<String>,
    #[serde(default)]
    supported_reasoning_levels: Option<Vec<CatalogReasoningLevel>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct CatalogReasoningLevel {
    effort: String,
    #[serde(default)]
    description: Option<String>,
}

fn validate_catalog(catalog: &Catalog) -> Result<()> {
    for model in &catalog.models {
        if model.slug.is_empty() || model.display_name.is_empty() {
            return Err(anyhow::anyhow!("Catalog"));
        }
        if model
            .default_reasoning_level
            .as_deref()
            .is_some_and(str::is_empty)
        {
            return Err(anyhow::anyhow!("Catalog"));
        }
        if let Some(levels) = &model.supported_reasoning_levels {
            for level in levels {
                if level.effort.is_empty() {
                    return Err(anyhow::anyhow!("Catalog"));
                }
            }
        }
    }
    Ok(())
}

fn map_catalog(catalog: &Catalog, native_models: &[Value]) -> Vec<Value> {
    catalog
        .models
        .iter()
        .filter(|model| model.visibility == "list")
        .map(|model| {
            let native = native_models.iter().find(|candidate| {
                candidate.get("slug").and_then(Value::as_str) == Some(model.slug.as_str())
            });
            let catalog_capabilities = match (
                &model.default_reasoning_level,
                &model.supported_reasoning_levels,
            ) {
                (Some(default_reasoning_level), Some(supported_levels))
                    if !default_reasoning_level.is_empty() =>
                {
                    let codex_model = CodexModel {
                        model: model.slug.clone(),
                        display_name: model.display_name.clone(),
                        is_default: false,
                        default_reasoning_effort: default_reasoning_level.clone(),
                        supported_reasoning_efforts: supported_levels
                            .iter()
                            .map(|level| CodexReasoningEffortOption {
                                description: level.description.clone().unwrap_or_default(),
                                reasoning_effort: level.effort.clone(),
                            })
                            .collect(),
                        default_service_tier: None,
                        service_tiers: None,
                        additional_speed_tiers: None,
                        available_access_programs: None,
                    };
                    serde_json::to_value(map_codex_model_capabilities(&codex_model)).ok()
                }
                _ => None,
            };

            let native_capabilities = native
                .and_then(|native| native.get("capabilities"))
                .filter(|capabilities| !capabilities.is_null())
                .cloned();
            let capabilities = native_capabilities
                .or(catalog_capabilities)
                .unwrap_or(Value::Null);

            let mut output: Map<String, Value> = native
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            output.insert("capabilities".to_string(), capabilities);
            output.insert("slug".to_string(), Value::String(model.slug.clone()));
            output.insert(
                "name".to_string(),
                Value::String(model.display_name.clone()),
            );
            output.insert("isCustom".to_string(), Value::Bool(false));
            Value::Object(output)
        })
        .collect()
}

async fn chat_gpt_models_at(
    url: &str,
    access_token: &str,
    native_models: &[Value],
) -> Result<Vec<Value>> {
    let client = ortres_provider::outbound_client::client();
    let (status, body) = tokio::time::timeout(CHAT_GPT_MODELS_TIMEOUT, async {
        let response = client.get(url).bearer_auth(access_token).send().await?;
        let status = i64::from(response.status().as_u16());
        if status == 200 {
            let body = response.text().await?;
            Ok::<(i64, Option<String>), anyhow::Error>((status, Some(body)))
        } else {
            Ok((status, None))
        }
    })
    .await
    .map_err(|_| anyhow::anyhow!("chatGptModels"))??;

    if status != 200 {
        return Err(ChatGptCatalogError { status }.into());
    }
    let body = body.ok_or_else(|| anyhow::anyhow!("chatGptModels"))?;
    let catalog: Catalog = serde_json::from_str(&body)?;
    validate_catalog(&catalog)?;
    Ok(map_catalog(&catalog, native_models))
}

/// `chatGptModels`.
pub async fn chat_gpt_models(access_token: &str, native_models: &[Value]) -> Result<Vec<Value>> {
    chat_gpt_models_at(CHAT_GPT_MODELS_URL, access_token, native_models).await
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use std::sync::{Arc, Mutex};

    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;

    async fn start_server<F>(
        responder: F,
    ) -> (String, Arc<Mutex<Vec<String>>>, tokio::task::JoinHandle<()>)
    where
        F: Fn(&str) -> (u16, String) + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("address");
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&requests);
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let mut buffer = vec![0u8; 16_384];
                let read = socket.read(&mut buffer).await.unwrap_or(0);
                let request = String::from_utf8_lossy(&buffer[..read]).to_string();
                let mut authorization = String::new();
                for line in request.lines() {
                    if let Some((name, value)) = line.split_once(':')
                        && name.eq_ignore_ascii_case("authorization")
                    {
                        authorization = value.trim().to_string();
                    }
                }
                recorded.lock().expect("lock").push(authorization.clone());
                let (status, body) = responder(&authorization);
                let reason = match status {
                    200 => "OK",
                    503 => "Service Unavailable",
                    _ => "Error",
                };
                let response = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
                let _ = socket.shutdown().await;
            }
        });
        (format!("http://{address}/v1/models"), requests, handle)
    }

    #[tokio::test]
    async fn uses_each_selected_profiles_token_and_the_servers_visible_catalog_order_and_names() {
        assert_eq!(CHAT_GPT_MODELS_URL, "https://api.openai.com/v1/models");
        let (url, requests, server) = start_server(|authorization| {
            let models = if authorization == "Bearer account-a" {
                json!([
                    {
                        "slug": "second",
                        "display_name": "Second from OpenAI",
                        "visibility": "list",
                        "default_reasoning_level": "low",
                        "supported_reasoning_levels": [
                            {"effort": "low", "description": "Fast"},
                            {"effort": "high", "description": "Deep"},
                        ],
                    },
                    {
                        "slug": "hidden",
                        "display_name": "Hidden",
                        "visibility": "hidden",
                        "default_reasoning_level": null,
                        "supported_reasoning_levels": null,
                    },
                    {
                        "slug": "first",
                        "display_name": "First from OpenAI",
                        "visibility": "list",
                        "default_reasoning_level": "high",
                        "supported_reasoning_levels": [{"effort": "high", "description": "Deep"}],
                    },
                ])
            } else {
                json!([
                    {
                        "slug": "account-b-only",
                        "display_name": "B",
                        "visibility": "list",
                        "default_reasoning_level": null,
                        "supported_reasoning_levels": null,
                    },
                ])
            };
            (200, json!({"models": models}).to_string())
        })
        .await;

        let native = vec![
            json!({
                "slug": "first",
                "name": "Cached first",
                "isCustom": false,
                "capabilities": {"optionDescriptors": []},
            }),
            json!({
                "slug": "not-entitled",
                "name": "Cached other",
                "isCustom": false,
                "capabilities": null,
            }),
        ];

        let a = chat_gpt_models_at(&url, "account-a", &native)
            .await
            .expect("account a models");
        let names: Vec<(&str, &str)> = a
            .iter()
            .map(|model| {
                (
                    model.get("slug").and_then(Value::as_str).unwrap_or(""),
                    model.get("name").and_then(Value::as_str).unwrap_or(""),
                )
            })
            .collect();
        assert_eq!(
            names,
            vec![
                ("second", "Second from OpenAI"),
                ("first", "First from OpenAI"),
            ]
        );
        assert_eq!(a[1]["capabilities"], native[0]["capabilities"]);
        assert_eq!(
            a[0]["capabilities"]["optionDescriptors"],
            json!([
                {
                    "id": "reasoningEffort",
                    "label": "Reasoning",
                    "type": "select",
                    "options": [
                        {"id": "low", "label": "Low", "isDefault": true},
                        {"id": "high", "label": "High"},
                    ],
                    "currentValue": "low",
                }
            ])
        );

        let b = chat_gpt_models_at(&url, "account-b", &native)
            .await
            .expect("account b models");
        let slugs: Vec<&str> = b
            .iter()
            .map(|model| model.get("slug").and_then(Value::as_str).unwrap_or(""))
            .collect();
        assert_eq!(slugs, vec!["account-b-only"]);
        assert_eq!(b[0]["capabilities"], Value::Null);
        assert_eq!(
            *requests.lock().expect("lock"),
            vec![
                "Bearer account-a".to_string(),
                "Bearer account-b".to_string()
            ]
        );
        server.abort();
    }

    #[tokio::test]
    async fn does_not_present_a_cached_catalog_as_account_entitlements_when_discovery_fails() {
        let (url, _requests, server) = start_server(|_| (503, String::new())).await;
        let error = chat_gpt_models_at(&url, "account-a", &[])
            .await
            .expect_err("status 503 must fail");
        let catalog_error = error
            .downcast_ref::<ChatGptCatalogError>()
            .expect("ChatGptCatalogError");
        assert_eq!(catalog_error.status, 503);
        assert_eq!(catalog_error.to_string(), "ChatGptCatalogError");
        server.abort();
    }
}
