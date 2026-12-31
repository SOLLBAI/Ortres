//! Web-app theme tokens and the GPUI Kit adapter (#4144).

mod project_icons;
pub mod terminal;
mod tokens;
pub mod usage;
pub mod wordmark;

pub use project_icons::project_icon;
pub use tokens::*;

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "tests.rs"]
mod tests;
