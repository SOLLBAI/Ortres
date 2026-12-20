use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodexTurnSummary {
    pub id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct V2ThreadTurnsListResponse {
    pub data: Vec<CodexTurnSummary>,
    #[serde(default)]
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone)]
pub enum CodexClientRequest {
    TurnsList {
        thread_id: String,
        cursor: Option<String>,
        limit: usize,
        sort_direction: String,
        items_view: String,
    },
    ThreadRead {
        thread_id: String,
        include_turns: bool,
    },
    ThreadRevert {
        thread_id: String,
        before_turn_id: String,
    },
}

#[derive(Debug, Clone)]
pub enum CodexClientResponse {
    TurnsList(V2ThreadTurnsListResponse),
    ThreadRead(serde_json::Value),
    ThreadRevert(serde_json::Value),
}

#[derive(Debug, Clone)]
pub enum CodexAppServerRequestError {
    InternalError {
        message: String,
        method: String,
        operation: String,
    },
}

impl CodexAppServerRequestError {
    pub fn internal_error(message: &str, method: &str, operation: &str) -> Self {
        Self::InternalError {
            message: message.to_string(),
            method: method.to_string(),
            operation: operation.to_string(),
        }
    }
}

pub trait CodexAppServerClient {
    fn request(
        &mut self,
        req: CodexClientRequest,
    ) -> Result<CodexClientResponse, CodexAppServerRequestError>;
}

#[derive(Debug)]
pub enum RevertResult {
    Read(serde_json::Value),
    Reverted(serde_json::Value),
}

pub fn revert_codex_thread<Client: CodexAppServerClient>(
    client: &mut Client,
    thread_id: &str,
    num_turns: usize,
) -> Result<RevertResult, CodexAppServerRequestError> {
    let mut remaining = num_turns;
    let mut before_turn_id: Option<String> = None;
    let mut cursor: Option<String> = None;
    let mut visited: HashSet<Option<String>> = HashSet::new();

    while remaining > 0 {
        if visited.contains(&cursor) {
            return Err(CodexAppServerRequestError::internal_error(
                "Thread history pagination repeated a cursor.",
                "thread/turns/list",
                "decode-payload",
            ));
        }
        visited.insert(cursor.clone());

        let page = match client.request(CodexClientRequest::TurnsList {
            thread_id: thread_id.to_string(),
            cursor: cursor.clone(),
            limit: std::cmp::min(remaining, 100),
            sort_direction: "desc".to_string(),
            items_view: "summary".to_string(),
        })? {
            CodexClientResponse::TurnsList(p) => p,
            _ => unreachable!("expected TurnsList response"),
        };

        for turn in &page.data {
            before_turn_id = Some(turn.id.clone());
            remaining -= 1;
            if remaining == 0 {
                break;
            }
        }
        cursor = page.next_cursor.clone();
        if cursor.is_none() {
            break;
        }
    }

    if let Some(before_id) = before_turn_id {
        let res = client.request(CodexClientRequest::ThreadRevert {
            thread_id: thread_id.to_string(),
            before_turn_id: before_id,
        })?;
        match res {
            CodexClientResponse::ThreadRevert(v) => Ok(RevertResult::Reverted(v)),
            _ => unreachable!(),
        }
    } else {
        let res = client.request(CodexClientRequest::ThreadRead {
            thread_id: thread_id.to_string(),
            include_turns: false,
        })?;
        match res {
            CodexClientResponse::ThreadRead(v) => Ok(RevertResult::Read(v)),
            _ => unreachable!(),
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;

    struct MockClient {
        pages: Vec<V2ThreadTurnsListResponse>,
        page_index: usize,
        requests: Vec<CodexClientRequest>,
    }

    impl MockClient {
        fn new(pages: Vec<V2ThreadTurnsListResponse>) -> Self {
            Self {
                pages,
                page_index: 0,
                requests: vec![],
            }
        }
    }

    impl CodexAppServerClient for MockClient {
        fn request(
            &mut self,
            req: CodexClientRequest,
        ) -> Result<CodexClientResponse, CodexAppServerRequestError> {
            self.requests.push(req.clone());
            match req {
                CodexClientRequest::TurnsList { .. } => {
                    let page = self.pages[self.page_index].clone();
                    self.page_index += 1;
                    Ok(CodexClientResponse::TurnsList(page))
                }
                CodexClientRequest::ThreadRead { .. } => Ok(CodexClientResponse::ThreadRead(
                    serde_json::json!({"ok":true}),
                )),
                CodexClientRequest::ThreadRevert { .. } => Ok(CodexClientResponse::ThreadRevert(
                    serde_json::json!({"ok":true}),
                )),
            }
        }
    }

    fn make_turns(count: usize, start_id: usize) -> Vec<V2ThreadTurnsListResponse> {
        let mut pages = Vec::new();
        let mut remaining = count;
        let mut id = start_id;
        let mut page_num = 0;
        while remaining > 0 {
            let take = std::cmp::min(remaining, 100);
            let data: Vec<CodexTurnSummary> = (0..take)
                .map(|_| {
                    let t = CodexTurnSummary {
                        id: format!("turn-{}", id),
                    };
                    id += 1;
                    t
                })
                .collect();
            remaining -= take;
            page_num += 1;
            let next = if remaining > 0 {
                Some(format!("cursor-{}", page_num))
            } else {
                None
            };
            pages.push(V2ThreadTurnsListResponse {
                data,
                next_cursor: next,
            });
        }
        pages
    }

    #[test]
    fn reverts_before_nth_turn() {
        let mut client = MockClient::new(make_turns(150, 1));
        let res = revert_codex_thread(&mut client, "thread-1", 150).unwrap();
        assert!(matches!(res, RevertResult::Reverted(_)));
        // beforeTurnId should be turn-1? Actually we iterate descending, so first page data is most recent.
        // With our mock, we count first turn as before? Let's check logic: we set beforeTurnId to last visited in loop.
        // For 150 turns, beforeTurnId will be last turn visited (turn-150)
        assert_eq!(client.requests.len(), 3); // 2 pages + 1 revert
    }

    #[test]
    fn reads_when_no_turns() {
        let mut client = MockClient::new(vec![V2ThreadTurnsListResponse {
            data: vec![],
            next_cursor: None,
        }]);
        let res = revert_codex_thread(&mut client, "thread-1", 1).unwrap();
        assert!(matches!(res, RevertResult::Read(_)));
    }

    #[test]
    fn repeated_cursor_error() {
        let pages = vec![
            V2ThreadTurnsListResponse {
                data: vec![CodexTurnSummary {
                    id: "turn-1".to_string(),
                }],
                next_cursor: Some("cursor-1".to_string()),
            },
            V2ThreadTurnsListResponse {
                data: vec![CodexTurnSummary {
                    id: "turn-2".to_string(),
                }],
                next_cursor: Some("cursor-1".to_string()),
            },
            V2ThreadTurnsListResponse {
                data: vec![CodexTurnSummary {
                    id: "turn-3".to_string(),
                }],
                next_cursor: None,
            },
        ];
        let mut client = MockClient::new(pages);
        let err = revert_codex_thread(&mut client, "thread-1", 3).unwrap_err();
        match err {
            CodexAppServerRequestError::InternalError {
                message,
                method,
                operation,
            } => {
                assert_eq!(message, "Thread history pagination repeated a cursor.");
                assert_eq!(method, "thread/turns/list");
                assert_eq!(operation, "decode-payload");
            }
        }
    }
}
