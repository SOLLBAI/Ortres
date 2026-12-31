//! What a member may do without asking (`executionMode.ts`).

use serde_json::{Value, json};

use super::document::{flag, some_text, text};
use super::edits::{update_agent, update_group};

/// `resolveExecutionMode`: a member that follows the team takes the team's level.
pub fn resolve_mode<'a>(agent: &'a Value, group: Option<&'a Value>) -> &'a str {
    group
        .filter(|_| flag(agent, "followsTeamAccess"))
        .and_then(|group| some_text(group, "defaultExecutionMode"))
        .or_else(|| some_text(agent, "executionMode"))
        .unwrap_or("supervised")
}

/// `teamAccessState`: the level that every member runs with, or `None` while they differ.
pub fn team_mode<'a>(group: &'a Value, members: &[&'a Value]) -> Option<&'a str> {
    let mut modes = members
        .iter()
        .map(|member| resolve_mode(member, Some(group)));
    let Some(first) = modes.next() else {
        return Some(some_text(group, "defaultExecutionMode").unwrap_or("supervised"));
    };
    modes.all(|mode| mode == first).then_some(first)
}

/// `teamAccessControl`: every member follows the team from now on, so later ones match.
pub fn set_team_mode(doc: &mut Value, team: &str, mode: &str) {
    update_group(doc, team, &json!({ "defaultExecutionMode": mode }));
    let members: Vec<String> = super::document::members(doc, team)
        .into_iter()
        .map(|member| text(member, "id").to_owned())
        .collect();
    for member in members {
        let patch = json!({ "executionMode": mode, "followsTeamAccess": true });
        update_agent(doc, &member, &patch);
    }
}

/// `runtimeModeForExecutionMode`
pub fn runtime_mode(mode: &str) -> &'static str {
    match mode {
        "manual" => "approval-required",
        "autonomous" => "full-access",
        _ => "auto-accept-edits",
    }
}

/// `runtimeModeConfig`, the line under the name of a mode.
pub fn mode_detail(mode: &str) -> &'static str {
    match mode {
        "manual" => "Ask before commands and file changes.",
        "autonomous" => "Allow commands and edits without prompts.",
        _ => "Auto-approve edits, ask before other actions.",
    }
}

/// The levels an organization can set as the highest, the narrowest first.
const LEVELS: [(&str, &str); 4] = [
    ("approval-required", "Supervised"),
    ("auto-accept-edits", "Auto-accept edits"),
    ("auto", "Auto"),
    ("full-access", "Full access"),
];

/// `runtimeModeDenial`: why the server's organization does not allow a mode.
pub fn mode_denial(config: Option<&Value>, mode: &str) -> Option<String> {
    let policy = config?.get("managedPolicy")?;
    let most = policy.get("limits")?.get("maxRuntimeMode")?.as_str()?;
    let place = |mode: &str| LEVELS.iter().position(|(level, _)| *level == mode);
    let most = place(most)?;
    (place(runtime_mode(mode))? > most).then(|| {
        let organization = text(policy, "organization");
        format!("{organization} limits threads to {}.", LEVELS[most].1)
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use core::prelude::v1::test;

    use super::super::document;
    use super::*;
    use crate::screens::agents::recorded;

    #[test]
    fn a_team_has_one_level_only_while_its_members_agree() {
        let mut doc = recorded()["workspace"].clone();
        let shown = |doc: &Value| {
            let group = document::group(doc, "team-shop").unwrap();
            team_mode(group, &document::members(doc, "team-shop")).map(str::to_owned)
        };
        set_team_mode(&mut doc, "team-shop", "manual");
        assert_eq!(shown(&doc).as_deref(), Some("manual"));
        let own = json!({ "executionMode": "autonomous", "followsTeamAccess": false });
        update_agent(&mut doc, "leo", &own);
        assert_eq!(shown(&doc), None);
    }

    #[test]
    fn an_organization_can_limit_the_access() {
        let config = json!({ "managedPolicy": {
            "organization": "Example Corp", "limits": { "maxRuntimeMode": "auto" },
        } });
        assert_eq!(mode_denial(Some(&config), "supervised"), None);
        assert_eq!(
            mode_denial(Some(&config), "autonomous").unwrap(),
            "Example Corp limits threads to Auto."
        );
        assert_eq!(mode_denial(Some(&json!({})), "autonomous"), None);
    }
}
