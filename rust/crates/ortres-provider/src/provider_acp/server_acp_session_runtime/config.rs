use serde_json::{Value, json};

use crate::acp_connection::{AcpConnectionError, AcpRpcError};
use crate::acp_normalize::normalize_config_options;
use crate::acp_session_config::{
    AcpSessionModeState, collect_session_config_option_values, extract_model_config_id,
    find_session_config_option, js_trim, parse_session_mode_state,
};

use crate::acp_session_update::{AcpParsedSessionEvent, ParsedSessionUpdate};

use super::AcpSession;

#[derive(Clone, Copy)]
pub enum AcpConfigValue<'a> {
    Id(&'a str),
    Boolean(bool),
}

impl AcpSession {
    pub(crate) fn apply_config_update(&mut self, update: &ParsedSessionUpdate) {
        for event in &update.events {
            if let AcpParsedSessionEvent::ConfigOptionsUpdated { config_options, .. } = event {
                self.setup_result["configOptions"] = config_options.clone();
            }
        }
        if let Some(mode) = &update.mode_id
            && self.setup_result["modes"].is_object()
        {
            self.setup_result["modes"]["currentModeId"] = json!(mode);
        }
    }

    pub fn mode_state(&self) -> Option<AcpSessionModeState> {
        parse_session_mode_state(&self.setup_result)
    }

    pub async fn set_config_option(
        &mut self,
        config_id: &str,
        value: AcpConfigValue<'_>,
    ) -> Result<(), AcpConnectionError> {
        let config_options = self.setup_result.get("configOptions");
        let previous = find_session_config_option(config_options, config_id);
        let (kind, wire_value) = match value {
            AcpConfigValue::Id(id) => ("id", json!(id)),
            AcpConfigValue::Boolean(value) => ("boolean", json!(value)),
        };
        if let Some(option) = previous {
            validate_option(option, value, &wire_value)?;
            let already_selected = match value {
                AcpConfigValue::Id(id) => option["currentValue"]
                    .as_str()
                    .is_some_and(|current| js_trim(current) == js_trim(id)),
                AcpConfigValue::Boolean(value) => option["currentValue"] == value,
            };
            if already_selected {
                return Ok(());
            }
        }
        let mut payload = json!({"sessionId": self.id, "configId": config_id, "value": wire_value});
        if self.protocol_v2 || kind == "boolean" {
            payload["type"] = json!(kind);
        }
        let response = self
            .connection
            .request("session/set_config_option", payload)
            .await?;
        if self.protocol_v2 {
            self.setup_result["configOptions"] =
                json!(normalize_config_options(response.get("configOptions")).unwrap_or_default());
        } else if let Some(options) = response.get("configOptions") {
            self.setup_result["configOptions"] = options.clone();
        }
        Ok(())
    }

    pub async fn set_model(&mut self, model_id: &str) -> Result<(), AcpConnectionError> {
        let advertised = extract_model_config_id(&self.setup_result);
        if self.protocol_v2 || advertised.is_some() {
            self.set_config_option(
                advertised.as_deref().unwrap_or("model"),
                AcpConfigValue::Id(model_id),
            )
            .await
        } else {
            self.connection
                .request(
                    "session/set_model",
                    json!({"sessionId": self.id, "modelId": model_id}),
                )
                .await?;
            if self.setup_result["models"].is_object() {
                self.setup_result["models"]["currentModelId"] = json!(model_id);
            }
            Ok(())
        }
    }

    pub async fn set_mode(&mut self, mode_id: &str) -> Result<(), AcpConnectionError> {
        let current = self.mode_state();
        if current
            .as_ref()
            .is_some_and(|mode| mode.current_mode_id == mode_id)
        {
            return Ok(());
        }
        let mode_config = self.setup_result["configOptions"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|option| option["category"] == "mode" && option["type"] == "select")
            .and_then(|option| option["id"].as_str())
            .map(str::to_owned);
        if self.protocol_v2 || mode_config.is_some() || current.is_none() {
            self.set_config_option(
                mode_config.as_deref().unwrap_or("mode"),
                AcpConfigValue::Id(mode_id),
            )
            .await?;
        } else {
            self.connection
                .request(
                    "session/set_mode",
                    json!({"sessionId": self.id, "modeId": mode_id}),
                )
                .await?;
            self.setup_result["modes"]["currentModeId"] = json!(mode_id);
        }
        Ok(())
    }
}

