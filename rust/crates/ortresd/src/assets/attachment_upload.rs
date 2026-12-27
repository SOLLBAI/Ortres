#![allow(dead_code)]

//! Port of `apps/server/src/assets/AttachmentUpload.ts` (289 lines).
//!
//! Declarations: `ATTACHMENT_UPLOAD_ROUTE_PREFIX`, `PENDING_ATTACHMENT_SWEEP_INTERVAL_MS`,
//! `lastPendingSweepByDirectory`, `AttachmentUploadClaims`, `attachmentUploadClaimsJson`,
//! `decodeAttachmentUploadClaims`, `encodeAttachmentUploadClaims`, `decodeClaims`,
//! `issueAttachmentUploadUrl`, `validateAttachmentUploadToken`, `StoreAttachmentUploadResult`,
//! `storeAttachmentUpload`, `deletePendingAttachment`.
//!
//! The `attachmentStore`/`attachmentPaths` helpers this file uses are not ported
//! as standalone modules yet, so the used subset is implemented locally below
//! (same approach as the other ports); `DocumentText.ensure`, the `AssetSigner`
//! (`PayloadSigner`) and `image_mime::infer_image_extension` are reused.

use std::collections::HashMap;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::assets::asset_signer::AssetSigner;
use crate::image_mime::infer_image_extension;
use crate::provider::document_text::DocumentText;

/// `ATTACHMENT_UPLOAD_ROUTE_PREFIX`.
pub const ATTACHMENT_UPLOAD_ROUTE_PREFIX: &str = "/api/attachments/upload";

const PENDING_ATTACHMENT_SWEEP_INTERVAL_MS: u64 = 15 * 60_000;

/// `ATTACHMENT_UPLOAD_URL_TTL_MS` from `@ortres/contracts`.
pub const ATTACHMENT_UPLOAD_URL_TTL_MS: u64 = 10 * 60_000;

/// `lastPendingSweepByDirectory`.
static LAST_PENDING_SWEEP_BY_DIRECTORY: LazyLock<Mutex<HashMap<String, u64>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

const PENDING_ATTACHMENT_THREAD_SEGMENT: &str = "pending";
const PENDING_ATTACHMENT_MAX_AGE_MS: u64 = 24 * 60 * 60 * 1000;
const PARTIAL_UPLOAD_MAX_AGE_MS: u64 = 60 * 60 * 1000;
const ATTACHMENT_FILENAME_EXTENSIONS: [&str; 13] = [
    ".avif", ".bmp", ".gif", ".heic", ".heif", ".ico", ".jpeg", ".jpg", ".png", ".svg", ".tiff",
    ".webp", ".bin",
];

/// Attachment kind carried in the claims: `"image"` (default for tokens issued
/// before file support) or `"file"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AttachmentUploadType {
    #[default]
    Image,
    File,
}

/// `attachmentUploadClaims` schema (`version: 1`, `kind: "attachment-upload"`).
/// `type` has a decoding default of `"image"` (legacy tokens).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AttachmentUploadClaims {
    pub version: u8,
    pub kind: String,
    #[serde(default)]
    pub r#type: AttachmentUploadType,
    #[serde(rename = "attachmentId")]
    pub attachment_id: String,
    pub name: String,
    #[serde(rename = "mimeType")]
    pub mime_type: String,
    #[serde(rename = "sizeBytes")]
    pub size_bytes: u64,
    #[serde(rename = "expiresAt")]
    pub expires_at: u64,
}

/// `attachmentUploadClaimsJson` / `encodeAttachmentUploadClaims`.
fn encode_attachment_upload_claims(claims: &AttachmentUploadClaims) -> String {
    serde_json::to_string(claims).unwrap_or_default()
}

/// `decodeAttachmentUploadClaims` (`decodeUnknownOption`): `None` on any mismatch.
fn decode_attachment_upload_claims(json: &str) -> Option<AttachmentUploadClaims> {
    let claims: AttachmentUploadClaims = serde_json::from_str(json).ok()?;
    if claims.version != 1 || claims.kind != "attachment-upload" {
        return None;
    }
    Some(claims)
}

/// `decodeClaims`: base64url-decode + UTF-8 + claims decode; `None` on any failure.
fn decode_claims(encoded_payload: &str) -> Option<AttachmentUploadClaims> {
    let bytes = base64url_decode(encoded_payload)?;
    let json = String::from_utf8(bytes).ok()?;
    decode_attachment_upload_claims(&json)
}

fn base64url_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let first = chunk[0];
        let second = chunk.get(1).copied().unwrap_or(0);
        out.push(TABLE[(first >> 2) as usize] as char);
        out.push(TABLE[(((first & 0x03) << 4) | (second >> 4)) as usize] as char);
        if let Some(&third) = chunk.get(2) {
            out.push(TABLE[(((second & 0x0f) << 2) | (third >> 6)) as usize] as char);
            out.push(TABLE[(third & 0x3f) as usize] as char);
        } else if chunk.len() == 2 {
            out.push(TABLE[((second & 0x0f) << 2) as usize] as char);
        }
    }
    out
}

