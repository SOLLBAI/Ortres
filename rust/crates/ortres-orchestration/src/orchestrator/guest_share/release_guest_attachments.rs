use crate::guest_share_decider::released_guest_attachment_ids;
use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `releaseGuestAttachments`: `before` and `after` are the thread's `guestShare`.
    pub(crate) fn release_guest_attachments(
        &self,
        command: &Value,
        before: Option<&Value>,
        after: Option<&Value>,
        effects: &mut Effects,
    ) {
        let attachment_ids = released_guest_attachment_ids(
            before.filter(|share| !share.is_null()),
            after.filter(|share| !share.is_null()),
        );
        if attachment_ids.is_empty() {
            return;
        }
        effects.push(PendingOrchestrationEffectV2 {
            id: format!("effect:{}:guest-attachment.cleanup", command_id(command)),
            command_id: command_id(command).to_owned(),
            thread_id: required(command, "threadId").to_owned(),
            request: OrchestrationEffectRequestV2::AttachmentCleanup {
                attachment_ids,
                skip_referenced: None,
            },
            available_at: None,
        });
    }
}
