use std::collections::HashMap;
use std::ffi::OsString;
use std::io;
use std::process::{ExitStatus, Stdio};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::process::Command;

use super::stop::stop_child;

const MAX_AGENT_REQUESTS: usize = 4096;

struct AgentRequests {
    next_id: u64,
    pending: HashMap<u64, Value>,
}

impl AgentRequests {
    fn new() -> Self {
        Self {
            next_id: crate::acp_connection::REQUEST_ID_START,
            pending: HashMap::new(),
        }
    }

    fn submit(&mut self, frame: &mut Value) -> io::Result<bool> {
        if frame["jsonrpc"] != "2.0" || !frame["method"].is_string() {
            return Ok(false);
        }
        let Some(id) = frame
            .get_mut("id")
            .filter(|id| id.is_string() || id.is_number())
        else {
            return Ok(false);
        };
        if self.pending.len() >= MAX_AGENT_REQUESTS {
            return Err(io::Error::other("Too many outstanding ACP agent requests"));
        }
        let assigned = self.next_id;
        self.next_id += 1;
        self.pending
            .insert(assigned, std::mem::replace(id, Value::from(assigned)));
        Ok(true)
    }

    fn complete(&mut self, frame: &mut Value) -> bool {
        if frame["jsonrpc"] != "2.0"
            || frame.get("method").is_some()
            || (frame.get("result").is_some() == frame.get("error").is_some())
        {
            return false;
        }
        let Some(original) = frame["id"].as_u64().and_then(|id| self.pending.remove(&id)) else {
            return false;
        };
        frame["id"] = original;
        true
    }
}

async fn transfer(
    input: impl AsyncRead + Unpin,
    mut output: impl AsyncWrite + Unpin,
    rewrite: impl Fn(&mut Value) -> io::Result<bool>,
) -> io::Result<()> {
    let mut input = BufReader::new(input);
    let mut line = Vec::new();
    while input.read_until(b'\n', &mut line).await? != 0 {
        if let Ok(mut frame) = serde_json::from_slice(&line)
            && rewrite(&mut frame)?
        {
            line = serde_json::to_vec(&frame)?;
            line.push(b'\n');
        }
        output.write_all(&line).await?;
        output.flush().await?;
        line.clear();
    }
    Ok(())
}

