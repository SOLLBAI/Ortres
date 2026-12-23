#![allow(dead_code)]

//! Port of `apps/server/src/provider/acp/AntigravityAcpSupport.ts` lines 335–551 (part 2): the
//! prompt's content blocks. Files the agent cannot take natively stay paths in the prompt's text.

use std::path::Path;

use futures::future::BoxFuture;
use reqwest::Url;
use serde_json::{Value, json};
use tokio::io::AsyncReadExt;

use super::{invalid_params, js_trim};
use crate::antigravity_auth_support::AcpErrorSurface;
use crate::provider::user_input_attachments::ChatAttachment;

const IMAGE_MIME_TYPES: &[&str] = &["image/bmp", "image/jpeg", "image/png", "image/webp"];
const AUDIO_MIME_TYPES: &[&str] = &[
    "audio/aac",
    "audio/flac",
    "audio/mp3",
    "audio/mpeg",
    "audio/mp4",
    "audio/m4a",
    "audio/x-m4a",
    "audio/ogg",
    "audio/wav",
    "audio/x-wav",
    "audio/webm",
];
const ANTIGRAVITY_MAX_AUDIO_ATTACHMENT_BYTES: u64 = 20 * 1024 * 1024;
const TEXT_MIME_TYPES: &[&str] = &[
    "application/json",
    "application/ld+json",
    "application/javascript",
    "application/typescript",
    "application/xml",
    "application/yaml",
    "application/x-yaml",
    "application/x-sh",
];
const TEXT_FILE_EXTENSIONS: &[&str] = &[
    ".txt", ".md", ".mdx", ".json", ".jsonl", ".yaml", ".yml", ".toml", ".xml", ".csv", ".tsv",
    ".js", ".jsx", ".mjs", ".cjs", ".ts", ".tsx", ".html", ".css", ".scss", ".less", ".py", ".rs",
    ".go", ".java", ".kt", ".swift", ".c", ".h", ".cc", ".cpp", ".hpp", ".cs", ".rb", ".php",
    ".sh", ".bash", ".zsh", ".sql", ".graphql", ".svelte", ".vue", ".log", ".diff", ".patch",
    ".ini", ".conf",
];
const ANTIGRAVITY_MAX_TEXT_ATTACHMENT_BYTES: u64 = 1024 * 1024;
/// `PROVIDER_SEND_TURN_MAX_IMAGE_BYTES`.
const PROVIDER_SEND_TURN_MAX_IMAGE_BYTES: u64 = 10 * 1024 * 1024;
/// `MAX_TOTAL_ATTACHMENT_BYTES`: `PROVIDER_SEND_TURN_MAX_FILE_BYTES`.
const MAX_TOTAL_ATTACHMENT_BYTES: u64 = 50 * 1024 * 1024;

/// The `FileSystem` calls a prompt makes.
pub trait PromptFiles: Send + Sync {
    /// The size of a regular file, or `None` for anything else.
    fn file_size<'a>(&'a self, path: &'a str) -> BoxFuture<'a, std::io::Result<Option<u64>>>;
    /// At most `limit` bytes from the start.
    fn read<'a>(&'a self, path: &'a str, limit: u64) -> BoxFuture<'a, std::io::Result<Vec<u8>>>;
}

/// The files of this machine.
pub struct LocalPromptFiles;

impl PromptFiles for LocalPromptFiles {
    fn file_size<'a>(&'a self, path: &'a str) -> BoxFuture<'a, std::io::Result<Option<u64>>> {
        Box::pin(async move {
            let info = tokio::fs::metadata(path).await?;
            Ok(info.is_file().then_some(info.len()))
        })
    }

    fn read<'a>(&'a self, path: &'a str, limit: u64) -> BoxFuture<'a, std::io::Result<Vec<u8>>> {
        Box::pin(async move {
            let mut bytes = Vec::new();
            let file = tokio::fs::File::open(path).await?;
            file.take(limit).read_to_end(&mut bytes).await?;
            Ok(bytes)
        })
    }
}

/// The input of `buildAntigravityPrompt`.
pub struct AntigravityPromptInput<'a> {
    pub input: Option<&'a str>,
    pub attachments: &'a [ChatAttachment],
    pub resolve_attachment_path: &'a (dyn Fn(&ChatAttachment) -> Option<String> + Send + Sync),
    /// `AgentCapabilities["promptCapabilities"]`.
    pub prompt_capabilities: Option<&'a Value>,
}

