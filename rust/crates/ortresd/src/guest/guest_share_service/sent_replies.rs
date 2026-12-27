//! The image replies each share's guest stream has sent, in its opening snapshot or live, so an
//! image loads while the guest's page can show its reply, inherited ones included. Keyed by share,
//! so a new link on the thread starts empty.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use indexmap::IndexMap;
use ortres_shared::markdown_pipeline::chat_markdown_image_sources;
use serde_json::Value;

use crate::guest_attachments::has_image_syntax;

/// Shares whose sent image replies are kept. Past it, those with no open guest stream are dropped,
/// oldest first.
const SHARED_THREAD_REPLIES_LIMIT: usize = 64;

/// A reply a guest's stream sent, with its image sources once a media request parsed them.
pub(super) struct SentReply {
    pub text: String,
    sources: OnceLock<Arc<[String]>>,
}

impl SentReply {
    pub fn sources(&self) -> Arc<[String]> {
        let parse = || chat_markdown_image_sources(&self.text).into();
        Arc::clone(self.sources.get_or_init(parse))
    }
}

#[derive(Default)]
struct SharedReplies {
    open_streams: usize,
    /// By thread and item id.
    replies: HashMap<(String, String), Arc<SentReply>>,
}

#[derive(Default)]
pub(super) struct SentReplies(Mutex<IndexMap<String, SharedReplies>>);

/// `sentRecord`.
fn record<'a>(
    shares: &'a mut IndexMap<String, SharedReplies>,
    share_id: &str,
) -> &'a mut SharedReplies {
    if !shares.contains_key(share_id) {
        let excess = (shares.len() + 1).saturating_sub(SHARED_THREAD_REPLIES_LIMIT);
        let closed = shares.iter().filter(|(_, share)| share.open_streams == 0);
        let dropped: Vec<_> = closed.take(excess).map(|(id, _)| id.clone()).collect();
        for id in dropped {
            shares.shift_remove(&id);
        }
    }
    shares.entry(share_id.to_owned()).or_default()
}

impl SentReplies {
    fn shares(&self) -> MutexGuard<'_, IndexMap<String, SharedReplies>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `rememberSent`: a reply edited to drop its images stops allowing them.
    pub fn remember<'a>(&self, share_id: &str, items: impl IntoIterator<Item = &'a Value>) {
        let mut shares = self.shares();
        for item in items {
            let (Some("assistant_message"), Some(thread_id), Some(item_id), Some(text)) = (
                item["type"].as_str(),
                item["threadId"].as_str(),
                item["id"].as_str(),
                item["text"].as_str(),
            ) else {
                continue;
            };
            let key = (thread_id.to_owned(), item_id.to_owned());
            if has_image_syntax(text) {
                let reply = Arc::new(SentReply {
                    text: text.to_owned(),
                    sources: OnceLock::new(),
                });
                record(&mut shares, share_id).replies.insert(key, reply);
            } else if let Some(share) = shares.get_mut(share_id) {
                share.replies.remove(&key);
            }
        }
    }

    pub fn of_share(&self, share_id: &str) -> Vec<Arc<SentReply>> {
        let shares = self.shares();
        let share = shares.get(share_id);
        share.map_or_else(Vec::new, |share| share.replies.values().cloned().collect())
    }

    /// Keeps the share's record until the answer is dropped.
    pub fn open(self: &Arc<Self>, share_id: &str) -> OpenStream {
        record(&mut self.shares(), share_id).open_streams += 1;
        OpenStream {
            sent: Arc::clone(self),
            share_id: share_id.to_owned(),
        }
    }
}

/// A guest stream that is running.
pub(super) struct OpenStream {
    sent: Arc<SentReplies>,
    share_id: String,
}

impl OpenStream {
    pub fn remember<'a>(&self, items: impl IntoIterator<Item = &'a Value>) {
        self.sent.remember(&self.share_id, items);
    }
}

impl Drop for OpenStream {
    fn drop(&mut self) {
        if let Some(share) = self.sent.shares().get_mut(&self.share_id) {
            share.open_streams = share.open_streams.saturating_sub(1);
        }
    }
}
