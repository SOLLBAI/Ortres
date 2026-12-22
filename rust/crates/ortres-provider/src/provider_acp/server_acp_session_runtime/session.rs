use serde_json::{Value, json};

use crate::acp_connection::{AcpConnection, AcpConnectionError, AcpIncoming, AcpRpcError};
use crate::acp_normalize_setup::{
    normalize_permission_request, normalize_v2_session_setup_response, to_v2_mcp_server,
    to_v2_resume_request,
};
use crate::acp_session_update::{ParsedSessionUpdate, parse_session_update_event};

use super::startup::{AcpSessionRuntime, AcpStartupError, startup_request};

pub struct AcpSession {
    pub id: String,
    pub setup_result: Value,
    pub(super) connection: AcpConnection,
    pub(super) protocol_v2: bool,
}

pub struct AcpSessionOptions {
    pub cwd: String,
    pub resume_id: Option<String>,
    pub prefer_resume: bool,
    pub mcp_servers: Vec<Value>,
    pub additional_directories: Vec<String>,
    pub meta: Option<Value>,
    pub auth_method_id: Option<String>,
    pub authenticate_on_required: bool,
}

impl AcpSessionRuntime {
    pub async fn open_session(
        &self,
        options: &AcpSessionOptions,
    ) -> Result<AcpSession, AcpStartupError> {
        let capabilities = &self.initialize_result["agentCapabilities"];
        let method = match options.resume_id {
            None => "session/new",
            Some(_) if !options.prefer_resume && capabilities["loadSession"] == true => {
                "session/load"
            }
            Some(_) if !capabilities["sessionCapabilities"]["resume"].is_null() => "session/resume",
            Some(_) => {
                return Err(AcpConnectionError::Agent(AcpRpcError {
                    code: -32601,
                    message: "ACP agent does not advertise session/load or session/resume support"
                        .to_owned(),
                    data: None,
                })
                .into());
            }
        };
        let mut params = json!({"cwd": options.cwd, "mcpServers": options.mcp_servers});
        if let Some(id) = &options.resume_id {
            params["sessionId"] = json!(id);
        }
        if !capabilities["sessionCapabilities"]["additionalDirectories"].is_null() {
            params["additionalDirectories"] = json!(options.additional_directories);
        }
        if let Some(meta) = &options.meta {
            params["_meta"] = meta.clone();
        }
        if self.protocol_v2 {
            if method == "session/resume" {
                params = to_v2_resume_request(&params, None);
            } else {
                params["mcpServers"] =
                    Value::Array(options.mcp_servers.iter().map(to_v2_mcp_server).collect());
            }
        }
        let request = || {
            startup_request(
                &self.connection,
                method,
                params.clone(),
                self.startup_timeout,
            )
        };
        let result = match request().await {
            Err(AcpStartupError::Connection(AcpConnectionError::Agent(error)))
                if error.code == -32000 && options.authenticate_on_required =>
            {
                let methods = self.initialize_result["authMethods"].as_array();
                let configured = options
                    .auth_method_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|id| !id.is_empty());
                let selected = methods.and_then(|methods| {
                    methods.iter().find(|method| {
                        configured.map_or_else(
                            || method["type"].is_null() || method["type"] == "agent",
                            |id| method["id"] == id,
                        )
                    })
                });
                let method_id = selected
                    .filter(|method| method["type"].is_null() || method["type"] == "agent")
                    .and_then(|method| method["id"].as_str())
                    .or_else(|| methods.is_none().then_some(configured).flatten())
                    .ok_or(AcpConnectionError::Agent(error))?;
                self.authenticate(method_id).await?;
                request().await?
            }
            other => other?,
        };
        let id = options
            .resume_id
            .as_deref()
            .or_else(|| result["sessionId"].as_str())
            .ok_or_else(|| {
                AcpConnectionError::Protocol("session/new returned no sessionId".to_owned())
            })?;
        Ok(AcpSession {
            id: id.to_owned(),
            setup_result: if self.protocol_v2 {
                normalize_v2_session_setup_response(&result)
            } else {
                result
            },
            connection: self.connection.clone(),
            protocol_v2: self.protocol_v2,
        })
    }
}

impl AcpSession {
    pub async fn prompt(&self, prompt: Vec<Value>) -> Result<Value, AcpConnectionError> {
        self.connection
            .request(
                "session/prompt",
                json!({"sessionId": self.id, "prompt": prompt}),
            )
            .await
    }

    pub fn parse_update(&self, incoming: &AcpIncoming) -> Option<ParsedSessionUpdate> {
        match incoming {
            AcpIncoming::Notification { method, params }
                if method == "session/update" && params["sessionId"] == self.id =>
            {
                Some(parse_session_update_event(params))
            }
            _ => None,
        }
    }

    pub fn permission_request(
        &self,
        incoming: &AcpIncoming,
    ) -> Result<Option<Value>, AcpConnectionError> {
        match incoming {
            AcpIncoming::Request { method, params, id }
                if method == "session/request_permission" && params["sessionId"] == self.id =>
            {
                let context_id = match id {
                    crate::acp_connection::AcpRpcId::Number(number) => {
                        format!("$t3:jsonrpc:number:{number}")
                    }
                    crate::acp_connection::AcpRpcId::String(text)
                        if text.starts_with("$t3:jsonrpc:") =>
                    {
                        format!("$t3:jsonrpc:string:{text}")
                    }
                    crate::acp_connection::AcpRpcId::String(text) => text.clone(),
                };
                let params = incoming.decode_request_params().transpose()?;
                Ok(params.map(|params| {
                    if params.get("toolCall").is_some() {
                        params
                    } else {
                        normalize_permission_request(&params, &context_id)
                    }
                }))
            }
            _ => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{error::Error, time::Duration};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    #[tokio::test]
    async fn prompt_receives_updates_before_completion() -> Result<(), Box<dyn Error>> {
        let (client, agent) = tokio::io::duplex(4096);
        let (reader, writer) = tokio::io::split(client);
        let (connection, mut events) = AcpConnection::connect(reader, writer);
        let session = AcpSession {
            id: "s".to_owned(),
            setup_result: json!({}),
            connection,
            protocol_v2: false,
        };
        let (reader, mut writer) = tokio::io::split(agent);
        let peer = async {
            let line = BufReader::new(reader)
                .lines()
                .next_line()
                .await?
                .ok_or("missing prompt")?;
            let request: Value = serde_json::from_str(&line)?;
            assert_eq!(request["method"], "session/prompt");
            assert_eq!(request["params"]["sessionId"], "s");
            let update = json!({"jsonrpc":"2.0","method":"session/update","params":{
                "sessionId":"s","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"hello"}}
            }});
            let result =
                json!({"jsonrpc":"2.0","id":request["id"],"result":{"stopReason":"end_turn"}});
            writer
                .write_all(format!("{update}\n{result}\n").as_bytes())
                .await?;
            Ok::<_, Box<dyn Error>>(())
        };
        let client = async {
            let (result, event) = tokio::join!(
                session.prompt(vec![json!({"type":"text","text":"hello"})]),
                events.recv()
            );
            assert_eq!(result?["stopReason"], "end_turn");
            assert!(
                event
                    .and_then(|event| session.parse_update(&event))
                    .is_some()
            );
            Ok::<_, Box<dyn Error>>(())
        };
        tokio::time::timeout(Duration::from_secs(5), async {
            tokio::try_join!(peer, client)
        })
        .await??;
        Ok(())
    }
}
