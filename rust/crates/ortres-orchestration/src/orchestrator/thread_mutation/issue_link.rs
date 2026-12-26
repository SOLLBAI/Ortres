use ortres_shared::js_text::js_trim;

use super::shared::UpdatedThread;
use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `thread.issue.link` of `dispatchThreadMutation`.
    pub(super) async fn thread_issue_link(
        &self,
        command: &Value,
        thread: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched {
        let now = self.now();
        let mut links = list(thread, "issues").to_vec();
        let mut updated = thread.clone();
        if !links
            .iter()
            .any(|link| thread_issue_keys_equal(link, command))
        {
            let trimmed = |key: &str| js_trim(required(command, key)).to_owned();
            links.push(json!({
                "tracker": command["tracker"],
                "host": trimmed("host").to_lowercase(),
                "scope": trimmed("scope"),
                "key": trimmed("key"),
                "projectId": command["projectId"],
                "url": command["url"],
                "displayKey": command["displayKey"],
                "title": command["title"],
                "source": command["source"],
                "linkedAt": now,
            }));
            updated = spread(thread, json!({"issues": links, "updatedAt": now}));
        }
        self.emit_updated_thread(
            command,
            &UpdatedThread {
                event_type: "thread.issue-synced",
                thread,
                updated: &updated,
                now: &now,
            },
            events,
            effects,
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests;
