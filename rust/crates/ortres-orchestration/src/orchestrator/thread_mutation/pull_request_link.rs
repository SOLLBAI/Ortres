use ortres_store::thread_pull_requests::{
    thread_pull_request_keys_equal, visible_thread_pull_requests,
};

use super::shared::{NamedLink, UpdatedThread};
use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `thread.pull-request.link` of `dispatchThreadMutation`.
    pub(super) async fn thread_pull_request_link(
        &self,
        command: &Value,
        thread: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched {
        let now = self.now();
        let NamedLink {
            key,
            links,
            existing,
        } = self.named_pull_request_link(command, thread);
        let source = required(command, "source");
        let found = existing.map(|at| &links[at]);
        let undismisses = found.is_some_and(|link| {
            text(link, "source") == Some("stack-dismissed")
                && !matches!(source, "stack" | "stack-dismissed")
        });
        if found.is_some() && !undismisses {
            // The link stays as it is; the sync reactor reads it again from the synced event.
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
        }
        let canonical = &self.services.canonicalize_git_cafe_pull_request_url;
        let url = canonical(required(command, "url"));
        let mut link = match found {
            Some(found) => spread(found, json!({"source": source, "url": url})),
            None => {
                let mut link = spread(&key, json!({"url": url}));
                if let Some(web_url) = command.get("repositoryWebUrl") {
                    link["repositoryWebUrl"] = web_url.clone();
                }
                spread(
                    &link,
                    json!({"source": source, "linkedAt": now, "snapshot": null, "stack": null}),
                )
            }
        };
        if let Some(web_url) = command.get("repositoryWebUrl") {
            link["repositoryWebUrl"] = web_url.clone();
        }
        let branch = &thread["branchPullRequest"];
        let branch_key = (!branch.is_null()).then(|| self.legacy_pull_request_key(branch));
        let hosts = self.services.change_request_hosts.as_ref();
        // A link hides the branch pull request, so the first one keeps it: always when the user
        // links, and for one opened here when it is in another repository, such as a tracked one.
        let kept = branch_key.filter(|branch_key| {
            (source == "manual"
                || source == "created"
                    && (branch_key["host"] != key["host"]
                        || branch_key["repository"] != key["repository"]))
                && visible_thread_pull_requests(&links).is_empty()
                && !thread_pull_request_keys_equal(hosts, branch_key, &key)
                && !links
                    .iter()
                    .any(|entry| thread_pull_request_keys_equal(hosts, entry, branch_key))
        });
        let mut pull_requests: Vec<Value> = kept
            .map(|branch_key| {
                let url = canonical(required(branch, "url"));
                let rest = json!({
                    "url": url,
                    "source": "manual",
                    "linkedAt": now,
                    "snapshot": null,
                    "stack": null,
                });
                spread(&branch_key, rest)
            })
            .into_iter()
            .collect();
        pull_requests.extend(
            links
                .iter()
                .filter(|entry| !thread_pull_request_keys_equal(hosts, entry, &key))
                .cloned(),
        );
        pull_requests.push(link);
        let updated = spread(
            &self.with_pull_requests(thread, pull_requests),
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
