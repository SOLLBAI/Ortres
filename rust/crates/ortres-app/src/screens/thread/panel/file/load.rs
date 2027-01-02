//! Reads a file from the server and turns it into something to look at, away from the window.

use std::sync::Arc;
use std::time::Duration;

use gpui_kit::ImageFormat;
use ortres_client::connection::RpcError;
use ortres_shared::delimited_preview::file_preview_delimiter;
use ortres_shared::file_preview::{
    binary_preview_kind, is_workspace_font_preview_path, is_workspace_video_preview_path,
    office_preview_kind,
};
use ortres_shared::media_preview::{
    is_workspace_audio_preview_path, is_workspace_image_preview_path, media_mime_type,
};
use serde_json::{Value, json};

use super::document::Media;
use super::lines::Lines;
use super::strings;
use super::table::notebook::Notebook;
use super::table::sheet::Sheet;
use crate::data::{Data, DataError};
use crate::screens::thread::panel::shared::{absolute, failure};

/// The most of one file that is held in memory at once.
pub const MOST_BYTES: usize = 32 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(60);

/// How a file is shown, by its name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Text,
    Image(ImageFormat),
    Table(char),
    Notebook,
    /// Shown by another program.
    Outside(Media),
}

impl Kind {
    pub fn of(path: &str) -> Self {
        let name = path.to_lowercase();
        if let Some(format) = is_workspace_image_preview_path(path)
            .then(|| media_mime_type(path))
            .flatten()
            .and_then(|mime| ImageFormat::from_mime_type(&mime))
        {
            return Self::Image(format);
        }
        if let Some(delimiter) = file_preview_delimiter(path, None) {
            return Self::Table(delimiter);
        }
        if is_workspace_video_preview_path(path) {
            return Self::Outside(Media::Video);
        }
        if is_workspace_audio_preview_path(path) {
            return Self::Outside(Media::Audio);
        }
        match office_preview_kind(path, "") {
            Some("ipynb") => return Self::Notebook,
            Some(_) => return Self::Outside(Media::Document),
            None => {}
        }
        // Java starts this archive when it is opened.
        if name.ends_with(".jar") {
            return Self::Outside(Media::Unknown);
        }
        let other = name.ends_with(".pdf")
            || is_workspace_font_preview_path(path)
            || is_workspace_image_preview_path(path)
            || binary_preview_kind(path, "").is_some();
        if other {
            Self::Outside(Media::Document)
        } else {
            Self::Text
        }
    }
}

/// Which file: a path inside `cwd`, or an absolute one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    pub thread_id: String,
    pub cwd: String,
    pub path: String,
}

/// A file of a message has a tab like any other, under `attachment:<id>/<name>`.
const ATTACHMENT: &str = "attachment:";

pub fn attachment_path(id: &str, name: &str) -> String {
    format!("{ATTACHMENT}{id}/{}", name.replace(['/', '\\'], "_"))
}

/// The attachment's id and name, when `path` names one.
pub fn attachment(path: &str) -> Option<(&str, &str)> {
    path.strip_prefix(ATTACHMENT)?.split_once('/')
}

impl Place {
    /// The path on the server; an attachment has none, only its name.
    pub fn absolute(&self) -> String {
        match attachment(&self.path) {
            Some((_, name)) => name.to_owned(),
            None => absolute(&self.cwd, &self.path),
        }
    }
}

pub enum Content {
    /// The whole file, which can be edited.
    Text {
        text: String,
        hash: Option<String>,
    },
    /// Too long to edit here.
    Long(Arc<Lines>),
    Table {
        sheet: Arc<Sheet>,
        source: String,
    },
    Notebook(Arc<Notebook>),
    Image {
        bytes: Vec<u8>,
        format: ImageFormat,
    },
    /// Another program shows it. `size` is known when the bytes were read already.
    Outside(Media, Option<Arc<Vec<u8>>>),
}

struct Text {
    contents: String,
    truncated: bool,
    content_hash: Option<String>,
}

/// `None` stands for a file that is no text.
async fn read_text(data: &Data, place: &Place) -> Result<Option<Text>, String> {
    let payload = json!({ "cwd": place.cwd, "relativePath": place.path });
    match data.call(None, "projects.readFile", payload).await {
        Ok(reply) => Ok(Some(Text {
            contents: reply["contents"].as_str().unwrap_or_default().to_owned(),
            truncated: reply["truncated"].as_bool().unwrap_or(false),
            content_hash: reply["contentHash"].as_str().map(str::to_owned),
        })),
        Err(error) => match read_failure(&error) {
            Some("binary_file") => Ok(None),
            reason => Err(describe(reason, &error)),
        },
    }
}

pub(crate) fn read_failure(error: &DataError) -> Option<&str> {
    let DataError::Rpc {
        error: RpcError::Fail(value),
        ..
    } = error
    else {
        return None;
    };
    value.get("failure").and_then(Value::as_str)
}

fn describe(reason: Option<&str>, error: &DataError) -> String {
    match reason {
        Some("workspace_path_outside_root") => strings::OUTSIDE.to_owned(),
        Some("resolved_path_outside_root") => strings::RESOLVES_OUTSIDE.to_owned(),
        Some("path_not_file") => strings::NOT_A_FILE.to_owned(),
        Some("binary_file") => strings::BINARY.to_owned(),
        Some("operation_failed") => strings::UNREADABLE.to_owned(),
        _ => failure(error),
    }
}

