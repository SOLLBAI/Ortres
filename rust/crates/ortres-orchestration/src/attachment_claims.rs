#![allow(dead_code)]

//! Port of `apps/server/src/orchestration-v2/AttachmentClaims.ts` (172 lines).
//!
//! Declarations: `AttachmentClaimError`, `validateAttachmentLimits`,
//! `ClaimedAttachments`, `attachmentIsPendingUpload`,
//! `releaseClaimedAttachments`, `claimPendingAttachments`. Depends on the
//! `config` (#1021), `attachmentStore` (#1281/#1280), `image` (#1290), and
//! `DocumentText` (#2050) ports. Effects become futures over injected
//! filesystem/document slices; the contracts attachment types are modelled
//! locally with exact JSON field names.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use ortres_shared::image::{infer_image_extension, is_svg_attachment};
use ortres_store::attachment_segment::{
    parse_thread_segment_from_attachment_id, to_safe_thread_attachment_segment,
};

/// `PENDING_ATTACHMENT_THREAD_SEGMENT` (attachmentStore).
pub const PENDING_ATTACHMENT_THREAD_SEGMENT: &str = "pending";

/// `ServerConfig` fields this slice reads (`attachmentsDir`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ServerConfigLike {
    pub attachments_dir: String,
}

/// `AttachmentClaimPlan` (attachmentStore.ts lines 207–215).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachmentClaimPlan {
    pub current_path: String,
    pub final_id: String,
    pub final_path: String,
}

pub enum AttachmentPathResolution {
    Ok(AttachmentClaimPlan),
    Err(String),
}

pub fn plan_attachment_claim(input: PlanClaimInput<'_>) -> AttachmentPathResolution {
    let Some(uuid) = parse_attachment_uuid(input.attachment_id) else {
        return AttachmentPathResolution::Err("invalid attachment id".to_string());
    };
    let Some(requested_segment) = parse_thread_segment_from_attachment_id(input.attachment_id)
    else {
        return AttachmentPathResolution::Err("invalid attachment id".to_string());
    };
    if to_safe_thread_attachment_segment(input.thread_id).is_none() {
        return AttachmentPathResolution::Err("invalid thread id".to_string());
    }
    if requested_segment != PENDING_ATTACHMENT_THREAD_SEGMENT {
        return AttachmentPathResolution::Err("attachment must be a pending upload".to_string());
    }
    let Some(current_path) =
        resolve_attachment_path_by_id_local(input.attachments_dir, input.attachment_id, &uuid)
    else {
        return AttachmentPathResolution::Err(
            "attachment not found (removed or expired)".to_string(),
        );
    };
    let _ = uuid;
    let file_extension = parse_attachment_file_extension(input.attachment_id);
    let Some(final_id) = create_attachment_id(input.thread_id, file_extension.as_deref()) else {
        return AttachmentPathResolution::Err("failed to create attachment id".to_string());
    };
    let extension = path_extension(&current_path);
    let Some(expected_final_path) =
        resolve_attachment_relative_path(input.attachments_dir, &format!("{final_id}{extension}"))
    else {
        return AttachmentPathResolution::Err("failed to resolve attachment path".to_string());
    };
    AttachmentPathResolution::Ok(AttachmentClaimPlan {
        current_path,
        final_id,
        final_path: expected_final_path,
    })
}

pub fn resolve_attachment_path(
    attachments_dir: &str,
    attachment: &ChatAttachment,
) -> Option<String> {
    let relative_path = attachment_relative_path_local(attachment)?;
    resolve_attachment_relative_path(attachments_dir, &relative_path)
}

fn parse_attachment_uuid(attachment_id: &str) -> Option<String> {
    // UUID portion after the thread segment (attachmentStore `parseAttachmentUuid`).
    let rest = attachment_id
        .split_once('-')
        .map(|(_, tail)| tail)
        .unwrap_or(attachment_id);
    let candidate = rest.get(..36)?;
    if candidate.len() == 36
        && candidate
            .bytes()
            .enumerate()
            .all(|(index, byte)| match index {
                8 | 13 | 18 | 23 => byte == b'-',
                _ => byte.is_ascii_hexdigit(),
            })
    {
        Some(candidate.to_string())
    } else {
        None
    }
}

