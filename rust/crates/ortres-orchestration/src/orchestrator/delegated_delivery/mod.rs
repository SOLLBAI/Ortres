//! Waking a parent with the results of its delegated tasks.

pub(crate) mod accept;
pub(crate) mod cohort;
mod completion_delivery_resolution;
mod finalize;
mod notification_accepted;
mod offer;
mod offer_child_tasks;
pub(crate) mod plan;
pub(crate) mod records;
mod wake_policy;
