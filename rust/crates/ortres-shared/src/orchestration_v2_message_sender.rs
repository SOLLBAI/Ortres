//! Port of `withMessageSenderNote` in `packages/contracts/src/orchestrationV2.ts`.

use std::sync::OnceLock;

use regex::Regex;
use serde_json::Value;

use crate::js_text::js_trim_start;

/// `LEADING_COMMAND`, after the leading space.
fn starts_with_command(text: &str) -> bool {
    static PATTERN: OnceLock<Option<Regex>> = OnceLock::new();
    PATTERN
        .get_or_init(|| Regex::new(r"^(?:/|\p{Sc}[a-zA-Z0-9:_-]*[a-zA-Z])").ok())
        .as_ref()
        .is_some_and(|pattern| pattern.is_match(js_trim_start(text)))
}

/// `withMessageSenderNote`; `message` is the JSON of a message or a `user_message` item.
///
/// Who sent a message, in a line the model reads before its text, or the text unchanged when a
/// person typed it. Providers parse slash commands and skill mentions such as `$deploy` from the
/// start of a prompt, so those stay as sent.
pub fn with_message_sender_note(message: &Value, text: &str) -> String {
    let field = |key: &str| message.get(key).filter(|value| !value.is_null());
    let is = |key: &str, expected: &str| field(key).and_then(Value::as_str) == Some(expected);
    let agent = is("createdBy", "agent");
    // A JSON string prints as `JSON.stringify` writes it.
    let note = if let Some(linked) = field("linkedSender").filter(|_| agent) {
        let (thread, environment) = (&linked["threadId"], &linked["environmentId"]);
        format!(
            "[Ortres: the agent in Ortres thread {thread} on linked environment {environment} sent this message, not the user.]"
        )
    } else if let Some(thread) = field("senderThreadId").filter(|_| agent) {
        format!("[Ortres: the agent in Ortres thread {thread} sent this message, not the user.]")
    } else if let Some(task) = field("scheduledTaskId") {
        format!(
            "[Ortres: scheduled task {task} sent this prompt, not the user typing in this chat.]"
        )
    } else if agent && is("creationSource", "mcp") {
        "[Ortres: this message came through Ortres's tools, not from the user typing in this chat.]"
            .to_owned()
    } else {
        return text.to_owned();
    };
    if starts_with_command(text) {
        text.to_owned()
    } else if text.is_empty() {
        note
    } else {
        format!("{note}\n\n{text}")
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    const FROM_THREAD: &str =
        "[Ortres: the agent in Ortres thread \"t\" sent this message, not the user.]";

    #[test]
    fn labels_a_message_for_the_provider() {
        let thread =
            json!({ "createdBy": "agent", "creationSource": "mcp", "senderThreadId": "t" });
        let linked = json!({
            "createdBy": "agent", "creationSource": "mcp",
            "linkedSender": { "environmentId": "e", "threadId": "r", "title": "x" },
        });
        let scheduled =
            json!({ "createdBy": "user", "creationSource": "web", "scheduledTaskId": "s" });
        let tools = json!({ "createdBy": "agent", "creationSource": "mcp" });
        let person = json!({ "createdBy": "user", "creationSource": "web" });
        let server = json!({ "createdBy": "agent", "creationSource": "server" });
        for (message, text, expected) in [
            (&thread, "Hi", format!("{FROM_THREAD}\n\nHi")),
            (&thread, "", FROM_THREAD.to_owned()),
            (&thread, " /git/review staged", " /git/review staged".to_owned()),
            (&thread, "$deploy ship it", "$deploy ship it".to_owned()),
            (&thread, "$25 left", format!("{FROM_THREAD}\n\n$25 left")),
            (
                &linked,
                "Hi",
                "[Ortres: the agent in Ortres thread \"r\" on linked environment \"e\" sent this message, not the user.]\n\nHi".to_owned(),
            ),
            (
                &scheduled,
                "Hi",
                "[Ortres: scheduled task \"s\" sent this prompt, not the user typing in this chat.]\n\nHi".to_owned(),
            ),
            (
                &tools,
                "Hi",
                "[Ortres: this message came through Ortres's tools, not from the user typing in this chat.]\n\nHi".to_owned(),
            ),
            (&person, "Hi", "Hi".to_owned()),
            (&server, "Hi", "Hi".to_owned()),
        ] {
            assert_eq!(with_message_sender_note(message, text), expected, "{message} {text:?}");
        }
    }

    #[test]
    fn a_linked_sender_comes_first_and_only_an_agent_has_a_sender_thread() {
        let mut message = json!({
            "createdBy": "agent", "creationSource": "mcp", "senderThreadId": "t",
            "linkedSender": { "environmentId": "e", "threadId": "a\"b" }, "scheduledTaskId": "s",
        });
        assert!(with_message_sender_note(&message, "Hi").starts_with(
            r#"[Ortres: the agent in Ortres thread "a\"b" on linked environment "e""#
        ));
        message["createdBy"] = json!("user");
        assert!(with_message_sender_note(&message, "Hi").starts_with("[Ortres: scheduled task"));
    }

    #[test]
    fn a_command_may_follow_any_space_and_any_currency_sign() {
        let message = json!({ "createdBy": "agent", "creationSource": "mcp" });
        for text in ["\u{feff}\n/goal", "€deploy", "$1:a_b-c"] {
            assert_eq!(with_message_sender_note(&message, text), text);
        }
        for text in ["$", "$_-1", "run /goal"] {
            assert!(with_message_sender_note(&message, text).starts_with("[Ortres: "));
        }
    }
}
