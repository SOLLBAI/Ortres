//! How `apps/server/src/cli/thread.ts` reads a thread and waits for a run of it.

use std::time::Duration;

use serde_json::{Map, Value, json};

use super::results::{PAGE, WAITED, take_list};
use super::tools::Tools;
use super::{Stop, text};

/// Short enough that a run which stops to ask the user something is noticed soon, since
/// `t3_thread_wait` only returns on a terminal run.
const WAIT_SLICE_MS: u64 = 15_000;
const WAKE_POLL: Duration = Duration::from_millis(500);
/// For ten seconds.
const WAKE_POLLS: usize = 20;
const TERMINAL_RUN_STATUSES: [&str; 5] = [
    "completed",
    "failed",
    "cancelled",
    "interrupted",
    "rolled_back",
];
const READ_PAGE_LIMIT: i64 = 100;
const READ_ITEM_MAX_CHARS: i64 = 20_000;

fn is_terminal(status: &str) -> bool {
    TERMINAL_RUN_STATUSES.contains(&status)
}

fn has_type(item: &Value, name: &str) -> bool {
    item["type"] == name
}

async fn read(tools: &Tools, arguments: Value) -> Result<Value, Stop> {
    tools.call("t3_thread_read", arguments, &PAGE).await
}

/// The state of a thread, with one item.
pub async fn read_state(tools: &Tools, thread_id: &str) -> Result<Value, Stop> {
    let mut page = read(
        tools,
        json!({ "threadId": thread_id, "limit": 1, "runLimit": 1 }),
    )
    .await?;
    Ok(page["thread"].take())
}

/// One page of items after a position.
async fn read_page(
    tools: &Tools,
    thread_id: &str,
    view: &str,
    after_position: i64,
) -> Result<Value, Stop> {
    let arguments = json!({
        "threadId": thread_id,
        "view": view,
        "limit": READ_PAGE_LIMIT,
        "maxCharsPerItem": READ_ITEM_MAX_CHARS,
        "runLimit": 1,
        "afterPosition": after_position,
    });
    read(tools, arguments).await
}

/// `readTimeline`: every item on a view, oldest first.
async fn read_timeline(tools: &Tools, thread_id: &str, view: &str) -> Result<Vec<Value>, Stop> {
    let mut items = Vec::new();
    let mut after_position = -1;
    loop {
        let mut page = read_page(tools, thread_id, view, after_position).await?;
        items.append(&mut take_list(&mut page, "items"));
        match page["nextPosition"].as_i64() {
            Some(next) if page["hasMore"] == true => after_position = next,
            _ => return Ok(items),
        }
    }
}

/// `readLatestMessages`: the thread and its last `count` user and assistant messages, oldest first.
/// Positions count every item, so it starts near the end and widens backward only while other items
/// leave too few messages.
pub async fn read_latest_messages(
    tools: &Tools,
    thread_id: &str,
    count: i64,
) -> Result<(Value, Vec<Value>), Stop> {
    let mut thread = read_state(tools, thread_id).await?;
    let mut messages: Vec<Value> = Vec::new();
    // The newest window has no end, so items added since the first read are still shown.
    let mut before: Option<i64> = None;
    let mut start = thread["itemCount"].as_i64().unwrap_or_default();
    let mut span = count.max(READ_PAGE_LIMIT);
    loop {
        let end = before;
        start = start.saturating_sub(span).max(0);
        let mut window = Vec::new();
        let mut after_position = start - 1;
        let last = loop {
            let mut page = read_page(tools, thread_id, "messages", after_position).await?;
            let items = take_list(&mut page, "items").into_iter().filter(|item| {
                let position = item["position"].as_i64().unwrap_or_default();
                (has_type(item, "user_message") || has_type(item, "assistant_message"))
                    && end.is_none_or(|end| position < end)
            });
            window.extend(items);
            match page["nextPosition"].as_i64() {
                Some(next) if page["hasMore"] == true && end.is_none_or(|end| next < end - 1) => {
                    after_position = next;
                }
                _ => break page["thread"].take(),
            }
        };
        // Only the first read has previews of the pull requests.
        if let (Value::Object(thread), Value::Object(last)) = (&mut thread, last) {
            thread.extend(last);
        }
        window.append(&mut messages);
        messages = window;
        before = Some(start);
        span = span.saturating_mul(2);
        let found = i64::try_from(messages.len()).unwrap_or(i64::MAX);
        if found >= count || start <= 0 {
            let extra = usize::try_from(found.saturating_sub(count)).unwrap_or_default();
            return Ok((thread, messages.into_iter().skip(extra).collect()));
        }
    }
}