/// Owns the agent's request IDs while keeping the caller's protocol version and update order.
pub async fn relay_stdio(
    command: &OsString,
    args: &[OsString],
    input: impl AsyncRead + Unpin,
    mut output: impl AsyncWrite + Unpin,
) -> io::Result<ExitStatus> {
    let mut child = Command::new(command)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()?;
    let mut child_input = child
        .stdin
        .take()
        .ok_or_else(|| io::Error::other("ACP stdin missing"))?;
    let child_output = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("ACP stdout missing"))?;
    let requests = Mutex::new(AgentRequests::new());
    let result = {
        let outgoing_requests = &requests;
        let send = async move {
            transfer(input, &mut child_input, |frame| {
                outgoing_requests
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .submit(frame)
            })
            .await?;
            child_input.shutdown().await
        };
        let receive = async {
            transfer(child_output, &mut output, |frame| {
                Ok(requests
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .complete(frame))
            })
            .await
        };
        tokio::pin!(send, receive);
        tokio::select! {
            result = &mut receive => result.map(|()| None),
            status = child.wait() => {
                let _ = tokio::time::timeout(Duration::from_millis(250), &mut receive).await;
                status.map(Some)
            },
            result = &mut send => match result {
                Err(error) => Err(error),
                Ok(()) => match tokio::time::timeout(Duration::from_secs(2), &mut receive).await {
                    Ok(result) => result.map(|()| None),
                    Err(_) => Err(io::Error::new(io::ErrorKind::TimedOut, "ACP did not close after stdin EOF")),
                }
            },
        }
    };
    match result {
        Ok(Some(status)) => return Ok(status),
        Ok(None) => {}
        Err(error) => {
            let _ = stop_child(&mut child).await;
            return Err(error);
        }
    }
    if let Ok(status) = tokio::time::timeout(Duration::from_secs(2), child.wait()).await {
        return status;
    }
    stop_child(&mut child).await?;
    child.wait().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncReadExt;

    #[tokio::test]
    async fn relays_stdio_without_changing_json_rpc_frames() -> io::Result<()> {
        let (mut client, relay_in) = tokio::io::duplex(4096);
        let (relay_out, mut received) = tokio::io::duplex(4096);
        let command = OsString::from("node");
        let args = ["-e", "process.stdin.pipe(process.stdout)"].map(OsString::from);
        let frame = b"{\"jsonrpc\":\"2.0\", \"method\":\"session/cancel\"}\r\n";
        let peer = async {
            client.write_all(frame).await?;
            client.shutdown().await?;
            let mut actual = Vec::new();
            received.read_to_end(&mut actual).await?;
            assert_eq!(actual, frame);
            Ok::<_, io::Error>(())
        };
        let (status, ()) =
            tokio::try_join!(relay_stdio(&command, &args, relay_in, relay_out), peer)?;
        assert!(status.success());
        Ok(())
    }

    #[tokio::test]
    async fn routes_a_turn_and_its_reverse_request_without_reordering_updates() -> io::Result<()> {
        let agent_script = r#"
const lines = require('node:readline').createInterface({input:process.stdin});
const write = (frame) => console.log(JSON.stringify({jsonrpc:'2.0',...frame}));
let pending;
let cancelled = false;
lines.on('line', (line) => {
  const frame = JSON.parse(line);
  if (frame.method === 'session/prompt') {
    if (!Number.isSafeInteger(frame.id) || frame.id < 1073741824) process.exit(1);
    pending = frame;
    write({id:frame.id,method:'session/request_permission',params:{sessionId:frame.params.sessionId}});
  } else if (frame.method === 'session/cancel') {
    cancelled = frame.params.sessionId === pending?.params.sessionId;
  } else if (frame.id === pending?.id) {
    if (!cancelled || frame.result?.outcome !== 'cancelled') process.exit(2);
    write({method:'session/update',params:{sessionId:pending.params.sessionId,update:{sessionUpdate:'available_commands_update',availableCommands:[]}}});
    write({id:pending.id,result:{stopReason:'cancelled'}});
  }
});
"#;
        let (mut client, relay_in) = tokio::io::duplex(4096);
        let (relay_out, received) = tokio::io::duplex(4096);
        let command = OsString::from("node");
        let args = ["-e", agent_script].map(OsString::from);
        let peer = async {
            let mut frames = BufReader::new(received).lines();
            client.write_all(br#"{"jsonrpc":"2.0","id":"turn:1","method":"session/prompt","params":{"sessionId":"session:1","prompt":[]}}
"#).await?;
            let permission = next_frame(&mut frames).await?;
            assert_eq!(permission["method"], "session/request_permission");
            let cancellation = serde_json::json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":"session:1"}});
            let answer = serde_json::json!({"jsonrpc":"2.0","id":permission["id"],"result":{"outcome":"cancelled"}});
            client
                .write_all(format!("{cancellation}\n{answer}\n").as_bytes())
                .await?;
            let update = next_frame(&mut frames).await?;
            assert_eq!(update["method"], "session/update");
            assert_eq!(
                update["params"]["update"]["sessionUpdate"],
                "available_commands_update"
            );
            let result = next_frame(&mut frames).await?;
            assert_eq!(result["id"], "turn:1");
            assert_eq!(result["result"]["stopReason"], "cancelled");
            client.shutdown().await
        };
        let (status, ()) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::try_join!(relay_stdio(&command, &args, relay_in, relay_out), peer)
        })
        .await??;
        assert!(status.success());
        Ok(())
    }

    async fn next_frame(
        frames: &mut tokio::io::Lines<BufReader<impl AsyncRead + Unpin>>,
    ) -> io::Result<Value> {
        let line = frames
            .next_line()
            .await?
            .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "ACP reply missing"))?;
        Ok(serde_json::from_str(&line)?)
    }
}
