use std::sync::LazyLock;

pub mod milestone_events;
pub mod milestone_hub;
pub mod orchestration_milestones;

/// The one hub of a server without Node, which its threads and workflows publish to.
pub static HUB: LazyLock<milestone_hub::MilestoneHub> = LazyLock::new(milestone_hub::layer);
