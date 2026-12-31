//! Pictures in messages. The server signs a short-lived URL for each (`assets.createUrl`).

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::*;
use serde_json::{Value, json};

use super::view::TimelineView;
use crate::data::{Data, DataError};
use crate::live;

const MAX_FILE_BYTES: usize = 32 * 1024 * 1024;
const FETCH_TIMEOUT: Duration = Duration::from_secs(60);
/// The decoded pictures of messages long out of view are dropped beyond this many.
const MOST_HELD: usize = 24;

#[derive(Clone)]
pub enum Picture {
    Loading,
    Ready(Arc<Image>),
    Failed,
}

/// By attachment, the one used last at the end.
#[derive(Default)]
pub struct Images(Vec<(String, Picture)>);

/// The bytes of an attachment, through the signed address the server gives for it.
pub(crate) async fn attachment_bytes(
    data: &Data,
    id: &str,
    most: usize,
) -> Result<Vec<u8>, DataError> {
    let payload = json!({"resource": {"_tag": "attachment", "attachmentId": id}});
    let reply = data.call(None, "assets.createUrl", payload).await?;
    let session = data.environment(None)?.session();
    let session = session.ok_or(DataError::NotConnected)?;
    let url = reply.get("relativeUrl").and_then(Value::as_str);
    let url = url.unwrap_or_default();
    let file = session.http().asset(url, most, FETCH_TIMEOUT);
    file.await.map_err(|_| DataError::NotConnected)
}

/// The format by the file's first bytes: the name and type sent with it can be wrong.
pub(crate) fn format(bytes: &[u8]) -> Option<ImageFormat> {
    let starts = |magic: &[u8]| bytes.starts_with(magic);
    if starts(b"\x89PNG") {
        Some(ImageFormat::Png)
    } else if starts(b"\xff\xd8\xff") {
        Some(ImageFormat::Jpeg)
    } else if starts(b"GIF8") {
        Some(ImageFormat::Gif)
    } else if starts(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        Some(ImageFormat::Webp)
    } else if starts(b"BM") {
        Some(ImageFormat::Bmp)
    } else {
        let head = String::from_utf8_lossy(bytes.get(..256).unwrap_or(bytes));
        head.contains("<svg").then_some(ImageFormat::Svg)
    }
}

impl Images {
    /// Drops the pictures of attachments that are not of `files`.
    pub fn retain(&mut self, files: &HashSet<&str>, cx: &mut App) {
        self.0.retain(|(id, picture)| {
            let is_kept = files.contains(id.as_str());
            if let (false, Picture::Ready(image)) = (is_kept, picture) {
                image.clone().remove_asset(cx);
            }
            is_kept
        });
    }
}

impl TimelineView {
    /// Shows the pictures of one message large, over the window, starting at `id`.
    pub(super) fn view_picture(
        &mut self,
        files: &[(String, String)],
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut ready = Vec::new();
        let mut at = 0;
        for (file, name) in files {
            if let Picture::Ready(image) = self.picture(file, cx) {
                if file == id {
                    at = ready.len();
                }
                ready.push((name.clone(), image));
            }
        }
        if let Some(composer) = &self.composer {
            composer.update(cx, |composer, cx| {
                composer.view_pictures(ready, at, window, cx);
            });
        }
    }

    /// The picture of an attachment, which is asked for the first time it shows.
    pub(super) fn picture(&mut self, id: &str, cx: &mut Context<Self>) -> Picture {
        let held = &mut self.images.0;
        if let Some(at) = held.iter().position(|(held, _)| held == id) {
            let entry = held.remove(at);
            let picture = entry.1.clone();
            held.push(entry);
            return picture;
        }
        held.push((id.to_owned(), Picture::Loading));
        if held.len() > MOST_HELD
            && let (_, Picture::Ready(image)) = held.remove(0)
        {
            image.remove_asset(cx);
        }
        let id = id.to_owned();
        let asked = id.clone();
        live::run(
            cx,
            move |data| async move { Ok(attachment_bytes(&data, &asked, MAX_FILE_BYTES).await.ok()) },
            move |this, file, cx| {
                let image = file.ok().flatten().and_then(|bytes| {
                    let format = format(&bytes)?;
                    Some(Arc::new(Image::from_bytes(format, bytes)))
                });
                if let Some((_, picture)) = this.images.0.iter_mut().find(|(held, _)| *held == id) {
                    *picture = image.map_or(Picture::Failed, Picture::Ready);
                    cx.notify();
                }
            },
        );
        Picture::Loading
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn reads_the_format_from_the_file() {
        assert_eq!(format(b"\x89PNG\r\n"), Some(ImageFormat::Png));
        assert_eq!(format(b"RIFF\0\0\0\0WEBPVP8 "), Some(ImageFormat::Webp));
        let svg = b"<?xml version=\"1.0\"?><svg/>";
        assert_eq!(format(svg), Some(ImageFormat::Svg));
        assert_eq!(format(b"hello"), None);
    }
}