/// `parseAttachmentFileExtension` (attachmentStore).
pub(crate) fn parse_attachment_file_extension(attachment_id: &str) -> Option<String> {
    parse_thread_segment_from_attachment_id(attachment_id)?;
    // The id ends with its UUID, whose last group has 12 digits, or with an extension.
    let last = attachment_id.rsplit('-').next()?;
    (last.len() <= 10).then(|| last.to_ascii_lowercase())
}

fn create_attachment_id(thread_id: &str, extension: Option<&str>) -> Option<String> {
    let segment = to_safe_thread_attachment_segment(thread_id)?;
    let uuid = uuid_v4_random();
    Some(match extension {
        Some(extension) => format!("{segment}-{uuid}-{extension}").to_lowercase(),
        None => format!("{segment}-{uuid}").to_lowercase(),
    })
}

fn uuid_v4_random() -> String {
    // Random UUID v4 from the OS (mirrors crypto.randomUUID()).
    let mut bytes = [0u8; 16];
    fill_random(&mut bytes);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

#[cfg(unix)]
fn fill_random(bytes: &mut [u8]) {
    use std::io::Read;
    if let Ok(mut file) = std::fs::File::open("/dev/urandom") {
        let _ = file.read_exact(bytes);
    }
}

#[cfg(not(unix))]
fn fill_random(bytes: &mut [u8]) {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};
    static STATE: AtomicU64 = AtomicU64::new(0);
    let mut state = STATE
        .fetch_add(0x9e37_79b9_7f4a_7c15, Ordering::SeqCst)
        .wrapping_add(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|duration| duration.as_nanos() as u64)
                .unwrap_or(0),
        )
        .wrapping_add((std::process::id() as u64) << 32);
    for byte in bytes {
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        *byte = state.wrapping_mul(0x2545_f491_4f6c_dd1d).to_le_bytes()[7];
    }
}

fn attachment_relative_path_local(attachment: &ChatAttachment) -> Option<String> {
    match attachment.attachment_type.as_str() {
        "image" => Some(format!(
            "{}{}",
            attachment.id,
            infer_image_extension(&attachment.mime_type, Some(&attachment.name))
        )),
        "file" => Some(format!(
            "{}{}",
            attachment.id,
            attachment_file_extension_local(&attachment.name)
        )),
        _ => None,
    }
}

fn attachment_file_extension_local(file_name: &str) -> String {
    let extension = std::path::Path::new(file_name)
        .extension()
        .map(|ext| format!(".{}", ext.to_string_lossy().to_lowercase()))
        .unwrap_or_default();
    if extension == ".part"
        || extension.len() < 2
        || extension.len() > 11
        || !extension[1..]
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
    {
        return ".bin".to_string();
    }
    extension
}

pub(crate) fn resolve_attachment_path_by_id_local(
    attachments_dir: &str,
    attachment_id: &str,
    _uuid: &str,
) -> Option<String> {
    let normalized = normalize_attachment_relative_path_local(attachment_id)?;
    if normalized.contains('/') || normalized.contains('.') {
        return None;
    }
    if let Some(extension) = parse_attachment_file_extension(&normalized) {
        let file_path = resolve_attachment_relative_path(
            attachments_dir,
            &format!("{normalized}.{extension}"),
        )?;
        return std::path::Path::new(&file_path)
            .exists()
            .then_some(file_path);
    }
    for extension in [
        ".avif", ".bmp", ".gif", ".heic", ".heif", ".ico", ".jpeg", ".jpg", ".png", ".svg",
        ".tiff", ".webp", ".bin",
    ] {
        let Some(maybe_path) =
            resolve_attachment_relative_path(attachments_dir, &format!("{normalized}{extension}"))
        else {
            continue;
        };
        if std::path::Path::new(&maybe_path).exists() {
            return Some(maybe_path);
        }
    }
    None
}

