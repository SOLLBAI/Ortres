#![allow(dead_code)]
#![allow(private_interfaces)]
#![allow(clippy::result_large_err, clippy::type_complexity)]

pub mod frame_unanswered;
pub mod net_error_codes;

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use indexmap::{IndexMap, IndexSet};
use regex::{Captures, Regex};
use serde_json::{Value, json};
use tokio::time::Instant;

use crate::preview::session_control::BrowserControlInterrupted;

pub mod page_answer;
pub mod shrink_png;

pub(crate) const MAX_EVALUATION_BYTES: usize = 64_000;
pub(crate) const MAX_VISIBLE_TEXT_LENGTH: usize = 20_000;
pub(crate) const MAX_SCREENSHOT_WIDTH: u32 = 1280;
pub(crate) const SCREENSHOT_TIMEOUT_MS: u64 = 3_000;
pub(crate) const WAIT_POLL_MS: u64 = 100;
pub const DIAGNOSTIC_BUFFER_LIMIT: usize = 200;

#[derive(Debug, Clone, PartialEq)]
pub struct ServerBrowserOperationError {
    pub tag: String,
    pub message: String,
    pub detail: Option<Value>,
    pub cause: Option<()>,
}

impl ServerBrowserOperationError {
    pub(crate) fn new(tag: &str, message: &str) -> Self {
        Self {
            tag: tag.to_string(),
            message: message.to_string(),
            detail: None,
            cause: None,
        }
    }

    pub(crate) fn with_detail(tag: &str, message: &str, detail: Option<Value>) -> Self {
        Self {
            tag: tag.to_string(),
            message: message.to_string(),
            detail,
            cause: None,
        }
    }
}

impl std::fmt::Display for ServerBrowserOperationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for ServerBrowserOperationError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    pub name: String,
    pub message: String,
}

impl std::fmt::Display for Error {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

pub trait Locator {
    fn scroll_into_view_if_needed<'a>(
        &'a self,
        timeout_ms: u64,
    ) -> Pin<Box<dyn Future<Output = Result<(), Error>> + Send + 'a>>;

    fn bounding_box<'a>(
        &'a self,
        timeout_ms: u64,
    ) -> Pin<Box<dyn Future<Output = Result<Option<(f64, f64, f64, f64)>, Error>> + Send + 'a>>;
}

pub trait Page {
    fn page_id(&self) -> usize;
    fn locator(&self, selector: &str) -> Box<dyn Locator + '_>;
    fn on(&self, event: &str, listener: Box<dyn Fn() + Send + Sync>);
    fn viewport_size(&self) -> Option<(f64, f64)>;
}

pub trait ConsoleMessage {
    fn args_len(&self) -> usize;
    fn text(&self) -> &str;
}

