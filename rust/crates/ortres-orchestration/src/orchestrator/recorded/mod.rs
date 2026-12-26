#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! Sends the commands of `rust/fixtures/golden/orchestrator` to an orchestrator, and compares the
//! whole database with Node's after each one.

pub mod counted_ids;
mod fixture;
mod replay;
mod tables;
mod tests;

pub use fixture::Sequence;
pub use replay::{Outcome, Service, Waits, replay, sequences};
