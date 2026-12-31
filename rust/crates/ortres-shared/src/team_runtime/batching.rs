//! Messages that wait, with the others to the same agent, to be sent as one request
//! (`replyBatching.ts`).

use super::state::{Message, State, millis};
use crate::js_text::js_trim;

pub struct Batch {
    pub group_id: String,
    pub agent_id: String,
    /// In the order they were sent; the last one's id becomes the request's id.
    pub message_ids: Vec<String>,
    pub text: String,
    pub last_at: String,
}

impl Batch {
    /// When the batch goes out, in milliseconds.
    pub fn due(&self, delay_seconds: f64) -> i64 {
        millis(&self.last_at).unwrap_or_default() + (delay_seconds * 1000.0) as i64
    }
}

/// The messages still waiting to be sent, one batch per team and agent.
pub fn pending_batches(state: &State) -> Vec<Batch> {
    let mut batches: Vec<Batch> = Vec::new();
    for group in &state.groups {
        let first = batches.len();
        for message in state
            .log(&group.id)
            .iter()
            .filter(|message| message.pending)
        {
            let Some(agent_id) = &message.recipient_id else {
                continue;
            };
            let text = js_trim(&message.text);
            match batches[first..]
                .iter_mut()
                .find(|batch| batch.agent_id == *agent_id)
            {
                Some(batch) => {
                    batch.message_ids.push(message.id.clone());
                    batch.text = format!("{}\n\n{text}", batch.text);
                    batch.last_at.clone_from(&message.at);
                }
                None => batches.push(Batch {
                    group_id: group.id.clone(),
                    agent_id: agent_id.clone(),
                    message_ids: vec![message.id.clone()],
                    text: text.to_owned(),
                    last_at: message.at.clone(),
                }),
            }
        }
    }
    batches
}

/// Adds a message to the team chat that waits to be sent.
pub fn queue_message(
    state: &mut State,
    group_id: &str,
    agent_id: &str,
    text: &str,
    id: String,
    at: &str,
) {
    state.log_mut(group_id).push(Message {
        id,
        role: "user".into(),
        text: text.into(),
        at: at.into(),
        recipient_id: Some(agent_id.into()),
        visibility: Some("group".into()),
        pending: true,
        ..Message::default()
    });
    state.updated_at = at.into();
}