pub fn is_browser_control_interrupted(cause: &(dyn std::error::Error + 'static)) -> bool {
    cause.downcast_ref::<BrowserControlInterrupted>().is_some()
}

pub fn is_server_browser_operation_error(cause: &(dyn std::error::Error + 'static)) -> bool {
    cause
        .downcast_ref::<ServerBrowserOperationError>()
        .is_some()
}

pub fn to_operation_error(
    cause: &(dyn std::error::Error + 'static),
    timeout_ms: Option<u64>,
) -> ServerBrowserOperationError {
    if let Some(interrupted) = cause.downcast_ref::<BrowserControlInterrupted>() {
        return ServerBrowserOperationError::with_detail(
            "PreviewAutomationControlInterruptedError",
            &interrupted.message,
            Some(Value::String(interrupted.reason.clone())),
        );
    }
    if let Some(error) = cause.downcast_ref::<ServerBrowserOperationError>() {
        return error.clone();
    }
    let message = match cause.downcast_ref::<Error>() {
        Some(error) => error.message.clone(),
        None => cause.to_string(),
    };
    let first_line = message.split('\n').next().unwrap_or(message.as_str());
    if let Some(error) = cause.downcast_ref::<Error>()
        && error.name == "TimeoutError"
    {
        return ServerBrowserOperationError::with_detail(
            "PreviewAutomationTimeoutError",
            &with_actionability_reason(first_line, error),
            timeout_ms.map(|timeout_ms| json!({ "timeoutMs": timeout_ms })),
        );
    }
    let lower = message.to_lowercase();
    if [
        "while parsing selector",
        "unknown engine",
        "unexpected token",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
    {
        return ServerBrowserOperationError::new(
            "PreviewAutomationInvalidSelectorError",
            first_line,
        );
    }
    if ["not an <input>", "not editable", "not an editable"]
        .iter()
        .any(|needle| lower.contains(needle))
    {
        return ServerBrowserOperationError::new(
            "PreviewAutomationTargetNotEditableError",
            first_line,
        );
    }
    ServerBrowserOperationError::new("PreviewAutomationExecutionError", first_line)
}

static VT_CONTROL: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(r"\x1b(?:[@-Z\\-_]|\[[0-?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\)?)").ok()
});

fn strip_vt_control_characters(value: &str) -> String {
    match VT_CONTROL.as_ref() {
        Some(pattern) => pattern.replace_all(value, "").into_owned(),
        None => value.to_string(),
    }
}

pub fn with_actionability_reason(message: &str, cause: &Error) -> String {
    let stripped = strip_vt_control_characters(&cause.message);
    let reason = stripped
        .split('\n')
        .map(str::trim)
        .rfind(|line| line.starts_with("- element is "))
        .map(|line| &line[2..]);
    match reason {
        Some(reason) => format!("{message} Playwright last saw: {reason}."),
        None => message.to_string(),
    }
}

pub(crate) const DEFAULT_TIMEOUT_MS: u64 = 15_000;
pub(crate) const TARGET_COUNT_MS: u64 = 250;
const MAX_TARGET_CHARS: usize = 200;

#[derive(Debug, Clone)]
pub struct PageRefState {
    generation: String,
    refs: HashMap<String, String>,
}

#[allow(non_upper_case_globals)]
static page_refs: LazyLock<Mutex<HashMap<usize, PageRefState>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

#[allow(non_upper_case_globals)]
static ref_namespace: LazyLock<String> =
    LazyLock::new(|| uuid::Uuid::new_v4().to_string().chars().take(8).collect());

#[allow(non_upper_case_globals)]
static snapshot_sequence: AtomicU64 = AtomicU64::new(0);

fn base36(mut value: u64) -> String {
    const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    if value == 0 {
        return "0".to_string();
    }
    let mut digits = Vec::new();
    while value > 0 {
        digits.push(DIGITS[(value % 36) as usize]);
        value /= 36;
    }
    digits.reverse();
    String::from_utf8(digits).unwrap_or_default()
}

pub fn next_ref_generation() -> String {
    let sequence = snapshot_sequence.fetch_add(1, Ordering::SeqCst) + 1;
    format!("{}-{}", *ref_namespace, base36(sequence))
}

fn lock_page_refs() -> std::sync::MutexGuard<'static, HashMap<usize, PageRefState>> {
    match page_refs.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

fn invalidate_refs_by_id(page_id: usize) {
    let mut states = lock_page_refs();
    if let Some(state) = states.get_mut(&page_id) {
        state.generation = next_ref_generation();
        state.refs.clear();
    }
}

pub fn invalidate_refs(page: &dyn Page) {
    invalidate_refs_by_id(page.page_id());
}

pub fn refs_for(page: &dyn Page) -> PageRefState {
    let page_id = page.page_id();
    {
        let mut states = lock_page_refs();
        if let Some(state) = states.get(&page_id) {
            return state.clone();
        }
        states.insert(
            page_id,
            PageRefState {
                generation: next_ref_generation(),
                refs: HashMap::new(),
            },
        );
    }
    page.on(
        "framenavigated",
        Box::new(move || invalidate_refs_by_id(page_id)),
    );
    page.on(
        "framedetached",
        Box::new(move || invalidate_refs_by_id(page_id)),
    );
    let states = lock_page_refs();
    states.get(&page_id).cloned().unwrap_or(PageRefState {
        generation: String::new(),
        refs: HashMap::new(),
    })
}

/// Revokes the page's refs and answers with the generation of those to come.
pub(crate) fn begin_refs(page: &dyn Page) -> String {
    refs_for(page);
    invalidate_refs(page);
    refs_for(page).generation
}

/// Gives out the refs of a snapshot, unless the page has changed since `begin_refs`.
pub(crate) fn store_refs(page_id: usize, generation: &str, refs: HashMap<String, String>) -> bool {
    let mut states = lock_page_refs();
    let state = states.get_mut(&page_id);
    let Some(state) = state.filter(|state| state.generation == generation) else {
        return false;
    };
    state.refs.extend(refs);
    true
}

/// For a page that has closed.
pub(crate) fn forget_refs(page_id: usize) {
    lock_page_refs().remove(&page_id);
}

static SELECTOR_ESCAPES: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(r#"\\.|"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|`(?:\\.|[^`\\])*`"#).ok()
});
static ARIA_REF_ENGINE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?:^|>>)\s*\*?aria-ref\s*=").ok());
static ARIA_REF_SELECTOR: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^\s*aria-ref\s*=\s*(\S+)\s*$").ok());

