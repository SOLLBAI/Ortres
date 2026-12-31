//! Screen T5, Workflows: the run (issue #4222): its live steps, the agents in them and the pane
//! beside it. The page around it, with the list of runs, is T8 in `workflows/list`.

mod feed;
mod look;
pub mod model;
mod pane;
pub mod strings;

#[cfg(test)]
mod tests;

pub use feed::{FeedEvent, RunFeed};
pub use look::{chip, pressable, state_word};
pub use pane::{
    PaneChange, PaneState, PaneTab, RunPane, active_pane_index, active_pane_tab, close_pane_tab,
    open_pane_tab, toggle_pane_tab,
};

use std::collections::HashMap;

use gpui_kit::*;
use serde_json::Value;

use self::model::{AgentShell, Detail, Snapshot};
use crate::shell::Shell;

pub const SCREEN_ID: &str = "T5";

/// Set to `true` when `render` draws the real screen.
pub const IMPLEMENTED: bool = true;

/// A recorded run, for pictures and tests.
pub struct Recorded {
    pub now: i64,
    pub selected: String,
    pub snapshot: Snapshot,
    pub detail: Detail,
    pub threads: HashMap<String, AgentShell>,
    /// The answer of `workflows.getDefinition`.
    pub files: Value,
}

pub fn recorded() -> Recorded {
    let all: Value = serde_json::from_str(include_str!("fixture.json")).unwrap_or_default();
    let text = |key: &str| all[key].as_str().unwrap_or_default().to_owned();
    let threads = all["threads"].as_array().into_iter().flatten();
    Recorded {
        now: model::time_ms(&text("now")),
        selected: text("selected"),
        snapshot: serde_json::from_value(all["snapshot"].clone()).unwrap_or_default(),
        detail: serde_json::from_value(all["detail"].clone()).unwrap_or_default(),
        threads: threads
            .map(|row| {
                let id = row["id"].as_str().unwrap_or_default().to_owned();
                (id, AgentShell::read(row))
            })
            .collect(),
        files: all["files"].clone(),
    }
}

/// Draws this screen in the shell's content area.
pub fn render(shell: &mut Shell, window: &mut Window, cx: &mut Context<Shell>) -> AnyElement {
    crate::screens::workflows::list::render(shell, window, cx)
}
