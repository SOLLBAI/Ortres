use ortres_store::thread_pull_requests::thread_pull_request_keys_equal;

use super::shared::{NamedLink, UpdatedThread};
use crate::orchestrator::prelude::*;

/// The watch a link starts with, which keeps what an ended one already told.
fn new_watch(command: &Value, link: &Value, started_at: &str) -> Value {
    let ended = link.get("endedWatch");
    let carried = |field: &str| ended.and_then(|ended| ended.get(field));
    let mut watch = json!({
        "startedAt": started_at,
        "headSha": null,
        "failedChecks": [],
        "passed": false,
        "passedChecks": [],
        "conflicting": false,
    });
    // Watching again must not repeat check or conflict news the last watch told.
    for field in [
        "headSha",
        "failedChecks",
        "passed",
        "passedChecks",
        "conflicting",
        "rebaseRequired",
    ] {
        if let Some(value) = carried(field) {
            watch[field] = value.clone();
        }
    }
    let awaiting = match ended {
        Some(ended) => ended.get("awaitingBaseline").cloned(),
        None => Some(json!("all")),
    };
    if let Some(awaiting) = awaiting {
        watch["awaitingBaseline"] = awaiting;
    }
    for field in ["owedChecks", "awaitingApproval", "approvalAnnounced"] {
        if let Some(value) = carried(field) {
            watch[field] = value.clone();
        }
    }
    // CI pending with no failure yet at the start may fail before the first read. A caller's
    // fresh read beats the link's last sync; a finished-checks answer kept from the last watch may
    // be an older head's.
    let pending = match command.get("checksPending") {
        Some(pending) => *pending == true,
        None => {
            text(&link["snapshot"], "checksState") == Some("pending")
                || carried("checksPending").is_some_and(|pending| *pending == true)
        }
    };
    if pending {
        watch["checksPending"] = json!(true);
    }
    if let Some(since) = carried("checksAwaitedSince") {
        watch["checksAwaitedSince"] = since.clone();
    }
    spread(
        &watch,
        json!({"remarksThrough": started_at, "remarkIds": [], "wakes": 0}),
    )
}

impl Orchestrator {
    /// `thread.pull-request.watch` of `dispatchThreadMutation`.
    pub(super) async fn thread_pull_request_watch(
        &self,
        command: &Value,
        thread: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched {
        let watching = command["watching"] == true;
        if watching {
            self.refuse_pull_request_watch(command, thread).await?;
        }
        let now = self.now();
        let NamedLink {
            key,
            links: linked,
            existing: dismissed,
        } = self.named_pull_request_link(command, thread);
        let mut links = linked.clone();
        let mut added = false;
        if let Some(link) = command.get("link")
            && watching
            && self.watched_link(&linked, &key).is_none()
        {
            let hosts = self.services.change_request_hosts.as_ref();
            let dismissed = dismissed.map(|at| &linked[at]);
            links.retain(|entry| !thread_pull_request_keys_equal(hosts, entry, &key));
            let canonical = &self.services.canonicalize_git_cafe_pull_request_url;
            let mut next = spread(&key, json!({"url": canonical(required(link, "url"))}));
            let web_url = link
                .get("repositoryWebUrl")
                .or_else(|| dismissed?.get("repositoryWebUrl"));
            if let Some(web_url) = web_url {
                next["repositoryWebUrl"] = web_url.clone();
            }
            next = spread(
                &next,
                json!({
                    "source": link["source"],
                    "linkedAt": now,
                    "snapshot": null,
                    "stack": null,
                }),
            );
            if let Some(ended) = dismissed.and_then(|link| link.get("endedWatch")) {
                next["endedWatch"] = ended.clone();
            }
            links.push(next);
            added = true;
        }
        let mut updated = thread.clone();
        if let Some(at) = self.watched_link(&links, &key) {
            let current = links[at].get("watch");
            let next = watching.then(|| {
                let watch = current
                    .cloned()
                    .unwrap_or_else(|| new_watch(command, &links[at], &now));
                with_until(&watch, text(command, "until"))
            });
            if added || next.as_ref() != current {
                links[at] = with_pull_request_watch(&links[at], next);
                updated = spread(thread, json!({"pullRequests": links, "updatedAt": now}));
            }
        }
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

impl Orchestrator {
    /// Who may not start a watch.
    async fn refuse_pull_request_watch(&self, command: &Value, thread: &Value) -> Dispatched {
        let thread_id = required(command, "threadId");
        let refuse = |cause: &str| dispatch_error(command, format!("Thread {thread_id} {cause}"));
        if is_provider_native_subagent_thread(thread) {
            return Err(OrchestratorError::SubagentThreadReadOnly {
                command_id: command_id(command).to_owned(),
                thread_id: thread_id.to_owned(),
            });
        }
        if text(thread, "settledOverride") == Some("settled")
            || !thread["settledAt"].is_null()
            || !thread["archivedAt"].is_null()
        {
            return Err(refuse(
                "is settled or archived and cannot watch pull requests.",
            ));
        }
        // Child tasks report to their parent, which owns PR monitoring; child watches would cause
        // unrelated wakes.
        if text(&thread["lineage"], "relationshipToParent") == Some("subagent") {
            return Err(refuse(
                "is a subagent; its parent thread watches pull requests.",
            ));
        }
        // Agent watches use the latest executed run to catch calls racing Stop; users can still
        // watch.
        if text(&command["link"], "source") != Some("agent") {
            return Ok(());
        }
        let records = self
            .projection_store
            .get_thread_records(
                thread_id,
                &[ProjectionRecordField::Runs],
                ProjectionRecordFilter::default(),
            )
            .await
            .map_err(map_dispatch_error(command))?;
        if let Some(latest) = latest_executed_run(&records.runs)
            && self
                .stop_reached_run(command, thread_id, required(latest, "id"))
                .await?
        {
            return Err(refuse("was stopped."));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