/// `path.extname(name).toLowerCase()`.
fn lower_extension(name: &str) -> String {
    let base = name.rsplit(std::path::is_separator).next().unwrap_or(name);
    base.rfind('.')
        .filter(|&dot| dot > 0)
        .map(|dot| base[dot..].to_lowercase())
        .unwrap_or_default()
}

/// `path.toFileUrl(path).href`.
fn file_url(path: &str) -> Option<String> {
    let absolute = std::path::absolute(Path::new(path)).ok()?;
    Url::from_file_path(absolute).ok().map(String::from)
}

fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut encoded = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let byte = |index: usize| u32::from(chunk.get(index).copied().unwrap_or(0));
        let group = byte(0) << 16 | byte(1) << 8 | byte(2);
        for index in 0..4 {
            encoded.push(if index <= chunk.len() {
                char::from(ALPHABET[(group >> (18 - 6 * index) & 0x3f) as usize])
            } else {
                '='
            });
        }
    }
    encoded
}

/// `new TextDecoder(encoding, { fatal: true }).decode(bytes)`, or the encoding it is not.
fn decode_text(bytes: &[u8]) -> Result<String, &'static str> {
    let utf16 = |encoding: &'static str, unit: fn([u8; 2]) -> u16| {
        let (pairs, rest) = bytes[2..].as_chunks::<2>();
        if !rest.is_empty() {
            return Err(encoding);
        }
        char::decode_utf16(pairs.iter().map(|pair| unit(*pair)))
            .collect::<Result<String, _>>()
            .map_err(|_| encoding)
    };
    match bytes {
        [0xff, 0xfe, ..] => utf16("UTF-16LE", u16::from_le_bytes),
        [0xfe, 0xff, ..] => utf16("UTF-16BE", u16::from_be_bytes),
        _ => std::str::from_utf8(bytes)
            .map(|text| text.strip_prefix('\u{feff}').unwrap_or(text).to_owned())
            .map_err(|_| "UTF-8"),
    }
}

