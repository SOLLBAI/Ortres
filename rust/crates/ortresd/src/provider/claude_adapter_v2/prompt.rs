//! The SDK user message of a prompt or a steer: the text, a skill's or a goal's command block,
//! attachments within the native session's budget, and MCP app context.

use std::collections::HashMap;
use std::io::Read as _;

use futures::FutureExt as _;
use ortres_orchestration::orchestrator::parse_goal_command;
use ortres_provider::claude_session_runtime::ClaudePromptReservation;
use ortres_provider::provider_adapter_error::{
    ProviderAdapterFailureReason, ProviderAdapterV2Error,
};
use ortres_provider::provider_adapter_input::ProviderAdapterV2AppContextEntry;
use ortres_provider::provider_muse::server_adapter::launch_host::encode_base64;
use ortres_provider::server_attachment_prompt::provider_message_text_with_attachment_paths;
use ortres_shared::js_text::js_trim;
use serde_json::{Value, json};

use super::{DRIVER, protocol};
use crate::provider::document_text::resolve_extracted_text_path;
use crate::provider::drivers::claude_skill_dispatch::{
    ClaudeSkillDispatch, ClaudeSkillTarget, plan_claude_skill_dispatch,
};
use crate::provider::user_input_attachments::{ChatAttachment, resolve_attachment_path};

const SUPPORTED_IMAGE_MIME_TYPES: [&str; 4] =
    ["image/gif", "image/jpeg", "image/png", "image/webp"];
const MAX_PDF_BYTES: i64 = 20 * 1024 * 1024;

/// What the native session's prompts may still add, less what this prompt reserved.
pub(super) struct PromptBudget {
    remaining: ClaudePromptReservation,
    pub reserved: ClaudePromptReservation,
}

fn signed(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

fn unsigned(value: usize) -> u64 {
    u64::try_from(value).unwrap_or(u64::MAX)
}

impl PromptBudget {
    pub(super) fn new(remaining: ClaudePromptReservation) -> Self {
        Self {
            remaining,
            reserved: ClaudePromptReservation::default(),
        }
    }

    /// Below zero when text alone exceeds the budget: text is always sent.
    fn remaining_bytes(&self) -> i64 {
        signed(self.remaining.bytes) - signed(self.reserved.bytes)
    }

    fn remaining_pages(&self) -> u64 {
        self.remaining.pages.saturating_sub(self.reserved.pages)
    }

    fn reserve_text(&mut self, content: &Value) {
        self.reserved.bytes += unsigned(content.to_string().len());
    }

    /// Reserves a file's base64 if it still fits.
    fn reserve_file(&mut self, bytes: usize) -> bool {
        let retained = 4 * unsigned(bytes).div_ceil(3) + 128;
        let fits = signed(retained) <= self.remaining_bytes();
        if fits {
            self.reserved.bytes += retained;
        }
        fits
    }
}

/// A prompt or a steer to build.
#[derive(Default)]
pub(super) struct PromptInput<'a> {
    pub text: &'a str,
    pub attachments: &'a [Value],
    pub priority: Option<&'a str>,
    pub uuid: Option<&'a str>,
    pub attachments_dir: &'a str,
    pub skills: Option<&'a HashMap<String, ClaudeSkillTarget>>,
    /// Mentions before this byte are history, not this turn's skill.
    pub skill_mentions_from: usize,
}

fn text_block(text: &str) -> Value {
    json!({ "type": "text", "text": text })
}

/// A block or line comment at the start is ordinary text, not a slash command.
fn starts_with_comment(text: &str) -> bool {
    text.starts_with("/*") || text.starts_with("//")
}

fn is_slash_command(text: &str) -> bool {
    text.starts_with('/') && !starts_with_comment(text)
}

fn literal_comment_message(message: Value, text: &str) -> Value {
    if !starts_with_comment(text) {
        return message;
    }
    let mut message = message;
    message["client_composed"] = json!(true);
    message
}

