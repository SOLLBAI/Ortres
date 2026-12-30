//! A client's WebSocket, in the clear or encrypted. Whoever uses it sees the same text frames.

use std::fmt::Display;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::ws::{CloseFrame, Message, Utf8Bytes, close_code};
use futures::{Sink, SinkExt as _, Stream, StreamExt as _};
use ring::agreement::EphemeralPrivateKey;

use super::{Channel, E2eeError, HANDSHAKE_TIMEOUT, HELLO_NONCE_LENGTH, ServerIdentity, ephemeral};

/// For the client to answer the close.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(1);
const BYTE_ORDER_MARK: &[u8] = b"\xef\xbb\xbf";

pub struct ClientSocket<S> {
    socket: S,
    /// `None` on a socket in the clear.
    channel: Option<Channel>,
    failure: Option<E2eeError>,
    /// The close code for what the client did wrong below the encryption.
    violation: Option<u16>,
}

impl<S, E> ClientSocket<S>
where
    S: Stream<Item = Result<Message, E>> + Sink<Message> + Unpin,
    E: Display,
{
    pub fn plain(socket: S) -> Self {
        Self {
            socket,
            channel: None,
            failure: None,
            violation: None,
        }
    }

    /// Runs the handshake. `None` once it has failed and the socket is closed.
    pub async fn encrypted(mut socket: S, identity: &ServerIdentity) -> Option<Self> {
        match handshake(&mut socket, identity, ephemeral).await {
            Ok(channel) => Some(Self {
                socket,
                channel: Some(channel),
                failure: None,
                violation: None,
            }),
            Err(error) => {
                refuse(&mut socket, error).await;
                None
            }
        }
    }

    /// `None` once the socket has ended, or has to because of what the client sent.
    pub async fn recv(&mut self) -> Option<Message> {
        if self.failure.is_some() {
            return None;
        }
        let message = match self.socket.next().await? {
            Ok(message) => message,
            Err(error) => {
                self.violation = violation_code(&error.to_string());
                return None;
            }
        };
        let Some(channel) = &mut self.channel else {
            return Some(message);
        };
        let opened = match message {
            Message::Binary(record) => channel.open(&record),
            Message::Text(_) => Err(E2eeError::Plaintext),
            control => return Some(control),
        };
        match opened {
            Ok(plaintext) => Some(Message::Text(text_of(plaintext))),
            Err(error) => {
                self.failure = Some(error);
                None
            }
        }
    }

    pub async fn send(&mut self, message: Message) -> Result<(), E2eeError> {
        let message = match &mut self.channel {
            None => message,
            Some(channel) => {
                let record = match &message {
                    Message::Text(text) => Some(channel.seal(text.as_bytes())),
                    Message::Binary(bytes) => Some(channel.seal(bytes)),
                    _ => None,
                };
                match record {
                    Some(Ok(record)) => Message::Binary(record.into()),
                    Some(Err(error)) => {
                        self.failure = Some(error);
                        return Err(error);
                    }
                    None => message,
                }
            }
        };
        self.socket
            .send(message)
            .await
            .map_err(|_| E2eeError::Closed)
    }

    pub async fn close(mut self) {
        match self.failure {
            Some(error) => refuse(&mut self.socket, error).await,
            None => {
                let _ = self.socket.send(Message::Close(None)).await;
            }
        }
    }

    /// Ends the socket with the code Node uses: for what the client did wrong, or else for a
    /// session that is over.
    pub async fn end(mut self) {
        match self.failure {
            Some(error) => refuse(&mut self.socket, error).await,
            None => {
                let code = self.violation.unwrap_or(close_code::NORMAL);
                end_with(&mut self.socket, code).await;
            }
        }
    }
}

/// The code `ws` closes with. axum hides the type of its error, but not the text.
fn violation_code(error: &str) -> Option<u16> {
    let codes = [
        ("Space limit exceeded", close_code::SIZE),
        ("UTF-8 encoding error", close_code::INVALID),
        ("WebSocket protocol error", close_code::PROTOCOL),
    ];
    codes
        .iter()
        .find(|(start, _)| error.starts_with(start))
        .map(|(_, code)| *code)
}

/// The key and nonce that answer one hello.
type Ephemeral = (EphemeralPrivateKey, [u8; HELLO_NONCE_LENGTH]);

async fn handshake<S, E>(
    socket: &mut S,
    identity: &ServerIdentity,
    ephemeral: impl FnOnce() -> Result<Ephemeral, E2eeError>,
) -> Result<Channel, E2eeError>
where
    S: Stream<Item = Result<Message, E>> + Sink<Message> + Unpin,
{
    let shaken = tokio::time::timeout(HANDSHAKE_TIMEOUT, shake(socket, identity, ephemeral));
    shaken.await.unwrap_or(Err(E2eeError::TimedOut))
}

async fn shake<S, E>(
    socket: &mut S,
    identity: &ServerIdentity,
    ephemeral: impl FnOnce() -> Result<Ephemeral, E2eeError>,
) -> Result<Channel, E2eeError>
where
    S: Stream<Item = Result<Message, E>> + Sink<Message> + Unpin,
{
    let hello = handshake_frame(socket).await?;
    let (private_key, nonce) = ephemeral()?;
    let (answer, answered) = identity.answer(&hello, private_key, nonce)?;
    socket
        .send(Message::Binary(answer.into()))
        .await
        .map_err(|_| E2eeError::Closed)?;
    let unconfirmed = answered.agree()?;
    let confirmation = handshake_frame(socket).await?;
    unconfirmed.confirm(&confirmation)
}

async fn handshake_frame<S, E>(socket: &mut S) -> Result<Bytes, E2eeError>
where
    S: Stream<Item = Result<Message, E>> + Unpin,
{
    loop {
        match socket.next().await {
            Some(Ok(Message::Binary(frame))) => return Ok(frame),
            Some(Ok(Message::Text(_))) => return Err(E2eeError::UnexpectedFrame),
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
            Some(Ok(Message::Close(_)) | Err(_)) | None => return Err(E2eeError::Closed),
        }
    }
}

/// Closes the socket with the code Node uses. Why is only logged here.
async fn refuse<S, E>(socket: &mut S, error: E2eeError)
where
    S: Stream<Item = Result<Message, E>> + Sink<Message> + Unpin,
{
    if error == E2eeError::Closed {
        return;
    }
    tracing::warn!(%error, "ended an encrypted socket");
    end_with(socket, close_code::ERROR).await;
}

async fn end_with<S, E>(socket: &mut S, code: u16)
where
    S: Stream<Item = Result<Message, E>> + Sink<Message> + Unpin,
{
    let close = CloseFrame {
        code,
        reason: Utf8Bytes::default(),
    };
    let ending = async {
        // Fails when the client closed first; reading on then sends the answer to its close.
        let _ = socket.send(Message::Close(Some(close))).await;
        // Frames left unread would reset the connection, and the client would miss the code.
        while let Some(Ok(_)) = socket.next().await {}
    };
    let _ = tokio::time::timeout(CLOSE_TIMEOUT, ending).await;
}

/// As `new TextDecoder().decode`: without the first byte order mark, and with U+FFFD for what is
/// no UTF-8.
pub fn text_of(mut plaintext: Vec<u8>) -> Utf8Bytes {
    if plaintext.starts_with(BYTE_ORDER_MARK) {
        plaintext.drain(..BYTE_ORDER_MARK.len());
    }
    String::from_utf8(plaintext)
        .unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned())
        .into()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "tests.rs"]
mod tests;
