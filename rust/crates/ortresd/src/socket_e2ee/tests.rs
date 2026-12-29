//! Repeats what the real client and server did (`rust/fixtures/golden/socket_e2ee`).

use std::collections::VecDeque;
use std::convert::Infallible;
use std::path::Path;
use std::pin::Pin;
use std::sync::LazyLock;
use std::task::{Context, Poll};

use pretty_assertions::assert_eq;
use ring::agreement::X25519;
#[allow(deprecated)] // Only it can give ring a chosen private key.
use ring::test::rand::FixedSliceRandom;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use tokio::time::Instant;

use super::*;
use crate::socket_e2ee::{MAX_RECORD_COUNTER, RECORD_HEADER_LENGTH, asked_for};

static GOLDEN: LazyLock<Value> = LazyLock::new(|| {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/golden/socket_e2ee/node.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
});

fn golden_bytes(value: &Value) -> Vec<u8> {
    hex::decode(value.as_str().unwrap()).unwrap()
}

fn identity(environment_id: &str) -> ServerIdentity {
    ServerIdentity::new(&golden_bytes(&GOLDEN["identity"]["seed"]), environment_id).unwrap()
}

#[allow(deprecated)]
fn golden_ephemeral() -> Result<Ephemeral, E2eeError> {
    let bytes = golden_bytes(&GOLDEN["serverPrivateKey"]);
    let key = EphemeralPrivateKey::generate(&X25519, &FixedSliceRandom { bytes: &bytes }).unwrap();
    let nonce = golden_bytes(&GOLDEN["serverNonce"]).try_into().unwrap();
    Ok((key, nonce))
}

/// A client whose frames are known before.
#[derive(Default)]
struct Scripted {
    incoming: VecDeque<Message>,
    /// Says nothing after its frames, instead of closing.
    silent: bool,
    written: Vec<Message>,
}

impl Stream for Scripted {
    type Item = Result<Message, Infallible>;

    fn poll_next(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        match self.incoming.pop_front() {
            Some(message) => Poll::Ready(Some(Ok(message))),
            None if self.silent => Poll::Pending,
            None => Poll::Ready(None),
        }
    }
}

impl Sink<Message> for Scripted {
    type Error = Infallible;

    fn poll_ready(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        Poll::Ready(Ok(()))
    }

    fn start_send(mut self: Pin<&mut Self>, message: Message) -> Result<(), Infallible> {
        self.written.push(message);
        Ok(())
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        Poll::Ready(Ok(()))
    }

    fn poll_close(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        Poll::Ready(Ok(()))
    }
}

fn frames_of(recorded: &Value) -> VecDeque<Message> {
    let frame = |frame: &Value| match frame["text"].as_str() {
        Some(text) => Message::Text(text.into()),
        None => Message::Binary(golden_bytes(&frame["binary"]).into()),
    };
    recorded.as_array().unwrap().iter().map(frame).collect()
}

fn recorded_of(frames: &[Message]) -> Value {
    frames
        .iter()
        .map(|frame| match frame {
            Message::Text(text) => json!({ "text": text.as_str() }),
            Message::Binary(bytes) => json!({ "binary": hex::encode(bytes) }),
            other => panic!("wrote {other:?}"),
        })
        .collect()
}

/// `serve` of the recorder: the same fields it writes.
async fn serve(environment_id: &str, frames: &Value, answers: &Value) -> Value {
    let mut socket = Scripted {
        incoming: frames_of(frames),
        ..Scripted::default()
    };
    let shaken = handshake(&mut socket, &identity(environment_id), golden_ephemeral).await;
    let mut received = Vec::new();
    let (socket, end) = match shaken {
        Err(error) => {
            let end = match error {
                E2eeError::Closed => "the client closed".to_owned(),
                E2eeError::Decryption => "DecryptionFailed".to_owned(),
                E2eeError::NoAgreement => "defect".to_owned(),
                error => error.to_string(),
            };
            (socket, end)
        }
        Ok(channel) => {
            let mut client = ClientSocket {
                socket,
                channel: Some(channel),
                failure: None,
                violation: None,
            };
            for answer in answers.as_array().unwrap() {
                let answer = Message::Text(answer.as_str().unwrap().into());
                client.send(answer).await.unwrap();
            }
            while let Some(message) = client.recv().await {
                let Message::Text(text) = message else {
                    panic!("read {message:?}");
                };
                received.push(text.as_str().to_owned());
            }
            let end = client
                .failure
                .map_or("the client closed".to_owned(), |error| error.to_string());
            (client.socket, end)
        }
    };
    json!({ "written": recorded_of(&socket.written), "received": received, "end": end })
}

