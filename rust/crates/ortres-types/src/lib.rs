//! Rust types for the RPC payloads, successes and errors, generated from
//! `rust/schema` by `ortres-typegen`. Every struct keeps unknown keys in `extra`,
//! so reading a value and writing it back never drops data.

#[allow(clippy::all, clippy::pedantic, missing_docs)]
mod methods;
#[allow(clippy::all, clippy::pedantic, missing_docs)]
pub mod projects;
#[allow(clippy::all, clippy::pedantic, missing_docs)]
pub mod server;

pub use methods::METHODS;

/// Reads a present key as `Some`, for fields where a missing key and `null` differ.
pub(crate) fn deserialize_some<'de, T, D>(deserializer: D) -> Result<Option<T>, D::Error>
where
    T: serde::Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    T::deserialize(deserializer).map(Some)
}
