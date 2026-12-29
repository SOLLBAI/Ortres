//! The server's end of the encrypted `/ws` channel (`packages/shared/src/socketE2ee.ts`): an
//! Ed25519 identity that clients pin, an X25519 handshake for each socket, then
//! XChaCha20-Poly1305 records that count up from 0 in each direction.
//!
//! Nothing that holds a key or plaintext has a `Debug`, and errors are fixed text.

mod client_socket;

use std::fmt;
use std::time::Duration;

use chacha20poly1305::{AeadInOut as _, Key, KeyInit as _, XChaCha20Poly1305, XNonce};
use reqwest::Url;
use ring::agreement::{EphemeralPrivateKey, UnparsedPublicKey, X25519, agree_ephemeral};
use ring::digest::{Digest, SHA256, digest};
use ring::hkdf::{HKDF_SHA256, Salt};
use ring::rand::{SystemRandom, generate};
use ring::signature::{Ed25519KeyPair, KeyPair as _};

pub use client_socket::{ClientSocket, text_of};

use crate::auth::owner::{Answering, sign_in};
use crate::server_get_config;

/// `E2EE_HANDSHAKE_TIMEOUT`.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
/// `maxPayload` of Node's WebSocket server.
pub const MAX_FRAME_BYTES: usize = 100 << 20;

const QUERY_PARAM: &str = "e2ee";
const PROTOCOL_VERSION: u8 = 1;
const CLIENT_HELLO_TYPE: u8 = 0xc1;
const SERVER_HELLO_TYPE: u8 = 0xc2;
const TRANSCRIPT_PREFIX: &[u8] = b"m3code-e2ee-v1";
const CLIENT_TO_SERVER_INFO: &[u8] = b"m3code-e2ee-v1-c2s";
const SERVER_TO_CLIENT_INFO: &[u8] = b"m3code-e2ee-v1-s2c";
const KEY_LENGTH: usize = 32;
const HELLO_NONCE_LENGTH: usize = 32;

const RECORD_VERSION: u8 = 1;
const CLIENT_TO_SERVER: u8 = 1;
const SERVER_TO_CLIENT: u8 = 2;
/// The version and the counter, which stay readable.
const RECORD_HEADER_LENGTH: usize = 9;
const TAG_LENGTH: usize = 16;
const MAX_RECORD_COUNTER: u64 = u32::MAX as u64;

/// Why a socket ended. Every one of them is final.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum E2eeError {
    Closed,
    TimedOut,
    UnexpectedFrame,
    InvalidHello,
    /// The client's key is a point of small order.
    NoAgreement,
    ConfirmationNotEmpty,
    Plaintext,
    TooShort,
    UnknownVersion,
    Replayed,
    OutOfOrder,
    Decryption,
    RecordLimit,
    /// No random bytes, or a primitive that refused what it always takes.
    Internal,
}

impl fmt::Display for E2eeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Closed => "The client closed the E2EE socket.",
            Self::TimedOut => "The E2EE handshake timed out.",
            Self::UnexpectedFrame => "Unexpected frame during the E2EE handshake.",
            Self::InvalidHello => "The client sent an invalid E2EE handshake.",
            Self::NoAgreement => "The client sent an unusable E2EE key.",
            Self::ConfirmationNotEmpty => "The E2EE key confirmation record was not empty.",
            Self::Plaintext => "A plaintext frame arrived on an E2EE socket.",
            Self::TooShort => "E2EE record is too short.",
            Self::UnknownVersion => "Unknown E2EE record version.",
            Self::Replayed => "E2EE record replayed.",
            Self::OutOfOrder => "E2EE record arrived out of order.",
            Self::Decryption => "E2EE record decryption failed.",
            Self::RecordLimit => {
                "The E2EE session reached its record limit. Reconnect for fresh keys."
            }
            Self::Internal => "The E2EE handshake failed on this server.",
        })
    }
}

/// Whether Node reads `query` as asking for encryption: the first such parameter is `1`.
pub fn asked_for(query: &str) -> bool {
    let Ok(mut url) = Url::parse("http://localhost/") else {
        return false;
    };
    url.set_query(Some(query));
    url.query_pairs()
        .find(|(name, _)| name == QUERY_PARAM)
        .is_some_and(|(_, value)| value == "1")
}

