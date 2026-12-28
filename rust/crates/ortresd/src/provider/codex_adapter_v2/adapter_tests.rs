#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! `CodexAdapterV2.test.ts`. The line above each test is the one in that file; its `it.each` rows
//! are loops here.

mod approval_tests;
mod background_tests;
pub mod create_tests;
mod failure_tests;
mod goal_tests;
pub mod harness;
mod history_tests;
mod item_tests;
mod mcp_tests;
mod orchestrator_host;
mod orchestrator_tests;
mod params_tests;
mod session_tests;
mod steer_tests;
mod stop_tests;
mod subagent_tests;
mod thread_tests;
mod turn_tests;