pub fn target_locator<'a>(
    page: &'a dyn Page,
    locator: Option<&str>,
    selector: Option<&str>,
) -> Result<Option<Box<dyn Locator + 'a>>, ServerBrowserOperationError> {
    let selector = target_selector(page.page_id(), locator, selector)?;
    Ok(selector.map(|selector| page.locator(&selector)))
}

/// The selector `target_locator` gives Playwright.
pub(crate) fn target_selector(
    page_id: usize,
    locator: Option<&str>,
    selector: Option<&str>,
) -> Result<Option<String>, ServerBrowserOperationError> {
    let Some(selector) = locator.or(selector) else {
        return Ok(None);
    };
    let engines = match SELECTOR_ESCAPES.as_ref() {
        Some(pattern) => pattern.replace_all(selector, " ").into_owned(),
        None => selector.to_string(),
    };
    let is_ref_engine = match ARIA_REF_ENGINE.as_ref() {
        Some(pattern) => pattern.is_match(&engines),
        None => engines.contains("aria-ref"),
    };
    if is_ref_engine {
        let captured = ARIA_REF_SELECTOR
            .as_ref()
            .and_then(|pattern| pattern.captures(selector))
            .and_then(|captures| captures.get(1))
            .map(|capture| capture.as_str().to_string());
        let native_ref = captured.and_then(|reference| {
            let states = lock_page_refs();
            states
                .get(&page_id)
                .and_then(|state| state.refs.get(&reference))
                .cloned()
        });
        let Some(native_ref) = native_ref else {
            return Err(ServerBrowserOperationError::with_detail(
                "PreviewAutomationInvalidSelectorError",
                "This element ref is stale or belongs to another tab. Take a fresh snapshot and use its locator.",
                Some(json!({ "staleRef": true })),
            ));
        };
        return Ok(Some(format!("aria-ref={native_ref}")));
    }
    Ok(Some(selector.to_owned()))
}

