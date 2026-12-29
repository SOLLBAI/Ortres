//! Port of `apps/server/src/cli/managedChatGptToken.ts`: what managed Codex runs for each access
//! token. It asks the token broker of the server that started the session.

use std::io::Write as _;
use std::time::Duration;

use serde_json::{Map, Value, json};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt as _};

use crate::provider::codex_managed_token_protocol::{
    COMMAND_TIMEOUT_MS, RESPONSE_BYTES, Request, Response, read_frame,
};

/// The first argument that selects this helper.
pub const ARGUMENT: &str = "__managed-chatgpt-token";

#[cfg(unix)]
async fn connect(endpoint: &str) -> std::io::Result<impl AsyncRead + AsyncWrite + Unpin> {
    tokio::net::UnixStream::connect(endpoint).await
}

/// A pipe has one free instance at a time, so another helper can be ahead of this one.
#[cfg(windows)]
async fn connect(endpoint: &str) -> std::io::Result<impl AsyncRead + AsyncWrite + Unpin> {
    const ERROR_PIPE_BUSY: i32 = 231;
    loop {
        let opened = tokio::net::windows::named_pipe::ClientOptions::new().open(endpoint);
        match opened {
            Err(error) if error.raw_os_error() == Some(ERROR_PIPE_BUSY) => {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            opened => return opened,
        }
    }
}

fn decode_token(frame: &str) -> Option<String> {
    let fields: Map<String, Value> = serde_json::from_str(frame).ok()?;
    if fields.keys().any(|name| name != "token") {
        return None;
    }
    let response: Response = serde_json::from_value(Value::Object(fields)).ok()?;
    Some(response.token)
}

async fn ask(args: &[String]) -> Option<String> {
    let [endpoint, instance_id, environment_id, profile_key] = args else {
        return None;
    };
    let request: Request = serde_json::from_value(json!({
        "version": 1,
        "instanceId": instance_id,
        "environmentId": environment_id,
        "profileKey": profile_key,
    }))
    .ok()?;
    let request = serde_json::to_string(&request).ok()?;
    let mut socket = connect(endpoint).await.ok()?;
    // The broker takes the end of this side for a helper that has gone, so it stays open.
    socket
        .write_all(format!("{request}\n").as_bytes())
        .await
        .ok()?;
    let answer = read_frame(&mut socket, RESPONSE_BYTES, COMMAND_TIMEOUT_MS).await;
    decode_token(&answer.ok()?)
}

fn print(token: &str) -> std::io::Result<()> {
    let mut output = std::io::stdout();
    output.write_all(token.as_bytes())?;
    output.flush()
}

/// Codex's `auth.command` takes a bare token on stdout, never a diagnostic. Returns the exit code.
pub fn run(args: &[String]) -> i32 {
    let limit = Duration::from_millis(COMMAND_TIMEOUT_MS);
    let asked = crate::runtime().ok().and_then(|runtime| {
        let answer = runtime.block_on(async { tokio::time::timeout(limit, ask(args)).await });
        answer.ok().flatten()
    });
    if asked.is_some_and(|token| print(&token).is_ok()) {
        return 0;
    }
    eprintln!("Could not access the managed ChatGPT connection. Reconnect in Ortres.");
    1
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::Arc;

    use futures::FutureExt as _;
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::provider::codex_managed_token_broker::{
        CodexChatGptAuthAccess, CodexChatGptAuthInput, CodexManagedTokenBroker,
    };

    const ENVIRONMENT: &str = "00000000-0000-4000-8000-000000000001";

    #[tokio::test]
    async fn gets_the_token_of_its_own_profile_from_the_broker() {
        let access: CodexChatGptAuthAccess = Arc::new(|input: CodexChatGptAuthInput| {
            let token = format!("token-of-{}", input.instance_id);
            std::future::ready(if input.expected_profile_key == "a".repeat(64) {
                Ok(token)
            } else {
                Err("another connection".to_owned())
            })
            .boxed()
        });
        let broker = CodexManagedTokenBroker::make(ENVIRONMENT, access);
        let endpoint = broker.endpoint().unwrap();
        let args = |instance_id: &str, environment_id: &str, profile_key: &str| {
            [endpoint.as_str(), instance_id, environment_id, profile_key].map(str::to_owned)
        };
        let (own, other) = ("a".repeat(64), "b".repeat(64));

        let first = args("codex", ENVIRONMENT, &own);
        let second = args("codex_work", ENVIRONMENT, &own);
        let (first, second) = tokio::join!(ask(&first), ask(&second));
        assert_eq!(first.as_deref(), Some("token-of-codex"));
        assert_eq!(second.as_deref(), Some("token-of-codex_work"));

        assert_eq!(ask(&args("codex", ENVIRONMENT, &other)).await, None);
        assert_eq!(ask(&args("codex", "another-server", &own)).await, None);
        assert_eq!(ask(&args("codex", ENVIRONMENT, "short")).await, None);
        assert_eq!(ask(&args("codex", ENVIRONMENT, &own)[..3]).await, None);
        broker.close().await;
        assert_eq!(ask(&args("codex", ENVIRONMENT, &own)).await, None);
    }

    #[test]
    fn takes_only_a_token_as_the_answer() {
        assert_eq!(decode_token(r#"{"token":"one"}"#).as_deref(), Some("one"));
        for refused in [
            r#"{"token":""}"#,
            r#"{"token":1}"#,
            r#"{"token":"one","more":1}"#,
            r#"{}"#,
            "one",
        ] {
            assert_eq!(decode_token(refused), None, "{refused}");
        }
    }
}