/// The identity to encrypt a socket with here. `None` leaves an encrypted socket to Node: while it
/// signs clients in, and when the key or the environment's id cannot be read.
pub async fn identity_for(query: &str) -> Option<ServerIdentity> {
    if !asked_for(query) || !matches!(sign_in(), Answering::Ortresd(_)) {
        return None;
    }
    server_identity().await
}

pub async fn server_identity() -> Option<ServerIdentity> {
    let parts = server_get_config::parts().await?;
    let environment = parts.environment().await?;
    let seed = parts.identity_seed().await?;
    ServerIdentity::new(&seed, environment.get("environmentId")?.as_str()?)
}

pub struct ServerIdentity {
    key: Ed25519KeyPair,
    /// The environment's id behind its length.
    environment_id: Vec<u8>,
}

impl ServerIdentity {
    /// `None` for a seed that is not 32 bytes and an id too long for the transcript.
    pub fn new(seed: &[u8], environment_id: &str) -> Option<Self> {
        let length = u16::try_from(environment_id.len()).ok()?;
        Some(Self {
            key: Ed25519KeyPair::from_seed_unchecked(seed).ok()?,
            environment_id: [length.to_be_bytes().as_slice(), environment_id.as_bytes()].concat(),
        })
    }

    /// The signed answer to the client's hello. `private_key` and `nonce` belong to one socket.
    fn answer(
        &self,
        hello: &[u8],
        private_key: EphemeralPrivateKey,
        nonce: [u8; HELLO_NONCE_LENGTH],
    ) -> Result<(Vec<u8>, Answered), E2eeError> {
        // The key and the nonce, in the order the transcript has them too.
        let client = hello
            .strip_prefix(&[CLIENT_HELLO_TYPE, PROTOCOL_VERSION])
            .filter(|client| client.len() == KEY_LENGTH + HELLO_NONCE_LENGTH)
            .ok_or(E2eeError::InvalidHello)?;
        let (client_key, _) = client
            .split_first_chunk::<KEY_LENGTH>()
            .ok_or(E2eeError::InvalidHello)?;
        let public_key = private_key
            .compute_public_key()
            .map_err(|_| E2eeError::Internal)?;
        let public_key = public_key.as_ref();
        let identity = self.key.public_key().as_ref();
        let environment_id = self.environment_id.as_slice();
        let transcript = [
            TRANSCRIPT_PREFIX,
            environment_id,
            client,
            public_key,
            nonce.as_slice(),
            identity,
        ]
        .concat();
        let transcript = digest(&SHA256, &transcript);
        let signature = self.key.sign(transcript.as_ref());
        let answer = [
            [SERVER_HELLO_TYPE, PROTOCOL_VERSION].as_slice(),
            public_key,
            nonce.as_slice(),
            identity,
            signature.as_ref(),
            environment_id,
        ]
        .concat();
        let answered = Answered {
            private_key,
            client_key: *client_key,
            transcript,
        };
        Ok((answer, answered))
    }
}

/// A new key and nonce for the answer to one hello.
fn ephemeral() -> Result<(EphemeralPrivateKey, [u8; HELLO_NONCE_LENGTH]), E2eeError> {
    let random = SystemRandom::new();
    let private_key =
        EphemeralPrivateKey::generate(&X25519, &random).map_err(|_| E2eeError::Internal)?;
    let nonce = generate(&random).map_err(|_| E2eeError::Internal)?;
    Ok((private_key, nonce.expose()))
}

/// The answer is made; the keys are not yet.
struct Answered {
    private_key: EphemeralPrivateKey,
    client_key: [u8; KEY_LENGTH],
    transcript: Digest,
}

impl Answered {
    fn agree(self) -> Result<Unconfirmed, E2eeError> {
        let client_key = UnparsedPublicKey::new(&X25519, self.client_key);
        let channel = agree_ephemeral(self.private_key, &client_key, |shared_secret| {
            Channel::derive(shared_secret, self.transcript.as_ref())
        })
        .map_err(|_| E2eeError::NoAgreement)?;
        channel.map(Unconfirmed)
    }
}