pub type PointerReporter =
    Arc<dyn Fn((f64, f64), &'static str) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

pub fn no_pointer() -> PointerReporter {
    Arc::new(|_, _| Box::pin(async {}))
}

const DETACHED_PREFIX: &str = "locator.scrollIntoViewIfNeeded: Element is not attached to the DOM";

fn is_detached(message: &str) -> bool {
    message == DETACHED_PREFIX
        || message
            .strip_prefix(DETACHED_PREFIX)
            .is_some_and(|rest| rest.starts_with('\n'))
}

pub async fn scroll_into_view(
    locator: &(impl Locator + ?Sized),
    timeout_ms: u64,
) -> Result<(), Error> {
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    loop {
        let remaining = deadline
            .saturating_duration_since(Instant::now())
            .as_millis()
            .max(1) as u64;
        match locator.scroll_into_view_if_needed(remaining).await {
            Ok(()) => return Ok(()),
            Err(cause) => {
                if !is_detached(&cause.message) || Instant::now() >= deadline {
                    return Err(cause);
                }
            }
        }
    }
}

pub async fn target_point(
    page: &(impl Page + ?Sized),
    locator: Option<&(impl Locator + ?Sized)>,
    x: Option<f64>,
    y: Option<f64>,
    timeout: impl Fn() -> u64,
) -> Result<(f64, f64), Error> {
    let Some(locator) = locator else {
        return Ok((x.unwrap_or(0.0), y.unwrap_or(0.0)));
    };
    scroll_into_view(locator, timeout()).await?;
    let bounds = locator.bounding_box(timeout()).await?;
    if let Some((left, top, width, height)) = bounds {
        return Ok((left + width / 2.0, top + height / 2.0));
    }
    let (width, height) = page.viewport_size().unwrap_or((0.0, 0.0));
    Ok((width / 2.0, height / 2.0))
}

#[rustfmt::skip]
pub(crate) const SNAPSHOT_SCRIPT: &str = r#"(() => {
  return {
    url: location.href,
    title: document.title,
    loading: document.readyState !== "complete",
    visibleText: document.body?.innerText || "",
  };
})()"#;

pub(crate) const MASKED_VALUE: &str = "••••••••";

static DATA_ESCAPE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?i)\\(x[\da-f]{2}|u[\da-f]{4}|.)").ok());
static DATA_SCHEME: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?i)^data:([^,;]*)").ok());
static MEDIA_TYPE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?i)^[A-Za-z0-9_.+-]{1,64}/[A-Za-z0-9_.+-]{1,64}$").ok());

fn decode_data_escape(captures: &Captures<'_>) -> String {
    let code = captures
        .get(1)
        .map(|capture| capture.as_str())
        .unwrap_or("");
    if code.len() > 1 {
        let digits = &code[1..];
        return u32::from_str_radix(digits, 16)
            .ok()
            .and_then(char::from_u32)
            .map(|character| character.to_string())
            .unwrap_or_else(|| "\u{0001}".to_string());
    }
    match code {
        "t" => "\t".to_string(),
        "n" => "\n".to_string(),
        "r" => "\r".to_string(),
        "\"" => "\"".to_string(),
        "\\" => "\\".to_string(),
        _ => "\u{0001}".to_string(),
    }
}

pub fn without_data_payload(url: &str) -> String {
    let value = url
        .strip_prefix('"')
        .or_else(|| url.strip_prefix('\''))
        .unwrap_or(url);
    let value = match DATA_ESCAPE.as_ref() {
        Some(pattern) => pattern
            .replace_all(value, |captures: &Captures<'_>| {
                decode_data_escape(captures)
            })
            .into_owned(),
        None => value.to_string(),
    };
    let value: String = value
        .chars()
        .filter(|character| !matches!(character, '\t' | '\n' | '\r'))
        .collect();
    let value = value.trim_start_matches(|character: char| character <= '\u{0020}');
    let Some(captures) = DATA_SCHEME
        .as_ref()
        .and_then(|pattern| pattern.captures(value))
    else {
        return url.to_string();
    };
    let media_type = captures
        .get(1)
        .map(|capture| capture.as_str().trim())
        .unwrap_or("");
    let valid = MEDIA_TYPE
        .as_ref()
        .is_some_and(|pattern| pattern.is_match(media_type));
    format!("data:{},…", if valid { media_type } else { "" })
}

