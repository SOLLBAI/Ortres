#![allow(dead_code)]
#![allow(private_interfaces)]
#![allow(
    clippy::enum_variant_names,
    clippy::large_enum_variant,
    clippy::result_large_err,
    clippy::type_complexity
)]

//! Port of `apps/server/src/preview/ServerBrowser.ts` lines 1–308.
//!
//! Declarations: `SERVER_HOST_CLIENT_ID`, `SavedProfilesJson`, `decodeSavedProfiles`,
//! `encodeSavedProfiles`, `RENDER_SCALE`, `SCREENCAST_ACK_PACE_MS`, `SCREENCAST_SETTLE_MS`,
//! `SCREENCAST_MOTION_FRAMES`, `SCREENCAST_MOTION_WINDOW_MS`, `SCREENCAST_MOTION_QUALITY`,
//! `HOST_RECONNECT_DELAY`, `DESKTOP_ATTACH_TIMEOUT`, `VIEWER_STILL_TIMEOUT_MS`,
//! `VIEWER_OUTPUT_LIMIT`, `RECORDING_SCREENCAST`, `RECORDING_BINARY_EXPORT_MIN_BYTES`,
//! `RECORDING_DOWNLOAD_TIMEOUT_MS`, `decodeViewportSetting`, `AGENT_CURSOR_MOVE_MS`,
//! `AGENT_CURSOR_CLICK_LEAD_MS`, `DESKTOP_VIEWPORT_READ_TIMEOUT`, `DESKTOP_RESIZE_WAIT_MS`,
//! `DESKTOP_PAINT_CAPTURE`, `REVEAL_VIEWER_WAIT_MS`, `REVEAL_DESKTOP_SHOWN_WAIT_MS`,
//! `sleepUntil`, `awaitViewer`, `EDITABLE_AT_POINT_SCRIPT`, `UNATTACHED_FILL_VIEWPORT`,
//! `NAVIGATION_TIMEOUT_MS`, `STATUS_READ_MS`, `VIEWER_NAVIGATION_OPTIONS`,
//! `ACTION_TIMELINE_LIMIT`, `ServerBrowserTabNotFoundError`, `isTabNotFound`,
//! `isHostSetupError`, `ServerBrowserDownloadsCleanupError`, `ServerBrowserLaunchError`,
//! `ServerBrowserViewerOutput`, `ServerBrowserViewer`, `ProfileReporter`, `ServerBrowser`.

pub mod recordings;
pub mod viewer_state;

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ortres_shared::preview_viewport::PREVIEW_VIEWPORT_PRESETS;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::watch;

use crate::preview::manager::PreviewViewportSetting;
use crate::preview::preview_browser_host::PreviewBrowserHostError;

type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// `SERVER_HOST_CLIENT_ID` (the `SERVER_BROWSER_AUTOMATION_CLIENT_ID` contract value).
pub const SERVER_HOST_CLIENT_ID: &str = "server-browser";

/// `BrowserProfileKind` from `packages/contracts/src/browserProfile.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BrowserProfileKind {
    Persistent,
    Incognito,
}

/// `BrowserProfile` from `packages/contracts/src/browserProfile.ts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserProfile {
    pub id: String,
    pub name: String,
    pub kind: BrowserProfileKind,
}

/// `BrowserRecordingFrameRate` from `packages/contracts/src/preview.ts`.
pub type BrowserRecordingFrameRate = u32;

/// `PreviewReportProfilesInput` from `packages/contracts/src/preview.ts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewReportProfilesInput {
    pub profiles: Vec<BrowserProfile>,
    pub default_profile_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recording_frame_rate: Option<BrowserRecordingFrameRate>,
}

/// `SavedProfilesJson`: the `reported-profiles.json` catalog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedProfilesJson {
    pub profiles: Vec<BrowserProfile>,
    pub default_profile_id: String,
}

const BROWSER_PROFILE_ID_MAX_LENGTH: usize = 64;
const BROWSER_PROFILE_NAME_MAX_LENGTH: usize = 48;

fn utf16_length(value: &str) -> usize {
    value.encode_utf16().count()
}

