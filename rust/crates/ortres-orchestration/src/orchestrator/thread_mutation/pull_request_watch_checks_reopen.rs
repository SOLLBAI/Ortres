use ortres_store::thread_pull_requests::thread_pull_requests_of;

use super::shared::UpdatedThread;
use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `thread.pull-request-watch.checks-reopen` of `dispatchThreadMutation`.
    pub(super) async fn thread_pull_request_watch_checks_reopen(
        &self,
        command: &Value,
        thread: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched {
        let now = self.now();
        let hosts = self.services.change_request_hosts.as_ref();
        let mut links = thread_pull_requests_of(hosts, thread);
        let answered = |link: &Value| link["watch"].get("checksPending").is_some();
        if !links.iter().any(answered) {
            return Ok(());
        }
        for link in &mut links {
            if answered(link) {
                let watch = without_checks_answer(&link["watch"]);
                *link = spread(link, json!({"watch": watch}));
            }
        }
        let updated = spread(thread, json!({"pullRequests": links}));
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