/// `buildAntigravityPrompt`: ACP `ContentBlock`s.
pub async fn build_antigravity_prompt(
    files: &dyn PromptFiles,
    input: AntigravityPromptInput<'_>,
) -> Result<Vec<Value>, AcpErrorSurface> {
    let supports = |capability: &str| {
        input
            .prompt_capabilities
            .and_then(|capabilities| capabilities.get(capability))
            == Some(&Value::Bool(true))
    };
    let mut blocks = Vec::new();
    let text = js_trim(input.input.unwrap_or_default());
    if !text.is_empty() {
        blocks.push(json!({ "type": "text", "text": text }));
    }
    let mut total_bytes: u64 = 0;

    for attachment in input.attachments {
        let name = &attachment.name;
        let is_file = attachment.attachment_type == "file";
        let is_image = attachment.attachment_type == "image";
        // The text already carries the path; keep folded pastes lazy so agents can search without
        // embedding the whole file.
        let is_pasted_text = is_file
            && attachment
                .source
                .as_ref()
                .and_then(|source| source.get("_tag"))
                .and_then(Value::as_str)
                == Some("pasted-text");
        let essence = attachment.mime_type.split(';').next().unwrap_or_default();
        let mime_type = js_trim(essence).to_lowercase();
        let image = is_image && IMAGE_MIME_TYPES.contains(&mime_type.as_str());
        let audio = is_file && AUDIO_MIME_TYPES.contains(&mime_type.as_str());
        let pdf = is_file && mime_type == "application/pdf";
        let text_file = is_file
            && (mime_type.starts_with("text/")
                || TEXT_MIME_TYPES.contains(&mime_type.as_str())
                || TEXT_FILE_EXTENSIONS.contains(&lower_extension(name).as_str()));
        let is_path_only = (is_image && (!image || !supports("image")))
            || (is_file
                && (is_pasted_text
                    || if audio {
                        !supports("audio")
                    } else {
                        !(pdf || text_file) || !supports("embeddedContext")
                    }));
        let invalid = || invalid_params(format!("Invalid attachment '{name}'."));
        let unreadable = || invalid_params(format!("Could not read attachment '{name}'."));
        let path = (input.resolve_attachment_path)(attachment)
            .filter(|path| !path.is_empty())
            .ok_or_else(invalid)?;
        let size = files
            .file_size(&path)
            .await
            .ok()
            .flatten()
            .ok_or_else(unreadable)?;
        if is_path_only {
            continue;
        }
        let limit = if image {
            PROVIDER_SEND_TURN_MAX_IMAGE_BYTES
        } else if audio {
            ANTIGRAVITY_MAX_AUDIO_ATTACHMENT_BYTES
        } else if pdf {
            MAX_TOTAL_ATTACHMENT_BYTES
        } else {
            ANTIGRAVITY_MAX_TEXT_ATTACHMENT_BYTES
        };
        if size > limit || total_bytes + size > MAX_TOTAL_ATTACHMENT_BYTES {
            if is_file {
                continue;
            }
            return Err(invalid_params(format!(
                "Image '{name}' is too large. Antigravity accepts images up to 10 MiB and 50 MiB of native attachments per message."
            )));
        }
        let uri = file_url(&path).ok_or_else(invalid)?;
        if pdf {
            total_bytes += size;
            blocks.push(json!({
                "type": "resource_link",
                "uri": uri,
                "name": name,
                "mimeType": mime_type,
                "size": size,
            }));
            continue;
        }
        let bytes = files
            .read(&path, limit + 1)
            .await
            .map_err(|_| unreadable())?;
        let length = bytes.len() as u64;
        total_bytes += length;
        if length > limit || total_bytes > MAX_TOTAL_ATTACHMENT_BYTES {
            return Err(invalid_params(format!(
                "Attachment '{name}' changed while being read and is too large."
            )));
        }
        blocks.push(if image || audio {
            json!({
                "type": if image { "image" } else { "audio" },
                "data": base64(&bytes),
                "mimeType": mime_type,
            })
        } else {
            let decoded = decode_text(&bytes).map_err(|encoding| {
                invalid_params(format!(
                    "Attachment '{name}' is not a {encoding} text file."
                ))
            })?;
            if decoded.contains('\0') {
                return Err(invalid_params(format!(
                    "Attachment '{name}' contains binary data."
                )));
            }
            json!({
                "type": "resource",
                "resource": { "uri": uri, "mimeType": mime_type, "text": decoded },
            })
        });
    }
    if blocks.is_empty() {
        return Err(invalid_params(
            "A turn requires text or supported attachments.".to_owned(),
        ));
    }
    Ok(blocks)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::fs::File;
    use std::path::PathBuf;

    use pretty_assertions::assert_eq;
    use tempfile::TempDir;

    use super::*;

    const MIB: u64 = 1024 * 1024;

    fn attachment(kind: &str, id: &str, name: &str, mime_type: &str) -> ChatAttachment {
        ChatAttachment {
            attachment_type: kind.to_owned(),
            id: id.to_owned(),
            name: name.to_owned(),
            mime_type: mime_type.to_owned(),
            size_bytes: 1,
            source: None,
        }
    }

    fn image_attachment() -> ChatAttachment {
        attachment("image", "image-1", "screen.png", "image/png")
    }

    fn text_attachment() -> ChatAttachment {
        attachment("file", "text-1", "example.tsx", "application/octet-stream")
    }

    fn pdf_attachment() -> ChatAttachment {
        attachment("file", "pdf-1", "report.pdf", "application/pdf")
    }

    fn all_capabilities() -> Value {
        json!({ "image": true, "audio": true, "embeddedContext": true })
    }

    struct Fixture(TempDir);

    impl Fixture {
        fn new() -> Self {
            Self(tempfile::tempdir().unwrap())
        }

        fn path(&self, attachment: &ChatAttachment) -> PathBuf {
            self.0.path().join(&attachment.id)
        }

        fn text(&self, attachment: &ChatAttachment) -> String {
            self.path(attachment).to_str().unwrap().to_owned()
        }

        fn uri(&self, attachment: &ChatAttachment) -> String {
            Url::from_file_path(self.path(attachment)).unwrap().into()
        }

        fn write(&self, attachment: &ChatAttachment, content: impl AsRef<[u8]>) {
            std::fs::write(self.path(attachment), content).unwrap();
        }

        /// A sparse file.
        fn size(&self, attachment: &ChatAttachment, size: u64) {
            let file = File::create(self.path(attachment)).unwrap();
            file.set_len(size).unwrap();
        }

        async fn build_with(
            &self,
            files: &dyn PromptFiles,
            input: Option<&str>,
            attachments: &[ChatAttachment],
            prompt_capabilities: Option<&Value>,
        ) -> Result<Vec<Value>, AcpErrorSurface> {
            let input = AntigravityPromptInput {
                input,
                attachments,
                resolve_attachment_path: &|attachment| Some(self.text(attachment)),
                prompt_capabilities,
            };
            build_antigravity_prompt(files, input).await
        }

        async fn build(
            &self,
            input: Option<&str>,
            attachments: &[ChatAttachment],
        ) -> Result<Vec<Value>, AcpErrorSurface> {
            let capabilities = all_capabilities();
            self.build_with(&LocalPromptFiles, input, attachments, Some(&capabilities))
                .await
        }

        async fn error(&self, input: Option<&str>, attachments: &[ChatAttachment]) -> String {
            invalid_message(self.build(input, attachments).await)
        }

        fn link(&self, attachment: &ChatAttachment, size: u64) -> Value {
            json!({
                "type": "resource_link",
                "uri": self.uri(attachment),
                "name": attachment.name,
                "mimeType": "application/pdf",
                "size": size,
            })
        }
    }

    fn invalid_message(result: Result<Vec<Value>, AcpErrorSurface>) -> String {
        let Err(AcpErrorSurface::Request(error)) = result else {
            panic!("expected a request error");
        };
        assert_eq!(error.code, -32602);
        error.error_message
    }

    fn text_block(text: &str) -> Value {
        json!({ "type": "text", "text": text })
    }

    /// Fails the test when a file is read.
    struct Unread;

    impl PromptFiles for Unread {
        fn file_size<'a>(&'a self, path: &'a str) -> BoxFuture<'a, std::io::Result<Option<u64>>> {
            LocalPromptFiles.file_size(path)
        }
        fn read<'a>(&'a self, _: &'a str, _: u64) -> BoxFuture<'a, std::io::Result<Vec<u8>>> {
            panic!("path attachments must not be read into the prompt")
        }
    }

    /// Writes `content` to `path` right after its size was read.
    struct GrowsAfterStat {
        path: String,
        content: &'static str,
    }

    impl PromptFiles for GrowsAfterStat {
        fn file_size<'a>(&'a self, path: &'a str) -> BoxFuture<'a, std::io::Result<Option<u64>>> {
            Box::pin(async move {
                let size = LocalPromptFiles.file_size(path).await;
                if path == self.path {
                    std::fs::write(path, self.content).unwrap();
                }
                size
            })
        }
        fn read<'a>(
            &'a self,
            path: &'a str,
            limit: u64,
        ) -> BoxFuture<'a, std::io::Result<Vec<u8>>> {
            LocalPromptFiles.read(path, limit)
        }
    }

    #[tokio::test]
    async fn sends_image_bytes_as_native_image_content_alongside_the_user_prompt() {
        let fixture = Fixture::new();
        // A 1x1 PNG.
        let bytes = [
            0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x04, 0x00, 0x00,
            0x00, 0xb5, 0x1c, 0x0c, 0x02, 0x00, 0x00, 0x00, 0x0b, 0x49, 0x44, 0x41, 0x54, 0x78,
            0xda, 0x63, 0xfc, 0xff, 0x1f, 0x00, 0x03, 0x03, 0x02, 0x00, 0xef, 0xa3, 0x63, 0xd9,
            0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
        ];
        fixture.write(&image_attachment(), bytes);
        let prompt = fixture
            .build(Some("  Explain this image.  "), &[image_attachment()])
            .await
            .unwrap();
        assert_eq!(
            prompt,
            [
                text_block("Explain this image."),
                json!({
                    "type": "image",
                    "data": "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jY9kAAAAASUVORK5CYII=",
                    "mimeType": "image/png",
                }),
            ]
        );
    }

    #[tokio::test]
    async fn embeds_code_from_the_selected_environment_and_keeps_the_upload_in_place() {
        let source = "  const name = \"caf\u{e9} 🚀\";\r\n";
        let utf16 = |bytes: fn(u16) -> [u8; 2]| -> Vec<u8> {
            format!("\u{feff}{source}")
                .encode_utf16()
                .flat_map(bytes)
                .collect()
        };
        for bytes in [
            source.as_bytes().to_vec(),
            utf16(u16::to_le_bytes),
            utf16(u16::to_be_bytes),
        ] {
            let selected = Fixture::new();
            let other = Fixture::new();
            selected.write(&text_attachment(), &bytes);
            other.write(&text_attachment(), "Different environment.");
            let prompt = selected.build(None, &[text_attachment()]).await.unwrap();
            assert_eq!(
                prompt,
                [json!({
                    "type": "resource",
                    "resource": {
                        "uri": selected.uri(&text_attachment()),
                        "mimeType": "application/octet-stream",
                        "text": source,
                    },
                })]
            );
            assert_eq!(
                std::fs::read(selected.path(&text_attachment())).unwrap(),
                bytes
            );
            assert_eq!(std::fs::read_dir(selected.0.path()).unwrap().count(), 1);
        }
    }

    #[tokio::test]
    async fn keeps_folded_clipboard_text_out_of_native_context() {
        let fixture = Fixture::new();
        let pasted = ChatAttachment {
            source: Some(json!({ "_tag": "pasted-text" })),
            ..attachment("file", "text-1", "pasted-text.txt", "text/plain")
        };
        fixture.write(&pasted, "A very large crash report");
        let input = "Inspect the pasted text only as needed.";
        assert_eq!(
            fixture.build(Some(input), &[pasted]).await.unwrap(),
            [text_block(input)]
        );
    }

    #[tokio::test]
    async fn keeps_other_files_as_paths_without_reading_or_spending_the_media_budget() {
        for (name, mime_type, size) in [
            ("archive.zip", "application/zip", 50 * MIB),
            ("clip.mp4", "video/mp4", 50 * MIB),
            ("recording.aiff", "audio/aiff", 50 * MIB),
            ("large.pdf", "application/pdf", 75_000_000),
            ("large.txt", "text/plain", MIB + 1),
            ("large.wav", "audio/wav", 20 * MIB + 1),
        ] {
            let fixture = Fixture::new();
            let file = attachment("file", "text-1", name, mime_type);
            fixture.size(&file, size);
            fixture.size(&pdf_attachment(), 50 * MIB);
            let input = format!("Inspect the file at {}", fixture.text(&file));
            let prompt = fixture
                .build_with(
                    &Unread,
                    Some(&input),
                    &[file, pdf_attachment()],
                    Some(&all_capabilities()),
                )
                .await
                .unwrap();
            assert_eq!(
                prompt,
                [
                    text_block(&input),
                    fixture.link(&pdf_attachment(), 50 * MIB)
                ],
                "{name}"
            );
        }
    }

    #[tokio::test]
    async fn keeps_attachments_path_only_when_native_prompt_capabilities_are_absent() {
        for capabilities in [
            None,
            Some(json!({})),
            Some(json!({ "image": false, "audio": false, "embeddedContext": false })),
        ] {
            let fixture = Fixture::new();
            let attachments = [
                image_attachment(),
                attachment("image", "unsupported-gif", "animation.gif", "image/gif"),
                pdf_attachment(),
                text_attachment(),
                attachment("file", "unsupported-audio", "audio.wav", "audio/wav"),
            ];
            for (attachment, content) in attachments
                .iter()
                .zip(["pixels", "GIF89a", "%PDF-1.7", "hello", "RIFF"])
            {
                fixture.write(attachment, content);
            }
            let paths: Vec<_> = attachments.iter().map(|file| fixture.text(file)).collect();
            let input = format!("Read {}", paths.join(", "));
            let prompt = fixture
                .build_with(&Unread, Some(&input), &attachments, capabilities.as_ref())
                .await
                .unwrap();
            assert_eq!(prompt, [text_block(&input)]);
            let prompt = fixture
                .build_with(&Unread, Some("Continue"), &[], capabilities.as_ref())
                .await
                .unwrap();
            assert_eq!(prompt, [text_block("Continue")]);
        }
    }

    #[tokio::test]
    async fn sends_supported_audio_files_as_native_audio_content() {
        for mime_type in ["audio/wav", "audio/wav;codecs=1", "Audio/WAV \t; codecs=1"] {
            let fixture = Fixture::new();
            let audio = attachment("file", "recording-1", "recording.wav", mime_type);
            fixture.write(&audio, "RIFF....WAVEfmt ");
            let prompt = fixture
                .build(Some("Transcribe this."), &[audio])
                .await
                .unwrap();
            assert_eq!(
                prompt,
                [
                    text_block("Transcribe this."),
                    json!({
                        "type": "audio",
                        "data": "UklGRi4uLi5XQVZFZm10IA==",
                        "mimeType": "audio/wav",
                    }),
                ]
            );
        }
    }

    #[tokio::test]
    async fn keeps_unsupported_image_formats_path_only() {
        let fixture = Fixture::new();
        let gif = attachment("image", "image-1", "animation.gif", "image/gif");
        fixture.write(&gif, "GIF89a");
        let input = format!("Analyze the image at {}", fixture.text(&gif));
        let prompt = fixture
            .build_with(
                &Unread,
                Some(&input),
                &[gif],
                Some(&json!({ "image": true })),
            )
            .await
            .unwrap();
        assert_eq!(prompt, [text_block(&input)]);
    }

    #[tokio::test]
    async fn rejects_oversized_images_using_file_size_instead_of_upload_metadata() {
        let fixture = Fixture::new();
        fixture.size(&image_attachment(), PROVIDER_SEND_TURN_MAX_IMAGE_BYTES + 1);
        let error = fixture
            .error(Some("Read this attachment."), &[image_attachment()])
            .await;
        assert!(error.contains("'screen.png' is too large"), "{error}");
    }

    #[tokio::test]
    async fn keeps_pdf_overflow_on_the_file_path_route() {
        let fixture = Fixture::new();
        let first = pdf_attachment();
        let second = attachment("file", "pdf-1-second", "second.pdf", "application/pdf");
        let attachments = [first.clone(), second.clone()];
        fixture.size(&first, 25 * MIB);
        fixture.size(&second, 25 * MIB);
        let input = format!(
            "Read {} and {}",
            fixture.text(&first),
            fixture.text(&second)
        );
        let prompt = fixture.build(Some(&input), &attachments).await.unwrap();
        assert_eq!(
            prompt,
            [
                text_block(&input),
                fixture.link(&first, 25 * MIB),
                fixture.link(&second, 25 * MIB),
            ]
        );
        fixture.size(&second, 25 * MIB + 1);
        let prompt = fixture.build(Some(&input), &attachments).await.unwrap();
        assert_eq!(prompt, [text_block(&input), fixture.link(&first, 25 * MIB)]);
    }

    #[tokio::test]
    async fn still_rejects_images_when_the_native_budget_is_full() {
        let fixture = Fixture::new();
        fixture.size(&pdf_attachment(), 50 * MIB);
        fixture.write(&image_attachment(), [1]);
        let error = fixture
            .error(
                Some("Inspect both attachments."),
                &[pdf_attachment(), image_attachment()],
            )
            .await;
        assert!(error.contains("'screen.png' is too large"), "{error}");
    }

    #[tokio::test]
    async fn rejects_aggregate_overflow_when_a_text_upload_grows_after_its_size_check() {
        let fixture = Fixture::new();
        fixture.size(&pdf_attachment(), 50 * MIB - 1);
        fixture.write(&text_attachment(), "a");
        let files = GrowsAfterStat {
            path: fixture.text(&text_attachment()),
            content: "ab",
        };
        let result = fixture
            .build_with(
                &files,
                None,
                &[pdf_attachment(), text_attachment()],
                Some(&all_capabilities()),
            )
            .await;
        assert_eq!(
            invalid_message(result),
            "Attachment 'example.tsx' changed while being read and is too large."
        );
    }

    #[tokio::test]
    async fn rejects_binary_data_disguised_as_code() {
        for (bytes, message) in [
            (&[0x80][..], "is not a UTF-8 text file"),
            (&[0xff, 0xfe, 0x61], "is not a UTF-16LE text file"),
            (&[0xfe, 0xff, 0x00, 0x00], "contains binary data"),
            (&[0x61, 0, 0x62], "contains binary data"),
        ] {
            let fixture = Fixture::new();
            fixture.write(&text_attachment(), bytes);
            let error = fixture.error(None, &[text_attachment()]).await;
            assert!(error.contains(message), "{error}");
        }
    }

    #[tokio::test]
    async fn reports_a_missing_upload_instead_of_sending_only_the_remaining_text() {
        let fixture = Fixture::new();
        let error = fixture
            .error(Some("Read this image."), &[image_attachment()])
            .await;
        assert_eq!(error, "Could not read attachment 'screen.png'.");
    }

    #[tokio::test]
    async fn rejects_an_unresolved_attachment_and_an_empty_turn() {
        let input = AntigravityPromptInput {
            input: Some("Read it."),
            attachments: &[image_attachment()],
            resolve_attachment_path: &|_| None,
            prompt_capabilities: None,
        };
        let result = build_antigravity_prompt(&LocalPromptFiles, input).await;
        assert_eq!(invalid_message(result), "Invalid attachment 'screen.png'.");
        assert_eq!(
            Fixture::new().error(Some(" \n"), &[]).await,
            "A turn requires text or supported attachments."
        );
    }

    #[test]
    fn reads_the_extension_of_the_name() {
        assert_eq!(lower_extension("Example.TSX"), ".tsx");
        assert_eq!(lower_extension(".conf"), "");
        assert_eq!(lower_extension("folder.d/Makefile"), "");
    }
}
