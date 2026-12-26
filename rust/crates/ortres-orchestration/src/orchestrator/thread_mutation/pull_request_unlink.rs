use super::shared::{NamedLink, UpdatedThread};
use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `thread.pull-request.unlink` of `dispatchThreadMutation`.
    pub(super) async fn thread_pull_request_unlink(
        &self,
        command: &Value,
        thread: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched {
        let now = self.now();
        let NamedLink {
            key,
            mut links,
            existing,
        } = self.named_pull_request_link(command, thread);
        let Some(at) = existing else {
            let updated = thread.clone();
            self.emit_updated_thread(
                command,
                &UpdatedThread {
                    event_type: "thread.pull-request-synced",
                    thread,
                    updated: &updated,
                    now: &now,
                },
                events,
                effects,
            );
            return Ok(());
        };
        let belongs_to_stack = text(&links[at], "source") == Some("stack")
            || !links[at]["stack"].is_null()
            || links.iter().any(|link| {
                let lower = |name: &str| text(link, name).map(str::to_lowercase);
                lower("host").as_deref() == text(&key, "host")
                    && lower("repository").as_deref() == text(&key, "repository")
                    && list(&link["stack"], "layers")
                        .iter()
                        .any(|layer| layer["number"] == key["number"])
            });
        if belongs_to_stack {
            links[at] = spread(
                &with_pull_request_watch(&links[at], None),
                json!({"source": "stack-dismissed"}),
            );
        } else {
            links.remove(at);
        }
        let updated = spread(
            &self.with_pull_requests(thread, links),
            json!({"updatedAt": now}),
        );
        self.emit_updated_thread(
            command,
            &UpdatedThread {
                event_type: "thread.pull-request-synced",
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
