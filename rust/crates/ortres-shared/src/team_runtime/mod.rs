//! The rules that run agent teams: which member's turn starts next, what its session is told, and
//! what its answer changes. No interface, clock or network: state and events in, new state and a
//! list of effects out.

pub mod batching;
pub mod deletion;
pub mod inbox;
pub mod lock;
pub mod mentions;
pub mod prompts;
pub mod recovery;
pub mod requests;
pub mod runtime;
pub mod saving;
pub mod session;
pub mod sessions;
pub mod settings;
pub mod settle;
pub mod simulated;
pub mod stamp;
pub mod state;
pub mod sync;
pub mod taking_back;
pub mod task_cards;
pub mod task_queue;
pub mod text;
pub mod turn;
pub mod user_rules;
pub mod words;
pub mod workflow;

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod web_calls;