fn base64url_decode_value(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'-' => Some(62),
        b'_' => Some(63),
        _ => None,
    }
}

fn base64url_decode(input: &str) -> Option<Vec<u8>> {
    let stripped: String = input.chars().filter(|c| *c != '\n' && *c != '\r').collect();
    let bytes = stripped.as_bytes();
    let length = bytes.len();
    let padded = stripped.ends_with('=');
    if (padded && !length.is_multiple_of(4)) || (!padded && length % 4 == 1) {
        return None;
    }
    let mut padding = 0usize;
    let mut saw_padding = false;
    for &byte in bytes {
        if byte == b'=' {
            saw_padding = true;
            padding += 1;
            if padding > 2 {
                return None;
            }
        } else if saw_padding || base64url_decode_value(byte).is_none() {
            return None;
        }
    }
    let end = if !padded {
        length
    } else if bytes.get(length.saturating_sub(2)) == Some(&b'=') {
        length - 2
    } else {
        length - 1
    };
    let mut result = Vec::with_capacity(end * 3 / 4);
    let full_end = end & !3;
    let mut index = 0;
    while index < full_end {
        let a = base64url_decode_value(*bytes.get(index)?)?;
        let b = base64url_decode_value(*bytes.get(index + 1)?)?;
        let c = base64url_decode_value(*bytes.get(index + 2)?)?;
        let d = base64url_decode_value(*bytes.get(index + 3)?)?;
        result.push((a << 2) | (b >> 4));
        result.push((b << 4) | (c >> 2));
        result.push((c << 6) | d);
        index += 4;
    }
    if end > full_end {
        let a = base64url_decode_value(*bytes.get(full_end)?)?;
        let b = base64url_decode_value(*bytes.get(full_end + 1)?)?;
        result.push((a << 2) | (b >> 4));
        if end - full_end == 3 {
            let c = base64url_decode_value(*bytes.get(full_end + 2)?)?;
            result.push((b << 4) | (c >> 2));
        }
    }
    Some(result)
}

/// `isSvgAttachment` from `@ortres/shared/image`.
fn is_svg_attachment(name: &str, mime_type: &str) -> bool {
    const GENERIC: [&str; 5] = [
        "application/octet-stream",
        "binary/octet-stream",
        "application/unknown",
        "video/mp2t",
        "video/vnd.dlna.mpeg-tts",
    ];
    let mime = mime_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_lowercase();
    mime == "image/svg+xml"
        || ((mime.is_empty() || GENERIC.contains(&mime.as_str()))
            && name.to_lowercase().ends_with(".svg"))
}

/// `AttachmentCreateUploadUrlInput` (`@ortres/contracts`).
#[derive(Debug, Clone, PartialEq)]
pub struct AttachmentCreateUploadUrlInput {
    pub r#type: Option<AttachmentUploadType>,
    pub name: String,
    pub mime_type: String,
    pub size_bytes: u64,
}

/// `AttachmentCreateUploadUrlResult` (`@ortres/contracts`).
#[derive(Debug, Clone, PartialEq)]
pub struct AttachmentCreateUploadUrlResult {
    pub attachment_id: String,
    pub relative_url: String,
    pub expires_at: u64,
}

/// `AttachmentUploadSigningKeyError` (`@ortres/contracts`).
#[derive(Debug)]
pub struct AttachmentUploadSigningKeyError {
    pub cause: String,
}

impl std::fmt::Display for AttachmentUploadSigningKeyError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Failed to load the attachment upload signing key.")
    }
}

impl std::error::Error for AttachmentUploadSigningKeyError {}

/// `attachmentFileExtension` from `attachmentStore.ts`.
fn attachment_file_extension(file_name: &str) -> String {
    let extension = Path::new(file_name)
        .extension()
        .map(|ext| format!(".{}", ext.to_string_lossy().to_lowercase()))
        .unwrap_or_default();
    if extension == ".part"
        || extension.len() < 2
        || extension.len() > 11
        || !extension[1..]
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
    {
        return ".bin".to_string();
    }
    extension
}

fn attachment_id_extension_suffix(extension: Option<&str>) -> String {
    let Some(extension) = extension else {
        return String::new();
    };
    let normalized = extension.trim_start_matches('.').to_lowercase();
    if !normalized.is_empty()
        && normalized.len() <= 10
        && normalized
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
    {
        format!("-{normalized}")
    } else {
        "-bin".to_string()
    }
}

/// `createPendingAttachmentId` from `attachmentStore.ts`.
fn create_pending_attachment_id(extension: Option<&str>) -> String {
    format!(
        "{PENDING_ATTACHMENT_THREAD_SEGMENT}-{}{}",
        uuid::Uuid::new_v4(),
        attachment_id_extension_suffix(extension)
    )
}

/// `[a-z0-9_]+(?:-[a-z0-9_]+)*`, ASCII case-insensitive.
fn is_valid_thread_segment(segment: &str) -> bool {
    if segment.is_empty() {
        return false;
    }
    let mut part_len = 0usize;
    for &byte in segment.as_bytes() {
        if byte == b'-' {
            if part_len == 0 {
                return false;
            }
            part_len = 0;
        } else if byte.is_ascii_alphanumeric() || byte == b'_' {
            part_len += 1;
        } else {
            return false;
        }
    }
    part_len > 0
}

