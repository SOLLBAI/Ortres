//! What a guest's page loads besides its stream. Each read checks the session first and answers
//! only from the shared thread.

use std::sync::Arc;

use futures::StreamExt;
use futures::future::ready;
use futures::stream::BoxStream;
use ortres_orchestration::command_output_hub::{CommandOutputFrame, CommandOutputTarget};
use ortres_provider::provider_acp::server_adapter::compact_tool_output::html_render_from_tool_item;
use ortres_store::thread_attachment_ids::RenderItem;
use ortres_store::thread_projection_wire::project_turn_item_for_detail;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use ortres_store::timeline_page::TimelinePageOptions;
use ortres_store::tool_output_attachments::thread_html_render_attachment_ids;
use serde_json::{Value, json};

use super::access::{Shared, TokenKind};
use super::stream::{row_items, rows_without_file_text, without_file_text};
use super::submit::inspect_file;
use super::{GuestShareAccessError, GuestShareService};
use crate::assets::attachment_upload::resolve_attachment_path_by_id;
use crate::guest_attachments::{
    guest_host_image_type, matches_image_signature, replies_show_image_with,
};
use crate::provider::user_input_attachments::resolve_attachment_path;

/// The file of an HTML render in the shared thread.
pub struct GuestRender {
    pub path: String,
    pub title: String,
}

pub struct GuestAttachment {
    pub path: String,
    /// The encoded `ChatAttachment`.
    pub attachment: Value,
}

pub struct GuestMedia {
    pub path: String,
    pub mime_type: &'static str,
}

fn attachment_among<'a>(
    messages: impl IntoIterator<Item = &'a Value>,
    attachment_id: &str,
) -> Option<Value> {
    messages
        .into_iter()
        .flat_map(|message| message["attachments"].as_array().into_iter().flatten())
        .find(|attachment| attachment["id"] == attachment_id)
        .cloned()
}

fn unavailable<E>(_cause: E) -> GuestShareAccessError {
    GuestShareAccessError::Unavailable
}

impl GuestShareService {
    async fn shared(&self, session: &str) -> Result<Shared, GuestShareAccessError> {
        self.access.authorize(session, TokenKind::Session).await
    }

    /// The items of a page of the timeline. Only a fork has some that are not its own: it shows its
    /// source's earlier items, which stay in the source thread.
    async fn inherited(
        &self,
        shared: &Shared,
        options: TimelinePageOptions,
    ) -> Result<Vec<Value>, GuestShareAccessError> {
        if shared.thread["forkedFrom"].is_null() {
            return Ok(Vec::new());
        }
        let orchestrator = &self.access.orchestrator;
        let page = orchestrator.get_timeline_page(&shared.thread_id, &options);
        let rows = page.await.map_err(unavailable)?.items;
        Ok(rows.into_iter().map(|mut row| row["item"].take()).collect())
    }

    /// An item of the shared thread, read after the session check.
    async fn thread_item(
        &self,
        session: &str,
        item_id: &str,
    ) -> Result<(Shared, Value), GuestShareAccessError> {
        let shared = self.shared(session).await?;
        let own = self
            .access
            .orchestrator
            .get_turn_item(&shared.thread_id, item_id)
            .await
            .map_err(unavailable)?;
        let item = match own {
            Some(item) => Some(item),
            None => {
                let options = TimelinePageOptions {
                    item_id: Some(item_id.to_owned()),
                    limit: 1.0,
                    ..TimelinePageOptions::default()
                };
                self.inherited(&shared, options).await?.into_iter().next()
            }
        };
        let item = item.ok_or(GuestShareAccessError::Unavailable)?;
        Ok((shared, item))
    }

    /// `render`.
    pub async fn render(
        &self,
        session: &str,
        item_id: &str,
    ) -> Result<GuestRender, GuestShareAccessError> {
        let (_, item) = self.thread_item(session, item_id).await?;
        if item["type"] != "dynamic_tool" {
            return Err(GuestShareAccessError::Unavailable);
        }
        let reference = html_render_from_tool_item(item["toolName"].as_str(), item.get("output"));
        let rendered = RenderItem {
            tool_name: item["toolName"].as_str().map(str::to_owned),
            output: item.get("output").cloned(),
        };
        let owner = item["threadId"].as_str().unwrap_or_default();
        let ids = thread_html_render_attachment_ids(owner, &[rendered]);
        let path = ids
            .first()
            .and_then(|id| resolve_attachment_path_by_id(&self.attachments_dir, id));
        let (Some(reference), Some(path)) = (reference, path) else {
            return Err(GuestShareAccessError::Unavailable);
        };
        Ok(GuestRender {
            path,
            title: reference.title,
        })
    }

    /// `item`: the encoded `OrchestrationV2GetTurnItemResult`, as the owner's expanded row loads
    /// it, without file diffs.
    pub async fn item(&self, session: &str, item_id: &str) -> Result<Value, GuestShareAccessError> {
        let (_, mut item) = self.thread_item(session, item_id).await?;
        without_file_text(&mut item.clone());
        let _ = &mut item;
        Ok(json!({ "item": project_turn_item_for_detail(item) }))
    }