fn validate_browser_profile_id(id: &str) -> Result<String, String> {
    let trimmed = id.trim();
    if trimmed.is_empty() {
        return Err("expected a non-blank string".to_owned());
    }
    if utf16_length(trimmed) > BROWSER_PROFILE_ID_MAX_LENGTH {
        return Err(format!(
            "expected a string at most {BROWSER_PROFILE_ID_MAX_LENGTH} characters long"
        ));
    }
    if trimmed.chars().any(char::is_control) {
        return Err("expected a string without control characters".to_owned());
    }
    Ok(trimmed.to_owned())
}

fn validate_browser_profile_name(name: &str) -> Result<String, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("expected a non-blank string".to_owned());
    }
    if utf16_length(trimmed) > BROWSER_PROFILE_NAME_MAX_LENGTH {
        return Err(format!(
            "expected a string at most {BROWSER_PROFILE_NAME_MAX_LENGTH} characters long"
        ));
    }
    Ok(trimmed.to_owned())
}

/// `decodeSavedProfiles`: parse and validate `reported-profiles.json`.
pub fn decode_saved_profiles(json: &str) -> Result<SavedProfilesJson, String> {
    let mut saved: SavedProfilesJson =
        serde_json::from_str(json).map_err(|error| error.to_string())?;
    saved.default_profile_id = validate_browser_profile_id(&saved.default_profile_id)?;
    for profile in &mut saved.profiles {
        profile.id = validate_browser_profile_id(&profile.id)?;
        profile.name = validate_browser_profile_name(&profile.name)?;
    }
    Ok(saved)
}

/// `encodeSavedProfiles`: write the catalog as `reported-profiles.json`.
pub fn encode_saved_profiles(saved: &SavedProfilesJson) -> String {
    let mut normalized = saved.clone();
    normalized.default_profile_id = normalized.default_profile_id.trim().to_owned();
    for profile in &mut normalized.profiles {
        profile.id = profile.id.trim().to_owned();
        profile.name = profile.name.trim().to_owned();
    }
    serde_json::to_string(&normalized).unwrap_or_default()
}

/// `RENDER_SCALE`.
pub const RENDER_SCALE: u32 = 2;
/// `SCREENCAST_ACK_PACE_MS`.
pub const SCREENCAST_ACK_PACE_MS: u64 = 100;
/// `SCREENCAST_SETTLE_MS`.
pub const SCREENCAST_SETTLE_MS: u64 = 200;
/// `SCREENCAST_MOTION_FRAMES`.
pub const SCREENCAST_MOTION_FRAMES: usize = 4;
/// `SCREENCAST_MOTION_WINDOW_MS`.
pub const SCREENCAST_MOTION_WINDOW_MS: u64 = 300;
/// `SCREENCAST_MOTION_QUALITY`.
pub const SCREENCAST_MOTION_QUALITY: u32 = 50;
/// `HOST_RECONNECT_DELAY`.
pub const HOST_RECONNECT_DELAY: &str = "1 second";
/// `DESKTOP_ATTACH_TIMEOUT`.
pub const DESKTOP_ATTACH_TIMEOUT: &str = "10 seconds";
/// `VIEWER_STILL_TIMEOUT_MS`.
pub const VIEWER_STILL_TIMEOUT_MS: u64 = 2_000;
/// `VIEWER_OUTPUT_LIMIT`.
pub const VIEWER_OUTPUT_LIMIT: usize = 64;

/// `RECORDING_SCREENCAST`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordingScreencast {
    pub format: &'static str,
    pub quality: u32,
    pub every_nth_frame: u32,
}

/// `RECORDING_SCREENCAST`.
pub const RECORDING_SCREENCAST: RecordingScreencast = RecordingScreencast {
    format: "jpeg",
    quality: 90,
    every_nth_frame: 1,
};

/// `RECORDING_BINARY_EXPORT_MIN_BYTES`.
pub const RECORDING_BINARY_EXPORT_MIN_BYTES: usize = 8 * 1024 * 1024;
/// `RECORDING_DOWNLOAD_TIMEOUT_MS`.
pub const RECORDING_DOWNLOAD_TIMEOUT_MS: u64 = 5_000;
/// `AGENT_CURSOR_MOVE_MS`.
pub const AGENT_CURSOR_MOVE_MS: u64 = 160;
/// `AGENT_CURSOR_CLICK_LEAD_MS`.
pub const AGENT_CURSOR_CLICK_LEAD_MS: u64 = 40;
/// `DESKTOP_VIEWPORT_READ_TIMEOUT`.
pub const DESKTOP_VIEWPORT_READ_TIMEOUT: &str = "1 second";
/// `DESKTOP_RESIZE_WAIT_MS`.
pub const DESKTOP_RESIZE_WAIT_MS: u64 = 1000;