fn is_uuid(bytes: &[u8]) -> bool {
    bytes.len() == 36
        && bytes.iter().enumerate().all(|(index, &byte)| match index {
            8 | 13 | 18 | 23 => byte == b'-',
            _ => byte.is_ascii_hexdigit(),
        })
}

/// Parses `<segment>-<uuid>[-<ext>]`; returns `(segment, ext)`.
fn parse_attachment_id(attachment_id: &str) -> Option<(String, Option<String>)> {
    let normalized = normalize_attachment_relative_path(attachment_id)?;
    if normalized.contains('/') || normalized.contains('.') {
        return None;
    }
    let bytes = normalized.as_bytes();
    if bytes.len() >= 2 + 36 {
        let uuid_start = bytes.len() - 36;
        if bytes[uuid_start - 1] == b'-' && is_uuid(&bytes[uuid_start..]) {
            let segment = &normalized[..uuid_start - 1];
            if is_valid_thread_segment(segment) {
                return Some((segment.to_ascii_lowercase(), None));
            }
        }
    }
    for ext_len in 1..=10.min(bytes.len()) {
        let ext_start = bytes.len() - ext_len;
        let ext = &bytes[ext_start..];
        if !ext.iter().all(u8::is_ascii_alphanumeric) {
            break;
        }
        if ext_start == 0 || bytes[ext_start - 1] != b'-' {
            continue;
        }
        let uuid_end = ext_start - 1;
        if uuid_end < 36 + 2 {
            continue;
        }
        let uuid_start = uuid_end - 36;
        if bytes[uuid_start - 1] != b'-' || !is_uuid(&bytes[uuid_start..uuid_end]) {
            continue;
        }
        let segment = &normalized[..uuid_start - 1];
        if is_valid_thread_segment(segment) {
            return Some((
                segment.to_ascii_lowercase(),
                Some(normalized[ext_start..].to_ascii_lowercase()),
            ));
        }
    }
    None
}

/// `parseThreadSegmentFromAttachmentId` from `attachmentStore.ts`.
pub(crate) fn parse_thread_segment_from_attachment_id(attachment_id: &str) -> Option<String> {
    parse_attachment_id(attachment_id).map(|(segment, _)| segment)
}

/// `parseAttachmentFileExtension` from `attachmentStore.ts`.
pub(crate) fn parse_attachment_file_extension(attachment_id: &str) -> Option<String> {
    parse_attachment_id(attachment_id).and_then(|(_, ext)| ext)
}

fn normalized_attachment_relative_path(raw: &str) -> Option<String> {
    let with_forward_slashes = raw.replace('\\', "/");
    let normalized = normalize_posix_path(&with_forward_slashes);
    let stripped = normalized.trim_start_matches('/');
    if stripped.is_empty() || stripped.starts_with("..") || stripped.contains('\0') {
        return None;
    }
    Some(stripped.replace('\\', "/"))
}

fn normalize_posix_path(path: &str) -> String {
    let is_absolute = path.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if matches!(parts.last(), Some(&"..")) || parts.is_empty() {
                    if !is_absolute {
                        parts.push("..");
                    }
                } else {
                    parts.pop();
                }
            }
            other => parts.push(other),
        }
    }
    let joined = parts.join("/");
    if is_absolute {
        format!("/{joined}")
    } else if joined.is_empty() {
        ".".to_string()
    } else {
        joined
    }
}

/// `normalizeAttachmentRelativePath` from `attachmentPaths.ts`.
fn normalize_attachment_relative_path(raw_relative_path: &str) -> Option<String> {
    normalized_attachment_relative_path(raw_relative_path)
}