/// The bytes of a file, through the signed address the web app uses too.
pub async fn read_bytes(data: &Data, place: &Place) -> Result<Vec<u8>, String> {
    let resource = match attachment(&place.path) {
        Some((id, _)) => json!({ "_tag": "attachment", "attachmentId": id }),
        None => json!({
            "_tag": "media-file",
            "threadId": place.thread_id,
            "path": place.absolute(),
            "disposition": "attachment",
        }),
    };
    let payload = json!({ "resource": resource });
    let created = data
        .call(None, "assets.createUrl", payload)
        .await
        .map_err(|error| failure(&error))?;
    let url = created["relativeUrl"]
        .as_str()
        .ok_or_else(|| strings::FAILED.to_owned())?;
    let session = data
        .environment(None)
        .map_err(|error| error.to_string())?
        .session()
        .ok_or_else(|| strings::NOT_CONNECTED.to_owned())?;
    session
        .http()
        .asset(url, MOST_BYTES, TIMEOUT)
        .await
        .map_err(|error| error.to_string())
}

/// Reads `place` as what its name says it is.
pub async fn read(data: Arc<Data>, place: Place) -> Result<Content, String> {
    let kind = Kind::of(&place.path);
    match kind {
        Kind::Image(format) => {
            let bytes = read_bytes(&data, &place).await?;
            return Ok(Content::Image { bytes, format });
        }
        // Sound and video can be long, so they are read only when someone opens them.
        Kind::Outside(media @ (Media::Audio | Media::Video)) => {
            return Ok(Content::Outside(media, None));
        }
        Kind::Outside(media) => {
            // The page still offers the web app when the file cannot be read here.
            let bytes = read_bytes(&data, &place).await.ok().map(Arc::new);
            return Ok(Content::Outside(media, bytes));
        }
        Kind::Text | Kind::Table(_) | Kind::Notebook => {}
    }
    if attachment(&place.path).is_some() {
        let bytes = read_bytes(&data, &place).await?;
        return Ok(match String::from_utf8(bytes) {
            // Nothing can be saved back, so it is never put into an editor.
            Ok(contents) => show(kind, contents, true),
            Err(error) => Content::Outside(Media::Unknown, Some(Arc::new(error.into_bytes()))),
        });
    }
    let Some(text) = read_text(&data, &place).await? else {
        let bytes = read_bytes(&data, &place).await.ok().map(Arc::new);
        return Ok(Content::Outside(Media::Unknown, bytes));
    };
    let hash = text.content_hash;
    let contents = if text.truncated {
        // The server cuts a long text; the whole of it comes as a file.
        let bytes = read_bytes(&data, &place).await?;
        String::from_utf8(bytes).map_err(|_| strings::BINARY.to_owned())?
    } else {
        text.contents
    };
    let mut content = show(kind, contents, text.truncated);
    if let Content::Text { hash: slot, .. } = &mut content {
        *slot = hash;
    }
    Ok(content)
}

/// Turns the text of a file into its view. Slow for a large file: never call it while drawing.
pub fn show(kind: Kind, contents: String, long: bool) -> Content {
    match kind {
        Kind::Table(delimiter) => Content::Table {
            sheet: Arc::new(Sheet::read(&contents, delimiter)),
            source: contents,
        },
        Kind::Notebook => match Notebook::read(&contents) {
            Some(notebook) => Content::Notebook(Arc::new(notebook)),
            None => text(contents, long),
        },
        _ => text(contents, long),
    }
}

fn text(contents: String, long: bool) -> Content {
    if long {
        Content::Long(Arc::new(Lines::new(contents)))
    } else {
        Content::Text {
            text: contents,
            hash: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn the_name_says_how_a_file_is_shown() {
        for (path, kind) in [
            ("src/main.rs", Kind::Text),
            ("Makefile", Kind::Text),
            ("a/shot.PNG", Kind::Image(ImageFormat::Png)),
            ("data.csv", Kind::Table(',')),
            ("data.tsv", Kind::Table('\t')),
            ("a.ipynb", Kind::Notebook),
            ("talk.mp4", Kind::Outside(Media::Video)),
            ("song.mp3", Kind::Outside(Media::Audio)),
            ("paper.pdf", Kind::Outside(Media::Document)),
            ("letter.docx", Kind::Outside(Media::Document)),
            ("run.jar", Kind::Outside(Media::Unknown)),
            ("all.zip", Kind::Outside(Media::Document)),
            ("face.woff2", Kind::Outside(Media::Document)),
        ] {
            assert_eq!(Kind::of(path), kind, "{path}");
        }
    }

    #[test]
    fn a_broken_notebook_is_shown_as_text() {
        assert!(matches!(
            show(Kind::Notebook, "{".into(), false),
            Content::Text { .. }
        ));
    }

    #[test]
    fn says_why_a_file_cannot_be_read() {
        let error = |failure: &str| DataError::Rpc {
            method: "projects.readFile".into(),
            error: RpcError::Fail(json!({"failure": failure, "message": "raw"})),
        };
        let outside = error("workspace_path_outside_root");
        assert_eq!(describe(read_failure(&outside), &outside), strings::OUTSIDE);
        let other = error("something_new");
        assert_eq!(describe(read_failure(&other), &other), "raw");
    }
}
