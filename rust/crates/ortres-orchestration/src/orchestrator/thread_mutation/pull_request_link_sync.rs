use super::shared::NamedLink;
use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `thread.pull-request-link.sync` of `dispatchThreadMutation`.
    pub(super) async fn thread_pull_request_link_sync(
        &self,
        command: &Value,
        thread: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched {
        let _ = effects;
        let now = self.now();
        let NamedLink {
            mut links,
            existing,
            ..
        } = self.named_pull_request_link(command, thread);
        let Some(at) = existing else {
            return Ok(());
        };
        let link = spread(
            &links[at],
            json!({"snapshot": command["snapshot"], "stack": command["stack"]}),
        );
        links[at] = link.clone();
        let updated = self.with_pull_requests(thread, links);
        self.emit_pull_request_link_updated(command, &updated, &link, &now, events);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