fn normalize_components(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

fn resolve_node_path(input: &str) -> PathBuf {
    let path = Path::new(input);
    if path.is_absolute() {
        normalize_components(path)
    } else {
        let base = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        normalize_components(&base.join(path))
    }
}

/// `resolveAttachmentRelativePath` from `attachmentPaths.ts`.
fn resolve_attachment_relative_path(attachments_dir: &str, relative_path: &str) -> Option<String> {
    let normalized_relative_path = normalize_attachment_relative_path(relative_path)?;
    let attachments_root = resolve_node_path(attachments_dir);
    let file_path = normalize_components(&attachments_root.join(&normalized_relative_path));
    if file_path != attachments_root && file_path.starts_with(&attachments_root) {
        Some(file_path.to_string_lossy().into_owned())
    } else {
        None
    }
}

/// `resolveAttachmentPathById` from `attachmentStore.ts`.
pub(crate) fn resolve_attachment_path_by_id(
    attachments_dir: &str,
    attachment_id: &str,
) -> Option<String> {
    let normalized_id = normalize_attachment_relative_path(attachment_id)?;
    if normalized_id.contains('/') || normalized_id.contains('.') {
        return None;
    }
    if let Some(file_extension) = parse_attachment_file_extension(&normalized_id) {
        let file_path = resolve_attachment_relative_path(
            attachments_dir,
            &format!("{normalized_id}.{}", file_extension.to_lowercase()),
        )?;
        return if Path::new(&file_path).exists() {
            Some(file_path)
        } else {
            None
        };
    }
    for extension in ATTACHMENT_FILENAME_EXTENSIONS {
        let Some(maybe_path) = resolve_attachment_relative_path(
            attachments_dir,
            &format!("{normalized_id}{extension}"),
        ) else {
            continue;
        };
        if Path::new(&maybe_path).exists() {
            return Some(maybe_path);
        }
    }
    None
}

/// An explicit extension locates extracted text even after the attachment has gone.
pub(crate) fn resolve_attachment_cleanup_path(attachments_dir: &str, id: &str) -> Option<String> {
    resolve_attachment_path_by_id(attachments_dir, id).or_else(|| {
        let extension = parse_attachment_file_extension(id)?;
        resolve_attachment_relative_path(attachments_dir, &format!("{id}.{extension}"))
    })
}

fn parse_attachment_id_from_relative_path(relative_path: &str) -> Option<String> {
    let normalized = normalize_attachment_relative_path(relative_path)?;
    if normalized.contains('/') {
        return None;
    }
    let extension_index = normalized.rfind('.')?;
    if extension_index == 0 {
        return None;
    }
    let id = &normalized[..extension_index];
    if id.is_empty() || id.contains('.') {
        None
    } else {
        Some(id.to_string())
    }
}

/// `sweepStalePendingAttachments` from `attachmentStore.ts` (returns deleted count).
fn sweep_stale_pending_attachments(attachments_dir: &str, now_ms: u64) -> u64 {
    let Ok(entries) = std::fs::read_dir(attachments_dir) else {
        return 0;
    };
    let mut deleted = 0u64;
    for entry in entries.flatten() {
        let entry_name = entry.file_name().to_string_lossy().into_owned();
        let is_partial = entry_name.ends_with(".part");
        if !is_partial {
            let candidate = if entry_name.ends_with(".txt")
                && entry_name[..entry_name.len() - 4].contains('.')
            {
                &entry_name[..entry_name.len() - 4]
            } else {
                &entry_name
            };
            let Some(attachment_id) = parse_attachment_id_from_relative_path(candidate) else {
                continue;
            };
            if parse_thread_segment_from_attachment_id(&attachment_id)
                != Some(PENDING_ATTACHMENT_THREAD_SEGMENT.to_string())
            {
                continue;
            }
        }
        let Some(resolved) = resolve_attachment_relative_path(attachments_dir, &entry_name) else {
            continue;
        };
        let max_age_ms = if is_partial {
            PARTIAL_UPLOAD_MAX_AGE_MS
        } else {
            PENDING_ATTACHMENT_MAX_AGE_MS
        };
        let Ok(metadata) = std::fs::metadata(&resolved) else {
            continue;
        };
        let Ok(modified) = metadata.modified() else {
            continue;
        };
        let is_stale = modified
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| now_ms.saturating_sub(d.as_millis() as u64) > max_age_ms)
            .unwrap_or(false);
        if is_stale && std::fs::remove_file(&resolved).is_ok() {
            deleted += 1;
        }
    }
    deleted
}

/// Issues a signed upload URL for `input`, sweeping stale pending uploads at
/// most once per `PENDING_ATTACHMENT_SWEEP_INTERVAL_MS` per directory.
pub fn issue_attachment_upload_url<E>(
    input: &AttachmentCreateUploadUrlInput,
    attachments_dir: &str,
    now_ms: u64,
    signer: &AssetSigner<E>,
) -> Result<AttachmentCreateUploadUrlResult, AttachmentUploadSigningKeyError>
where
    E: std::fmt::Display,
{
    {
        let mut last_sweep = LAST_PENDING_SWEEP_BY_DIRECTORY
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let previous = last_sweep.get(attachments_dir).copied();
        if previous
            .is_none_or(|prev| now_ms.saturating_sub(prev) >= PENDING_ATTACHMENT_SWEEP_INTERVAL_MS)
        {
            last_sweep.insert(attachments_dir.to_string(), now_ms);
            drop(last_sweep);
            let deleted = sweep_stale_pending_attachments(attachments_dir, now_ms);
            if deleted > 0 {
                tracing::info!(deleted, "Removed expired attachment uploads.");
            }
        }
    }

    let attachment_type = input.r#type.unwrap_or_default();
    let name = if attachment_type == AttachmentUploadType::File
        && is_svg_attachment(&input.name, &input.mime_type)
        && !input.name.to_lowercase().ends_with(".svg")
    {
        format!("{}.svg", input.name)
    } else {
        input.name.clone()
    };
    let extension =
        (attachment_type == AttachmentUploadType::File).then(|| attachment_file_extension(&name));
    let attachment_id = create_pending_attachment_id(extension.as_deref());
    let expires_at = now_ms + ATTACHMENT_UPLOAD_URL_TTL_MS;
    let encoded_payload = base64url_encode(
        encode_attachment_upload_claims(&AttachmentUploadClaims {
            version: 1,
            kind: "attachment-upload".to_string(),
            r#type: attachment_type,
            attachment_id: attachment_id.clone(),
            name,
            mime_type: input.mime_type.clone(),
            size_bytes: input.size_bytes,
            expires_at,
        })
        .as_bytes(),
    );
    let signature =
        signer
            .sign(&encoded_payload)
            .map_err(|cause| AttachmentUploadSigningKeyError {
                cause: cause.to_string(),
            })?;
    Ok(AttachmentCreateUploadUrlResult {
        attachment_id: attachment_id.clone(),
        relative_url: format!("{ATTACHMENT_UPLOAD_ROUTE_PREFIX}/{encoded_payload}.{signature}"),
        expires_at,
    })
}