/// `readFullText`: the text of an item, past what one read gives of it.
pub async fn read_full_text(tools: &Tools, thread_id: &str, item: &Value) -> Result<String, Stop> {
    let next_offset = |item: &Value| {
        let next = item.get("nextTextOffset").and_then(Value::as_i64);
        next.filter(|_| item["textTruncated"] == true)
    };
    let mut full = text(item, "text").to_owned();
    let mut offset = next_offset(item);
    while let Some(from) = offset {
        let arguments = json!({
            "threadId": thread_id,
            "itemId": item["itemId"],
            "textOffset": from,
            "runLimit": 1,
            "maxCharsPerItem": READ_ITEM_MAX_CHARS,
        });
        let mut page = read(tools, arguments).await?;
        let mut items = take_list(&mut page, "items").into_iter();
        let Some(more) = items.find(|more| more["itemId"] == item["itemId"]) else {
            break;
        };
        full.push_str(text(&more, "text"));
        offset = next_offset(&more);
    }
    Ok(full)
}

/// `runResultText`: the run's last assistant message, or its last error.
async fn run_result_text(
    tools: &Tools,
    thread_id: &str,
    run_id: &str,
    kind: &str,
) -> Result<Option<String>, Stop> {
    let view = if kind == "assistant_message" {
        "messages"
    } else {
        "activity"
    };
    let items = read_timeline(tools, thread_id, view).await?;
    let mut latest = items.iter().rev();
    match latest.find(|item| item["runId"] == run_id && has_type(item, kind)) {
        Some(item) => read_full_text(tools, thread_id, item).await.map(Some),
        None => Ok(None),
    }
}

/// `latestRunError`: the last error of a latest run that ended without completing.
pub async fn latest_run_error(tools: &Tools, thread: &Value) -> Result<Option<String>, Stop> {
    let status = text(thread, "status");
    let run_id = thread["latestRunId"].as_str();
    match run_id.filter(|_| status != "completed" && is_terminal(status)) {
        Some(run_id) => run_result_text(tools, text(thread, "threadId"), run_id, "error").await,
        None => Ok(None),
    }
}

/// `threadIsIdle`: whether the thread has no run and no other work left. Only then is the work that
/// a later wait settles on this message's own.
pub async fn thread_is_idle(tools: &Tools, thread_id: &str) -> Result<bool, Stop> {
    let arguments = json!({
        "threadId": thread_id,
        "timeoutMs": 1,
        "untilDelegatedWorkSettled": true,
    });
    let waited = tools.call("t3_thread_wait", arguments, &WAITED).await?;
    Ok(waited["timedOut"] != true)
}

struct After {
    later: Vec<Value>,
    /// Whether a later run holds a message that someone sent. Background work wakes a run with a
    /// notification, so such a run is another request.
    is_sent: bool,
}

/// `runsAfter`.
async fn runs_after(tools: &Tools, thread_id: &str, run_id: &str) -> Result<After, Stop> {
    let arguments = json!({ "threadId": thread_id, "limit": 1, "runLimit": 50 });
    let mut page = read(tools, arguments).await?;
    let mut runs = take_list(&mut page, "recentRuns");
    let own = runs.iter().find(|run| run["runId"] == run_id);
    let Some(own) = own.and_then(|own| own["ordinal"].as_i64()) else {
        return Ok(After {
            later: Vec::new(),
            is_sent: true,
        });
    };
    runs.retain(|run| run["ordinal"].as_i64() > Some(own));
    let is_sent = !runs.is_empty() && {
        let items = read_timeline(tools, thread_id, "messages").await?;
        items.iter().any(|item| {
            has_type(item, "user_message") && runs.iter().any(|run| run["runId"] == item["runId"])
        })
    };
    Ok(After {
        later: runs,
        is_sent,
    })
}

struct Ended {
    run_id: String,
    status: String,
    output: Option<Value>,
}

impl Ended {
    /// The same run, with what it or a later one handed in.
    fn settled(&self, output: Option<Value>) -> Outcome {
        Outcome::Ended(Self {
            run_id: self.run_id.clone(),
            status: self.status.clone(),
            output,
        })
    }
}

enum Outcome {
    Ended(Ended),
    NeedsInput,
}

struct Wait<'a> {
    tools: &'a Tools,
    thread_id: &'a str,
    run_id: &'a str,
}

