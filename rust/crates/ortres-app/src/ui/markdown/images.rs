//! Pictures that a message names by a file of its workspace. The server signs an address for
//! the file (`assets.createUrl`); data URLs are decoded by the kit. Pictures from the web do not
//! load: the app has no HTTP client of its own to fetch them with.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::*;
use ortres_client::markdown_images::{MarkdownImageSource, classify_markdown_image_source};
use serde_json::{Value, json};

use crate::data::DataError;
use crate::live;

const MOST_BYTES: usize = 16 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(60);

struct Picture;

impl Asset for Picture {
    /// The thread and the file's absolute path.
    type Source = (String, String);
    type Output = Option<Arc<Image>>;

    fn load(
        (thread, path): Self::Source,
        cx: &mut App,
    ) -> impl Future<Output = Self::Output> + Send + 'static {
        let payload = json!({"resource": {
            "_tag": "media-file",
            "threadId": thread,
            "path": path,
            "disposition": "attachment",
        }});
        let request = live::request(cx, move |data| async move {
            let reply = data.call(None, "assets.createUrl", payload).await?;
            let session = data.environment(None)?.session();
            let session = session.ok_or(DataError::NotConnected)?;
            let url = reply.get("relativeUrl").and_then(Value::as_str);
            let url = url.unwrap_or_default();
            let file = session.http().asset(url, MOST_BYTES, TIMEOUT);
            file.await.map_err(|_| DataError::NotConnected)
        });
        async move {
            let bytes = request.await.ok()?;
            let format = format_of(&bytes)?;
            Some(Arc::new(Image::from_bytes(format, bytes)))
        }
    }
}

/// The format by the file's first bytes: a name can be wrong.
fn format_of(bytes: &[u8]) -> Option<ImageFormat> {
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

/// Where a picture of a message comes from.
pub fn source(url: &SharedUri, thread: Option<&str>, workspace: Option<&str>) -> ImageSource {
    let found = classify_markdown_image_source(Some(&url.to_string()), workspace);
    let (Some(thread), MarkdownImageSource::WorkspaceFile { path, .. }) = (thread, found) else {
        // The kit reads data URLs and leaves what it cannot load empty.
        return url.clone().into();
    };
    let key = (thread.to_owned(), path);
    ImageSource::Custom(Arc::new(move |window, cx| {
        let image = window.use_asset::<Picture>(&key, cx)??;
        image.use_render_image(window, cx).map(Ok)
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui_kit::*` brings its own `test` macro.
    use core::prelude::v1::test;

    #[test]
    fn reads_the_format_from_the_file() {
        assert_eq!(format_of(b"\x89PNG\r\n"), Some(ImageFormat::Png));
        assert_eq!(format_of(b"RIFF\0\0\0\0WEBPVP8 "), Some(ImageFormat::Webp));
        assert_eq!(format_of(b"hello"), None);
    }
}