/// Validates a `<payload>.<signature>` upload token; `None` when malformed,
/// unverifiable, or expired.
pub fn validate_attachment_upload_token<E>(
    token: &str,
    signer: &AssetSigner<E>,
    now_ms: u64,
) -> Option<AttachmentUploadClaims>
where
    E: std::fmt::Display,
{
    let mut parts = token.splitn(3, '.');
    let encoded_payload = parts.next()?;
    let signature = parts.next()?;
    if encoded_payload.is_empty() || signature.is_empty() || parts.next().is_some() {
        return None;
    }
    let verified = match signer.verify(encoded_payload, signature) {
        Ok(verified) => verified,
        Err(cause) => {
            tracing::error!(%cause, "Failed to load the attachment upload signing key.");
            false
        }
    };
    if !verified {
        return None;
    }
    let claims = decode_claims(encoded_payload)?;
    if claims.expires_at <= now_ms {
        return None;
    }
    Some(claims)
}

/// `StoreAttachmentUploadResult`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreAttachmentUploadResult {
    Ok,
    Failed { status: u16, detail: String },
}

/// Stores `body` (in-memory bytes, or chunks simulating the HTTP stream) for
/// `claims`, publishing without replacement so uploads stay immutable.
pub async fn store_attachment_upload(
    claims: &AttachmentUploadClaims,
    body: AttachmentUploadBody,
    attachments_dir: &str,
    documents: &DocumentText,
) -> StoreAttachmentUploadResult {
    if let AttachmentUploadBody::Bytes(bytes) = &body
        && bytes.len() as u64 != claims.size_bytes
    {
        return StoreAttachmentUploadResult::Failed {
            status: 400,
            detail: format!(
                "Body was {} bytes, expected {}.",
                bytes.len(),
                claims.size_bytes
            ),
        };
    }

    let extension = if claims.r#type == AttachmentUploadType::File {
        attachment_file_extension(&claims.name)
    } else {
        infer_image_extension(&claims.mime_type, Some(&claims.name))
    };
    let relative_path = format!("{}{}", claims.attachment_id, extension);
    let final_path = resolve_attachment_relative_path(attachments_dir, &relative_path);
    let part_id = uuid::Uuid::new_v4().to_string();
    let part_path = resolve_attachment_relative_path(
        attachments_dir,
        &format!("{relative_path}.{part_id}.part"),
    );
    let (Some(final_path), Some(part_path)) = (final_path, part_path) else {
        return StoreAttachmentUploadResult::Failed {
            status: 500,
            detail: "Failed to resolve attachment path.".to_string(),
        };
    };

    let result =
        store_attachment_upload_inner(claims, body, &final_path, &part_path, documents).await;
    let _ = tokio::fs::remove_file(&part_path).await;
    result
}

async fn store_attachment_upload_inner(
    claims: &AttachmentUploadClaims,
    body: AttachmentUploadBody,
    final_path: &str,
    part_path: &str,
    documents: &DocumentText,
) -> StoreAttachmentUploadResult {
    async move {
        if let Some(parent) = Path::new(final_path).parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        let mut received: u64 = 0;
        let overflow = match write_body(&body, part_path, claims.size_bytes, &mut received).await {
            Ok(overflow) => overflow,
            Err(error) => return Err(error),
        };
        let _ = overflow;
        if received != claims.size_bytes {
            return Ok(StoreAttachmentUploadResult::Failed {
                status: 400,
                detail: format!("Body was {received} bytes, expected {}.", claims.size_bytes),
            });
        }
        // Publishing without replacement keeps an upload and its cached text immutable.
        let published = publish_without_replacement(part_path, final_path).await?;
        if !published {
            let final_size = tokio::fs::metadata(final_path).await?.len();
            if final_size != received {
                return Ok(StoreAttachmentUploadResult::Failed {
                    status: 409,
                    detail: "Attachment already uploaded.".to_string(),
                });
            }
            let part_hash = sha256_hex_of_file(part_path).await?;
            let final_hash = sha256_hex_of_file(final_path).await?;
            if part_hash != final_hash {
                return Ok(StoreAttachmentUploadResult::Failed {
                    status: 409,
                    detail: "Attachment already uploaded.".to_string(),
                });
            }
        }
        let _ = documents.ensure(final_path).await;
        Ok(StoreAttachmentUploadResult::Ok)
    }
    .await
    .unwrap_or_else(|_: io::Error| {
        tracing::error!(
            attachment_id = %claims.attachment_id,
            "Failed to persist attachment upload."
        );
        StoreAttachmentUploadResult::Failed {
            status: 500,
            detail: "Failed to persist upload.".to_string(),
        }
    })
}