fn find_console_data_url(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    for index in 0..bytes.len() {
        if index + 5 <= bytes.len() && bytes[index..index + 5].eq_ignore_ascii_case(b"data:") {
            if let Some(previous) = text[..index].chars().next_back()
                && previous.is_ascii_alphanumeric()
            {
                continue;
            }
            if text[index + 5..]
                .bytes()
                .any(|byte| byte == b',' || byte == b';')
            {
                return Some(index);
            }
        }
    }
    None
}

pub fn console_text(message: &dyn ConsoleMessage) -> String {
    if message.args_len() > 0 {
        return message.text().to_string();
    }
    let text = message.text();
    let Some(start) = find_console_data_url(text) else {
        return text.to_string();
    };
    let mut output = String::with_capacity(text.len());
    output.push_str(&text[..start]);
    output.push_str(&without_data_payload(&text[start..]));
    output
}

static TREE_URL: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^(\s*- /url: )(.*)$").ok());

pub fn without_tree_data_payloads(tree: &str) -> String {
    tree.split('\n')
        .map(|line| {
            let Some(captures) = TREE_URL.as_ref().and_then(|pattern| pattern.captures(line))
            else {
                return line.to_string();
            };
            let prefix = captures
                .get(1)
                .map(|capture| capture.as_str())
                .unwrap_or("");
            let url = captures
                .get(2)
                .map(|capture| capture.as_str())
                .unwrap_or("");
            format!("{prefix}{}", without_data_payload(url))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) const SNAPSHOT_TIMEOUT_MS: u64 = 10_000;
pub(crate) const FRAME_ANSWER_MS: u64 = 1_000;

#[rustfmt::skip]
pub(crate) const DOTTED_SCRIPT: &str = r#"(() => {
  const values = [];
  const visit = (root) => {
    for (const element of root.querySelectorAll("*")) {
      if (element.shadowRoot) visit(element.shadowRoot);
      const field = element.localName === "input" || element.localName === "textarea";
      if (!field && !element.isContentEditable) continue;
      const dots = getComputedStyle(element).getPropertyValue("-webkit-text-security");
      if (element.type !== "password" && (dots === "none" || dots === "")) continue;
      // Raw as page text shows it, and normalized as the tree does.
      for (const value of field ? [element.value, element.defaultValue] : [element.textContent ?? ""])
        values.push(value, value.replace(/[\u200b\u00ad]/g, "").trim().replace(/\s+/g, " "));
    }
  };
  visit(document);
  return [...new Set(values.filter((value) => value.trim()))];
})()"#;

pub fn page_changed() -> ServerBrowserOperationError {
    ServerBrowserOperationError::new(
        "PreviewAutomationExecutionError",
        "The page changed while capturing its snapshot. Take another snapshot.",
    )
}

pub type SnapshotStage = String;

#[derive(Debug, Clone, Default)]
pub struct SnapshotStages {
    pub running: IndexMap<SnapshotStage, usize>,
    pub timed_out: IndexSet<SnapshotStage>,
}