fn validate_option(
    option: &Value,
    value: AcpConfigValue<'_>,
    wire_value: &Value,
) -> Result<(), AcpConnectionError> {
    let id = option["id"].as_str().unwrap_or_default();
    let invalid = |expected, data| {
        AcpConnectionError::Agent(AcpRpcError {
            code: -32602,
            message: format!(
                "Invalid value {wire_value} for session config option \"{id}\": {expected}"
            ),
            data: Some(data),
        })
    };
    let expected_type = if option["type"] == "boolean" {
        "boolean"
    } else {
        "string"
    };
    match (expected_type, value) {
        ("boolean", AcpConfigValue::Boolean(_)) => Ok(()),
        ("string", AcpConfigValue::Id(id_value)) => {
            let allowed = collect_session_config_option_values(option);
            if allowed.iter().any(|allowed| allowed == id_value) {
                Ok(())
            } else {
                Err(invalid(
                    format!("expected one of {}", allowed.join(", ")),
                    json!({
                        "configId": id, "allowedValues": allowed, "receivedValue": wire_value,
                    }),
                ))
            }
        }
        _ => Err(invalid(
            format!("expected {expected_type}"),
            json!({
                "configId": id, "expectedType": expected_type, "receivedValue": wire_value,
            }),
        )),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::Value;
    use std::{error::Error, time::Duration};

    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    use super::*;
    use crate::acp_connection::AcpConnection;

    #[tokio::test]
    async fn applies_the_advertised_model_option_and_keeps_the_agent_response()
    -> Result<(), Box<dyn Error>> {
        let (client, agent) = tokio::io::duplex(4096);
        let (reader, writer) = tokio::io::split(client);
        let (connection, _events) = AcpConnection::connect(reader, writer);
        let mut session = AcpSession {
            id: "s".to_owned(),
            setup_result: json!({"configOptions":[{
                "id":"model-choice","name":"Model","category":"model","type":"select",
                "currentValue":"default",
                "options":[{"value":"default","name":"Default"},{"value":"selected","name":"Selected"}]
            }]}),
            connection,
            protocol_v2: true,
        };
        let (reader, mut writer) = tokio::io::split(agent);
        let mut lines = BufReader::new(reader).lines();
        let peer = async {
            let line = lines.next_line().await?.ok_or("missing model request")?;
            let frame: Value = serde_json::from_str(&line)?;
            assert_eq!(frame["method"], "session/set_config_option");
            assert_eq!(
                frame["params"],
                json!({"sessionId":"s","configId":"model-choice","type":"id","value":"selected"})
            );
            let reply = json!({"jsonrpc":"2.0","id":frame["id"],"result":{"configOptions":[{
                "configId":"model-choice","name":"Model","category":"model","type":"select",
                "currentValue":"selected",
                "options":[{"value":"selected","name":"Selected"}]
            }]}});
            writer.write_all(format!("{reply}\n").as_bytes()).await?;
            Ok::<_, Box<dyn Error>>(())
        };
        let client = async {
            session.set_model("selected").await?;
            assert_eq!(
                session.setup_result["configOptions"][0]["currentValue"],
                "selected"
            );
            session.set_model("selected").await?;
            assert!(matches!(
                session.set_model("unavailable").await,
                Err(AcpConnectionError::Agent(AcpRpcError { code: -32602, .. }))
            ));
            Ok::<_, Box<dyn Error>>(())
        };
        tokio::time::timeout(Duration::from_secs(5), async {
            tokio::try_join!(peer, client)
        })
        .await??;
        Ok(())
    }
}