/// `DESKTOP_PAINT_CAPTURE` clip.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct DesktopPaintCaptureClip {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub scale: u32,
}

/// `DESKTOP_PAINT_CAPTURE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct DesktopPaintCapture {
    pub format: &'static str,
    pub quality: u32,
    pub clip: DesktopPaintCaptureClip,
}

/// `DESKTOP_PAINT_CAPTURE`: answered only once the guest paints a frame.
pub const DESKTOP_PAINT_CAPTURE: DesktopPaintCapture = DesktopPaintCapture {
    format: "jpeg",
    quality: 1,
    clip: DesktopPaintCaptureClip {
        x: 0,
        y: 0,
        width: 1,
        height: 1,
        scale: 1,
    },
};

/// `REVEAL_VIEWER_WAIT_MS`.
pub const REVEAL_VIEWER_WAIT_MS: u64 = 1000;
/// `REVEAL_DESKTOP_SHOWN_WAIT_MS`.
pub const REVEAL_DESKTOP_SHOWN_WAIT_MS: u64 = 3000;

/// `UNATTACHED_FILL_VIEWPORT`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreviewViewportSize {
    pub width: u32,
    pub height: u32,
}

/// `UNATTACHED_FILL_VIEWPORT`.
pub const UNATTACHED_FILL_VIEWPORT: PreviewViewportSize = PreviewViewportSize {
    width: 1280,
    height: 800,
};

/// `NAVIGATION_TIMEOUT_MS`.
pub const NAVIGATION_TIMEOUT_MS: u64 = 15_000;
/// `STATUS_READ_MS`.
pub const STATUS_READ_MS: u64 = 250;

/// `VIEWER_NAVIGATION_OPTIONS`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ViewerNavigationOptions {
    pub wait_until: &'static str,
    pub timeout: u64,
}

/// `VIEWER_NAVIGATION_OPTIONS`.
pub const VIEWER_NAVIGATION_OPTIONS: ViewerNavigationOptions = ViewerNavigationOptions {
    wait_until: "commit",
    timeout: NAVIGATION_TIMEOUT_MS,
};

/// `ACTION_TIMELINE_LIMIT`.
pub const ACTION_TIMELINE_LIMIT: usize = 50;

const LEGACY_PREVIEW_VIEWPORT_PRESET_IDS: [&str; 8] = [
    "desktop-1920x1080",
    "desktop-1440x900",
    "laptop-1366x768",
    "laptop-1280x800",
    "ipad-pro-11",
    "iphone-15-pro",
    "pixel-8",
    "galaxy-s24",
];

const PREVIEW_VIEWPORT_MIN_DIMENSION: i64 = 240;
const PREVIEW_VIEWPORT_MAX_DIMENSION: i64 = 3840;
const PREVIEW_VIEWPORT_MAX_AREA: i64 = 3840 * 2160;

fn decode_viewport_dimension(value: Option<&Value>, key: &str) -> Result<i64, String> {
    let number = match value {
        Some(Value::Number(number)) => number.as_i64().or_else(|| {
            number
                .as_f64()
                .filter(|value| value.fract() == 0.0)
                .map(|value| value as i64)
        }),
        _ => None,
    }
    .ok_or_else(|| format!("{key} must be an integer"))?;
    if !(PREVIEW_VIEWPORT_MIN_DIMENSION..=PREVIEW_VIEWPORT_MAX_DIMENSION).contains(&number) {
        return Err(format!(
            "{key} must be between {PREVIEW_VIEWPORT_MIN_DIMENSION} and {PREVIEW_VIEWPORT_MAX_DIMENSION}"
        ));
    }
    Ok(number)
}

fn decode_viewport_size(object: &serde_json::Map<String, Value>) -> Result<(i64, i64), String> {
    let width = decode_viewport_dimension(object.get("width"), "width")?;
    let height = decode_viewport_dimension(object.get("height"), "height")?;
    if width * height > PREVIEW_VIEWPORT_MAX_AREA {
        return Err(format!(
            "Viewport area must not exceed {PREVIEW_VIEWPORT_MAX_AREA} pixels."
        ));
    }
    Ok((width, height))
}