/// Nothing is sent on it before the client has shown that it has the same keys.
struct Unconfirmed(Channel);

impl Unconfirmed {
    /// The client's first record has to be empty.
    fn confirm(self, record: &[u8]) -> Result<Channel, E2eeError> {
        let Self(mut channel) = self;
        if channel.open(record)?.is_empty() {
            Ok(channel)
        } else {
            Err(E2eeError::ConfirmationNotEmpty)
        }
    }
}

/// The keys of one socket. Not `Clone`: a second one would use the same nonces again.
struct Channel {
    send_key: XChaCha20Poly1305,
    receive_key: XChaCha20Poly1305,
    send_counter: u64,
    receive_counter: u64,
}

fn nonce_of(counter: u64) -> XNonce {
    let mut nonce = [0; 24];
    nonce[16..].copy_from_slice(&counter.to_be_bytes());
    XNonce::from(nonce)
}

fn associated_data(direction: u8, counter: u64) -> [u8; 10] {
    let mut data = [RECORD_VERSION; 10];
    data[1] = direction;
    data[2..].copy_from_slice(&counter.to_be_bytes());
    data
}

impl Channel {
    fn derive(shared_secret: &[u8], transcript: &[u8]) -> Result<Self, E2eeError> {
        let secret = Salt::new(HKDF_SHA256, transcript).extract(shared_secret);
        let key = |info: &[u8]| -> Result<XChaCha20Poly1305, E2eeError> {
            let mut key = [0; KEY_LENGTH];
            secret
                .expand(&[info], HKDF_SHA256)
                .and_then(|output| output.fill(&mut key))
                .map_err(|_| E2eeError::Internal)?;
            Ok(XChaCha20Poly1305::new(&Key::from(key)))
        };
        Ok(Self {
            send_key: key(SERVER_TO_CLIENT_INFO)?,
            receive_key: key(CLIENT_TO_SERVER_INFO)?,
            send_counter: 0,
            receive_counter: 0,
        })
    }

    fn seal(&mut self, plaintext: &[u8]) -> Result<Vec<u8>, E2eeError> {
        let counter = self.send_counter;
        if counter >= MAX_RECORD_COUNTER {
            return Err(E2eeError::RecordLimit);
        }
        // Taken before anything can fail, so that no other plaintext gets this nonce.
        self.send_counter += 1;
        let mut record = Vec::with_capacity(RECORD_HEADER_LENGTH + plaintext.len() + TAG_LENGTH);
        record.push(RECORD_VERSION);
        record.extend_from_slice(&counter.to_be_bytes());
        record.extend_from_slice(plaintext);
        let tag = self
            .send_key
            .encrypt_inout_detached(
                &nonce_of(counter),
                &associated_data(SERVER_TO_CLIENT, counter),
                (&mut record[RECORD_HEADER_LENGTH..]).into(),
            )
            .map_err(|_| E2eeError::Internal)?;
        record.extend_from_slice(tag.as_slice());
        Ok(record)
    }

    /// After an error the socket has to end.
    fn open(&mut self, record: &[u8]) -> Result<Vec<u8>, E2eeError> {
        let (header, sealed) = record
            .split_first_chunk::<RECORD_HEADER_LENGTH>()
            .filter(|(_, sealed)| sealed.len() >= TAG_LENGTH)
            .ok_or(E2eeError::TooShort)?;
        let [version, counter @ ..] = *header;
        if version != RECORD_VERSION {
            return Err(E2eeError::UnknownVersion);
        }
        let counter = u64::from_be_bytes(counter);
        if counter < self.receive_counter {
            return Err(E2eeError::Replayed);
        }
        if counter > self.receive_counter {
            return Err(E2eeError::OutOfOrder);
        }
        let mut plaintext = sealed.to_vec();
        self.receive_key
            .decrypt_in_place(
                &nonce_of(counter),
                &associated_data(CLIENT_TO_SERVER, counter),
                &mut plaintext,
            )
            .map_err(|_| E2eeError::Decryption)?;
        self.receive_counter += 1;
        Ok(plaintext)
    }
}
