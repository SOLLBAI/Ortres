use ortres_shared::assistant_citations::expand_assistant_citations_for_provider;
use ortres_shared::js_text::{en_us_integer, js_trim};

use crate::orchestrator::prelude::*;

/// `PROVIDER_SEND_TURN_MAX_INPUT_CHARS`.
pub(crate) const PROVIDER_SEND_TURN_MAX_INPUT_CHARS: u64 = 120_000;

impl Orchestrator {
    /// `ensureSteeringMessage`: `message` has `text`, `attachments` and maybe `context`.
    pub(crate) fn ensure_steering_message(&self, command: &Value, message: &Value) -> Dispatched {
        let sent = required(message, "text");
        let length = expand_assistant_citations_for_provider(sent)
            .encode_utf16()
            .count() as u64;
        if length > PROVIDER_SEND_TURN_MAX_INPUT_CHARS {
            let limit = en_us_integer(PROVIDER_SEND_TURN_MAX_INPUT_CHARS);
            return Err(OrchestratorError::CommandRejected {
                command_id: command_id(command).to_owned(),
                command_type: command_type(command).to_owned(),
                cause: Some(
                    format!(
                        "Message exceeds {limit} characters after expanding quotes. Shorten it and try again."
                    )
                    .into(),
                ),
            });
        }
        if is_native_maintenance_command(message) {
            return Err(dispatch_error(
                command,
                if js_trim(sent).to_lowercase() == "/compact" {
                    "Context compaction must run as a separate turn. Queue it or wait for the active turn to finish."
                } else {
                    "Signing out must run as a separate turn. Queue it or wait for the active turn to finish."
                },
            ));
        }
        if parse_goal_command(message).is_some() {
            return Err(dispatch_error(
                command,
                "Goal commands must run as a separate turn. Queue it or wait for the active turn to finish.",
            ));
        }
        Ok(())
    }
}
