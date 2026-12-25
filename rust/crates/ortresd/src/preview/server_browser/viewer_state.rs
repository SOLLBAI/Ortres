#![allow(dead_code, private_interfaces, clippy::type_complexity)]

//! Port of `apps/server/src/preview/ServerBrowser.ts` lines 309–766: the server browser's viewer
//! state, tab/download/recording data shapes, limits and pure helpers. The `make` function that
//! starts at line 578 continues past line 766 into the sibling parts (`reportLoaded`, `remeasure`,
//! `takeSessionCopies`, `resolveNavigationUrl`, `recordings`, `setting`) and is left for them.

use std::collections::HashMap;
use std::sync::Arc;

use futures::future::{BoxFuture, Shared};
use serde_json::{Map, Value};
use tokio::sync::watch;

use crate::mcp::preview_automation_broker::PreviewAutomationOperation;
use crate::preview::desktop_browser_channel::PreviewAutomationLoadError;
use crate::preview::manager::{
    PreviewAppearancePreference, PreviewReportStatusInput, PreviewViewportSetting,
};
use crate::preview::server_browser_page::DIAGNOSTIC_BUFFER_LIMIT;
use crate::preview::session_control::SessionControl;

use super::{PreviewViewportSize, ServerBrowserViewerOutput};

pub(super) type Promise<T> = Shared<BoxFuture<'static, T>>;
pub(super) type DesktopClose = Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>;

/// Playwright's `Page` surface. Parts that call its methods add the calls they need.
pub(super) trait Page: Send + Sync {}

/// Playwright's `CDPSession` surface.
pub(super) trait CDPSession: Send + Sync {}

/// Playwright's `Frame` surface.
pub(super) trait Frame: Send + Sync {}

/// Playwright's `Dialog` surface.
pub(super) trait Dialog: Send + Sync {}

