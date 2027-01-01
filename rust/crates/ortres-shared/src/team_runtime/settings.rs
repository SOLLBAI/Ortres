//! A team's settings with their defaults (`managerPackage.ts`).

use super::state::{BackupModel, Group, State, number};
use crate::team_reach::{Link, longest_path};

const HANDOFF_LIMIT: u64 = 6;
const RETRY_STOPPED: u64 = 1;

fn seconds(value: Option<f64>, default: f64) -> f64 {
    value
        .filter(|seconds| seconds.is_finite() && *seconds >= 0.0)
        .unwrap_or(default)
}

fn whole(value: Option<f64>, least: f64, default: u64) -> u64 {
    value
        .filter(|value| value.fract() == 0.0 && *value >= least)
        .map_or(default, |value| value as u64)
}

impl Group {
    pub fn reply_delay_seconds(&self) -> f64 {
        seconds(number(&self.reply_delay_seconds), 0.0)
    }

    pub fn manager_wake_delay_seconds(&self) -> f64 {
        seconds(number(&self.manager_wake_delay_seconds), 0.0)
    }

    pub fn handoff_limit(&self) -> u64 {
        whole(number(&self.handoff_limit), 1.0, HANDOFF_LIMIT)
    }

    pub fn takes_over_stopped(&self) -> bool {
        self.take_over_stopped.unwrap_or(true)
    }

    pub fn manager_involvement(&self) -> &str {
        match self.manager_involvement.as_deref() {
            Some(given @ ("low" | "high")) => given,
            _ => "balanced",
        }
    }

    pub fn members_get_worktrees(&self) -> bool {
        self.member_worktrees.unwrap_or(false)
    }

    pub fn new_session_per_task(&self) -> bool {
        self.new_session_per_task.unwrap_or(false)
    }

    pub fn retry_stopped(&self) -> u64 {
        whole(number(&self.retry_stopped), 0.0, RETRY_STOPPED)
    }

    pub fn backup_models(&self) -> &[BackupModel] {
        self.backup_models.as_deref().unwrap_or_default()
    }

    /// "Decide and report": the user does not want to be asked while the team can go on itself.
    pub fn decides_alone(&self) -> bool {
        self.decide_policy() == "decide"
    }

    pub fn decide_policy(&self) -> &str {
        self.decide_policy.as_deref().unwrap_or("balanced")
    }
}

impl State {
    /// The links between the members of a team.
    pub fn links(&self, group_id: &str) -> Vec<Link<'_>> {
        let inside = |id: &str| {
            self.agent(id)
                .is_some_and(|agent| agent.group_id.as_deref() == Some(group_id))
        };
        self.edges
            .iter()
            .filter(|edge| inside(&edge.source) && inside(&edge.target))
            .map(|edge| Link {
                source: &edge.source,
                target: &edge.target,
                kind: &edge.kind,
            })
            .collect()
    }

    /// How often work may change hands: the team's setting, or its longest path when that is more,
    /// so that the setting never ends a workflow halfway.
    pub fn handoff_limit(&self, group: &Group) -> u64 {
        group
            .handoff_limit()
            .max(longest_path(&self.links(&group.id)))
    }
}