/// A user message as the SDK takes it.
pub(super) fn sdk_user_message(
    content: Value,
    priority: Option<&str>,
    uuid: Option<&str>,
) -> Value {
    let mut message = json!({
        "type": "user",
        "message": { "role": "user", "content": content },
        "parent_tool_use_id": null,
    });
    if let Some(priority) = priority {
        message["priority"] = json!(priority);
    }
    if let Some(uuid) = uuid {
        message["uuid"] = json!(uuid);
    }
    message
}

fn dispatch(text: &str, input: &PromptInput<'_>) -> Option<ClaudeSkillDispatch> {
    plan_claude_skill_dispatch(text, input.skills?, input.skill_mentions_from)
}

fn dispatch_blocks(dispatch: &ClaudeSkillDispatch) -> Vec<Value> {
    dispatch
        .leading_text
        .iter()
        .chain([&dispatch.command_text])
        .map(|text| text_block(text))
        .collect()
}

/// `makeClaudeUserMessage`. Claude expands a skill only when `/name` starts the last text block,
/// so the whole request goes before that block. It runs `/goal` only when that opens the prompt,
/// so a goal stays one block.
pub(super) fn make_claude_user_message(input: &PromptInput<'_>) -> Value {
    let dispatch = dispatch(input.text, input);
    let content = if parse_goal_command(&json!({ "text": input.text })).is_some() {
        let leading = dispatch.and_then(|dispatch| dispatch.leading_text);
        json!(leading.as_deref().unwrap_or(input.text))
    } else {
        match dispatch {
            Some(dispatch) => Value::Array(dispatch_blocks(&dispatch)),
            None => json!(input.text),
        }
    };
    literal_comment_message(
        sdk_user_message(content, input.priority, input.uuid),
        input.text,
    )
}

/// `makeClaudeUserMessageWithAttachments`.
pub(super) fn make_claude_user_message_with_attachments(
    input: &PromptInput<'_>,
    budget: &mut PromptBudget,
) -> Result<Value, Box<ProviderAdapterV2Error>> {
    if input.attachments.is_empty() {
        let message = make_claude_user_message(input);
        budget.reserve_text(&message["message"]["content"]);
        return Ok(message);
    }
    let attachments = input
        .attachments
        .iter()
        .map(|attachment| serde_json::from_value(attachment.clone()))
        .collect::<Result<Vec<ChatAttachment>, _>>()
        .map_err(|error| protocol(format!("Invalid attachment: {error}")))?;
    let path_of = |attachment: &ChatAttachment| -> Option<String> {
        resolve_attachment_path(input.attachments_dir, attachment)
    };
    let text = provider_message_text_with_attachment_paths(
        input.text,
        input.attachments,
        &|attachment| path_of(&serde_json::from_value(attachment.clone()).ok()?),
        // The resolver only reads file metadata, so it finishes on its first poll.
        Some(&|path: &str| resolve_extracted_text_path(path).now_or_never().flatten()),
    );
    let dispatch = dispatch(&text, input);
    budget.reserve_text(&Value::Array(match &dispatch {
        Some(dispatch) => dispatch_blocks(dispatch),
        None => vec![text_block(&text)],
    }));

    // Reserve all text and actual image bytes before considering any document, including images
    // that follow it in attachment order.
    let mut images: HashMap<usize, Value> = HashMap::new();
    for (index, attachment) in attachments.iter().enumerate() {
        if attachment.attachment_type != "image" {
            continue;
        }
        let mime_type = attachment.mime_type.as_str();
        if !SUPPORTED_IMAGE_MIME_TYPES.contains(&mime_type) {
            return Err(protocol(format!(
                "Unsupported Claude image attachment type '{mime_type}'"
            )));
        }
        let path = path_of(attachment)
            .ok_or_else(|| protocol(format!("Invalid attachment id '{}'", attachment.id)))?;
        let bytes = std::fs::read(path).map_err(|error| {
            Box::new(ProviderAdapterV2Error::Protocol {
                driver: DRIVER.to_owned(),
                detail: format!("Failed to read attachment '{}'", attachment.id),
                reason: Some(ProviderAdapterFailureReason::AttachmentUnreadable),
                payload: Some(Box::new(json!({ "message": error.to_string() }))),
                cause: None,
            })
        })?;
        if budget.reserve_file(bytes.len()) {
            images.insert(index, base64_block("image", mime_type, &bytes));
        }
    }

    let mut content: Vec<Value> = dispatch
        .iter()
        .filter_map(|dispatch| dispatch.leading_text.as_deref())
        .map(text_block)
        .collect();
    for (index, attachment) in attachments.iter().enumerate() {
        if attachment.attachment_type == "file" {
            content.extend(document_block(attachment, path_of(attachment), budget));
        } else {
            content.extend(images.remove(&index));
        }
    }
    // Images must precede the command block for skill expansion.
    match &dispatch {
        Some(dispatch) => content.push(text_block(&dispatch.command_text)),
        None if !text.is_empty() => content.push(text_block(&text)),
        None => {}
    }
    Ok(literal_comment_message(
        sdk_user_message(Value::Array(content), input.priority, input.uuid),
        input.text,
    ))
}