fn normalize_attachment_relative_path_local(raw_relative_path: &str) -> Option<String> {
    let with_forward_slashes = raw_relative_path.replace('\\', "/");
    let normalized = normalize_posix_path(&with_forward_slashes);
    let stripped = normalized.trim_start_matches('/');
    if stripped.is_empty() || stripped.starts_with("..") || stripped.contains('\u{0}') {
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

pub(crate) fn resolve_attachment_relative_path(
    attachments_dir: &str,
    relative_path: &str,
) -> Option<String> {
    let normalized_relative_path = normalize_attachment_relative_path_local(relative_path)?;
    let attachments_root = resolve_node_path(attachments_dir);
    let file_path = normalize_components(&attachments_root.join(&normalized_relative_path));
    if file_path != attachments_root && file_path.starts_with(&attachments_root) {
        Some(file_path.to_string_lossy().into_owned())
    } else {
        None
    }
}

fn resolve_node_path(input: &str) -> std::path::PathBuf {
    let path = std::path::Path::new(input);
    if path.is_absolute() {
        normalize_components(path)
    } else {
        let base = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
        normalize_components(&base.join(path))
    }
}

fn normalize_components(path: &std::path::Path) -> std::path::PathBuf {
    use std::path::Component;
    let mut normalized = std::path::PathBuf::new();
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

fn path_extension(path: &str) -> String {
    std::path::Path::new(path)
        .extension()
        .map(|extension| format!(".{}", extension.to_string_lossy()))
        .unwrap_or_default()
}

/// `AttachmentClaimError` (`Schema.TaggedError`, lines 20–26).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentClaimError {
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<serde_json::Value>,
}

impl AttachmentClaimError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            cause: None,
        }
    }

    pub fn with_cause(message: impl Into<String>, cause: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            cause: Some(serde_json::json!({ "message": cause.into() })),
        }
    }

    pub fn tag(&self) -> &'static str {
        "AttachmentClaimError"
    }
}

impl std::fmt::Display for AttachmentClaimError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for AttachmentClaimError {}

/// `ChatAttachment` (`@ortres/contracts`): image/file/unknown union by `type`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatAttachment {
    #[serde(rename = "type")]
    pub attachment_type: String,
    pub id: String,
    pub name: String,
    #[serde(rename = "mimeType")]
    pub mime_type: String,
    #[serde(rename = "sizeBytes")]
    pub size_bytes: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<Value>,
}

/// `ClaimedAttachments` (lines 35–38).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimedAttachments {
    pub attachments: Vec<ChatAttachment>,
    pub claimed_paths: Vec<String>,
}

/// `getProviderAttachmentLimitError` (`@ortres/contracts`): the first limit error, or `None`.
pub fn get_provider_attachment_limit_error(attachments: &[ChatAttachment]) -> Option<String> {
    // MAX_ATTACHMENTS_PER_MESSAGE = 10
    if attachments.len() > 10 {
        return Some(format!(
            "Too many attachments: got {} (maximum 10 per message).",
            attachments.len()
        ));
    }
    // MAX_ATTACHMENT_BYTES_PER_MESSAGE = 25 * 1024 * 1024
    let total: i64 = attachments
        .iter()
        .map(|attachment| attachment.size_bytes)
        .sum();
    if total > 25 * 1024 * 1024 {
        return Some(format!(
            "Attachments total {total} bytes (maximum 26214400 bytes per message)."
        ));
    }
    // MAX_IMAGE_ATTACHMENT_BYTES = 10 * 1024 * 1024
    for attachment in attachments {
        if attachment.attachment_type == "image" && attachment.size_bytes > 10 * 1024 * 1024 {
            return Some(format!(
                "Attachment '{}' is too large: got {} bytes (maximum 10485760 bytes for an image).",
                attachment.name, attachment.size_bytes
            ));
        }
    }
    None
}

/// `validateAttachmentLimits` (lines 28–33).
pub fn validate_attachment_limits(
    attachments: &[ChatAttachment],
) -> Result<(), AttachmentClaimError> {
    match get_provider_attachment_limit_error(attachments) {
        Some(message) => Err(AttachmentClaimError::new(message)),
        None => Ok(()),
    }
}

/// `attachmentIsPendingUpload` (lines 40–42).
pub fn attachment_is_pending_upload(attachment: &ChatAttachment) -> bool {
    parse_thread_segment_from_attachment_id(&attachment.id).as_deref()
        == Some(PENDING_ATTACHMENT_THREAD_SEGMENT)
}

/// Filesystem slice (`FileSystem` subset).
pub type ClaimStatFn =
    Arc<dyn Fn(String) -> Pin<Box<dyn Future<Output = Result<i64, String>> + Send>> + Send + Sync>;