#[tokio::test]
async fn whole_sessions_are_nodes_byte_for_byte() {
    let sessions = GOLDEN["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 4);
    for session in sessions {
        let id = session["environmentId"].as_str().unwrap();
        let served = serve(id, &session["frames"], &session["answers"]).await;
        for field in ["written", "received", "end"] {
            assert_eq!(served[field], session[field], "{field} for {id}");
        }
    }
}

#[tokio::test]
async fn every_refusal_is_nodes() {
    let cases = GOLDEN["cases"].as_array().unwrap();
    assert!(cases.len() > 50);
    let id = GOLDEN["environmentId"].as_str().unwrap();
    for case in cases {
        let served = serve(id, &case["frames"], &json!(["answer"])).await;
        for field in ["written", "received", "end"] {
            assert_eq!(served[field], case[field], "{field} of {}", case["name"]);
        }
    }
}

#[test]
fn an_environment_id_has_to_fit_its_length() {
    let long = &GOLDEN["longId"];
    let (key, nonce) = golden_ephemeral().unwrap();
    let hello = golden_bytes(&long["hello"]);
    let longest = identity(&"e".repeat(0xffff));
    let Ok((answer, _)) = longest.answer(&hello, key, nonce) else {
        panic!("no answer");
    };
    assert_eq!(
        hex::encode(Sha256::digest(&answer)),
        long["longest"]["sha256"].as_str().unwrap()
    );
    let seed = golden_bytes(&GOLDEN["identity"]["seed"]);
    assert!(ServerIdentity::new(&seed, &"e".repeat(0x1_0000)).is_none());
    assert!(ServerIdentity::new(&seed[1..], "e").is_none());
}

/// A channel both ways, from the first recorded session.
async fn open_socket(rest: Vec<Message>) -> ClientSocket<Scripted> {
    let mut frames = frames_of(&GOLDEN["sessions"][0]["frames"]);
    let mut socket = Scripted {
        incoming: frames.drain(..2).chain(rest).collect(),
        ..Scripted::default()
    };
    let id = identity(GOLDEN["environmentId"].as_str().unwrap());
    let channel = match handshake(&mut socket, &id, golden_ephemeral).await {
        Ok(channel) => channel,
        Err(error) => panic!("{error}"),
    };
    socket.written.clear();
    ClientSocket {
        socket,
        channel: Some(channel),
        failure: None,
        violation: None,
    }
}

#[tokio::test]
async fn no_counter_is_used_twice_and_the_last_one_ends_the_socket() {
    let mut client = open_socket(Vec::new()).await;
    for _ in 0..2 {
        client.send(Message::Text("same".into())).await.unwrap();
    }
    client.channel.as_mut().unwrap().send_counter = MAX_RECORD_COUNTER - 1;
    client.send(Message::Text("last".into())).await.unwrap();
    for _ in 0..2 {
        let refused = client.send(Message::Text("more".into())).await;
        assert_eq!(refused, Err(E2eeError::RecordLimit));
    }
    let records: Vec<_> = client
        .socket
        .written
        .iter()
        .map(|message| message.clone().into_data())
        .collect();
    let counters: Vec<_> = records
        .iter()
        .map(|record| u64::from_be_bytes(record[1..RECORD_HEADER_LENGTH].try_into().unwrap()))
        .collect();
    assert_eq!(counters, [0, 1, MAX_RECORD_COUNTER - 1]);
    assert_ne!(
        records[0][RECORD_HEADER_LENGTH..],
        records[1][RECORD_HEADER_LENGTH..]
    );
    assert!(client.recv().await.is_none());
}

#[tokio::test]
async fn a_refused_record_closes_with_nodes_code() {
    let mut client = open_socket(vec![Message::Text("plain".into())]).await;
    assert!(client.recv().await.is_none());
    assert_eq!(client.failure, Some(E2eeError::Plaintext));
    refuse(&mut client.socket, E2eeError::Plaintext).await;
    let [Message::Close(Some(frame))] = client.socket.written.as_slice() else {
        panic!("wrote {:?}", client.socket.written);
    };
    assert_eq!((frame.code, frame.reason.as_str()), (1011, ""));
}

#[tokio::test]
async fn control_frames_pass_beside_the_records() {
    let ping = Message::Ping(vec![1].into());
    let mut client = open_socket(vec![ping.clone()]).await;
    assert_eq!(client.recv().await, Some(ping.clone()));
    client.send(ping.clone()).await.unwrap();
    assert_eq!(client.socket.written, [ping]);
}

#[tokio::test(start_paused = true)]
async fn a_silent_client_is_given_fifteen_seconds() {
    let hello = frames_of(&GOLDEN["sessions"][0]["frames"]).pop_front();
    for incoming in [None, hello] {
        let mut socket = Scripted {
            incoming: incoming.into_iter().collect(),
            silent: true,
            ..Scripted::default()
        };
        let started = Instant::now();
        let shaken = handshake(&mut socket, &identity("e"), golden_ephemeral).await;
        assert_eq!(shaken.err(), Some(E2eeError::TimedOut));
        assert_eq!(started.elapsed().as_secs(), 15);
    }
}

#[test]
fn every_socket_gets_its_own_key_and_nonce() {
    let (first, second) = (ephemeral().unwrap(), ephemeral().unwrap());
    let public = |key: &EphemeralPrivateKey| key.compute_public_key().unwrap().as_ref().to_vec();
    assert_ne!(public(&first.0), public(&second.0));
    assert_ne!(first.1, second.1);
}

#[test]
fn a_query_asks_for_encryption_as_node_reads_it() {
    for query in [
        "e2ee=1",
        "a=b&e2ee=1",
        "e2ee=1&e2ee=0",
        "%652ee=1",
        "e2ee=%31",
    ] {
        assert!(asked_for(query), "{query}");
    }
    for query in [
        "",
        "e2ee",
        "e2ee=",
        "e2ee=0",
        "e2ee=true",
        "e2ee=0&e2ee=1",
        "E2EE=1",
    ] {
        assert!(!asked_for(query), "{query}");
    }
}