    /// `history`: the encoded `OrchestrationV2ThreadHistoryPage` of older turns.
    pub async fn history(
        &self,
        session: &str,
        cursor: &str,
    ) -> Result<Value, GuestShareAccessError> {
        let shared = self.shared(session).await?;
        let orchestrator = &self.access.orchestrator;
        let page =
            orchestrator.get_thread_history_page(&shared.thread_id, cursor, None, false, None);
        let mut page = page.await.map_err(unavailable)?;
        self.sent
            .remember(&shared.share_id, row_items(&page["items"]));
        rows_without_file_text(page.get_mut("items"));
        Ok(page)
    }

    /// `commandOutput`: a command's output frames, as the owner's expanded row gets them, until the
    /// link ends. A lost hub stream ends the output; the row reloads it when reopened.
    pub async fn command_output(
        &self,
        session: &str,
        item_id: &str,
    ) -> Result<BoxStream<'static, CommandOutputFrame>, GuestShareAccessError> {
        let (shared, item) = self.thread_item(session, item_id).await?;
        let (Some("command_execution"), Some(thread_id), Some(item_id)) = (
            item["type"].as_str(),
            item["threadId"].as_str(),
            item["id"].as_str(),
        ) else {
            return Err(GuestShareAccessError::Unavailable);
        };
        let frames = self.command_outputs.subscribe(CommandOutputTarget {
            thread_id: thread_id.to_owned(),
            item_id: item_id.to_owned(),
        });
        let access = Arc::clone(&self.access);
        let revoked = access.until_revoked(session.to_owned(), shared.thread_id);
        Ok(frames
            .take_while(|frame| ready(frame.is_ok()))
            .filter_map(|frame| ready(frame.ok()))
            .take_until(Box::pin(revoked))
            .boxed())
    }

    /// `attachment`: a file in the shared thread or one of the share's messages, never a dismissed
    /// one's, whose files are deleted with it.
    pub async fn attachment(
        &self,
        session: &str,
        attachment_id: &str,
    ) -> Result<GuestAttachment, GuestShareAccessError> {
        let shared = self.shared(session).await?;
        let waiting = shared.thread["guestShare"]["messages"].as_array();
        let waiting = waiting.into_iter().flatten();
        let mut found = attachment_among(
            waiting.filter(|message| message["status"] != "none"),
            attachment_id,
        );
        if found.is_none() {
            let records = self.access.orchestrator.get_thread_records(
                &shared.thread_id,
                &[ProjectionRecordField::Messages],
                ProjectionRecordFilter::default(),
            );
            let messages = records.await.map_err(unavailable)?.messages;
            found = attachment_among(&messages, attachment_id);
        }
        if found.is_none() {
            let options = TimelinePageOptions {
                attachment_id: Some(attachment_id.to_owned()),
                limit: 1.0,
                ..TimelinePageOptions::default()
            };
            let items = self.inherited(&shared, options).await?;
            let messages = items.iter().filter(|item| item["type"] == "user_message");
            found = attachment_among(messages, attachment_id);
        }
        let attachment = found.ok_or(GuestShareAccessError::Unavailable)?;
        let path = serde_json::from_value(attachment.clone())
            .ok()
            .and_then(|attachment| resolve_attachment_path(&self.attachments_dir, &attachment))
            .ok_or(GuestShareAccessError::Unavailable)?;
        if !tokio::fs::try_exists(&path).await.unwrap_or(false) {
            return Err(GuestShareAccessError::Unavailable);
        }
        Ok(GuestAttachment { path, attachment })
    }

    /// `media`: an image on the host that an agent reply the guest sees shows, and its type.
    pub async fn media(
        &self,
        session: &str,
        path: &str,
    ) -> Result<GuestMedia, GuestShareAccessError> {
        let shared = self.shared(session).await?;
        let mime_type = guest_host_image_type(path).ok_or(GuestShareAccessError::Unavailable)?;
        let sent = self.sent.of_share(&shared.share_id);
        let shown = {
            let path = path.to_owned();
            // Each sent reply is parsed once, on the first request that needs it.
            tokio::task::spawn_blocking(move || {
                replies_show_image_with(&path, &sent, |reply| &reply.text, |reply| reply.sources())
            })
        };
        if !shown.await.unwrap_or(false) {
            return Err(GuestShareAccessError::Unavailable);
        }
        // The bytes must be the image the name says, as for a guest's own upload.
        let (_, header) = inspect_file(path).await.map_err(unavailable)?;
        if !matches_image_signature(mime_type, &header) {
            return Err(GuestShareAccessError::Unavailable);
        }
        Ok(GuestMedia {
            path: path.to_owned(),
            mime_type,
        })
    }
}
