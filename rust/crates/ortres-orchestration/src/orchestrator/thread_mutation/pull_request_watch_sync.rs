use super::shared::NamedLink;
use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `thread.pull-request-watch.sync` of `dispatchThreadMutation`.
    pub(super) async fn thread_pull_request_watch_sync(
        &self,
        command: &Value,
        thread: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched {
        let _ = effects;
        let now = self.now();
        let NamedLink { links, key, .. } = self.named_pull_request_link(command, thread);
        let Some(existing) = self.watched_link(&links, &key) else {
            return Ok(());
        };
        let link = &links[existing];
        let watch = link.get("watch");
        // A watch that was restarted while this read was in flight is not the one it read.
        if watch.and_then(|watch| watch.get("startedAt")) != command.get("startedAt") {
            return Ok(());
        }
        let synced = synced_pull_request_watch(watch, command);
        let finished = command
            .get("endedWatch")
            .filter(|watch| synced.is_none() && !watch.is_null());
        let link = match finished {
            Some(ended) => spread(link, json!({"watch": ended})),
            None => link.clone(),
        };
        let link = with_pull_request_watch(&link, synced);
        self.emit_pull_request_link_updated(command, thread, &link, &now, events);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
