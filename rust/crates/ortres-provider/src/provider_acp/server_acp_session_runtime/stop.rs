use std::io;
use std::time::Duration;

use serde_json::{Value, json};

use crate::acp_connection::AcpConnectionError;

use super::{AcpSession, AcpSessionRuntime};

const CANCEL_TIMEOUT: Duration = Duration::from_secs(15);

impl AcpSession {
    pub async fn cancel(&self, meta: Option<Value>) -> Result<(), AcpConnectionError> {
        let mut params = json!({"sessionId": self.id});
        if let Some(meta) = meta {
            params["_meta"] = meta;
        }
        tokio::time::timeout(
            CANCEL_TIMEOUT,
            self.connection.notify("session/cancel", params),
        )
        .await
        .map_err(|_| AcpConnectionError::Io("session/cancel timed out".to_owned()))?
    }
}

impl AcpSessionRuntime {
    pub async fn stop(mut self) -> io::Result<()> {
        let result = stop_child(&mut self.child).await;
        self.connection.shutdown().await;
        result
    }
}

pub(super) async fn stop_child(child: &mut tokio::process::Child) -> io::Result<()> {
    if let Some(pid) = child.id() {
        #[cfg(windows)]
        crate::server_rpc::terminate_windows_tree(i64::from(pid)).await;

        #[cfg(target_os = "linux")]
        {
            use super::process_tree::{
                AcpPosixOwnershipRoot, capture_posix_ownership_ledger,
                make_linux_process_tree_controller, terminate_posix_owned_process_tree,
            };
            let controller = make_linux_process_tree_controller();
            let mut ledger = std::collections::BTreeMap::new();
            let mut root = AcpPosixOwnershipRoot::default();
            let pid = i64::from(pid);
            if capture_posix_ownership_ledger(&controller, &mut ledger, pid, Some(&mut root), None)
                .is_ok()
                && let Err(error) = terminate_posix_owned_process_tree(
                    &controller,
                    pid,
                    Some(&mut ledger),
                    Some(&mut root),
                    None,
                    None,
                )
                .await
            {
                child.kill().await?;
                return Err(io::Error::other(error));
            }
        }

        #[cfg(not(any(windows, target_os = "linux")))]
        let _ = pid;
    }
    child.kill().await
}

#[cfg(test)]
mod tests {
    use std::error::Error;

    use super::*;
    use crate::acp_connection::AcpConnection;
    use tokio::io::{AsyncBufReadExt, BufReader};

    #[tokio::test]
    async fn cancel_is_a_notification_and_shutdown_settles_the_prompt() -> Result<(), Box<dyn Error>>
    {
        let (client, agent) = tokio::io::duplex(4096);
        let (reader, writer) = tokio::io::split(client);
        let (connection, _events) = AcpConnection::connect(reader, writer);
        let session = AcpSession {
            id: "s".to_owned(),
            setup_result: json!({}),
            connection: connection.clone(),
            protocol_v2: false,
        };
        let (reader, _writer) = tokio::io::split(agent);
        let mut lines = BufReader::new(reader).lines();
        let prompt = async {
            assert_eq!(
                session.prompt(vec![]).await,
                Err(AcpConnectionError::Closed)
            );
            Ok::<_, Box<dyn Error>>(())
        };
        let peer = async {
            let frame: Value =
                serde_json::from_str(&lines.next_line().await?.ok_or("missing prompt")?)?;
            assert_eq!(frame["method"], "session/prompt");
            session.cancel(None).await?;
            let frame: Value =
                serde_json::from_str(&lines.next_line().await?.ok_or("missing cancel")?)?;
            assert_eq!(
                frame,
                json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":"s"}})
            );
            connection.shutdown().await;
            Ok::<_, Box<dyn Error>>(())
        };
        tokio::time::timeout(Duration::from_secs(5), async {
            tokio::try_join!(prompt, peer)
        })
        .await??;
        Ok(())
    }
}
