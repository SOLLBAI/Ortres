//! Rust types for the RPC payloads, successes and errors, generated from
//! `rust/schema` by `ortres-typegen`. Every struct keeps unknown keys in `extra`,
//! so reading a value and writing it back never drops data.

#[cfg(feature = "filesystem")]
#[allow(clippy::all, clippy::pedantic, missing_docs)]
pub mod filesystem;
#[cfg(feature = "all")]
#[allow(clippy::all, clippy::pedantic, missing_docs)]
mod methods;
#[cfg(feature = "orchestration")]
#[allow(clippy::all, clippy::pedantic, missing_docs)]
pub mod orchestration;
#[cfg(feature = "peer-links")]
#[allow(clippy::all, clippy::pedantic, missing_docs)]
pub mod peer_links;
#[cfg(feature = "preview")]
#[allow(clippy::all, clippy::pedantic, missing_docs)]
pub mod preview;
#[cfg(feature = "projects")]
#[allow(clippy::all, clippy::pedantic, missing_docs)]
pub mod projects;
#[cfg(feature = "pull-requests")]
#[allow(clippy::all, clippy::pedantic, missing_docs)]
pub mod pull_requests;
#[cfg(feature = "server")]
#[allow(clippy::all, clippy::pedantic, missing_docs)]
pub mod server;
#[cfg(feature = "vcs")]
#[allow(clippy::all, clippy::pedantic, missing_docs)]
pub mod vcs;

#[cfg(feature = "all")]
pub use methods::{METHODS, SKIPPED, roundtrip};

/// The three values a method's schema describes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Payload,
    /// For a stream method, one item of the stream.
    Success,
    Error,
}

#[cfg(feature = "all")]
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
