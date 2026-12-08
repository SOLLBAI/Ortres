//! m3-agent-host: a native multi-session ACP agent for M3 Code (#491).
//!
//! One process serves many ACP sessions over a single stdio connection. Each
//! session is a tokio task; LLM traffic shares one HTTP/2 client; history is
//! persisted in SQLite; shell commands run under a global semaphore inside a
//! memory-capped Job Object (Windows) or process group with rlimits (Unix).

pub mod agent;
pub mod coalesce;
pub mod config;
pub mod governor;
pub mod llm;
pub mod mcp;
pub mod session;
pub mod store;
pub mod tools;