fn base64_block(kind: &str, media_type: &str, bytes: &[u8]) -> Value {
    json!({
        "type": kind,
        "source": { "type": "base64", "media_type": media_type, "data": encode_base64(bytes) },
    })
}

/// A PDF whose page count is known and fits; any other file is named by its path alone.
fn document_block(
    attachment: &ChatAttachment,
    path: Option<String>,
    budget: &mut PromptBudget,
) -> Option<Value> {
    let mime_type = attachment.mime_type.to_lowercase();
    let pasted_text = attachment
        .source
        .as_ref()
        .is_some_and(|source| source["_tag"] == "pasted-text");
    if budget.remaining_pages() == 0
        || js_trim(mime_type.split(';').next().unwrap_or_default()) != "application/pdf"
        || pasted_text
    {
        return None;
    }
    let path = path?;
    let max_bytes = MAX_PDF_BYTES.min(((budget.remaining_bytes() - 1024) * 3).div_euclid(4));
    let max_bytes = u64::try_from(max_bytes).ok().filter(|bytes| *bytes > 0)?;
    let info = std::fs::metadata(&path).ok()?;
    if !info.is_file() || info.len() > max_bytes {
        return None;
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(max_bytes + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if unsigned(bytes.len()) > max_bytes {
        return None;
    }
    let Some(pages) = estimate_pdf_pages(&bytes) else {
        tracing::debug!("Claude PDF page count is unknown; keeping attachment path-only.");
        return None;
    };
    if pages > budget.remaining_pages() || !budget.reserve_file(bytes.len()) {
        return None;
    }
    budget.reserved.pages += pages;
    Some(base64_block("document", "application/pdf", &bytes))
}

fn is_delimiter(byte: u8) -> bool {
    byte <= 32 || b"()<>[]{}/%".contains(&byte)
}

fn find(bytes: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    bytes
        .get(from..)?
        .windows(needle.len())
        .position(|window| window == needle)
        .map(|index| from + index)
}

fn skip_comment(bytes: &[u8], mut index: usize) -> usize {
    while bytes
        .get(index)
        .is_some_and(|byte| !matches!(byte, b'\n' | b'\r'))
    {
        index += 1;
    }
    index
}

/// `estimateClaudePdfPages`. Never decodes streams just to enforce a provider limit: only accepts
/// an explicit, uncompressed page tree whose `/Count` agrees with the visible page objects.
pub(super) fn estimate_pdf_pages(bytes: &[u8]) -> Option<u64> {
    let tail = &bytes[bytes.len().saturating_sub(1024)..];
    if signed(unsigned(bytes.len())) > MAX_PDF_BYTES
        || !bytes.starts_with(b"%PDF-")
        || find(tail, b"%%EOF", 0).is_none()
    {
        return None;
    }
    let mut pages = 0_u64;
    let mut count = 0_u64;
    let mut catalog = false;
    let mut page_tree = false;
    let mut previous: &[u8] = b"";
    let mut index = 0;
    while let Some(&byte) = bytes.get(index) {
        if byte == b'%' {
            index = skip_comment(bytes, index);
            continue;
        }
        if byte <= 32 {
            index += 1;
            continue;
        }
        if previous == b"/Type" && byte != b'/' {
            return None;
        }
        if previous == b"/Kids" {
            if byte != b'[' {
                return None;
            }
            previous = b"";
        }
        if byte == b'(' {
            let mut depth = 1_u32;
            index += 1;
            while depth > 0 {
                match bytes.get(index)? {
                    b'\\' => index += 1,
                    b'(' => depth += 1,
                    b')' => depth -= 1,
                    _ => {}
                }
                index += 1;
            }
            previous = b"";
            continue;
        }
        if byte == b'<' {
            index = if bytes.get(index + 1) == Some(&b'<') {
                index + 2
            } else {
                find(bytes, b">", index + 1)? + 1
            };
            previous = b"";
            continue;
        }
        if is_delimiter(byte) && byte != b'/' {
            index += 1;
            continue;
        }
        let start = index;
        index += 1;
        while bytes.get(index).is_some_and(|byte| !is_delimiter(*byte)) {
            index += 1;
        }
        let token = &bytes[start..index];
        if token.len() > 64
            || token.contains(&b'#')
            || [b"/ObjStm".as_slice(), b"/XRef", b"/Encrypt", b"/Prev"].contains(&token)
        {
            return None;
        }
        if token == b"stream" {
            index = find(bytes, b"endstream", index)? + b"endstream".len();
            previous = b"";
            continue;
        }
        if previous == b"/Type" {
            match token {
                b"/Page" => pages += 1,
                b"/Catalog" => catalog = true,
                b"/Pages" => page_tree = true,
                _ => {}
            }
        }
        if previous == b"/Count" {
            if token.first() == Some(&b'0')
                || token.len() > 9
                || !token.iter().all(u8::is_ascii_digit)
            {
                return None;
            }
            let mut next = index;
            while let Some(byte) = bytes.get(next) {
                match byte {
                    0..=32 => next += 1,
                    b'%' => next = skip_comment(bytes, next),
                    _ => break,
                }
            }
            // A second scalar is an indirect reference, not a direct page count.
            if bytes.get(next).is_some_and(|byte| !is_delimiter(*byte)) {
                return None;
            }
            count = count.max(std::str::from_utf8(token).ok()?.parse().ok()?);
        }
        previous = token;
    }
    (catalog && page_tree && pages > 0 && count == pages).then_some(pages)
}

/// `withClaudeAppContext`. MCP app notes are app-written, so they go as quoted user input. A slash
/// command runs only when it opens a plain-text prompt; its note waits for the next turn. Returns
/// whether the message now carries the notes.
pub(super) fn add_app_context(
    message: &mut Value,
    app_context: &[&ProviderAdapterV2AppContextEntry],
    budget: &mut PromptBudget,
) -> bool {
    let content = &mut message["message"]["content"];
    let is_command = content.as_str().is_some_and(is_slash_command);
    if app_context.is_empty() || is_command {
        return false;
    }
    let mut blocks: Vec<Value> = app_context
        .iter()
        .map(|entry| {
            let external = if entry.trusted == Some(true) {
                ""
            } else {
                "external_"
            };
            let (key, text) = (&entry.key, &entry.text);
            text_block(&format!("<{external}{key}>{text}</{external}{key}>"))
        })
        .collect();
    budget.reserve_text(&json!(blocks));
    match content.take() {
        Value::Array(own) => blocks.extend(own),
        own => blocks.push(json!({ "type": "text", "text": own })),
    }
    *content = Value::Array(blocks);
    true
}

/// Where this turn's own text starts in `prompt`, whose head is handoff history of
/// `inline_context_length` UTF-16 units: the end of both texts is the same.
pub(super) fn skill_mentions_from(
    prompt: &str,
    text: &str,
    inline_context_length: Option<usize>,
) -> usize {
    let Some(length) = inline_context_length else {
        return 0;
    };
    let mut units = 0;
    let own_start = text
        .char_indices()
        .find(|(_, character)| {
            let starts = units >= length;
            units += character.len_utf16();
            starts
        })
        .map_or(text.len(), |(index, _)| index);
    let own = text[own_start..].trim_end_matches(ortres_shared::js_text::is_js_space);
    prompt.len().saturating_sub(own.len())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
#[path = "prompt_tests.rs"]
mod tests;
