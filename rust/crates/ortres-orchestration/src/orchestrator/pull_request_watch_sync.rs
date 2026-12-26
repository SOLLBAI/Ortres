use ortres_store::thread_pull_requests::{
    ThreadPullRequestKeySource, normalize_thread_pull_request_key, thread_pull_request_keys_equal,
    thread_pull_requests_of,
};

use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `dispatchPullRequestWatchSync`.
    pub(crate) async fn dispatch_pull_request_watch_sync(
        &self,
        command: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched {
        let thread_id = required(command, "threadId");
        let thread = self
            .projection_store
            .get_thread(thread_id)
            .await
            .map_err(projection_error(thread_id))?;
        let wake = command.get("wake");
        let includes_remarks = wake.and_then(|wake| wake.get("includesRemarks"));
        let mut primary = command.clone();
        if let Some(fields) = primary.as_object_mut() {
            fields.shift_remove("others");
            fields.shift_remove("wake");
        }
        if let Some(includes_remarks) = includes_remarks {
            primary["includesRemarks"] = includes_remarks.clone();
        }
        let shared = json!({
            "type": command["type"],
            "commandId": command["commandId"],
            "threadId": thread_id,
        });
        let others = list(command, "others");
        let entries: Vec<Value> = std::iter::once(primary)
            .chain(others.iter().map(|other| spread(&shared, other.clone())))
            .collect();
        let hosts = self.services.change_request_hosts.as_ref();
        let links = thread_pull_requests_of(hosts, &thread);
        let keys: Vec<Value> = entries
            .iter()
            .map(|entry| {
                let source = ThreadPullRequestKeySource::from(entry);
                let key = normalize_thread_pull_request_key(hosts, &source);
                json!({"host": key.host, "repository": key.repository, "number": key.number})
            })
            .collect();
        let found: Vec<Option<&Value>> = keys
            .iter()
            .map(|key| {
                links.iter().find(|link| {
                    text(link, "source") != Some("stack-dismissed")
                        && thread_pull_request_keys_equal(hosts, link, key)
                })
            })
            .collect();
        let inactive = !thread["archivedAt"].is_null()
            || text(&thread, "settledOverride") == Some("settled")
            || !thread["settledAt"].is_null()
            || is_provider_native_subagent_thread(&thread);
        // An idle thread dispatches immediately, bypassing queued-wake validation.
        let monitor = wake.is_some_and(|wake| wake["notification"]["source"]["kind"] == "monitor");
        let outdated: Vec<bool> = entries
            .iter()
            .zip(&found)
            .map(|(entry, link)| {
                monitor
                    && !entry["watch"].is_null()
                    && link.is_some_and(|link| {
                        pull_request_snapshot_ends_watch(&link["snapshot"], &entry["startedAt"])
                    })
            })
            .collect();
        let restarted = entries.iter().zip(&found).any(|(entry, link)| {
            link.and_then(|link| link.get("watch")?.get("startedAt")) != entry.get("startedAt")
        });
        // One wake cannot drop the news of just some of its pull requests; the sender splits it.
        if restarted
            || (wake.is_some() && inactive)
            || (entries.len() > 1 && outdated.contains(&true))
        {
            return Err(dispatch_error(
                command,
                "The pull request watch ended or its thread settled while it was read.",
            ));
        }
        for entry in &entries {
            let mut mutation = entry.clone();
            if let Some(fields) = mutation.as_object_mut() {
                fields.shift_remove("includesRemarks");
            }
            self.dispatch_thread_mutation(&mutation, events, effects)
                .await?;
        }
        let Some(wake) = wake.filter(|_| outdated.first() != Some(&true)) else {
            return Ok(());
        };
        let sections = wake.get("sections").and_then(Value::as_array);
        let mut stamps = entries
            .iter()
            .zip(&keys)
            .enumerate()
            .map(|(index, (entry, key))| {
                let head_sha = if entry["includesRemarks"] == true {
                    Value::Null
                } else {
                    entry["watch"]["headSha"].clone()
                };
                let mut stamp = spread(
                    key,
                    json!({"watchStartedAt": entry["startedAt"], "headSha": head_sha}),
                );
                if entry["watch"].is_null() {
                    stamp["watchEnded"] = json!(true);
                }
                if entries.len() > 1
                    && let Some(section) = sections.and_then(|sections| sections.get(index))
                {
                    stamp["section"] = section.clone();
                }
                stamp
            });
        let mut notification = wake["notification"].clone();
        if monitor {
            let mut source = json!({"kind": "monitor", "pullRequest": stamps.next()});
            let rest: Vec<Value> = stamps.collect();
            if !rest.is_empty() {
                source["otherPullRequests"] = json!(rest);
            }
            notification["source"] = source;
        }
        let message = json!({
            "type": "message.dispatch",
            "commandId": command["commandId"],
            "threadId": thread_id,
            "messageId": wake["messageId"],
            "text": wake["text"],
            "notification": notification,
            "attachments": [],
            "dispatchMode": {"type": "queue_after_active"},
            "createdBy": "agent",
            "creationSource": "server",
        });
        self.dispatch_message(&message, events, effects).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
