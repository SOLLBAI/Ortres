//! What the list and the page of one issue both know (`packages/contracts/src/issue.ts`).

use gpui_kit::assets::IconName as AssetIcon;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::screens::pull_requests::detail::model::{Actor, Label, host_label};
use crate::screens::pull_requests::list::parts::with_query;
use crate::theme::Theme;

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct State {
    pub category: String,
    pub name: String,
    pub close_reason: Option<String>,
}

impl State {
    /// Green and violet mean what they mean on a pull request; work that stopped is grey.
    pub fn look(&self, theme: &Theme) -> (AssetIcon, gpui_kit::Hsla) {
        let colors = &theme.colors;
        if self.category == "open" {
            (AssetIcon::CircleDot, colors.success_foreground)
        } else if self
            .close_reason
            .as_deref()
            .is_some_and(|it| it != "completed")
        {
            (AssetIcon::CircleSlash, colors.muted_foreground)
        } else {
            (AssetIcon::CircleCheck, colors.guest)
        }
    }
}

/// Addresses one issue; `project_id` names the project whose credentials read it.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct IssueRef {
    pub project_id: String,
    pub tracker: String,
    pub host: Option<String>,
    pub scope: String,
    pub key: String,
}

impl IssueRef {
    pub fn with(&self, extra: Value) -> Value {
        let mut payload = json!({
            "projectId": self.project_id,
            "tracker": self.tracker,
            "scope": self.scope,
            "key": self.key,
        });
        if let Some(host) = &self.host {
            payload["host"] = json!(host);
        }
        if let Value::Object(extra) = extra {
            for (key, value) in extra {
                payload[key] = value;
            }
        }
        payload
    }

    pub fn route(&self) -> String {
        let mut pairs = vec![
            ("selectedProjectId", self.project_id.as_str()),
            ("tracker", &self.tracker),
            ("scope", &self.scope),
            ("key", &self.key),
        ];
        if let Some(host) = &self.host {
            pairs.push(("selectedHost", host));
        }
        with_query("/issues", &pairs)
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Issue {
    pub tracker: String,
    pub host: String,
    pub scope: String,
    pub key: String,
    pub display_key: String,
    pub title: String,
    pub author: Option<Actor>,
    pub state: State,
    pub updated_at: String,
    pub assignees: Vec<Actor>,
    pub labels: Vec<Label>,
    pub comment_count: u64,
    pub project_id: String,
}

impl Issue {
    pub fn reference(&self) -> IssueRef {
        IssueRef {
            project_id: self.project_id.clone(),
            tracker: self.tracker.clone(),
            host: Some(self.host.clone()),
            scope: self.scope.clone(),
            key: self.key.clone(),
        }
    }
}

/// A git host's tracker has the host's name; any other its own.
pub fn tracker_name(tracker: &str) -> String {
    match tracker {
        "linear" => "Linear".to_owned(),
        "vikunja" => "Vikunja".to_owned(),
        other => host_label(other).unwrap_or(other).to_owned(),
    }
}