fn is_stored_preview_viewport_preset_id(id: &str) -> bool {
    PREVIEW_VIEWPORT_PRESETS
        .iter()
        .any(|preset| preset.id == id)
        || LEGACY_PREVIEW_VIEWPORT_PRESET_IDS.contains(&id)
}

/// `decodeViewportSetting`.
pub fn decode_viewport_setting(value: &Value) -> Result<PreviewViewportSetting, String> {
    let object = value
        .as_object()
        .ok_or_else(|| "Expected an object".to_owned())?;
    let Some(tag) = object.get("_tag").and_then(Value::as_str) else {
        return Err("Expected _tag".to_owned());
    };
    match tag {
        "fill" => Ok(PreviewViewportSetting::Fill),
        "freeform" => {
            let (width, height) = decode_viewport_size(object)?;
            Ok(PreviewViewportSetting::Freeform { width, height })
        }
        "preset" => {
            let (width, height) = decode_viewport_size(object)?;
            let preset_id = object
                .get("presetId")
                .and_then(Value::as_str)
                .ok_or_else(|| "presetId must be a string".to_owned())?;
            if !is_stored_preview_viewport_preset_id(preset_id) {
                return Err(format!("Unknown preview viewport preset: {preset_id}"));
            }
            Ok(PreviewViewportSetting::Preset {
                width,
                height,
                preset_id: preset_id.to_owned(),
            })
        }
        other => Err(format!("Unknown preview viewport setting: {other}")),
    }
}

fn now_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |duration| duration.as_secs_f64() * 1000.0)
}

/// `sleepUntil`.
pub async fn sleep_until(deadline: f64) {
    let remaining = (deadline - now_ms()).max(0.0);
    tokio::time::sleep(Duration::from_secs_f64(remaining / 1000.0)).await;
}

/// `awaitViewer`: wait for `ServerTab.viewerAttached` to resolve, or give up after the timeout.
///
/// The TS `Promise.withResolvers()` is modelled as a `watch::Sender<bool>` slot on the tab,
/// where `true` means a viewer attached. Passing the slot keeps this part independent of the
/// later `ServerTab` declaration.
pub async fn await_viewer(viewer_attached: &mut Option<watch::Sender<bool>>, timeout_ms: u64) {
    let attached = viewer_attached.get_or_insert_with(|| watch::channel(false).0);
    let mut receiver = attached.subscribe();
    let resolved = *receiver.borrow();
    if resolved {
        return;
    }
    let wait_for_attached = async {
        loop {
            if receiver.changed().await.is_err() {
                return;
            }
            let resolved = *receiver.borrow();
            if resolved {
                return;
            }
        }
    };
    let _ = tokio::time::timeout(Duration::from_millis(timeout_ms), wait_for_attached).await;
}

/// `EDITABLE_AT_POINT_SCRIPT`.
pub const EDITABLE_AT_POINT_SCRIPT: &str = r#"(x, y) => {
  let element = document.elementFromPoint(x, y);
  while (element && element.shadowRoot) {
    const inner = element.shadowRoot.elementFromPoint(x, y);
    if (!inner || inner === element) break;
    element = inner;
  }
  if (element && element.tagName === "LABEL" && element.control) element = element.control;
  if (!element) return false;
  if (element.tagName === "IFRAME" || element.tagName === "FRAME") return true;
  if (element.isContentEditable) return true;
  if (element.tagName === "TEXTAREA") return !element.disabled && !element.readOnly;
  if (element.tagName !== "INPUT") return false;
  const nonText = ["button", "checkbox", "color", "file", "hidden", "image", "radio", "range", "reset", "submit"];
  return !nonText.includes(element.type) && !element.disabled && !element.readOnly;
}"#;

/// `ServerBrowserTabNotFoundError`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerBrowserTabNotFoundError {
    pub thread_id: String,
    pub tab_id: String,
}

impl ServerBrowserTabNotFoundError {
    pub fn message(&self) -> &'static str {
        "The server preview tab does not exist."
    }
}

impl fmt::Display for ServerBrowserTabNotFoundError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.message())
    }
}

impl std::error::Error for ServerBrowserTabNotFoundError {}

