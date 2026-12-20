use std::future::Future;
use std::time::Duration;

use serde_json::json;

use super::ServerBrowserOperationError;

pub async fn page_answer<A>(
    answer: impl Future<Output = Result<A, ServerBrowserOperationError>>,
    timeout: u64,
) -> Result<A, ServerBrowserOperationError> {
    match tokio::time::timeout(Duration::from_millis(timeout), answer).await {
        Ok(result) => result,
        Err(_) => Err(ServerBrowserOperationError::with_detail(
            "PreviewAutomationTimeoutError",
            &format!("The page did not answer within {timeout}ms, so no text was typed."),
            Some(json!({ "timeoutMs": timeout })),
        )),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use super::*;
    use pretty_assertions::assert_eq;
    use std::future::{pending, ready};

    #[tokio::test]
    async fn returns_the_answer_before_the_timeout() {
        let answer = page_answer(
            ready(Ok::<_, ServerBrowserOperationError>("focused")),
            5_000,
        );
        assert_eq!(answer.await, Ok("focused"));
    }

    #[tokio::test]
    async fn times_out_with_the_page_answer_error() {
        let answer = page_answer(pending::<Result<(), ServerBrowserOperationError>>(), 1);
        let error = answer.await.expect_err("a pending answer expires");
        assert_eq!(error.tag, "PreviewAutomationTimeoutError");
        assert_eq!(
            error.message,
            "The page did not answer within 1ms, so no text was typed."
        );
        assert_eq!(error.detail, Some(json!({ "timeoutMs": 1 })));
        assert_eq!(error.cause, None);
    }

    #[tokio::test]
    async fn keeps_errors_from_the_answer() {
        let inner = ServerBrowserOperationError::with_detail(
            "PreviewAutomationTargetNotEditableError",
            "The target is not an enabled text field, so no text was typed.",
            None,
        );
        let answer = page_answer(ready(Err::<(), _>(inner.clone())), 5_000);
        assert_eq!(answer.await, Err(inner));
    }
}
