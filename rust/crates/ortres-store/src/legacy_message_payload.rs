#![allow(dead_code)]

//! The two message decoders of
//! `apps/server/src/orchestration-v2/legacy/LegacyV1ThreadImporter.ts`: this crate owns the
//! schemas they read.

use serde_json::Value;

use crate::composer_context::orchestration_message_context;
use crate::turn_item_payload::{array, chat_attachment};

/// `decodeAttachments`, encoded again. `None` when one of them does not decode.
pub fn decode_attachments(value: &Value) -> Option<Vec<Value>> {
    match array(chat_attachment)(value).ok()? {
        Value::Array(attachments) => Some(attachments),
        _ => None,
    }
}

/// `decodeMessageContext`, encoded again.
pub fn decode_message_context(value: &Value) -> Option<Value> {
    orchestration_message_context(value).ok()
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    #[test]
    fn one_bad_attachment_rejects_the_list() {
        let file = json!({
            "type": "file", "id": "a", "name": "a.txt", "mimeType": "text/plain", "sizeBytes": 1,
        });
        assert_eq!(
            decode_attachments(&json!([file.clone()])),
            Some(vec![file.clone()])
        );
        assert_eq!(decode_attachments(&json!([file, { "type": "file" }])), None);
        assert_eq!(decode_attachments(&Value::Null), None);
    }

    #[test]
    fn a_context_of_another_version_is_rejected() {
        let context = json!({ "version": 1, "records": [] });
        assert_eq!(decode_message_context(&context), Some(context.clone()));
        assert_eq!(
            decode_message_context(&json!({ "version": 2, "records": [] })),
            None
        );
    }
}