pub fn snapshot_timed_out(stages: Option<&SnapshotStages>) -> ServerBrowserOperationError {
    let pending_stages: Vec<String> = match stages {
        Some(stages) => {
            let mut pending = stages.timed_out.clone();
            for stage in stages.running.keys() {
                pending.insert(stage.clone());
            }
            pending.into_iter().collect()
        }
        None => Vec::new(),
    };
    ServerBrowserOperationError::with_detail(
        "PreviewAutomationTimeoutError",
        &format!(
            "Snapshot capture timed out after {SNAPSHOT_TIMEOUT_MS}ms. Try the snapshot again."
        ),
        Some(json!({
            "timeoutMs": SNAPSHOT_TIMEOUT_MS,
            "pendingStages": pending_stages,
        })),
    )
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use super::*;
    use pretty_assertions::assert_eq;
    use std::cell::RefCell;

    struct FakeLocator;

    impl Locator for FakeLocator {
        fn scroll_into_view_if_needed<'a>(
            &'a self,
            _timeout_ms: u64,
        ) -> Pin<Box<dyn Future<Output = Result<(), Error>> + Send + 'a>> {
            Box::pin(async { Ok(()) })
        }

        fn bounding_box<'a>(
            &'a self,
            _timeout_ms: u64,
        ) -> Pin<Box<dyn Future<Output = Result<Option<(f64, f64, f64, f64)>, Error>> + Send + 'a>>
        {
            Box::pin(async { Ok(Some((10.0, 20.0, 40.0, 10.0))) })
        }
    }

    struct FakePage {
        id: usize,
        selectors: RefCell<Vec<String>>,
        listeners: RefCell<HashMap<String, Vec<Box<dyn Fn() + Send + Sync>>>>,
    }

    impl FakePage {
        fn new(id: usize) -> Self {
            Self {
                id,
                selectors: RefCell::new(Vec::new()),
                listeners: RefCell::new(HashMap::new()),
            }
        }

        fn fire(&self, event: &str) {
            let listeners = self.listeners.borrow();
            if let Some(listeners) = listeners.get(event) {
                for listener in listeners {
                    listener();
                }
            }
        }
    }

    impl Page for FakePage {
        fn page_id(&self) -> usize {
            self.id
        }

        fn locator(&self, selector: &str) -> Box<dyn Locator + '_> {
            self.selectors.borrow_mut().push(selector.to_string());
            Box::new(FakeLocator)
        }

        fn on(&self, event: &str, listener: Box<dyn Fn() + Send + Sync>) {
            self.listeners
                .borrow_mut()
                .entry(event.to_string())
                .or_default()
                .push(listener);
        }

        fn viewport_size(&self) -> Option<(f64, f64)> {
            Some((1280.0, 800.0))
        }
    }

    struct FakeConsole {
        args: usize,
        text: String,
    }

    impl ConsoleMessage for FakeConsole {
        fn args_len(&self) -> usize {
            self.args
        }

        fn text(&self) -> &str {
            &self.text
        }
    }

    fn timeout_error(message: &str) -> Error {
        Error {
            name: "TimeoutError".to_string(),
            message: message.to_string(),
        }
    }

    #[test]
    fn maps_operation_errors_like_the_ts_branches() {
        let timeout = to_operation_error(
            &timeout_error("Timeout 500ms exceeded.\n\u{1b}[2m- element is not visible\u{1b}[22m"),
            Some(500),
        );
        assert_eq!(timeout.tag, "PreviewAutomationTimeoutError");
        assert_eq!(
            timeout.message,
            "Timeout 500ms exceeded. Playwright last saw: element is not visible."
        );
        assert_eq!(timeout.detail, Some(json!({ "timeoutMs": 500 })));
        assert_eq!(timeout.cause, None);

        let no_detail = to_operation_error(&timeout_error("Timeout 1ms exceeded."), None);
        assert_eq!(no_detail.tag, "PreviewAutomationTimeoutError");
        assert_eq!(no_detail.message, "Timeout 1ms exceeded.");
        assert_eq!(no_detail.detail, None);

        let invalid = to_operation_error(
            &Error {
                name: "Error".to_string(),
                message: "Unknown engine \"foo\" while parsing selector\nsecond".to_string(),
            },
            None,
        );
        assert_eq!(invalid.tag, "PreviewAutomationInvalidSelectorError");
        assert_eq!(
            invalid.message,
            "Unknown engine \"foo\" while parsing selector"
        );

        let not_editable = to_operation_error(
            &Error {
                name: "Error".to_string(),
                message: "Element is not an <input>, textarea or contenteditable\nstack"
                    .to_string(),
            },
            None,
        );
        assert_eq!(not_editable.tag, "PreviewAutomationTargetNotEditableError");
        assert_eq!(
            not_editable.message,
            "Element is not an <input>, textarea or contenteditable"
        );

        let generic = to_operation_error(
            &Error {
                name: "Error".to_string(),
                message: "strict mode violation\nlocator resolved to 2 elements".to_string(),
            },
            Some(1000),
        );
        assert_eq!(generic.tag, "PreviewAutomationExecutionError");
        assert_eq!(generic.message, "strict mode violation");
        assert_eq!(generic.detail, None);

        let interrupted = BrowserControlInterrupted {
            message: "Browser control changed. Refresh the snapshot before trying again."
                .to_string(),
            reason: "humanControl".to_string(),
        };
        let mapped = to_operation_error(&interrupted, None);
        assert_eq!(mapped.tag, "PreviewAutomationControlInterruptedError");
        assert_eq!(mapped.message, interrupted.message);
        assert_eq!(
            mapped.detail,
            Some(Value::String("humanControl".to_string()))
        );
        assert!(is_browser_control_interrupted(&interrupted));

        let existing = ServerBrowserOperationError::with_detail(
            "PreviewAutomationExecutionError",
            "The page changed while capturing its snapshot. Take another snapshot.",
            Some(json!({ "x": 1 })),
        );
        assert_eq!(to_operation_error(&existing, None), existing);
        assert!(is_server_browser_operation_error(&existing));
    }

    #[test]
    fn redacts_data_payloads_like_the_snapshot_tests() {
        assert_eq!(
            without_data_payload("data:text/plain;charset=\"a,b\",head PAYLOAD'tail"),
            "data:text/plain,…"
        );
        assert_eq!(without_data_payload("data:PAYLOAD,x"), "data:,…");
        assert_eq!(
            without_data_payload(" data:text/plain,PAYLOAD"),
            "data:text/plain,…"
        );
        assert_eq!(
            without_data_payload("da\tta:text/plain,PAYLOAD"),
            "data:text/plain,…"
        );
        assert_eq!(
            without_data_payload("\"data:text/plain,relative"),
            "data:text/plain,…"
        );
        assert_eq!(
            without_data_payload(r"\x01data:text/plain,PAYLOAD"),
            "data:text/plain,…"
        );
        assert_eq!(
            without_data_payload(r"\x02da\tta:text/plain,PAYLOAD"),
            "data:text/plain,…"
        );
        assert_eq!(
            without_data_payload("data:text/plain,head\u{2028}PAYLOAD"),
            "data:text/plain,…"
        );
        assert_eq!(
            without_data_payload("https://example.com/data:report,2026"),
            "https://example.com/data:report,2026"
        );
        assert_eq!(
            without_data_payload("data:text/plain,label"),
            "data:text/plain,…"
        );
        assert_eq!(without_data_payload("data:;base64,abc"), "data:,…");
    }

    #[test]
    fn console_and_tree_texts_only_strip_page_data_urls() {
        let with_args = FakeConsole {
            args: 1,
            text: "data:text/plain,PAYLOAD".to_string(),
        };
        assert_eq!(console_text(&with_args), "data:text/plain,PAYLOAD");

        let without_args = FakeConsole {
            args: 0,
            text: "Failed to load data:text/plain,head PAYLOAD'tail".to_string(),
        };
        assert_eq!(
            console_text(&without_args),
            "Failed to load data:text/plain,…"
        );

        let inside_word = FakeConsole {
            args: 0,
            text: "metadata:text/plain,x".to_string(),
        };
        assert_eq!(console_text(&inside_word), "metadata:text/plain,x");

        let tree = "  - /url: data:text/plain;charset=a,b,PAYLOAD\n  - /url: https://example.com/data:report,2026\n  - text: /url: data:text/plain,label";
        assert_eq!(
            without_tree_data_payloads(tree),
            "  - /url: data:text/plain,…\n  - /url: https://example.com/data:report,2026\n  - text: /url: data:text/plain,label"
        );
    }

    #[test]
    fn refs_are_scoped_to_a_page_and_revoked_on_navigation() {
        let page = FakePage::new(101);
        let state = refs_for(&page);
        assert!(state.generation.starts_with(&ref_namespace[..]));
        assert_eq!(page.listeners.borrow().len(), 2);
        {
            let mut states = lock_page_refs();
            let state = states.get_mut(&101).expect("page state");
            state.refs.insert("t3-rev-e1".to_string(), "e1".to_string());
        }
        let locator = target_locator(&page, Some("aria-ref=t3-rev-e1"), None)
            .expect("locator")
            .expect("present");
        drop(locator);
        assert_eq!(page.selectors.borrow().as_slice(), ["aria-ref=e1"]);

        page.fire("framenavigated");
        let error = target_locator(&page, Some("aria-ref=t3-rev-e1"), None)
            .err()
            .expect("stale");
        assert_eq!(error.tag, "PreviewAutomationInvalidSelectorError");
        assert_eq!(
            error.message,
            "This element ref is stale or belongs to another tab. Take a fresh snapshot and use its locator."
        );
        assert_eq!(error.detail, Some(json!({ "staleRef": true })));

        let other = FakePage::new(102);
        let error = target_locator(&other, Some("aria-ref=t3-rev-e1"), None)
            .err()
            .expect("another tab");
        assert_eq!(error.tag, "PreviewAutomationInvalidSelectorError");
    }

    #[test]
    fn quoted_ref_engine_text_is_not_a_native_ref() {
        let page = FakePage::new(103);
        let selector = "button[data-example=\" >> aria-ref=e1\"]";
        let locator = target_locator(&page, None, Some(selector))
            .expect("locator")
            .expect("present");
        drop(locator);
        assert_eq!(page.selectors.borrow().as_slice(), [selector]);

        for locator in ["aria-ref=e1", " aria-ref=e1", "css=body >> aria-ref=e1"] {
            let error = target_locator(&page, Some(locator), None)
                .err()
                .expect("stale");
            assert_eq!(error.tag, "PreviewAutomationInvalidSelectorError");
        }
    }

    #[test]
    fn snapshot_timeout_and_page_change_errors_keep_ts_fields() {
        let error = snapshot_timed_out(None);
        assert_eq!(error.tag, "PreviewAutomationTimeoutError");
        assert_eq!(
            error.message,
            "Snapshot capture timed out after 10000ms. Try the snapshot again."
        );
        assert_eq!(
            error.detail,
            Some(json!({ "timeoutMs": 10000, "pendingStages": [] }))
        );

        let mut stages = SnapshotStages::default();
        stages.timed_out.insert("screenshot".to_string());
        stages.running.insert("metrics".to_string(), 1);
        stages.running.insert("accessibility tree".to_string(), 1);
        let error = snapshot_timed_out(Some(&stages));
        assert_eq!(
            error.detail,
            Some(json!({
                "timeoutMs": 10000,
                "pendingStages": ["screenshot", "metrics", "accessibility tree"]
            }))
        );

        let changed = page_changed();
        assert_eq!(changed.tag, "PreviewAutomationExecutionError");
        assert_eq!(
            changed.message,
            "The page changed while capturing its snapshot. Take another snapshot."
        );
    }

    #[test]
    fn constants_match_the_ts_values() {
        assert_eq!(MAX_EVALUATION_BYTES, 64_000);
        assert_eq!(MAX_VISIBLE_TEXT_LENGTH, 20_000);
        assert_eq!(MAX_SCREENSHOT_WIDTH, 1280);
        assert_eq!(SCREENSHOT_TIMEOUT_MS, 3_000);
        assert_eq!(WAIT_POLL_MS, 100);
        assert_eq!(DIAGNOSTIC_BUFFER_LIMIT, 200);
        assert_eq!(DEFAULT_TIMEOUT_MS, 15_000);
        assert_eq!(TARGET_COUNT_MS, 250);
        assert_eq!(MAX_TARGET_CHARS, 200);
        assert_eq!(SNAPSHOT_TIMEOUT_MS, 10_000);
        assert_eq!(FRAME_ANSWER_MS, 1_000);
        assert_eq!(MASKED_VALUE, "••••••••");
    }
}
