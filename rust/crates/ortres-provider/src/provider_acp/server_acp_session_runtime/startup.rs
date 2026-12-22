use std::io;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::process::{Child, Command};
use tokio::sync::mpsc;
use tokio::time::timeout;

use crate::acp_connection::{AcpConnection, AcpConnectionError, AcpIncoming};
use crate::acp_normalize_setup::{
    is_v2_initialize_response, normalize_initialize_response, to_negotiating_initialize_request,
};

const STARTUP_REQUEST_TIMEOUT: Duration = Duration::from_secs(90);

#[derive(Debug, thiserror::Error)]
pub enum AcpStartupError {
    #[error("could not spawn the ACP agent: {0}")]
    Spawn(#[source] io::Error),
    #[error("ACP {method} timed out after {duration:?}")]
    Timeout {
        method: &'static str,
        duration: Duration,
    },
    #[error(transparent)]
    Connection(#[from] AcpConnectionError),
}

pub struct AcpStartupOptions {
    pub client_info: Value,
    pub client_capabilities: Value,
    pub initialize_meta: Option<Value>,
    pub startup_timeout: Option<Duration>,
    pub eager_auth_method: Option<String>,
}

pub struct AcpSessionRuntime {
    pub child: Child,
    pub connection: AcpConnection,
    pub initialize_result: Value,
    pub(super) protocol_v2: bool,
    pub(super) startup_timeout: Duration,
}

impl AcpSessionRuntime {
    pub async fn start(
        command: &mut Command,
        options: AcpStartupOptions,
    ) -> Result<(Self, mpsc::Receiver<AcpIncoming>), AcpStartupError> {
        let (mut child, connection, incoming) =
            AcpConnection::spawn(command).map_err(AcpStartupError::Spawn)?;
        let startup_timeout = options.startup_timeout.unwrap_or(STARTUP_REQUEST_TIMEOUT);
        let (initialize_result, protocol_v2) =
            match initialize(&connection, options, startup_timeout).await {
                Ok(result) => result,
                Err(error) => {
                    let _ = super::stop::stop_child(&mut child).await;
                    return Err(error);
                }
            };
        Ok((
            Self {
                child,
                connection,
                initialize_result,
                protocol_v2,
                startup_timeout,
            },
            incoming,
        ))
    }

    pub async fn authenticate(&self, method_id: &str) -> Result<(), AcpStartupError> {
        authenticate(
            &self.connection,
            self.protocol_v2,
            method_id,
            self.startup_timeout,
        )
        .await
    }
}

pub(super) async fn startup_request(
    connection: &AcpConnection,
    method: &'static str,
    params: Value,
    duration: Duration,
) -> Result<Value, AcpStartupError> {
    Ok(timeout(duration, connection.request(method, params))
        .await
        .map_err(|_| AcpStartupError::Timeout { method, duration })??)
}

async fn initialize(
    connection: &AcpConnection,
    options: AcpStartupOptions,
    duration: Duration,
) -> Result<(Value, bool), AcpStartupError> {
    let mut params = json!({
        "protocolVersion": 2,
        "clientInfo": options.client_info,
        "clientCapabilities": options.client_capabilities,
    });
    if let Some(meta) = options.initialize_meta {
        params["_meta"] = meta;
    }
    let response = startup_request(
        connection,
        "initialize",
        to_negotiating_initialize_request(&params),
        duration,
    )
    .await?;
    let protocol_v2 = is_v2_initialize_response(&response);
    if let Some(method_id) = options.eager_auth_method {
        authenticate(connection, protocol_v2, &method_id, duration).await?;
    }
    let result = if protocol_v2 {
        normalize_initialize_response(&response)
    } else {
        response
    };
    Ok((result, protocol_v2))
}

async fn authenticate(
    connection: &AcpConnection,
    protocol_v2: bool,
    method_id: &str,
    duration: Duration,
) -> Result<(), AcpStartupError> {
    let method = if protocol_v2 {
        "auth/login"
    } else {
        "authenticate"
    };
    startup_request(connection, method, json!({"methodId": method_id}), duration).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::error::Error;

    use tokio::io::{
        AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines, ReadHalf, WriteHalf,
    };

    use super::*;

    fn options() -> AcpStartupOptions {
        AcpStartupOptions {
            client_info: json!({"name":"Ortres","version":"1"}),
            client_capabilities: json!({}),
            initialize_meta: None,
            startup_timeout: None,
            eager_auth_method: Some("key".to_owned()),
        }
    }

    async fn next(
        lines: &mut Lines<BufReader<ReadHalf<DuplexStream>>>,
    ) -> Result<Value, Box<dyn Error>> {
        Ok(serde_json::from_str(
            &lines.next_line().await?.ok_or("unexpected EOF")?,
        )?)
    }

    async fn reply(out: &mut WriteHalf<DuplexStream>, id: &Value, result: Value) -> io::Result<()> {
        let frame = json!({"jsonrpc":"2.0","id":id,"result":result});
        out.write_all(format!("{frame}\n").as_bytes()).await
    }

    #[tokio::test]
    async fn initializes_and_logs_in_for_each_protocol_generation() -> Result<(), Box<dyn Error>> {
        for (method, response) in [
            (
                "authenticate",
                json!({"protocolVersion":2,"agentInfo":{"name":"agent","version":"1"}}),
            ),
            (
                "auth/login",
                json!({"protocolVersion":2,"info":{"name":"agent","version":"1"}}),
            ),
        ] {
            let (client, agent) = tokio::io::duplex(4096);
            let (read, write) = tokio::io::split(client);
            let (connection, _events) = AcpConnection::connect(read, write);
            let (read, mut write) = tokio::io::split(agent);
            let mut lines = BufReader::new(read).lines();
            let agent = async {
                let request = next(&mut lines).await?;
                assert_eq!(request["method"], "initialize");
                assert_eq!(request["params"]["clientInfo"]["name"], "Ortres");
                reply(&mut write, &request["id"], response).await?;
                let request = next(&mut lines).await?;
                assert_eq!(request["method"], method);
                assert_eq!(request["params"], json!({"methodId":"key"}));
                reply(&mut write, &request["id"], json!({})).await?;
                Ok::<_, Box<dyn Error>>(())
            };
            let (result, agent_result) = timeout(Duration::from_secs(5), async {
                tokio::join!(
                    initialize(&connection, options(), Duration::from_secs(4)),
                    agent
                )
            })
            .await?;
            agent_result?;
            let (response, protocol_v2) = result?;
            assert_eq!(response["agentInfo"]["name"], "agent");
            assert_eq!(protocol_v2, method == "auth/login");
        }
        Ok(())
    }

    #[tokio::test]
    async fn initialize_and_login_time_out_when_agent_stays_silent() -> Result<(), Box<dyn Error>> {
        let (client, agent) = tokio::io::duplex(4096);
        let (read, write) = tokio::io::split(client);
        let (connection, _events) = AcpConnection::connect(read, write);
        let (_read, _write) = tokio::io::split(agent);
        let duration = Duration::ZERO;
        assert!(matches!(
            initialize(&connection, options(), duration).await,
            Err(AcpStartupError::Timeout {
                method: "initialize",
                ..
            })
        ));
        assert!(matches!(
            authenticate(&connection, true, "key", duration).await,
            Err(AcpStartupError::Timeout {
                method: "auth/login",
                ..
            })
        ));
        Ok(())
    }
}