/// `body: Uint8Array | HttpServerRequest["stream"]` in TS.
pub enum AttachmentUploadBody {
    Bytes(Vec<u8>),
    Chunks(Vec<Vec<u8>>),
}

/// Writes at most `size_bytes` of `body` to `part_path` (stream chunks beyond
/// the cap are dropped via `takeWhile` semantics); returns `received`.
async fn write_body(
    body: &AttachmentUploadBody,
    part_path: &str,
    size_bytes: u64,
    received: &mut u64,
) -> Result<bool, io::Error> {
    use tokio::io::AsyncWriteExt;

    let mut file = tokio::fs::File::create(part_path).await?;
    let mut chunks: Vec<Vec<u8>> = Vec::new();
    match body {
        AttachmentUploadBody::Bytes(bytes) => chunks.push(bytes.clone()),
        AttachmentUploadBody::Chunks(source) => chunks.extend(source.iter().cloned()),
    }
    let mut overflow = false;
    for chunk in &chunks {
        *received += chunk.len() as u64;
        if *received > size_bytes {
            file.write_all(chunk).await?;
            overflow = true;
            break;
        }
        file.write_all(chunk).await?;
    }
    file.flush().await?;
    Ok(overflow)
}

async fn publish_without_replacement(part_path: &str, final_path: &str) -> Result<bool, io::Error> {
    match tokio::fs::hard_link(part_path, final_path).await {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(_) => match copy_file_exclusive(part_path, final_path).await {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(false),
            Err(error) => Err(error),
        },
    }
}

async fn copy_file_exclusive(part_path: &str, final_path: &str) -> Result<(), io::Error> {
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create_new(true);
    let mut dest = options.open(final_path).await?;
    let mut source = tokio::fs::File::open(part_path).await?;
    tokio::io::copy(&mut source, &mut dest).await?;
    Ok(())
}

async fn sha256_hex_of_file(path: &str) -> Result<String, io::Error> {
    let bytes = tokio::fs::read(path).await?;
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    Ok(hex_lower(&hasher.finalize()))
}