impl Wait<'_> {
    async fn slice(&self, timeout_ms: u64, until_settled: bool) -> Result<Value, Stop> {
        let mut arguments = json!({
            "threadId": self.thread_id,
            "runId": self.run_id,
            "timeoutMs": timeout_ms,
        });
        if until_settled {
            arguments["untilDelegatedWorkSettled"] = json!(true);
        }
        self.tools.call("t3_thread_wait", arguments, &WAITED).await
    }

    async fn has_question(&self) -> Result<bool, Stop> {
        let thread = read_state(self.tools, self.thread_id).await?;
        Ok(thread["pendingRequestCount"].as_i64() > Some(0))
    }

    fn ended(&self, waited: &Value) -> Outcome {
        Outcome::Ended(Ended {
            run_id: waited["runId"].as_str().unwrap_or(self.run_id).to_owned(),
            status: text(waited, "status").to_owned(),
            output: waited.get("output").cloned(),
        })
    }

    async fn own_run(&self) -> Result<Outcome, Stop> {
        loop {
            let waited = self.slice(WAIT_SLICE_MS, false).await?;
            if waited["timedOut"] != true {
                return Ok(self.ended(&waited));
            }
            // A question of this run, or of one that it is queued behind, blocks it.
            if self.has_question().await? {
                // They are counted for the thread: if this run ended since, it is a later run's.
                let again = self.slice(1, false).await?;
                return Ok(if again["timedOut"] == true {
                    Outcome::NeedsInput
                } else {
                    self.ended(&again)
                });
            }
        }
    }

    /// A provider records the run that background work wakes only after that work has ended, so the
    /// thread looks settled for a moment.
    async fn is_wake_recorded(&self, run_id: &str) -> Result<bool, Stop> {
        for _ in 0..WAKE_POLLS {
            tokio::time::sleep(WAKE_POLL).await;
            let after = runs_after(self.tools, self.thread_id, run_id).await?;
            if after.is_sent {
                return Ok(false);
            }
            if !after.later.is_empty() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Goes on to the runs that the background work of `own` wakes, as long as no one else sends.
    async fn woken(&self, own: Ended) -> Result<Outcome, Stop> {
        let mut is_outlived = false;
        loop {
            let mut waited = self.slice(WAIT_SLICE_MS, true).await?;
            // A later run can hand in the output that this one owes.
            let output = waited.get_mut("output").map(Value::take);
            let output = output.or_else(|| own.output.clone());
            let after = runs_after(self.tools, self.thread_id, &own.run_id).await?;
            if after.is_sent {
                return Ok(own.settled(output));
            }
            if waited["timedOut"] == true {
                is_outlived = true;
                // Earlier runs have ended, so the question is of a run that this one's work woke.
                if self.has_question().await? {
                    return Ok(Outcome::NeedsInput);
                }
                continue;
            }
            // The latest run of the thread that finished, whoever sent it.
            if let Some(result) = waited.get("resultRun")
                && after
                    .later
                    .iter()
                    .any(|run| run["runId"] == result["runId"])
            {
                return Ok(Outcome::Ended(Ended {
                    run_id: text(result, "runId").to_owned(),
                    status: text(result, "status").to_owned(),
                    output,
                }));
            }
            if !is_outlived {
                return Ok(own.settled(output));
            }
            let mut later = after.later.iter();
            if later.any(|run| !is_terminal(text(run, "status"))) {
                continue;
            }
            if after.later.is_empty() && self.is_wake_recorded(&own.run_id).await? {
                continue;
            }
            return Ok(own.settled(output));
        }
    }
}

/// What `--wait` prints and how it exits.
pub struct Finished {
    /// For stdout.
    pub printed: Option<String>,
    pub stop: Option<Stop>,
}

/// `waitForRun` and `finishRun`: follows this exact run through a restart, so a message that another
/// client sends meanwhile cannot stand in for its result.
pub async fn finish_run(
    tools: &Tools,
    thread_id: &str,
    run_id: &str,
    is_json: bool,
    follow_wakes: bool,
) -> Result<Finished, Stop> {
    let wait = Wait {
        tools,
        thread_id,
        run_id,
    };
    let outcome = match wait.own_run().await? {
        Outcome::Ended(own) if follow_wakes && own.status == "completed" => wait.woken(own).await?,
        outcome => outcome,
    };
    let is_question = matches!(outcome, Outcome::NeedsInput);
    let ended = match outcome {
        Outcome::Ended(ended) => ended,
        Outcome::NeedsInput => Ended {
            run_id: run_id.to_owned(),
            status: "waiting".to_owned(),
            output: None,
        },
    };
    let is_completed = ended.status == "completed";
    let run_id = ended.run_id.as_str();
    let reply = if is_completed {
        run_result_text(tools, thread_id, run_id, "assistant_message").await?
    } else {
        None
    };
    // A run can also end as `waiting`, which is not an error either.
    let error = if is_completed || ended.status == "waiting" {
        None
    } else {
        run_result_text(tools, thread_id, run_id, "error").await?
    };
    let printed = if is_json {
        let mut printed = Map::new();
        for (name, value) in [
            ("threadId", json!(thread_id)),
            ("runId", json!(run_id)),
            ("status", json!(ended.status)),
            ("reply", json!(reply)),
            ("error", json!(error)),
        ] {
            printed.insert(name.to_owned(), value);
        }
        printed.extend(ended.output.map(|output| ("output".to_owned(), output)));
        Some(Value::Object(printed).to_string())
    } else {
        reply
    };
    let stop = if is_question {
        // Its own code lets a script tell "needs a person" from a failed run.
        Some(Stop::Told {
            code: 2,
            message: format!(
                "Thread {thread_id} is waiting for an answer. Open it in Ortres to respond."
            ),
        })
    } else if is_completed {
        None
    } else {
        let reason = error.map_or_else(|| ".".to_owned(), |error| format!(": {error}"));
        let status = ended.status;
        Some(Stop::told(format!(
            "Thread {thread_id} stopped with status {status}{reason}"
        )))
    };
    Ok(Finished { printed, stop })
}
