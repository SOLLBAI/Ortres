//! Port of `apps/server/src/provider/CodexThreadRevert.ts`.

use std::collections::HashSet;
use std::future::Future;

use serde_json::{Value, json};

use crate::codex_app_server::errors::{
    CodexAppServerError, CodexAppServerRequestError, CodexAppServerRequestOperation,
};

fn history_error(message: &str) -> CodexAppServerError {
    CodexAppServerRequestError {
        method: Some("thread/turns/list".to_owned()),
        operation: Some(CodexAppServerRequestOperation::DecodePayload),
        ..CodexAppServerRequestError::internal_error(Some(message))
    }
    .into()
}

/// `revertCodexThread`: drops the last `num_turns` turns of a thread. Answers what Codex says of
/// the thread that is left.
pub async fn revert_codex_thread<Answer, Error>(
    request: impl Fn(&'static str, Value) -> Answer,
    thread_id: &str,
    num_turns: usize,
) -> Result<Value, Error>
where
    Answer: Future<Output = Result<Value, Error>>,
    Error: From<CodexAppServerError>,
{
    let mut remaining = num_turns;
    let mut before_turn_id: Option<String> = None;
    let mut cursor: Option<String> = None;
    let mut visited: HashSet<Option<String>> = HashSet::new();
    while remaining > 0 {
        if !visited.insert(cursor.clone()) {
            return Err(history_error("Thread history pagination repeated a cursor.").into());
        }
        let params = json!({
            "threadId": thread_id,
            "cursor": cursor,
            "limit": remaining.min(100),
            "sortDirection": "desc",
            "itemsView": "summary",
        });
        let page = request("thread/turns/list", params).await?;
        let turns = page["data"]
            .as_array()
            .ok_or_else(|| history_error("Thread history is unreadable."))?;
        for turn in turns.iter().take(remaining) {
            let turn_id = turn["id"]
                .as_str()
                .ok_or_else(|| history_error("Thread history is unreadable."))?;
            before_turn_id = Some(turn_id.to_owned());
        }
        remaining -= turns.len().min(remaining);
        cursor = page["nextCursor"].as_str().map(str::to_owned);
        if cursor.is_none() {
            break;
        }
    }
    match before_turn_id {
        None => {
            let params = json!({ "threadId": thread_id, "includeTurns": false });
            request("thread/read", params).await
        }
        Some(before_turn_id) => {
            let params = json!({ "threadId": thread_id, "beforeTurnId": before_turn_id });
            request("thread/revert", params).await
        }
    }
}

/// Reverts every turn newer than `kept_turn_id` in the live thread. Unlike a turn count, this is
/// safe to retry: once the kept turn is the newest, nothing more is reverted.
/// `expected_reverted_turns` only sizes the pages read.
pub async fn revert_codex_thread_after_turn<Answer, Error>(
    request: impl Fn(&'static str, Value) -> Answer,
    thread_id: &str,
    kept_turn_id: &str,
    expected_reverted_turns: usize,
) -> Result<Value, Error>
where
    Answer: Future<Output = Result<Value, Error>>,
    Error: From<CodexAppServerError>,
{
    let mut oldest_reverted_turn_id: Option<String> = None;
    let mut cursor: Option<String> = None;
    let mut visited: HashSet<Option<String>> = HashSet::new();
    loop {
        if !visited.insert(cursor.clone()) {
            return Err(history_error("Thread history pagination repeated a cursor.").into());
        }
        let params = json!({
            "threadId": thread_id,
            "cursor": cursor,
            "limit": expected_reverted_turns.saturating_add(1).min(100),
            "sortDirection": "desc",
            "itemsView": "summary",
        });
        let page = request("thread/turns/list", params).await?;
        let turns = page["data"]
            .as_array()
            .ok_or_else(|| history_error("Thread history is unreadable."))?;
        for turn in turns {
            let turn_id = turn["id"]
                .as_str()
                .ok_or_else(|| history_error("Thread history is unreadable."))?;
            if turn_id == kept_turn_id {
                return match oldest_reverted_turn_id {
                    None => {
                        let params = json!({ "threadId": thread_id, "includeTurns": false });
                        request("thread/read", params).await
                    }
                    Some(before_turn_id) => {
                        let params =
                            json!({ "threadId": thread_id, "beforeTurnId": before_turn_id });
                        request("thread/revert", params).await
                    }
                };
            }
            oldest_reverted_turn_id = Some(turn_id.to_owned());
        }
        cursor = page["nextCursor"].as_str().map(str::to_owned);
        if cursor.is_none() {
            let message = format!("Turn {kept_turn_id} is not in Codex thread {thread_id}.");
            return Err(history_error(&message).into());
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::cell::RefCell;
    use std::collections::VecDeque;

    use futures::executor::block_on;
    use pretty_assertions::assert_eq;

    use super::*;

    fn page(turns: &[&str], next_cursor: Option<&str>) -> Value {
        let data: Vec<Value> = turns.iter().map(|id| json!({ "id": id })).collect();
        json!({ "data": data, "nextCursor": next_cursor })
    }

    /// Reverts three turns of a thread with this history; answers what was asked and the result.
    fn revert(answers: Vec<Value>) -> (Vec<(&'static str, Value)>, Result<Value, String>) {
        let answers = RefCell::new(VecDeque::from(answers));
        let asked = RefCell::new(Vec::new());
        let request = |method, params| {
            asked.borrow_mut().push((method, params));
            std::future::ready(Ok(answers.borrow_mut().pop_front().unwrap()))
        };
        let result: Result<Value, CodexAppServerError> =
            block_on(revert_codex_thread(request, "thread", 3));
        (
            asked.into_inner(),
            result.map_err(|error| error.to_string()),
        )
    }

    fn list(cursor: Option<&str>, limit: usize) -> (&'static str, Value) {
        let params = json!({
            "threadId": "thread",
            "cursor": cursor,
            "limit": limit,
            "sortDirection": "desc",
            "itemsView": "summary",
        });
        ("thread/turns/list", params)
    }

    // CodexThreadRevert.test.ts:41
    #[test]
    fn finds_the_revert_boundary_across_pages_of_newest_first_turns() {
        let (asked, result) = revert(vec![
            page(&["newest", "middle"], Some("older")),
            page(&["boundary"], None),
            json!({ "thread": { "id": "thread" } }),
        ]);
        assert_eq!(result, Ok(json!({ "thread": { "id": "thread" } })));
        let reverted = json!({ "threadId": "thread", "beforeTurnId": "boundary" });
        assert_eq!(
            asked,
            [
                list(None, 3),
                list(Some("older"), 1),
                ("thread/revert", reverted),
            ]
        );
    }

    // CodexThreadRevert.test.ts:74
    #[test]
    fn rejects_repeated_cursors_instead_of_reverting_incomplete_history() {
        let (asked, result) = revert(vec![
            page(&["newest"], Some("again")),
            page(&[], Some("again")),
        ]);
        assert_eq!(
            result,
            Err("Thread history pagination repeated a cursor.".to_owned())
        );
        assert_eq!(asked, [list(None, 3), list(Some("again"), 2)]);
    }

    #[test]
    fn reads_the_thread_when_it_has_no_turns() {
        let (asked, result) = revert(vec![page(&[], None), json!({ "thread": {} })]);
        assert_eq!(result, Ok(json!({ "thread": {} })));
        let read = json!({ "threadId": "thread", "includeTurns": false });
        assert_eq!(asked, [list(None, 3), ("thread/read", read)]);
    }

    fn revert_after_turn(
        answers: Vec<Value>,
        kept_turn_id: &str,
    ) -> (Vec<(&'static str, Value)>, Result<Value, String>) {
        let answers = RefCell::new(VecDeque::from(answers));
        let asked = RefCell::new(Vec::new());
        let request = |method, params| {
            asked.borrow_mut().push((method, params));
            std::future::ready(Ok(answers.borrow_mut().pop_front().unwrap()))
        };
        let result: Result<Value, CodexAppServerError> = block_on(revert_codex_thread_after_turn(
            request,
            "thread",
            kept_turn_id,
            1,
        ));
        (
            asked.into_inner(),
            result.map_err(|error| error.to_string()),
        )
    }

    // CodexThreadRevert.test.ts:91
    #[test]
    fn reverts_from_the_turn_just_newer_than_the_kept_turn_across_pages() {
        let (asked, result) = revert_after_turn(
            vec![
                page(&["newest", "unrecorded"], Some("older")),
                page(&["kept", "oldest"], None),
                json!({ "thread": { "id": "thread" } }),
            ],
            "kept",
        );
        assert_eq!(result, Ok(json!({ "thread": { "id": "thread" } })));
        let reverted = json!({ "threadId": "thread", "beforeTurnId": "unrecorded" });
        assert_eq!(
            asked,
            [
                list(None, 2),
                list(Some("older"), 2),
                ("thread/revert", reverted),
            ]
        );
    }

    // CodexThreadRevert.test.ts:127
    #[test]
    fn fails_instead_of_reverting_when_the_kept_turn_is_not_in_the_thread() {
        let (asked, result) = revert_after_turn(vec![page(&["newest", "older"], None)], "kept");
        assert_eq!(
            result,
            Err("Turn kept is not in Codex thread thread.".to_owned())
        );
        assert_eq!(asked, [list(None, 2)]);
    }
}