/// `isTabNotFound`.
pub fn is_tab_not_found(error: &(dyn std::error::Error + 'static)) -> bool {
    error
        .downcast_ref::<ServerBrowserTabNotFoundError>()
        .is_some()
}

/// `isHostSetupError`.
pub fn is_host_setup_error(error: &(dyn std::error::Error + 'static)) -> bool {
    error.downcast_ref::<PreviewBrowserHostError>().is_some()
}

/// `ServerBrowserDownloadsCleanupError`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ServerBrowserDownloadsCleanupError {
    pub cause: Value,
}

impl ServerBrowserDownloadsCleanupError {
    pub fn message(&self) -> &'static str {
        "The server preview could not clear earlier downloads."
    }
}

impl fmt::Display for ServerBrowserDownloadsCleanupError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.message())
    }
}

impl std::error::Error for ServerBrowserDownloadsCleanupError {}

/// `ServerBrowserLaunchError`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ServerBrowserLaunchError {
    pub cause: Value,
}

impl ServerBrowserLaunchError {
    pub fn message(&self) -> &'static str {
        "The server preview browser could not start."
    }
}

impl fmt::Display for ServerBrowserLaunchError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.message())
    }
}

impl std::error::Error for ServerBrowserLaunchError {}

/// `PreviewClearProfileError` from `packages/contracts/src/preview.ts`.
///
/// Kept local because `ortres-types` is compiled without its `preview` feature in `ortresd`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "_tag", rename_all_fields = "camelCase")]
pub enum PreviewClearProfileError {
    PreviewClearProfileError {
        profile_id: String,
        cause: Value,
    },
    EnvironmentAuthorizationError {
        message: String,
        required_scope: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        required_permission: Option<String>,
    },
}

impl fmt::Display for PreviewClearProfileError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PreviewClearProfileError { .. } => {
                formatter.write_str("The environment could not delete this browser profile's data.")
            }
            Self::EnvironmentAuthorizationError { message, .. } => formatter.write_str(message),
        }
    }
}

impl std::error::Error for PreviewClearProfileError {}

/// `ServerBrowserViewerOutput["control"]["controller"]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewerController {
    Agent,
    You,
    AnotherViewer,
    Unclaimed,
}

/// `ServerBrowserViewerOutput["control"]["dialog"]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewerDialog {
    pub r#type: String,
    pub message: String,
    pub default_value: String,
}

/// `ServerBrowserViewerOutput["pointer"]["phase"]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewerPointerPhase {
    Move,
    Click,
}

/// `ServerBrowserViewerOutput`.
pub enum ServerBrowserViewerOutput {
    Frame {
        data: Vec<u8>,
        ack: BoxFuture<'static, ()>,
    },
    Viewport {
        width: u32,
        height: u32,
    },
    Control {
        can_operate: bool,
        controller: ViewerController,
        generation: u64,
        dialog: Option<ViewerDialog>,
    },
    Probe {
        x: f64,
        y: f64,
        editable: bool,
    },
    Clipboard {
        text: String,
    },
    Pointer {
        phase: ViewerPointerPhase,
        x: f64,
        y: f64,
        sequence: u64,
    },
    FileChooser {
        id: String,
        multiple: bool,
        accept: String,
    },
    FileChooserClosed {
        id: String,
    },
    Popup {
        tab_id: String,
    },
    Download {
        id: String,
        file_name: String,
        size_bytes: u64,
    },
    Gone,
    Reconnect,
}

/// `ServerBrowserViewer`.
pub struct ServerBrowserViewer {
    pub output: tokio::sync::mpsc::UnboundedReceiver<ServerBrowserViewerOutput>,
    pub input: Box<dyn Fn(Value) -> BoxFuture<'static, ()> + Send + Sync>,
}

/// `ProfileReporter`.
pub type ProfileReporter =
    Arc<dyn Fn(PreviewReportProfilesInput) -> BoxFuture<'static, ()> + Send + Sync>;

/// `ServerBrowser.answerFileChooser` input file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerBrowserChooserFile {
    pub name: String,
    pub mime_type: String,
    pub buffer: Vec<u8>,
}

