#![allow(dead_code)]
#![allow(clippy::result_large_err)]

//! The config options, mode and model of a session in
//! `packages/provider-acp/src/server/AcpSessionRuntime.ts`.

use std::sync::Arc;

use serde_json::{Value, json};

use super::events::format_config_option_value;
use super::state::{AcpRuntimeCore, AcpRuntimeState};
use crate::acp_session_config::{
    collect_session_config_option_values, find_model_config_option, find_session_config_option,
    js_trim, parse_session_mode_state,
};
use crate::acp_session_update::AcpParsedSessionEvent;
use crate::provider_acp::server_adapter::acp_runtime::AcpSetConfigOptionOptions;
use crate::provider_acp::server_adapter::acp_session_scope::lock;
use crate::provider_options::OptionValue;
use crate::server_acp_session_router::AcpError;

/// `sessionConfigOptionsFromSetup`.
pub fn session_config_options_from_setup(response: &Value) -> Vec<Value> {
    response["configOptions"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

/// `configOptionCurrentValueMatches`.
fn current_value_matches(config_option: &Value, value: &OptionValue) -> bool {
    let current = &config_option["currentValue"];
    if config_option["type"] == "boolean" {
        return matches!(value, OptionValue::Bool(value) if current == value);
    }
    let Some(current) = current.as_str() else {
        return false;
    };
    match value {
        OptionValue::Bool(value) => js_trim(current) == value.to_string(),
        OptionValue::String(value) => js_trim(current) == js_trim(value),
    }
}

/// `validateConfigOptionValue`; `config_options` is an array.
fn validate_config_option_value(
    config_options: &Value,
    config_id: &str,
    value: &OptionValue,
    allow_unlisted_value: bool,
    custom_models: Option<&[String]>,
) -> Result<(), AcpError> {
    let Some(config_option) = find_session_config_option(Some(config_options), config_id) else {
        return Ok(());
    };
    let id = config_option["id"].as_str().unwrap_or_default();
    let received = json!(value);
    let invalid = |expected: &str, data: Value| AcpError {
        data: Some(data),
        ..AcpError::invalid_params(format!(
            "Invalid value {} for session config option \"{id}\": expected {expected}",
            format_config_option_value(&received),
        ))
    };
    let wrong_type = |expected: &str| {
        Err(invalid(
            expected,
            json!({ "configId": id, "expectedType": expected, "receivedValue": received }),
        ))
    };
    let value = match (config_option["type"] == "boolean", value) {
        (true, OptionValue::Bool(_)) => return Ok(()),
        (true, OptionValue::String(_)) => return wrong_type("boolean"),
        (false, OptionValue::Bool(_)) => return wrong_type("string"),
        (false, OptionValue::String(value)) => value,
    };
    let allowed = collect_session_config_option_values(config_option);
    if allow_unlisted_value || allowed.contains(value) {
        return Ok(());
    }
    let is_model = find_model_config_option(Some(config_options))
        .is_some_and(|model| std::ptr::eq(model, config_option));
    if is_model && custom_models.is_some_and(|models| models.contains(value)) {
        return Ok(());
    }
    Err(invalid(
        &format!("one of {}", allowed.join(", ")),
        json!({ "configId": id, "allowedValues": allowed, "receivedValue": received }),
    ))
}

impl AcpRuntimeCore {
    /// `updateConfigOptions`, for a write that saw `updates_before` applied
    /// `config_option_update`s. One that came since is newer than the answer: Kiro 2.32 answers a
    /// `model` write without `model`, then advertises it. The answer then stays out.
    fn update_config_options(&self, response: &Value, updates_before: u64) {
        self.project(|updates| {
            if self.config_option_update_count() != updates_before {
                return None;
            }
            let config_options = session_config_options_from_setup(response);
            updates.config_options = Arc::new(config_options.clone());
            Some(AcpParsedSessionEvent::ConfigOptionsUpdated {
                config_options: Value::Array(config_options),
                raw_payload: response.clone(),
            })
        });
    }

    /// `updateCurrentModeId`.
    fn update_current_mode_id(&self, mode_id: &str) {
        self.project(|updates| {
            if let Some(mode_state) = &mut updates.mode_state {
                mode_id.clone_into(&mut mode_state.current_mode_id);
            }
            None::<AcpParsedSessionEvent>
        });
    }
}

impl AcpRuntimeState {
    /// Gives a `SetSessionConfigOptionResponse`.
    pub async fn set_config_option(
        &self,
        config_id: &str,
        value: &OptionValue,
        options: AcpSetConfigOptionOptions,
    ) -> Result<Value, AcpError> {
        let core = &self.core;
        let config_options = Value::Array(core.config_options().to_vec());
        validate_config_option_value(
            &config_options,
            config_id,
            value,
            options.allow_unlisted_value,
            core.options.custom_models.as_deref(),
        )?;
        let started = core.get_started_state()?;
        let is_set = find_session_config_option(Some(&config_options), config_id)
            .is_some_and(|existing| current_value_matches(existing, value));
        if is_set && !options.resend_current_value {
            return Ok(json!({ "configOptions": config_options }));
        }
        let session_id = &started.session_id;
        let payload = match value {
            OptionValue::Bool(value) => json!({
                "sessionId": session_id,
                "configId": config_id,
                "type": "boolean",
                "value": value,
            }),
            OptionValue::String(value) => json!({
                "sessionId": session_id,
                "configId": config_id,
                "value": value,
            }),
        };
        let updates_before = core.config_option_update_count();
        let agent = self.connection.acp.agent();
        let response = self
            .run_logged_session_write(
                "session/set_config_option",
                &payload,
                agent.set_session_config_option(payload.clone()),
            )
            .await?;
        core.update_config_options(&response, updates_before);
        Ok(response)
    }

    /// A session's mode is its `category: "mode"` config option. ACP v1 agents that only advertise
    /// `modes` (gemini-cli) take `session/set_mode` instead, which ACP v2 removed.
    pub async fn set_mode(&self, mode_id: &str) -> Result<Value, AcpError> {
        let core = &self.core;
        let mode_state = core.mode_state();
        if mode_state
            .as_ref()
            .is_some_and(|state| state.current_mode_id == mode_id)
        {
            return Ok(json!({}));
        }
        let config_options = core.config_options();
        let mode_option = config_options
            .iter()
            .find(|option| option["category"] == "mode" && option["type"] == "select");
        if mode_option.is_none() && mode_state.is_some() {
            let started = core.get_started_state()?;
            let payload = json!({ "sessionId": started.session_id, "modeId": mode_id });
            let agent = self.connection.acp.agent();
            self.run_logged_session_write(
                "session/set_mode",
                &payload,
                agent.set_session_mode(payload.clone()),
            )
            .await?;
            core.update_current_mode_id(mode_id);
            return Ok(json!({}));
        }
        let config_id = mode_option
            .and_then(|option| option["id"].as_str())
            .unwrap_or("mode");
        let response = self
            .set_config_option(
                config_id,
                &OptionValue::String(mode_id.to_owned()),
                AcpSetConfigOptionOptions::default(),
            )
            .await?;
        let reported =
            parse_session_mode_state(&json!({ "configOptions": response["configOptions"] }));
        core.update_current_mode_id(
            reported
                .as_ref()
                .map_or(mode_id, |state| &state.current_mode_id),
        );
        Ok(json!({}))
    }

    /// Gives a `SetSessionModelResponse`.
    pub async fn set_session_model(
        &self,
        model_id: &str,
        meta: Option<&Value>,
    ) -> Result<Value, AcpError> {
        let started = self.core.get_started_state()?;
        let mut payload = json!({ "sessionId": started.session_id, "modelId": model_id });
        if let Some(meta) = meta {
            payload["_meta"] = meta.clone();
        }
        let agent = self.connection.acp.agent();
        self.run_logged_session_write(
            "session/set_model",
            &payload,
            agent.set_session_model(payload.clone()),
        )
        .await
    }

    pub async fn set_model(&self, model: &str) -> Result<(), AcpError> {
        self.core.get_started_state()?;
        let config_id = lock(&self.core.model_config_id).clone();
        self.set_config_option(
            config_id.as_deref().unwrap_or("model"),
            &OptionValue::String(model.to_owned()),
            AcpSetConfigOptionOptions::default(),
        )
        .await?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "config_options_tests.rs"]
mod tests;
