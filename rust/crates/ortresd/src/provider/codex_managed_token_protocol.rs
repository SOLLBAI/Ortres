#![allow(dead_code)]

use std::fmt;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const REQUEST_BYTES: usize = 1024;
pub const RESPONSE_BYTES: usize = 64 * 1024;
pub const SOCKET_IDLE_MS: u64 = 5_000;
pub const COMMAND_TIMEOUT_MS: u64 = 80_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProtocolError;

impl ProtocolError {
    fn message(&self) -> &'static str {
        "The managed token frame was invalid or incomplete."
    }
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.message())
    }
}

impl std::error::Error for ProtocolError {}

fn is_profile_key(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", try_from = "RequestWire")]
pub struct Request {
    pub version: u8,
    pub instance_id: String,
    pub environment_id: String,
    pub profile_key: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RequestWire {
    version: u8,
    instance_id: String,
    environment_id: String,
    profile_key: String,
}

impl TryFrom<RequestWire> for Request {
    type Error = ProtocolError;

    fn try_from(wire: RequestWire) -> Result<Self, Self::Error> {
        if wire.version != 1
            || wire.instance_id.is_empty()
            || wire.environment_id.is_empty()
            || !is_profile_key(&wire.profile_key)
        {
            return Err(ProtocolError);
        }
        Ok(Request {
            version: wire.version,
            instance_id: wire.instance_id,
            environment_id: wire.environment_id,
            profile_key: wire.profile_key,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(try_from = "ResponseWire")]
pub struct Response {
    pub token: String,
}

#[derive(Deserialize)]
struct ResponseWire {
    token: String,
}

impl TryFrom<ResponseWire> for Response {
    type Error = ProtocolError;

    fn try_from(wire: ResponseWire) -> Result<Self, Self::Error> {
        if wire.token.is_empty() {
            return Err(ProtocolError);
        }
        Ok(Response { token: wire.token })
    }
}

pub async fn read_frame<S: AsyncRead + Unpin>(
    socket: &mut S,
    max_bytes: usize,
    timeout_ms: u64,
) -> Result<String, ProtocolError> {
    let read = async {
        let mut bytes = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            let read = socket.read(&mut chunk).await.map_err(|_| ProtocolError)?;
            if read == 0 {
                return Err(ProtocolError);
            }
            if bytes.len() + read > max_bytes {
                return Err(ProtocolError);
            }
            bytes.extend_from_slice(&chunk[..read]);
            if let Some(end) = bytes.iter().position(|byte| *byte == 10) {
                if end != bytes.len() - 1 {
                    return Err(ProtocolError);
                }
                return Ok(String::from_utf8_lossy(&bytes[..end]).into_owned());
            }
        }
    };
    match tokio::time::timeout(Duration::from_millis(timeout_ms), read).await {
        Ok(result) => result,
        Err(_) => Err(ProtocolError),
    }
}

pub async fn write_frame<S: AsyncWrite + Unpin>(
    socket: &mut S,
    frame: &str,
    max_bytes: usize,
) -> Result<(), ProtocolError> {
    if frame.len() + 1 > max_bytes {
        return Err(ProtocolError);
    }
    let mut payload = Vec::with_capacity(frame.len() + 1);
    payload.extend_from_slice(frame.as_bytes());
    payload.push(10);
    let write = async {
        socket
            .write_all(&payload)
            .await
            .map_err(|_| ProtocolError)?;
        socket.flush().await.map_err(|_| ProtocolError)?;
        socket.shutdown().await.map_err(|_| ProtocolError)?;
        Ok(())
    };
    match tokio::time::timeout(Duration::from_millis(SOCKET_IDLE_MS), write).await {
        Ok(result) => result,
        Err(_) => Err(ProtocolError),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;
    use tokio::io::duplex;

    use super::*;

    fn valid_profile_key() -> String {
        "a".repeat(64)
    }

    #[test]
    fn request_and_response_validate_their_schema_branches() {
        let valid = json!({
            "version": 1,
            "instanceId": "instance:1",
            "environmentId": "environment:1",
            "profileKey": valid_profile_key(),
        });
        let request: Request = serde_json::from_value(valid.clone()).expect("valid request");
        assert_eq!(serde_json::to_value(&request).unwrap(), valid);
        for invalid in [
            json!({"version": 2, "instanceId": "i", "environmentId": "e", "profileKey": valid_profile_key()}),
            json!({"version": 1, "instanceId": "", "environmentId": "e", "profileKey": valid_profile_key()}),
            json!({"version": 1, "instanceId": "i", "environmentId": "", "profileKey": valid_profile_key()}),
            json!({"version": 1, "instanceId": "i", "environmentId": "e", "profileKey": "A".repeat(64)}),
            json!({"version": 1, "instanceId": "i", "environmentId": "e", "profileKey": "a".repeat(63)}),
        ] {
            assert!(serde_json::from_value::<Request>(invalid).is_err());
        }

        let response: Response =
            serde_json::from_value(json!({"token": "token"})).expect("valid response");
        assert_eq!(
            serde_json::to_value(&response).unwrap(),
            json!({"token": "token"})
        );
        assert!(serde_json::from_value::<Response>(json!({"token": ""})).is_err());
    }

    #[tokio::test]
    async fn read_frame_accepts_a_complete_newline_terminated_frame() {
        let (mut writer, mut reader) = duplex(64);
        writer.write_all(b"hello\n").await.unwrap();
        drop(writer);
        assert_eq!(
            read_frame(&mut reader, REQUEST_BYTES, COMMAND_TIMEOUT_MS).await,
            Ok("hello".to_owned())
        );
    }

    #[tokio::test]
    async fn read_frame_accepts_a_frame_of_exactly_max_bytes() {
        let (mut writer, mut reader) = duplex(64);
        writer.write_all(b"abc\n").await.unwrap();
        drop(writer);
        assert_eq!(read_frame(&mut reader, 4, 10).await, Ok("abc".to_owned()));
    }

    #[tokio::test]
    async fn read_frame_rejects_frames_over_max_bytes() {
        let (mut writer, mut reader) = duplex(64);
        writer.write_all(b"abcd\n").await.unwrap();
        drop(writer);
        assert_eq!(read_frame(&mut reader, 4, 10).await, Err(ProtocolError));
    }

    #[tokio::test]
    async fn read_frame_rejects_bytes_after_the_newline() {
        let (mut writer, mut reader) = duplex(64);
        writer.write_all(b"a\nb").await.unwrap();
        drop(writer);
        assert_eq!(read_frame(&mut reader, 1024, 10).await, Err(ProtocolError));
    }

    #[tokio::test]
    async fn read_frame_rejects_eof_before_a_newline() {
        let (mut writer, mut reader) = duplex(64);
        writer.write_all(b"incomplete").await.unwrap();
        drop(writer);
        assert_eq!(read_frame(&mut reader, 1024, 10).await, Err(ProtocolError));
    }

    #[tokio::test]
    async fn read_frame_times_out_without_a_complete_frame() {
        let (_writer, mut reader) = duplex(64);
        assert_eq!(read_frame(&mut reader, 1024, 10).await, Err(ProtocolError));
    }

    #[tokio::test]
    async fn write_frame_sends_the_frame_and_newline() {
        let (mut writer, mut reader) = duplex(64);
        write_frame(&mut writer, "payload", 8).await.unwrap();
        let mut received = Vec::new();
        reader.read_to_end(&mut received).await.unwrap();
        assert_eq!(received, b"payload\n");
    }

    #[tokio::test]
    async fn write_frame_rejects_frames_over_max_bytes_including_the_newline() {
        let (mut writer, _reader) = duplex(64);
        assert_eq!(
            write_frame(&mut writer, "abcd", 4).await,
            Err(ProtocolError)
        );
        assert_eq!(write_frame(&mut writer, "abc", 4).await, Ok(()));
    }

    #[tokio::test]
    async fn write_frame_reports_a_closed_socket_as_protocol_error() {
        let (mut writer, reader) = duplex(1);
        drop(reader);
        assert_eq!(
            write_frame(&mut writer, &"a".repeat(1024), RESPONSE_BYTES).await,
            Err(ProtocolError)
        );
    }
}