/// `ServerBrowser` service methods (`attachViewer`, `answerFileChooser`, `openDownload`,
/// `clearProfile`, `profileReporter`), passed in explicitly.
pub trait ServerBrowser: Send + Sync {
    fn attach_viewer<'a>(
        &'a self,
        thread_id: String,
        tab_id: String,
        max_width: u32,
        max_height: u32,
        quality: u32,
        can_operate: bool,
    ) -> BoxFuture<'a, Result<ServerBrowserViewer, BoxError>>;

    fn answer_file_chooser<'a>(
        &'a self,
        thread_id: String,
        tab_id: String,
        chooser_id: String,
        files: Vec<ServerBrowserChooserFile>,
    ) -> BoxFuture<'a, bool>;

    fn open_download<'a>(
        &'a self,
        thread_id: String,
        tab_id: String,
        download_id: String,
    ) -> BoxFuture<'a, Option<(String, String)>>;

    fn clear_profile<'a>(
        &'a self,
        profile_id: String,
    ) -> BoxFuture<'a, Result<(), PreviewClearProfileError>>;

    fn profile_reporter<'a>(&'a self) -> BoxFuture<'a, ProfileReporter>;
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    #[test]
    fn constants_match_the_ts_values() {
        assert_eq!(SERVER_HOST_CLIENT_ID, "server-browser");
        assert_eq!(RENDER_SCALE, 2);
        assert_eq!(SCREENCAST_ACK_PACE_MS, 100);
        assert_eq!(SCREENCAST_SETTLE_MS, 200);
        assert_eq!(SCREENCAST_MOTION_FRAMES, 4);
        assert_eq!(SCREENCAST_MOTION_WINDOW_MS, 300);
        assert_eq!(SCREENCAST_MOTION_QUALITY, 50);
        assert_eq!(HOST_RECONNECT_DELAY, "1 second");
        assert_eq!(DESKTOP_ATTACH_TIMEOUT, "10 seconds");
        assert_eq!(VIEWER_STILL_TIMEOUT_MS, 2_000);
        assert_eq!(VIEWER_OUTPUT_LIMIT, 64);
        assert_eq!(RECORDING_BINARY_EXPORT_MIN_BYTES, 8 * 1024 * 1024);
        assert_eq!(RECORDING_DOWNLOAD_TIMEOUT_MS, 5_000);
        assert_eq!(AGENT_CURSOR_MOVE_MS, 160);
        assert_eq!(AGENT_CURSOR_CLICK_LEAD_MS, 40);
        assert_eq!(DESKTOP_VIEWPORT_READ_TIMEOUT, "1 second");
        assert_eq!(DESKTOP_RESIZE_WAIT_MS, 1000);
        assert_eq!(REVEAL_VIEWER_WAIT_MS, 1000);
        assert_eq!(REVEAL_DESKTOP_SHOWN_WAIT_MS, 3000);
        assert_eq!(NAVIGATION_TIMEOUT_MS, 15_000);
        assert_eq!(STATUS_READ_MS, 250);
        assert_eq!(ACTION_TIMELINE_LIMIT, 50);
        assert_eq!(UNATTACHED_FILL_VIEWPORT.width, 1280);
        assert_eq!(UNATTACHED_FILL_VIEWPORT.height, 800);
        assert_eq!(RECORDING_SCREENCAST.format, "jpeg");
        assert_eq!(RECORDING_SCREENCAST.quality, 90);
        assert_eq!(RECORDING_SCREENCAST.every_nth_frame, 1);
        assert_eq!(DESKTOP_PAINT_CAPTURE.format, "jpeg");
        assert_eq!(DESKTOP_PAINT_CAPTURE.quality, 1);
        assert_eq!(DESKTOP_PAINT_CAPTURE.clip.x, 0);
        assert_eq!(DESKTOP_PAINT_CAPTURE.clip.y, 0);
        assert_eq!(DESKTOP_PAINT_CAPTURE.clip.width, 1);
        assert_eq!(DESKTOP_PAINT_CAPTURE.clip.height, 1);
        assert_eq!(DESKTOP_PAINT_CAPTURE.clip.scale, 1);
        assert_eq!(VIEWER_NAVIGATION_OPTIONS.wait_until, "commit");
        assert_eq!(VIEWER_NAVIGATION_OPTIONS.timeout, 15_000);
        assert_eq!(
            ServerBrowserTabNotFoundError {
                thread_id: "t".into(),
                tab_id: "tab".into(),
            }
            .message(),
            "The server preview tab does not exist."
        );
        assert_eq!(
            ServerBrowserDownloadsCleanupError { cause: json!(null) }.message(),
            "The server preview could not clear earlier downloads."
        );
        assert_eq!(
            ServerBrowserLaunchError { cause: json!(null) }.message(),
            "The server preview browser could not start."
        );
    }

    #[test]
    fn editable_at_point_script_is_copied_verbatim() {
        assert_eq!(
            EDITABLE_AT_POINT_SCRIPT,
            "(x, y) => {\n  let element = document.elementFromPoint(x, y);\n  while (element && element.shadowRoot) {\n    const inner = element.shadowRoot.elementFromPoint(x, y);\n    if (!inner || inner === element) break;\n    element = inner;\n  }\n  if (element && element.tagName === \"LABEL\" && element.control) element = element.control;\n  if (!element) return false;\n  if (element.tagName === \"IFRAME\" || element.tagName === \"FRAME\") return true;\n  if (element.isContentEditable) return true;\n  if (element.tagName === \"TEXTAREA\") return !element.disabled && !element.readOnly;\n  if (element.tagName !== \"INPUT\") return false;\n  const nonText = [\"button\", \"checkbox\", \"color\", \"file\", \"hidden\", \"image\", \"radio\", \"range\", \"reset\", \"submit\"];\n  return !nonText.includes(element.type) && !element.disabled && !element.readOnly;\n}"
        );
    }

    #[test]
    fn saved_profiles_decode_encode_and_trim() {
        let raw = r#"{
            "profiles": [
                {"id": "  profile-work  ", "name": "  Work  ", "kind": "persistent"},
                {"id": "profile-shared", "name": "Shared", "kind": "incognito"}
            ],
            "defaultProfileId": "  profile-work  "
        }"#;
        let decoded = decode_saved_profiles(raw).expect("valid catalog");
        assert_eq!(
            decoded,
            SavedProfilesJson {
                profiles: vec![
                    BrowserProfile {
                        id: "profile-work".into(),
                        name: "Work".into(),
                        kind: BrowserProfileKind::Persistent,
                    },
                    BrowserProfile {
                        id: "profile-shared".into(),
                        name: "Shared".into(),
                        kind: BrowserProfileKind::Incognito,
                    },
                ],
                default_profile_id: "profile-work".into(),
            }
        );
        assert_eq!(
            encode_saved_profiles(&decoded),
            r#"{"profiles":[{"id":"profile-work","name":"Work","kind":"persistent"},{"id":"profile-shared","name":"Shared","kind":"incognito"}],"defaultProfileId":"profile-work"}"#
        );

        let untrimmed = SavedProfilesJson {
            profiles: vec![BrowserProfile {
                id: " profile-work ".into(),
                name: " Work ".into(),
                kind: BrowserProfileKind::Persistent,
            }],
            default_profile_id: " profile-work ".into(),
        };
        assert_eq!(
            encode_saved_profiles(&untrimmed),
            r#"{"profiles":[{"id":"profile-work","name":"Work","kind":"persistent"}],"defaultProfileId":"profile-work"}"#
        );
    }

    #[test]
    fn saved_profiles_reject_invalid_catalogs() {
        assert!(decode_saved_profiles("").is_err());
        assert!(decode_saved_profiles("{").is_err());
        assert!(decode_saved_profiles(r#"{"profiles":[],"defaultProfileId":"   "}"#).is_err());
        assert!(
            decode_saved_profiles(r#"{"profiles":[],"defaultProfileId":"has\u0000control"}"#)
                .is_err()
        );

        let long_id = "a".repeat(65);
        assert!(
            decode_saved_profiles(&format!(
                r#"{{"profiles":[{{"id":"{long_id}","name":"Work","kind":"persistent"}}],"defaultProfileId":"default"}}"#
            ))
            .is_err()
        );
        let long_name = "a".repeat(49);
        assert!(
            decode_saved_profiles(&format!(
                r#"{{"profiles":[{{"id":"work","name":"{long_name}","kind":"persistent"}}],"defaultProfileId":"default"}}"#
            ))
            .is_err()
        );
        assert!(
            decode_saved_profiles(
                r#"{"profiles":[{"id":"work","name":"Work","kind":"unknown"}],"defaultProfileId":"default"}"#
            )
            .is_err()
        );
        assert!(
            decode_saved_profiles(
                r#"{"profiles":[{"id":"work","name":"   ","kind":"persistent"}],"defaultProfileId":"default"}"#
            )
            .is_err()
        );
    }

    #[test]
    fn decode_viewport_setting_decodes_and_validates() {
        assert_eq!(
            decode_viewport_setting(&json!({ "_tag": "fill" })),
            Ok(PreviewViewportSetting::Fill)
        );
        assert_eq!(
            decode_viewport_setting(&json!({ "_tag": "freeform", "width": 1280, "height": 800 })),
            Ok(PreviewViewportSetting::Freeform {
                width: 1280,
                height: 800,
            })
        );
        assert_eq!(
            decode_viewport_setting(&json!({
                "_tag": "preset",
                "width": 390,
                "height": 844,
                "presetId": "iphone-12-pro"
            })),
            Ok(PreviewViewportSetting::Preset {
                width: 390,
                height: 844,
                preset_id: "iphone-12-pro".into(),
            })
        );
        assert_eq!(
            decode_viewport_setting(&json!({
                "_tag": "preset",
                "width": 1280,
                "height": 800,
                "presetId": "laptop-1280x800"
            })),
            Ok(PreviewViewportSetting::Preset {
                width: 1280,
                height: 800,
                preset_id: "laptop-1280x800".into(),
            })
        );

        for invalid in [
            json!(null),
            json!({}),
            json!({ "_tag": "unknown" }),
            json!({ "_tag": "freeform", "width": 239, "height": 800 }),
            json!({ "_tag": "freeform", "width": 3841, "height": 800 }),
            json!({ "_tag": "freeform", "width": 500.5, "height": 800 }),
            json!({ "_tag": "freeform", "width": "1280", "height": 800 }),
            json!({ "_tag": "freeform", "width": 3840, "height": 2161 }),
            json!({ "_tag": "preset", "width": 390, "height": 844, "presetId": "nope" }),
            json!({ "_tag": "preset", "width": 390, "height": 844 }),
        ] {
            assert!(decode_viewport_setting(&invalid).is_err(), "{invalid}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn await_viewer_resolves_on_attach_or_gives_up() {
        let mut slot = None;
        let started = tokio::time::Instant::now();
        await_viewer(&mut slot, 150).await;
        assert_eq!(started.elapsed(), Duration::from_millis(150));

        let (sender, _receiver) = watch::channel(false);
        let mut slot = Some(sender.clone());
        let resolver = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            let _ = sender.send(true);
        });
        let started = tokio::time::Instant::now();
        await_viewer(&mut slot, 1000).await;
        resolver.await.expect("resolver task");
        assert_eq!(started.elapsed(), Duration::from_millis(20));

        let started = tokio::time::Instant::now();
        await_viewer(&mut slot, 1000).await;
        assert_eq!(started.elapsed(), Duration::ZERO);
    }

    #[tokio::test]
    async fn sleep_until_waits_for_its_deadline_and_skips_past_ones() {
        let started = std::time::Instant::now();
        sleep_until(now_ms() + 25.0).await;
        assert!(started.elapsed() >= Duration::from_millis(15));

        let started = std::time::Instant::now();
        sleep_until(0.0).await;
        assert!(started.elapsed() < Duration::from_millis(50));
    }

    #[test]
    fn host_setup_and_not_found_helpers_match_error_types() {
        let host = PreviewBrowserHostError::Root(
            crate::preview::preview_browser_host::PreviewBrowserRootError,
        );
        assert!(is_host_setup_error(&host));
        assert!(!is_tab_not_found(&host));

        let not_found = ServerBrowserTabNotFoundError {
            thread_id: "t".into(),
            tab_id: "tab".into(),
        };
        assert!(is_tab_not_found(&not_found));
        assert!(!is_host_setup_error(&not_found));
    }

    #[test]
    fn clear_profile_error_keeps_contract_tag_and_message() {
        let error = PreviewClearProfileError::PreviewClearProfileError {
            profile_id: "work".into(),
            cause: json!({ "name": "Error", "message": "boom" }),
        };
        assert_eq!(
            serde_json::to_value(&error).expect("serialize"),
            json!({
                "_tag": "PreviewClearProfileError",
                "profileId": "work",
                "cause": { "name": "Error", "message": "boom" }
            })
        );
        assert_eq!(
            error.to_string(),
            "The environment could not delete this browser profile's data."
        );
    }
}
