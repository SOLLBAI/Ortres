use std::ffi::OsString;
use std::io;
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::process::Command;

use super::stop::stop_child;

/// Preserve the ACP wire stream while the caller still owns session and event projection.
pub async fn relay_stdio(
    command: &OsString,
    args: &[OsString],
    mut input: impl AsyncRead + Unpin,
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
    let mut child_output = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("ACP stdout missing"))?;
    let result = {
        let send = async move {
            tokio::io::copy(&mut input, &mut child_input).await?;
            child_input.shutdown().await
        };
        let receive = async {
            tokio::io::copy(&mut child_output, &mut output).await?;
            output.flush().await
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
        let frame = b"{\"jsonrpc\":\"2.0\", \"id\":\"0001\", \"method\":\"initialize\"}\r\n";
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
}
