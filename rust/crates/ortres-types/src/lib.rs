//! Rust types for the RPC payloads, successes and errors, generated from
//! `rust/schema` by `ortres-typegen`. Every struct keeps unknown keys in `extra`,
//! so reading a value and writing it back never drops data.

#[allow(clippy::all, clippy::pedantic, missing_docs)]
mod methods;
#[allow(clippy::all, clippy::pedantic, missing_docs)]
pub mod filesystem;
#[allow(clippy::all, clippy::pedantic, missing_docs)]
pub mod orchestration;
#[allow(clippy::all, clippy::pedantic, missing_docs)]
pub mod peer_links;
#[allow(clippy::all, clippy::pedantic, missing_docs)]
pub mod preview;
#[allow(clippy::all, clippy::pedantic, missing_docs)]
pub mod projects;
#[allow(clippy::all, clippy::pedantic, missing_docs)]
pub mod pull_requests;
#[allow(clippy::all, clippy::pedantic, missing_docs)]
pub mod server;
#[allow(clippy::all, clippy::pedantic, missing_docs)]
pub mod vcs;

pub use methods::{METHODS, SKIPPED, roundtrip};

/// The three values a method's schema describes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Payload,
    /// For a stream method, one item of the stream.
    Success,
    Error,
}

fn roundtrip_as<T>(value: &serde_json::Value) -> Result<serde_json::Value, serde_json::Error>
where
    T: serde::de::DeserializeOwned + serde::Serialize,
{
    serde_json::to_value(serde_json::from_value::<T>(value.clone())?)
}

/// Reads a present key as `Some`, for fields where a missing key and `null` differ.
pub(crate) fn deserialize_some<'de, T, D>(deserializer: D) -> Result<Option<T>, D::Error>
where
    T: serde::Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    T::deserialize(deserializer).map(Some)
}