pub type ClaimCopyFileFn = Arc<
    dyn Fn(String, String) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>>
        + Send
        + Sync,
>;
pub type ClaimRemoveFn =
    Arc<dyn Fn(String) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>> + Send + Sync>;
pub type ClaimExistsFn =
    Arc<dyn Fn(&str) -> Pin<Box<dyn Future<Output = bool> + Send>> + Send + Sync>;

pub struct ClaimFsDeps {
    pub stat: ClaimStatFn,
    pub copy_file: ClaimCopyFileFn,
    pub remove: ClaimRemoveFn,
    pub exists: ClaimExistsFn,
}

/// Document extraction slice (`DocumentText.ensure`).
pub type EnsureExtractedFn =
    Arc<dyn Fn(String) -> Pin<Box<dyn Future<Output = Option<String>> + Send>> + Send + Sync>;

/// `releaseClaimedAttachments` (lines 45–64): sequential, uninterruptible, errors ignored.
pub async fn release_claimed_attachments(deps: &ClaimFsDeps, claimed_paths: &[String]) {
    if claimed_paths.is_empty() {
        return;
    }
    for path in claimed_paths {
        let _ = (deps.remove)(path.clone()).await;
        let _ = (deps.remove)(format!("{path}.txt")).await;
    }
}

/// `claimPendingAttachments` (lines 67–172).
#[allow(clippy::too_many_arguments)]
pub async fn claim_pending_attachments(
    config: &ServerConfigLike,
    fs: &ClaimFsDeps,
    ensure_extracted: &EnsureExtractedFn,
    thread_id: &str,
    attachments: &[ChatAttachment],
) -> Result<ClaimedAttachments, AttachmentClaimError> {
    validate_attachment_limits(attachments)?;
    let unique: std::collections::HashSet<&str> = attachments
        .iter()
        .map(|attachment| attachment.id.as_str())
        .collect();
    if unique.len() != attachments.len() {
        return Err(AttachmentClaimError::new(
            "Duplicate attachment ids are not allowed.",
        ));
    }
    if !attachments.iter().any(attachment_is_pending_upload) {
        return Ok(ClaimedAttachments {
            attachments: attachments.to_vec(),
            claimed_paths: Vec::new(),
        });
    }

    let mut claimed_paths: Vec<String> = Vec::new();
    let mut normalized_attachments: Vec<ChatAttachment> = Vec::new();
    let work = async {
        for attachment in attachments {
            if !attachment_is_pending_upload(attachment) {
                normalized_attachments.push(attachment.clone());
                continue;
            }
            let claim = plan_attachment_claim(PlanClaimInput {
                attachments_dir: &config.attachments_dir,
                thread_id,
                attachment_id: &attachment.id,
            });
            let claim = match claim {
                AttachmentPathResolution::Ok(claim) => claim,
                AttachmentPathResolution::Err(reason) => {
                    return Err(AttachmentClaimError::new(format!(
                        "Attachment '{}' cannot be sent: {reason}.",
                        attachment.name
                    )));
                }
            };
            let size = (fs.stat)(claim.current_path.clone())
                .await
                .map_err(|cause| {
                    AttachmentClaimError::with_cause(
                        format!(
                            "Attachment '{}' cannot be sent: attachment not found.",
                            attachment.name
                        ),
                        cause,
                    )
                })?;
            if size != attachment.size_bytes {
                return Err(AttachmentClaimError::new(format!(
                    "Attachment '{}' cannot be sent: stored size does not match.",
                    attachment.name
                )));
            }
            let mut normalized = attachment.clone();
            normalized.id = claim.final_id.clone();
            if attachment.attachment_type == "file"
                && is_svg_attachment(&attachment.name, &attachment.mime_type)
                && !attachment.name.to_lowercase().ends_with(".svg")
            {
                normalized.name = format!("{}.svg", attachment.name);
            }
            normalized.mime_type = attachment.mime_type.to_lowercase();

            let expected_path = resolve_attachment_path(&config.attachments_dir, &normalized);
            if expected_path.as_deref() != Some(claim.final_path.as_str()) {
                return Err(AttachmentClaimError::new(format!(
                    "Attachment '{}' cannot be sent: attachment type does not match the upload.",
                    attachment.name
                )));
            }
            // Copies isolate edits from the retry source. Keep the uncancellable copy and rollback registration
            // uninterruptible so cleanup always sees completed writes.
            (fs.copy_file)(claim.current_path.clone(), claim.final_path.clone())
                .await
                .map_err(|cause| {
                    AttachmentClaimError::with_cause(
                        format!(
                            "Failed to claim attachment '{}' for this thread.",
                            attachment.name
                        ),
                        cause,
                    )
                })?;
            claimed_paths.push(claim.final_path.clone());
            let sidecar = format!("{}.txt", claim.current_path);
            if (fs.exists)(&sidecar).await {
                let sidecar_copy =
                    (fs.copy_file)(sidecar, format!("{}.txt", claim.final_path)).await;
                if sidecar_copy.is_ok() {
                    claimed_paths.push(format!("{}.txt", claim.final_path));
                } else {
                    let _ = (fs.remove)(format!("{}.txt", claim.final_path)).await;
                }
            } else if let Some(extracted) = ensure_extracted(claim.final_path.clone()).await {
                claimed_paths.push(extracted);
            }
            normalized_attachments.push(normalized);
        }
        Ok(())
    };
    match work.await {
        Ok(()) => Ok(ClaimedAttachments {
            attachments: normalized_attachments,
            claimed_paths,
        }),
        Err(error) => {
            // `Effect.onError(() => releaseClaimedAttachments(claimedPaths))`
            release_claimed_attachments(fs, &claimed_paths).await;
            Err(error)
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlanClaimInput<'a> {
    pub attachments_dir: &'a str,
    pub thread_id: &'a str,
    pub attachment_id: &'a str,
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn attachment(id: &str, attachment_type: &str, name: &str, size: i64) -> ChatAttachment {
        ChatAttachment {
            attachment_type: attachment_type.to_string(),
            id: id.to_string(),
            name: name.to_string(),
            mime_type: "text/plain".to_string(),
            size_bytes: size,
            source: None,
        }
    }

    fn pending_id() -> String {
        "pending-00000000-0000-4000-8000-0000000000aa-txt".to_string()
    }

    fn test_config(label: &str) -> (ServerConfigLike, std::path::PathBuf) {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT_DIR: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "ortres-attachment-claims-{label}-{}-{}",
            std::process::id(),
            NEXT_DIR.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        (
            ServerConfigLike {
                attachments_dir: dir.to_string_lossy().into_owned(),
            },
            dir,
        )
    }

    fn pending_path(config: &ServerConfigLike) -> String {
        std::path::Path::new(&config.attachments_dir)
            .join(format!("{}.txt", pending_id()))
            .to_string_lossy()
            .into_owned()
    }

    #[allow(clippy::too_many_arguments)]
    fn fs_deps(
        sizes: std::collections::HashMap<String, i64>,
        copied: Arc<Mutex<Vec<(String, String)>>>,
        removed: Arc<Mutex<Vec<String>>>,
        existing_sidecars: std::collections::HashSet<String>,
    ) -> ClaimFsDeps {
        ClaimFsDeps {
            stat: Arc::new(move |path| {
                let sizes = sizes.clone();
                Box::pin(async move {
                    sizes
                        .get(&path)
                        .copied()
                        .ok_or_else(|| "NotFound".to_string())
                })
            }),
            copy_file: Arc::new(move |from, to| {
                let copied = Arc::clone(&copied);
                Box::pin(async move {
                    copied.lock().expect("lock").push((from, to));
                    Ok(())
                })
            }),
            remove: Arc::new(move |path| {
                let removed = Arc::clone(&removed);
                Box::pin(async move {
                    removed.lock().expect("lock").push(path);
                    Ok(())
                })
            }),
            exists: Arc::new(move |path| {
                let existing_sidecars = existing_sidecars.clone();
                let path = path.to_string();
                Box::pin(async move { existing_sidecars.contains(&path) })
            }),
        }
    }

    // TS: AttachmentClaims.test.ts branches (part-6 slice): claim/release/limits
    #[test]
    fn limit_validation_reports_the_first_error() {
        let many: Vec<ChatAttachment> = (0..11)
            .map(|index| attachment(&format!("id-{index}"), "file", "a.txt", 1))
            .collect();
        assert_eq!(
            validate_attachment_limits(&many)
                .expect_err("too many")
                .message,
            "Too many attachments: got 11 (maximum 10 per message)."
        );
        let total: Vec<ChatAttachment> = vec![
            attachment("a", "file", "a.bin", 20 * 1024 * 1024),
            attachment("b", "file", "b.bin", 6 * 1024 * 1024),
        ];
        assert_eq!(
            validate_attachment_limits(&total)
                .expect_err("total")
                .message,
            "Attachments total 27262976 bytes (maximum 26214400 bytes per message)."
        );
        let image = vec![attachment("img", "image", "big.png", 11 * 1024 * 1024)];
        assert_eq!(
            validate_attachment_limits(&image)
                .expect_err("image")
                .message,
            "Attachment 'big.png' is too large: got 11534336 bytes (maximum 10485760 bytes for an image)."
        );
        assert!(validate_attachment_limits(&[attachment("a", "file", "a.txt", 3)]).is_ok());
        assert_eq!(AttachmentClaimError::new("x").tag(), "AttachmentClaimError");
    }

    #[test]
    fn only_an_id_with_a_uuid_carries_a_file_extension() {
        let uuid = "00000000-0000-4000-8000-0000000000dd";
        let parsed = |id: String| parse_attachment_file_extension(&id);
        assert_eq!(
            parsed(format!("thread-1-{uuid}-pdf")).as_deref(),
            Some("pdf")
        );
        assert_eq!(
            parsed(format!("thread-1-{uuid}-PDF")).as_deref(),
            Some("pdf")
        );
        assert_eq!(
            parsed(format!("thread-1-{uuid}-abcdefghij")).as_deref(),
            Some("abcdefghij")
        );
        for id in [
            format!("thread-1-{uuid}"),
            format!("thread-1-{uuid}-abcdefghijk"),
            format!("thread-1-{uuid}.pdf"),
            format!("folder/thread-1-{uuid}-pdf"),
            format!("{uuid}-pdf"),
            "thread-abc".to_owned(),
            "thread-abc-pdf".to_owned(),
        ] {
            assert_eq!(parse_attachment_file_extension(&id), None, "{id}");
        }
    }

    #[test]
    fn an_image_path_carries_the_extension_of_its_type() {
        let folder = std::env::temp_dir().join("ortres-claims-extension");
        for (mime_type, name, extension) in [
            ("image/heic", "photo", "heic"),
            ("image/heif", "photo", "heif"),
            ("image/tiff", "scan", "tiff"),
            ("image/x-icon", "site.ico", "ico"),
            ("image/unknown", "photo.xyz", "bin"),
            ("image/png", "photo.jpg", "png"),
        ] {
            let attachment = ChatAttachment {
                mime_type: mime_type.to_owned(),
                ..attachment("thread-1", "image", name, 1)
            };
            let path = resolve_attachment_path(&folder.to_string_lossy(), &attachment);
            let expected = folder.join(format!("thread-1.{extension}"));
            assert_eq!(path.map(std::path::PathBuf::from), Some(expected), "{name}");
        }
    }

    #[test]
    fn pending_detection_uses_thread_segment() {
        assert!(attachment_is_pending_upload(&attachment(
            &pending_id(),
            "file",
            "a.txt",
            1
        )));
        assert!(!attachment_is_pending_upload(&attachment(
            "thread-1-00000000-0000-4000-8000-0000000000aa-txt",
            "file",
            "a.txt",
            1,
        )));
    }

    #[tokio::test]
    async fn claim_copies_pending_and_extracts_missing_sidecar() {
        let (config, dir) = test_config("copies");
        let pending = pending_path(&config);
        std::fs::write(&pending, b"abc").expect("write pending upload");
        let copied: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
        let removed: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let fs = fs_deps(
            std::collections::HashMap::from([(pending, 3)]),
            copied.clone(),
            removed.clone(),
            std::collections::HashSet::new(),
        );
        let ensure: EnsureExtractedFn =
            Arc::new(|path| Box::pin(async move { Some(format!("{path}.txt")) }));
        let claimed = claim_pending_attachments(
            &config,
            &fs,
            &ensure,
            "thread-1",
            &[attachment(&pending_id(), "file", "notes.TXT", 3)],
        )
        .await
        .expect("claimed");
        assert_eq!(claimed.attachments.len(), 1);
        let normalized = &claimed.attachments[0];
        assert!(normalized.id.starts_with("thread-1-"), "{}", normalized.id);
        assert!(normalized.mime_type == "text/plain");
        assert_eq!(copied.lock().expect("lock").len(), 1);
        assert!(
            claimed
                .claimed_paths
                .iter()
                .any(|path| path.ends_with(".txt")),
            "{:?}",
            claimed.claimed_paths
        );
        // Non-pending attachments pass through untouched.
        let plain = claim_pending_attachments(
            &config,
            &fs,
            &ensure,
            "thread-1",
            &[attachment(
                "thread-1-00000000-0000-4000-8000-0000000000aa-txt",
                "file",
                "a.txt",
                3,
            )],
        )
        .await
        .expect("plain");
        assert!(plain.claimed_paths.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn claim_rejects_duplicates_size_mismatch_and_missing() {
        let (config, dir) = test_config("rejects");
        let copied: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
        let removed: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let ensure: EnsureExtractedFn = Arc::new(|_| Box::pin(async { None }));
        // Duplicates.
        let fs = fs_deps(
            std::collections::HashMap::new(),
            copied.clone(),
            removed.clone(),
            std::collections::HashSet::new(),
        );
        let error = claim_pending_attachments(
            &config,
            &fs,
            &ensure,
            "thread-1",
            &[
                attachment(&pending_id(), "file", "a.txt", 3),
                attachment(&pending_id(), "file", "b.txt", 3),
            ],
        )
        .await
        .expect_err("duplicate");
        assert_eq!(error.message, "Duplicate attachment ids are not allowed.");

        // Missing file on disk.
        let error = claim_pending_attachments(
            &config,
            &fs,
            &ensure,
            "thread-1",
            &[attachment(&pending_id(), "file", "a.txt", 3)],
        )
        .await
        .expect_err("missing");
        assert_eq!(
            error.message,
            "Attachment 'a.txt' cannot be sent: attachment not found (removed or expired)."
        );

        // Staged file disappears before stat.
        let pending = pending_path(&config);
        std::fs::write(&pending, b"abc").expect("write pending upload");
        let error = claim_pending_attachments(
            &config,
            &fs,
            &ensure,
            "thread-1",
            &[attachment(&pending_id(), "file", "a.txt", 3)],
        )
        .await
        .expect_err("stat");
        assert_eq!(
            error.message,
            "Attachment 'a.txt' cannot be sent: attachment not found."
        );

        // Size mismatch.
        let fs = fs_deps(
            std::collections::HashMap::from([(pending, 99)]),
            copied.clone(),
            removed.clone(),
            std::collections::HashSet::new(),
        );
        let error = claim_pending_attachments(
            &config,
            &fs,
            &ensure,
            "thread-1",
            &[attachment(&pending_id(), "file", "a.txt", 3)],
        )
        .await
        .expect_err("size");
        assert_eq!(
            error.message,
            "Attachment 'a.txt' cannot be sent: stored size does not match."
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn release_removes_paths_and_sidecars_sequentially() {
        let removed: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let fs = ClaimFsDeps {
            stat: Arc::new(|_| Box::pin(async { Err("unused".to_string()) })),
            copy_file: Arc::new(|_, _| Box::pin(async { Ok(()) })),
            remove: Arc::new({
                let removed = Arc::clone(&removed);
                move |path| {
                    let removed = Arc::clone(&removed);
                    Box::pin(async move {
                        removed.lock().expect("lock").push(path);
                        Ok(())
                    })
                }
            }),
            exists: Arc::new(|_| Box::pin(async { false })),
        };
        release_claimed_attachments(&fs, &[]).await;
        assert!(removed.lock().expect("lock").is_empty());
        release_claimed_attachments(&fs, &["/a/b".to_string(), "/a/c".to_string()]).await;
        assert_eq!(
            removed.lock().expect("lock").as_slice(),
            ["/a/b", "/a/b.txt", "/a/c", "/a/c.txt"]
        );
    }
}