fn hex_lower(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Deletes a pending attachment and its extracted-text sidecar; thread-owned
/// (claimed) attachments are left alone.
pub async fn delete_pending_attachment(attachment_id: &str, attachments_dir: &str) {
    if parse_thread_segment_from_attachment_id(attachment_id).as_deref()
        != Some(PENDING_ATTACHMENT_THREAD_SEGMENT)
    {
        return;
    }
    let Some(attachment_path) = resolve_attachment_path_by_id(attachments_dir, attachment_id)
    else {
        return;
    };
    let _ = tokio::fs::remove_file(&attachment_path).await;
    let _ = tokio::fs::remove_file(format!("{attachment_path}.txt")).await;
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::payload_signer;

    fn test_signer() -> AssetSigner {
        payload_signer::from_secret(b"test-signing-key").expect("signer")
    }

    fn token_of(issued: &AttachmentCreateUploadUrlResult) -> String {
        issued
            .relative_url
            .strip_prefix(&format!("{ATTACHMENT_UPLOAD_ROUTE_PREFIX}/"))
            .expect("prefix")
            .to_string()
    }

    fn image_input() -> AttachmentCreateUploadUrlInput {
        AttachmentCreateUploadUrlInput {
            r#type: None,
            name: "screenshot.png".to_string(),
            mime_type: "image/png".to_string(),
            size_bytes: 6,
        }
    }

    fn dir() -> (tempfile::TempDir, String) {
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().to_string_lossy().into_owned();
        (directory, path)
    }

    fn claims_from(
        issued: &AttachmentCreateUploadUrlResult,
        signer: &AssetSigner,
        now_ms: u64,
    ) -> AttachmentUploadClaims {
        validate_attachment_upload_token(&token_of(issued), signer, now_ms).expect("claims")
    }

    // TS: "persists and replays immutable uploads (hard links unsupported: false/true)"
    // — hard-link path is exercised; the copy-fallback path is covered by publish_without_replacement on filesystems without links only implicitly.
    #[tokio::test]
    async fn persists_and_replays_immutable_uploads() {
        let (_directory, attachments_dir) = dir();
        let signer = test_signer();
        let documents = crate::provider::document_text::make_echoing();
        let bytes = serde_json::json!({
            "cells": [{ "cell_type": "markdown", "source": ["# Cargo\n", "Violet crates: 19"] }],
        })
        .to_string()
        .into_bytes();
        let issued = issue_attachment_upload_url(
            &AttachmentCreateUploadUrlInput {
                r#type: Some(AttachmentUploadType::File),
                name: "cargo.ipynb".to_string(),
                mime_type: "application/x-ipynb+json".to_string(),
                size_bytes: bytes.len() as u64,
            },
            &attachments_dir,
            1_000_000,
            &signer,
        )
        .expect("issued");
        let claims = claims_from(&issued, &signer, 1_000_000);
        assert_eq!(
            store_attachment_upload(
                &claims,
                AttachmentUploadBody::Bytes(bytes.clone()),
                &attachments_dir,
                &documents
            )
            .await,
            StoreAttachmentUploadResult::Ok
        );
        assert_eq!(
            store_attachment_upload(
                &claims,
                AttachmentUploadBody::Bytes(bytes.clone()),
                &attachments_dir,
                &documents
            )
            .await,
            StoreAttachmentUploadResult::Ok
        );
        let path = format!("{attachments_dir}/{}.ipynb", issued.attachment_id);
        let extracted = std::fs::read_to_string(format!("{path}.txt")).expect("extracted");
        assert!(extracted.contains("Violet crates: 19"));
        let replacement = serde_json::json!({
            "cells": [{ "cell_type": "markdown", "source": ["# Cargo\n", "Violet crates: 28"] }],
        })
        .to_string()
        .into_bytes();
        assert_eq!(
            store_attachment_upload(
                &claims,
                AttachmentUploadBody::Bytes(replacement),
                &attachments_dir,
                &documents
            )
            .await,
            StoreAttachmentUploadResult::Failed {
                status: 409,
                detail: "Attachment already uploaded.".to_string(),
            }
        );
        assert_eq!(std::fs::read(&path).expect("original"), bytes);
    }

    // TS: "rejects tampered and malformed upload tokens"
    #[test]
    fn rejects_tampered_and_malformed_upload_tokens() {
        let (_directory, attachments_dir) = dir();
        let signer = test_signer();
        let issued =
            issue_attachment_upload_url(&image_input(), &attachments_dir, 1_000_000, &signer)
                .expect("issued");
        let token = token_of(&issued);
        let (payload, signature) = token.split_once('.').expect("token");
        assert!(
            validate_attachment_upload_token(
                &format!("{payload}x.{signature}"),
                &signer,
                1_000_000
            )
            .is_none()
        );
        assert!(
            validate_attachment_upload_token(&format!("{token}.extra"), &signer, 1_000_000)
                .is_none()
        );
        assert!(validate_attachment_upload_token("garbage", &signer, 1_000_000).is_none());
    }

    // TS: "accepts unexpired image upload tokens issued before file support"
    #[test]
    fn accepts_legacy_tokens_without_a_type() {
        let (_directory, attachments_dir) = dir();
        let signer = test_signer();
        let issued =
            issue_attachment_upload_url(&image_input(), &attachments_dir, 1_000_000, &signer)
                .expect("issued");
        let legacy = AttachmentUploadClaims {
            version: 1,
            kind: "attachment-upload".to_string(),
            r#type: AttachmentUploadType::Image,
            attachment_id: issued.attachment_id.clone(),
            name: "screenshot.png".to_string(),
            mime_type: "image/png".to_string(),
            size_bytes: 6,
            expires_at: issued.expires_at,
        };
        let _ = &legacy;
        let legacy_json = serde_json::json!({
            "version": 1,
            "kind": "attachment-upload",
            "attachmentId": issued.attachment_id,
            "name": "screenshot.png",
            "mimeType": "image/png",
            "sizeBytes": 6,
            "expiresAt": issued.expires_at,
        });
        let encoded = base64url_encode(
            serde_json::to_string(&legacy_json)
                .expect("json")
                .as_bytes(),
        );
        let signature = signer.sign(&encoded).expect("sign");
        let claims =
            validate_attachment_upload_token(&format!("{encoded}.{signature}"), &signer, 1_000_000)
                .expect("legacy claims");
        assert_eq!(claims.r#type, AttachmentUploadType::Image);
        assert_eq!(claims.attachment_id, issued.attachment_id);
    }

    // TS: "stores the expected bytes without leaving temporary files"
    #[tokio::test]
    async fn stores_expected_bytes_without_temporary_files() {
        let (_directory, attachments_dir) = dir();
        let signer = test_signer();
        let documents = crate::provider::document_text::make();
        let issued =
            issue_attachment_upload_url(&image_input(), &attachments_dir, 1_000_000, &signer)
                .expect("issued");
        let claims = claims_from(&issued, &signer, 1_000_000);
        assert_eq!(
            store_attachment_upload(
                &claims,
                AttachmentUploadBody::Bytes(vec![1, 2, 3]),
                &attachments_dir,
                &documents
            )
            .await,
            StoreAttachmentUploadResult::Failed {
                status: 400,
                detail: "Body was 3 bytes, expected 6.".to_string(),
            }
        );
        assert_eq!(
            store_attachment_upload(
                &claims,
                AttachmentUploadBody::Bytes(vec![0; 6]),
                &attachments_dir,
                &documents
            )
            .await,
            StoreAttachmentUploadResult::Ok
        );
        assert!(Path::new(&format!("{attachments_dir}/{}.png", issued.attachment_id)).exists());
        let parts: Vec<String> = std::fs::read_dir(&attachments_dir)
            .expect("readdir")
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".part"))
            .collect();
        assert!(parts.is_empty());
    }

    // TS: "streams generic files to a path with their original extension"
    #[tokio::test]
    async fn streams_generic_files_with_original_extension() {
        let (_directory, attachments_dir) = dir();
        let signer = test_signer();
        let documents = crate::provider::document_text::make();
        let issued = issue_attachment_upload_url(
            &AttachmentCreateUploadUrlInput {
                r#type: Some(AttachmentUploadType::File),
                name: "report.PDF".to_string(),
                mime_type: "application/pdf".to_string(),
                size_bytes: 6,
            },
            &attachments_dir,
            1_000_000,
            &signer,
        )
        .expect("issued");
        let claims = claims_from(&issued, &signer, 1_000_000);
        assert_eq!(
            store_attachment_upload(
                &claims,
                AttachmentUploadBody::Chunks(vec![vec![1, 2, 3], vec![4, 5, 6]]),
                &attachments_dir,
                &documents,
            )
            .await,
            StoreAttachmentUploadResult::Ok
        );
        assert!(
            issued.attachment_id.ends_with("-pdf"),
            "{}",
            issued.attachment_id
        );
        assert_eq!(
            std::fs::read(format!("{attachments_dir}/{}.pdf", issued.attachment_id))
                .expect("stored"),
            vec![1, 2, 3, 4, 5, 6]
        );
        delete_pending_attachment(&issued.attachment_id, &attachments_dir).await;
        assert_eq!(
            std::fs::read_dir(&attachments_dir)
                .expect("readdir")
                .count(),
            0
        );
    }

    // TS: "stores MIME-identified SVG files with a previewable signed extension"
    #[tokio::test]
    async fn stores_mime_identified_svg_files_with_signed_extension() {
        let (_directory, attachments_dir) = dir();
        let signer = test_signer();
        let documents = crate::provider::document_text::make();
        let bytes = b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>".to_vec();
        for name in ["diagram", "diagram.bin"] {
            let issued = issue_attachment_upload_url(
                &AttachmentCreateUploadUrlInput {
                    r#type: Some(AttachmentUploadType::File),
                    name: name.to_string(),
                    mime_type: "image/svg+xml".to_string(),
                    size_bytes: bytes.len() as u64,
                },
                &attachments_dir,
                1_000_000,
                &signer,
            )
            .expect("issued");
            let claims = claims_from(&issued, &signer, 1_000_000);
            assert_eq!(claims.name, format!("{name}.svg"));
            assert!(
                issued.attachment_id.ends_with("-svg"),
                "{}",
                issued.attachment_id
            );
            assert_eq!(
                store_attachment_upload(
                    &claims,
                    AttachmentUploadBody::Bytes(bytes.clone()),
                    &attachments_dir,
                    &documents
                )
                .await,
                StoreAttachmentUploadResult::Ok
            );
            assert_eq!(
                std::fs::read(format!("{attachments_dir}/{}.svg", issued.attachment_id))
                    .expect("stored"),
                bytes
            );
            delete_pending_attachment(&issued.attachment_id, &attachments_dir).await;
        }
        assert_eq!(
            std::fs::read_dir(&attachments_dir)
                .expect("readdir")
                .count(),
            0
        );
    }

    // TS: "removes partial streamed uploads that exceed their signed size"
    #[tokio::test]
    async fn removes_partial_uploads_exceeding_signed_size() {
        let (_directory, attachments_dir) = dir();
        let signer = test_signer();
        let documents = crate::provider::document_text::make();
        let issued =
            issue_attachment_upload_url(&image_input(), &attachments_dir, 1_000_000, &signer)
                .expect("issued");
        let claims = claims_from(&issued, &signer, 1_000_000);
        assert_eq!(
            store_attachment_upload(
                &claims,
                AttachmentUploadBody::Chunks(vec![vec![0; 7]]),
                &attachments_dir,
                &documents,
            )
            .await,
            StoreAttachmentUploadResult::Failed {
                status: 400,
                detail: "Body was 7 bytes, expected 6.".to_string(),
            }
        );
        assert_eq!(
            std::fs::read_dir(&attachments_dir)
                .expect("readdir")
                .count(),
            0
        );
    }

    // TS: "deletes pending uploads without deleting thread-owned copies"
    #[tokio::test]
    async fn deletes_pending_uploads_without_deleting_thread_owned_copies() {
        let (_directory, attachments_dir) = dir();
        let uuid = "00000000-0000-4000-8000-0000000000dd";
        let pending_id = format!("pending-{uuid}");
        let claimed_id = format!("thread-1-{uuid}");
        let pending_path = format!("{attachments_dir}/{pending_id}.png");
        let claimed_path = format!("{attachments_dir}/{claimed_id}.png");
        std::fs::write(&pending_path, b"pixels").expect("pending");
        std::fs::write(&claimed_path, b"pixels").expect("claimed");
        delete_pending_attachment(&pending_id, &attachments_dir).await;
        delete_pending_attachment(&pending_id, &attachments_dir).await;
        delete_pending_attachment(&claimed_id, &attachments_dir).await;
        assert!(!Path::new(&pending_path).exists());
        assert!(Path::new(&claimed_path).exists());
    }
}
