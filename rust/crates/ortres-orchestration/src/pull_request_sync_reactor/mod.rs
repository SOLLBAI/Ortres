//! Ports `orchestration-v2/PullRequestSyncReactor.ts`: keeps the snapshots of linked pull requests
//! as their hosts have them, and links what an agent opens from a shell.

#![allow(dead_code)]

mod inputs;
pub(crate) mod support;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
pub(crate) mod test_hosts;

pub use inputs::*;

const SLOW_SYNC_INTERVAL_MS: i64 = 15 * 60 * 1_000;
/// Every server polls every open linked pull request, and most of them sit untouched for days.
/// One nobody has updated for `QUIET_AFTER_MS` is read on the quiet cadence instead of each sweep;
/// requested refreshes, watches and a host CLI's merge command still read it at once.
pub const QUIET_AFTER_MS: i64 = 30 * 60 * 1_000;
pub const QUIET_SYNC_INTERVAL_MS: i64 = 5 * 60 * 1_000;