/// Playwright's `FileChooser` surface.
pub(super) trait FileChooser: Send + Sync {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PressedKey {
    pub(super) key: String,
    pub(super) code: String,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct PressedButton {
    pub(super) x: f64,
    pub(super) y: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct RequestedSize {
    pub(super) width: f64,
    pub(super) height: f64,
    pub(super) order: u64,
}

/// `ViewerState`.
pub(super) struct ViewerState {
    pub(super) id: String,
    pub(super) can_operate: bool,
    pub(super) pressed_keys: HashMap<String, PressedKey>,
    pub(super) pressed_buttons: HashMap<String, PressedButton>,
    pub(super) push: Arc<dyn Fn(ServerBrowserViewerOutput) + Send + Sync>,
    pub(super) pause: Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>,
    pub(super) resume: Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>,
    pub(super) scrolled_at: f64,
    pub(super) requested_size: Option<RequestedSize>,
}

/// `{ mimeType: string | null; count: number; bytes: number }`, the result of `__t3Recorder.stop()`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct EncoderStop {
    pub(super) mime_type: Option<String>,
    pub(super) count: u64,
    pub(super) bytes: u64,
}

/// `EncoderWindow["__t3Recorder"]`.
pub(super) trait T3Recorder: Send + Sync {
    fn cursor(&self, x: f64, y: f64, click: bool);
    fn frame(&self, data: String, width: f64) -> BoxFuture<'static, bool>;
    fn stop(&self) -> BoxFuture<'static, EncoderStop>;
    fn chunk(&self, index: usize) -> BoxFuture<'static, String>;
    fn download(&self);
}

/// `EncoderWindow`.
pub(super) struct EncoderWindow {
    pub(super) __t3_recorder: Arc<dyn T3Recorder>,
}

/// `Recording`.
pub(super) struct Recording {
    pub(super) encoder: Arc<dyn Page>,
    pub(super) session: Arc<dyn CDPSession>,
    pub(super) started_at: String,
    pub(super) frames_in_flight: tokio::sync::Mutex<Vec<Promise<()>>>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct DesktopViewport {
    pub(super) width: f64,
    pub(super) height: f64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TitleWatch {
    pub(super) context_id: i64,
    pub(super) title: String,
}

pub(super) struct AbortedNavigation {
    pub(super) url: String,
    pub(super) generation: u64,
    pub(super) timer: tokio::task::AbortHandle,
}

pub(super) struct FileChooserOffer {
    pub(super) id: String,
    pub(super) chooser: Arc<dyn FileChooser>,
    pub(super) accept: String,
    pub(super) offered_to: Option<String>,
}

/// `ServerTab`.
pub(super) struct ServerTab {
    pub(super) thread_id: String,
    pub(super) tab_id: String,
    pub(super) page: Arc<dyn Page>,
    pub(super) cdp: Arc<dyn CDPSession>,
    /// `Map<Frame, CDPSession>`, keyed by frame identity.
    pub(super) frame_sessions: Vec<(Arc<dyn Frame>, Arc<dyn CDPSession>)>,
    /// Copy reads run in key order, outside the input queue.
    pub(super) copy_reads: Promise<()>,
    /// When the last copy or cut key was acknowledged; the next one starts after it.
    pub(super) copy_keyed_until: f64,
    pub(super) created_at: f64,
    pub(super) used_at: f64,
    pub(super) viewers: Vec<Arc<ViewerState>>,
    /// `PromiseWithResolvers<void> | null`, as the `watch::Sender<bool>` slot `await_viewer` reads.
    pub(super) viewer_attached: Option<watch::Sender<bool>>,
    pub(super) console_entries: Vec<Value>,
    pub(super) network_entries: Vec<Value>,
    pub(super) action_timeline: Vec<Value>,
    pub(super) control: SessionControl,
    pub(super) agent_operating: bool,
    pub(super) file_chooser_intercepted: bool,
    pub(super) on_file_chooser: Arc<dyn Fn(Arc<dyn FileChooser>) + Send + Sync>,
    pub(super) isolated_context: bool,
    pub(super) desktop: Option<DesktopClose>,
    pub(super) profile_id: Option<String>,
    pub(super) opener_tab_id: Option<String>,
    pub(super) downloads: Vec<ServerDownload>,
    pub(super) file_chooser: Option<FileChooserOffer>,
    pub(super) dialog: Option<Arc<dyn Dialog>>,
    pub(super) setting: PreviewViewportSetting,
    pub(super) color_scheme: PreviewAppearancePreference,
    pub(super) zoom_factor: f64,
    /// Last usable CSS size measured on the desktop.
    pub(super) desktop_viewport: Option<DesktopViewport>,
    pub(super) desktop_viewport_read: Promise<Option<DesktopViewport>>,
    /// A read queued behind `desktop_viewport_read`, shared by every caller that waits for it.
    pub(super) desktop_viewport_next: Option<Promise<Option<DesktopViewport>>>,
    /// A page resize or load since the last read started; status measures again.
    pub(super) desktop_viewport_stale: bool,
    /// Counts page resizes, loads and dialog closes, so a caller can tell one landed during a read.
    pub(super) desktop_viewport_changes: u64,
    /// `PromiseWithResolvers<void>`: changes at the desktop page's next main-frame resize.
    pub(super) desktop_resize: watch::Sender<u64>,
    /// The last resize failed undrawn, so the tab's setting is a size the page never took.
    pub(super) desktop_resize_undrawn: bool,
    pub(super) loading: bool,
    pub(super) load_error: Option<PreviewAutomationLoadError>,
    /// The renderer crash this page died of, or the one the page it replaced died of.
    pub(super) crash: Option<PreviewAutomationLoadError>,
    /// What Reload loads after a crash; the reported URL is shortened and drops data payloads.
    pub(super) crashed_url: Option<String>,
    pub(super) closing: bool,
    pub(super) recording: Option<Recording>,
    pub(super) initial_navigation: Option<Promise<()>>,
    pub(super) pending_initial_request_url: Option<String>,
    pub(super) navigation_generation: u64,
    pub(super) stopped_generation: Option<u64>,
    /// The reported title a watch in the main document's isolated world waits to change from.
    pub(super) title_watch: Option<TitleWatch>,
    pub(super) last_report: Option<PreviewReportStatusInput>,
    pub(super) aborted_navigation: Option<AbortedNavigation>,
    pub(super) recording_start: Option<Promise<Arc<Recording>>>,
    pub(super) capture_lock: Promise<()>,
    pub(super) capturing: u64,
}

/// `ServerDownload`.
pub(super) struct ServerDownload {
    pub(super) id: String,
    pub(super) file_name: String,
    pub(super) path: String,
    pub(super) size_bytes: u64,
    pub(super) url: String,
    pub(super) completed_at: String,
}

/// Read-only operations remain available during human control; evaluate requires control because
/// scripts can mutate the page.
pub(super) const READ_OPERATIONS: [PreviewAutomationOperation; 3] = [
    PreviewAutomationOperation::Status,
    PreviewAutomationOperation::Snapshot,
    PreviewAutomationOperation::WaitFor,
];

pub(super) const AGENT_TAB_LIMIT: usize = 8;
pub(super) const SERVER_TAB_LIMIT: usize = 32;
pub(super) const AGENT_TAB_IDLE_MS: u64 = 30 * 60 * 1000;
pub(super) const IDLE_SWEEP_INTERVAL: &str = "1 minute";

pub(super) const DOWNLOAD_LIMIT: usize = 20;
pub(super) const ABORTED_NAVIGATION_DOWNLOAD_WAIT_MS: u64 = 5_000;
pub(super) const PAGE_CLOSE_GRACE_MS: u64 = 5_000;
pub(super) const DOWNLOAD_MAX_BYTES: u64 = 1024 * 1024 * 1024;

pub(super) fn tab_key(thread_id: &str, tab_id: &str) -> String {
    format!("{thread_id}\u{0000}{tab_id}")
}

pub(super) fn push_bounded<A>(buffer: &mut Vec<A>, entry: A, limit: Option<usize>) {
    let limit = limit.unwrap_or(DIAGNOSTIC_BUFFER_LIMIT);
    buffer.push(entry);
    if buffer.len() > limit {
        let excess = buffer.len() - limit;
        buffer.drain(..excess);
    }
}

pub(super) fn viewport_settings_equal(
    left: &PreviewViewportSetting,
    right: &PreviewViewportSetting,
) -> bool {
    if std::mem::discriminant(left) != std::mem::discriminant(right) {
        return false;
    }
    match (left, right) {
        (PreviewViewportSetting::Fill, PreviewViewportSetting::Fill) => true,
        _ => fixed_viewport_size(left) == fixed_viewport_size(right),
    }
}

pub(super) fn fixed_viewport_size(setting: &PreviewViewportSetting) -> Option<PreviewViewportSize> {
    match setting {
        PreviewViewportSetting::Fill => None,
        PreviewViewportSetting::Freeform { width, height }
        | PreviewViewportSetting::Preset { width, height, .. } => Some(PreviewViewportSize {
            width: u32::try_from(*width).unwrap_or(0),
            height: u32::try_from(*height).unwrap_or(0),
        }),
    }
}

pub(super) fn as_record(value: &Value) -> Option<&Map<String, Value>> {
    value.as_object()
}

pub(super) fn num(value: Option<&Value>, fallback: f64) -> f64 {
    value
        .and_then(Value::as_f64)
        .filter(|value| value.is_finite())
        .unwrap_or(fallback)
}

pub(super) fn modifiers_of(message: &Value) -> u8 {
    let value = num(message.get("modifiers"), 0.0);
    if value.fract() == 0.0 && (0.0..16.0).contains(&value) {
        value as u8
    } else {
        0
    }
}

/// `{ commands: string[] }` returned by `editingCommand`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct EditingCommand {
    pub(super) commands: Vec<&'static str>,
}

// Linux/headless Chromium needs commands for Cmd editing shortcuts and Ctrl copy/cut.
pub(super) fn editing_command(key: &str, modifiers: u8) -> Option<EditingCommand> {
    let modifier = modifiers & 0b0111;
    if modifier != 2 && modifier != 4 {
        return None;
    }
    let lower = key.to_lowercase();
    let command = if lower == "c" {
        Some("copy")
    } else if lower == "x" {
        Some("cut")
    } else if modifier != 4 {
        None
    } else if lower == "a" {
        Some("selectAll")
    } else if lower == "z" {
        if modifiers & 8 != 0 {
            Some("redo")
        } else {
            Some("undo")
        }
    } else {
        None
    };
    command.map(|command| EditingCommand {
        commands: vec![command],
    })
}

pub(super) const TITLE_LIMIT: usize = 512;
pub(super) const TITLE_WORLD: &str = "t3-preview-title";

// Observe root replacement without subscribing to body subtree mutations.
const TITLE_CHANGE_TEMPLATE: &str = r#"new Promise((resolve) => {
  const changed = () => document.title.slice(0, @LIMIT@) !== @REPORTED@;
  if (changed()) return resolve();
  let head;
  let root;
  let title;
  const observer = new MutationObserver(() => {
    if (changed()) {
      observer.disconnect();
      resolve();
    } else if (head !== document.head || root !== document.documentElement || title !== document.querySelector('title')) {
      observe();
    }
  });
  const observe = () => {
    observer.disconnect();
    observer.observe(document, { childList: true });
    root = document.documentElement;
    head = document.head;
    title = document.querySelector('title');
    if (root) observer.observe(root, { childList: true });
    if (head) observer.observe(head, { subtree: true, childList: true, characterData: true });
    if (title && !head?.contains(title)) {
      observer.observe(title, { subtree: true, childList: true, characterData: true });
      for (let ancestor = title.parentElement; ancestor; ancestor = ancestor.parentElement) {
        observer.observe(ancestor, { childList: true });
      }
    }
  };
  observe();
})"#;

pub(super) fn title_change(reported: &str) -> String {
    TITLE_CHANGE_TEMPLATE
        .replace("@LIMIT@", &TITLE_LIMIT.to_string())
        .replace(
            "@REPORTED@",
            &serde_json::to_string(reported).unwrap_or_default(),
        )
}

pub(super) const CLIPBOARD_TEXT_LIMIT: usize = 1024 * 1024;
pub(super) const CLIPBOARD_WORLD: &str = "t3-preview-clipboard";
// Chromium shares its clipboard across contexts; capture real copy/cut keys in a page-inaccessible world instead.
#[rustfmt::skip]
pub(super) const CLIPBOARD_SCRIPT: &str = r#"(() => {
  let keying = false;
  // One entry per copy or cut key, oldest first, so a later key cannot overwrite an unread copy.
  const copies = [];
  // The same Ctrl or Cmd + C or X that editingCommand sends as copy or cut.
  addEventListener("keydown", (event) => {
    if (!event.isTrusted || event.altKey || event.ctrlKey === event.metaKey) return;
    const key = event.key.toLowerCase();
    if (key !== "c" && key !== "x") return;
    keying = true;
    copies.push({ at: Date.now(), text: "" });
    setTimeout(() => { keying = false; });
  }, true);
  const selection = () => {
    let field = document.activeElement;
    while (field?.shadowRoot?.activeElement) field = field.shadowRoot.activeElement;
    if ((field instanceof HTMLInputElement || field instanceof HTMLTextAreaElement) && field.selectionStart !== null)
      return field.value.slice(field.selectionStart, field.selectionEnd ?? field.selectionStart);
    return String(document.getSelection() ?? "");
  };
  const record = (text) => {
    const copy = copies.at(-1);
    if (copy) copy.text = String(text ?? "").slice(0, 1048576);
  };
  // Capturing at window runs before page handlers can stop the event, and
  // before cut removes the selection.
  const snapshot = (event) => {
    if (keying && event.isTrusted) record(selection());
  };
  // Bubbling back to window picks up text a page handler set instead.
  const replace = (event) => {
    if (keying && event.isTrusted && event.defaultPrevented) record(event.clipboardData?.getData("text/plain"));
  };
  for (const type of ["copy", "cut"]) {
    addEventListener(type, snapshot, true);
    addEventListener(type, replace);
  }
  // A key's copy was keyed between its dispatch and acknowledgement; older copies are stale.
  globalThis.takeCopy = (since, until) => {
    while (copies.length > 0 && copies[0].at < since) copies.shift();
    return copies[0] && copies[0].at <= until ? copies.shift().text : "";
  };
})();"#;

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    #[test]
    fn constants_match_the_ts_values() {
        assert_eq!(AGENT_TAB_LIMIT, 8);
        assert_eq!(SERVER_TAB_LIMIT, 32);
        assert_eq!(AGENT_TAB_IDLE_MS, 30 * 60 * 1000);
        assert_eq!(IDLE_SWEEP_INTERVAL, "1 minute");
        assert_eq!(DOWNLOAD_LIMIT, 20);
        assert_eq!(ABORTED_NAVIGATION_DOWNLOAD_WAIT_MS, 5_000);
        assert_eq!(PAGE_CLOSE_GRACE_MS, 5_000);
        assert_eq!(DOWNLOAD_MAX_BYTES, 1024 * 1024 * 1024);
        assert_eq!(TITLE_LIMIT, 512);
        assert_eq!(TITLE_WORLD, "t3-preview-title");
        assert_eq!(CLIPBOARD_TEXT_LIMIT, 1024 * 1024);
        assert_eq!(CLIPBOARD_WORLD, "t3-preview-clipboard");
        assert_eq!(
            READ_OPERATIONS,
            [
                PreviewAutomationOperation::Status,
                PreviewAutomationOperation::Snapshot,
                PreviewAutomationOperation::WaitFor,
            ]
        );
    }

    #[test]
    fn tab_key_joins_with_a_nul_separator() {
        assert_eq!(tab_key("thread-1", "tab-2"), "thread-1\u{0000}tab-2");
    }

    #[test]
    fn push_bounded_keeps_only_the_newest_entries() {
        let mut buffer = vec!["a", "b"];
        push_bounded(&mut buffer, "c", Some(2));
        assert_eq!(buffer, ["b", "c"]);

        let mut defaulted: Vec<usize> = Vec::new();
        for index in 0..=DIAGNOSTIC_BUFFER_LIMIT {
            push_bounded(&mut defaulted, index, None);
        }
        assert_eq!(defaulted.len(), DIAGNOSTIC_BUFFER_LIMIT);
        assert_eq!(defaulted.first().copied(), Some(1));

        let mut empty = vec!["a"];
        push_bounded(&mut empty, "b", Some(0));
        assert!(empty.is_empty());
    }

    #[test]
    fn viewport_settings_compare_by_kind_and_fixed_size() {
        let fill = PreviewViewportSetting::Fill;
        let freeform = PreviewViewportSetting::Freeform {
            width: 1280,
            height: 800,
        };
        let other_freeform = PreviewViewportSetting::Freeform {
            width: 1024,
            height: 768,
        };
        let preset = PreviewViewportSetting::Preset {
            width: 1280,
            height: 800,
            preset_id: "laptop-1280x800".into(),
        };
        let other_preset = PreviewViewportSetting::Preset {
            width: 1280,
            height: 800,
            preset_id: "other".into(),
        };
        let different_preset = PreviewViewportSetting::Preset {
            width: 390,
            height: 844,
            preset_id: "iphone-12-pro".into(),
        };

        assert!(viewport_settings_equal(&fill, &fill));
        assert!(!viewport_settings_equal(&fill, &freeform));
        assert!(viewport_settings_equal(&freeform, &freeform));
        assert!(!viewport_settings_equal(&freeform, &other_freeform));
        assert!(viewport_settings_equal(&preset, &other_preset));
        assert!(!viewport_settings_equal(&preset, &different_preset));
        assert!(!viewport_settings_equal(&freeform, &preset));
    }

    #[test]
    fn fixed_viewport_size_is_null_only_for_fill() {
        assert_eq!(fixed_viewport_size(&PreviewViewportSetting::Fill), None);
        assert_eq!(
            fixed_viewport_size(&PreviewViewportSetting::Freeform {
                width: 1280,
                height: 800,
            }),
            Some(PreviewViewportSize {
                width: 1280,
                height: 800,
            })
        );
        assert_eq!(
            fixed_viewport_size(&PreviewViewportSetting::Preset {
                width: 390,
                height: 844,
                preset_id: "iphone-12-pro".into(),
            }),
            Some(PreviewViewportSize {
                width: 390,
                height: 844,
            })
        );
    }

    #[test]
    fn as_record_accepts_only_objects() {
        let record = json!({ "modifiers": 4 });
        assert_eq!(
            as_record(&record).and_then(|record| record.get("modifiers")),
            Some(&json!(4))
        );
        assert!(as_record(&json!(null)).is_none());
        assert!(as_record(&json!([])).is_none());
        assert!(as_record(&json!("text")).is_none());
        assert!(as_record(&json!(1)).is_none());
    }

    #[test]
    fn num_uses_the_fallback_for_non_finite_or_non_number_values() {
        assert_eq!(num(Some(&json!(3.5)), 0.0), 3.5);
        assert_eq!(num(Some(&json!(0)), 7.0), 0.0);
        assert_eq!(num(Some(&json!("4")), 9.0), 9.0);
        assert_eq!(num(Some(&json!(null)), 9.0), 9.0);
        assert_eq!(num(None, 9.0), 9.0);
    }

    #[test]
    fn modifiers_of_accepts_bitmasks_below_sixteen() {
        assert_eq!(modifiers_of(&json!({ "modifiers": 0 })), 0);
        assert_eq!(modifiers_of(&json!({ "modifiers": 15 })), 15);
        assert_eq!(modifiers_of(&json!({ "modifiers": 16 })), 0);
        assert_eq!(modifiers_of(&json!({ "modifiers": -1 })), 0);
        assert_eq!(modifiers_of(&json!({ "modifiers": 1.5 })), 0);
        assert_eq!(modifiers_of(&json!({ "modifiers": "4" })), 0);
        assert_eq!(modifiers_of(&json!({})), 0);
    }

    #[test]
    fn editing_command_maps_copy_cut_select_all_undo_and_redo() {
        let commands = |key: &str, modifiers: u8| {
            editing_command(key, modifiers).map(|command| command.commands)
        };
        assert_eq!(commands("c", 2), Some(vec!["copy"]));
        assert_eq!(commands("C", 4), Some(vec!["copy"]));
        assert_eq!(commands("x", 2), Some(vec!["cut"]));
        assert_eq!(commands("X", 4), Some(vec!["cut"]));
        assert_eq!(commands("a", 4), Some(vec!["selectAll"]));
        assert_eq!(commands("a", 2), None);
        assert_eq!(commands("z", 4), Some(vec!["undo"]));
        assert_eq!(commands("z", 4 | 8), Some(vec!["redo"]));
        assert_eq!(commands("z", 2), None);
        assert_eq!(commands("c", 0), None);
        assert_eq!(commands("c", 1), None);
        assert_eq!(commands("v", 4), None);
    }

    #[test]
    fn title_change_embeds_the_reported_title_as_json() {
        let script = title_change("Old \"title\"");
        assert!(script.contains("document.title.slice(0, 512) !== \"Old \\\"title\\\"\";"));
        assert!(script.starts_with("new Promise((resolve) => {\n"));
        assert!(script.ends_with("  observe();\n})"));
    }

    #[test]
    fn clipboard_script_keeps_the_copy_queue_and_text_limit() {
        assert!(CLIPBOARD_SCRIPT.contains("globalThis.takeCopy = (since, until) => {"));
        assert!(CLIPBOARD_SCRIPT.contains("slice(0, 1048576)"));
        assert!(CLIPBOARD_SCRIPT.contains("addEventListener(type, snapshot, true);"));
    }
}
