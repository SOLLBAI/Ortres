//! What `preview_snapshot` answers with: `registerPreviewSnapshot` and `boundSnapshotMetadata` from
//! `apps/server/src/mcp/McpHttpServer.ts`.
//!
//! Claude Code spills an oversized result to a file and loses the locators, so both the text and
//! the structured content it prefers are bounded.

use std::path::{Path, PathBuf};

use ortres_shared::js_json::stringify;
use reqwest::Url;
use serde_json::{Map, Value, json};

use super::handlers::{Refused, Stop, picked};
use crate::mcp::mcp_invocation_context::OrchestratorMcpFailure;
use crate::mcp::tool_handler::ToolOutcome;
use crate::mcp_apps::mcp_app_snapshot::base64_decode;

const MAX_TEXT_BYTES: usize = 20_000;
const MAX_VISIBLE_TEXT_CHARS: usize = 8_000;
const MAX_TREE_CHARS: usize = 20_000;
/// Page text and the ARIA tree both shrink to this before either drops below it.
const TEXT_FLOOR_CHARS: usize = 2_000;
const MAX_LOG_ENTRIES: usize = 40;
const MAX_LOG_TEXT_CHARS: usize = 500;
/// Per list, the failures that outlast page text and the ARIA tree above their floor.
const RESERVED_FAILURES: usize = 5;
const MAX_IDENTIFIER_CHARS: usize = 2_048;
const MAX_SITE_SLUG_LENGTH: usize = 40;

const PAGE: [&str; 9] = [
    "url",
    "title",
    "loading",
    "loadError?",
    "visibleText",
    "accessibilityTree",
    "consoleEntries",
    "networkEntries",
    "actionTimeline",
];

#[derive(Clone, Copy)]
pub(super) struct Wanted {
    image: bool,
    save: bool,
}

impl Wanted {
    pub(super) fn of(arguments: &Map<String, Value>) -> Self {
        let asked = |key: &str| arguments.get(key) == Some(&json!(true));
        Self {
            image: asked("includeImage"),
            save: asked("save"),
        }
    }
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// `cutText`: `max` counts UTF-16 units, and no character is halved.
fn cut_text(text: &str, max: usize) -> String {
    if utf16_len(text) <= max {
        return text.to_owned();
    }
    let mut left = max;
    let mut cut: String = text
        .chars()
        .map_while(|character| {
            left = left.checked_sub(character.len_utf16())?;
            Some(character)
        })
        .collect();
    cut.push('…');
    cut
}

fn halve_to_floor(chars: usize) -> usize {
    if chars > TEXT_FLOOR_CHARS {
        TEXT_FLOOR_CHARS.max(chars / 2)
    } else {
        chars / 2
    }
}

fn text(value: &Value) -> Result<String, Stop> {
    stringify(value).map_err(|error| {
        tracing::error!(%error, "a preview snapshot could not be written");
        Stop::Defect
    })
}

/// A list of the snapshot, from which the oldest entries go first.
struct Log {
    key: &'static str,
    entries: Vec<Value>,
    /// Parallel to `entries`: newest failures that stay until text and the tree reach their floor.
    reserved: Vec<bool>,
    bounded: usize,
}

impl Log {
    fn has_spare(&self) -> bool {
        self.reserved.iter().any(|reserved| !reserved)
    }

    /// Sheds the oldest half of a log's spare entries, or of all entries when none are spare.
    fn shed(&mut self) {
        let len = self.entries.len();
        let mut shed = vec![false; len];
        let spare: Vec<usize> = (0..len).filter(|index| !self.reserved[*index]).collect();
        let candidates: Vec<usize> = if spare.is_empty() {
            (0..len).collect()
        } else {
            spare
        };
        let take = candidates.len().div_ceil(2);
        for index in candidates.into_iter().take(take) {
            shed[index] = true;
        }
        let mut kept_entries = Vec::with_capacity(len);
        let mut kept_reserved = Vec::with_capacity(len);
        let reserved = std::mem::take(&mut self.reserved);
        for (index, entry) in std::mem::take(&mut self.entries).into_iter().enumerate() {
            if !shed[index] {
                kept_entries.push(entry);
                kept_reserved.push(reserved[index]);
            }
        }
        self.entries = kept_entries;
        self.reserved = kept_reserved;
    }
    /// The latest entries, with their texts cut.
    fn tail(page: &Value, key: &'static str, label: &str, omitted: &mut Vec<String>) -> Self {
        let all = page.get(key).and_then(Value::as_array);
        let all = all.map(Vec::as_slice).unwrap_or_default();
        let older = all.len().saturating_sub(MAX_LOG_ENTRIES);
        if older > 0 {
            omitted.push(format!("{older} older {label}"));
        }
        let mut entries: Vec<Value> = all.iter().skip(older).cloned().collect();
        let mut cut = false;
        for entry in entries.iter_mut().filter_map(Value::as_object_mut) {
            for value in entry.values_mut() {
                let long = value
                    .as_str()
                    .filter(|text| utf16_len(text) > MAX_LOG_TEXT_CHARS)
                    .map(|text| cut_text(text, MAX_LOG_TEXT_CHARS));
                if let Some(text) = long {
                    *value = text.into();
                    cut = true;
                }
            }
        }
        if cut {
            omitted.push(format!(
                "{label} text after {MAX_LOG_TEXT_CHARS} characters"
            ));
        }
        let bounded = entries.len();
        Self {
            key,
            reserved: vec![false; bounded],
            entries,
            bounded,
        }
    }
}

struct Bounded {
    value: Value,
    text: String,
    omitted: Vec<String>,
}

fn string_of(page: &Value, key: &str) -> String {
    let text = page.get(key).and_then(Value::as_str);
    text.unwrap_or_default().to_owned()
}

fn bound(mut metadata: Map<String, Value>) -> Result<Bounded, Stop> {
    let mut omitted = Vec::new();
    let tree = match metadata.shift_remove("accessibilityTree") {
        Some(Value::String(tree)) => Some(tree),
        Some(_) => {
            omitted.push("accessibilityTree (use preview_evaluate)".to_owned());
            None
        }
        None => None,
    };
    let mut page = Value::Object(metadata);
    let (url, title) = (string_of(&page, "url"), string_of(&page, "title"));
    if utf16_len(&url).max(utf16_len(&title)) > MAX_IDENTIFIER_CHARS {
        omitted.push(format!(
            "url or title after {MAX_IDENTIFIER_CHARS} characters"
        ));
    }
    page["url"] = cut_text(&url, MAX_IDENTIFIER_CHARS).into();
    page["title"] = cut_text(&title, MAX_IDENTIFIER_CHARS).into();
    let mut logs: Vec<Log> = [
        ("consoleEntries", "console entries"),
        ("networkEntries", "network entries"),
        ("actionTimeline", "action timeline entries"),
    ]
    .into_iter()
    .map(|(key, label)| Log::tail(&page, key, label, &mut omitted))
    .collect();
    let reserve_newest = |reserved: &mut Vec<bool>, candidates: Vec<usize>| {
        let skip = candidates.len().saturating_sub(RESERVED_FAILURES);
        for index in candidates.into_iter().skip(skip) {
            reserved[index] = true;
        }
    };
    for log in &mut logs {
        match log.key {
            "consoleEntries" => {
                let warnings: Vec<usize> = log
                    .entries
                    .iter()
                    .enumerate()
                    .filter(|(_, entry)| entry["level"] == "warning")
                    .map(|(index, _)| index)
                    .collect();
                let errors: Vec<usize> = log
                    .entries
                    .iter()
                    .enumerate()
                    .filter(|(_, entry)| entry["level"] == "error")
                    .map(|(index, _)| index)
                    .collect();
                // Errors come last so that warnings never take their place.
                let candidates = warnings.into_iter().chain(errors).collect();
                reserve_newest(&mut log.reserved, candidates);
            }
            "networkEntries" => {
                let failures: Vec<usize> = log
                    .entries
                    .iter()
                    .enumerate()
                    .filter(|(_, entry)| {
                        entry["failed"] == true
                            || entry["status"]
                                .as_f64()
                                .is_some_and(|status| status >= 400.0)
                    })
                    .map(|(index, _)| index)
                    .collect();
                reserve_newest(&mut log.reserved, failures);
            }
            _ => {}
        }
    }
    // The order in which they shed.
    logs.reverse();

    let visible = string_of(&page, "visibleText");
    let visible_length = utf16_len(&visible);
    let tree_length = tree.as_deref().map_or(0, utf16_len);
    let mut visible_chars = visible_length.min(MAX_VISIBLE_TEXT_CHARS);
    let mut tree_chars = tree_length.min(MAX_TREE_CHARS);
    let text = loop {
        if let Some(tree) = &tree {
            page["accessibilityTree"] = cut_text(tree, tree_chars).into();
        }
        page["visibleText"] = cut_text(&visible, visible_chars).into();
        for log in &logs {
            page[log.key] = log.entries.clone().into();
        }
        let text = text(&page)?;
        if text.len() <= MAX_TEXT_BYTES {
            break text;
        }
        // Spare logs shed first, oldest first. Failed entries outlast text and tree above their
        // floor; below the floors, the locator-bearing tree goes last.
        let spare_log = logs.iter().position(Log::has_spare);
        let any_log = logs.iter().position(|log| !log.entries.is_empty());
        if let Some(at) = spare_log {
            logs[at].shed();
        } else if visible_chars > TEXT_FLOOR_CHARS {
            visible_chars = halve_to_floor(visible_chars);
        } else if tree_chars > TEXT_FLOOR_CHARS {
            tree_chars = halve_to_floor(tree_chars);
        } else if let Some(at) = any_log {
            logs[at].shed();
        } else if visible_chars > 0 {
            visible_chars = halve_to_floor(visible_chars);
        } else if tree_chars > 0 {
            tree_chars = halve_to_floor(tree_chars);
        } else {
            break text;
        }
    };
    if visible_chars < visible_length {
        omitted.push(format!(
            "visibleText after {visible_chars} characters (use preview_evaluate for more)"
        ));
    }
    if tree_chars < tree_length {
        omitted.push(format!("accessibilityTree after {tree_chars} characters"));
    }
    for log in &logs {
        let dropped = log.bounded - log.entries.len();
        if dropped > 0 {
            omitted.push(format!("{dropped} of {} {}", log.bounded, log.key));
        }
    }
    Ok(Bounded {
        value: page,
        text,
        omitted,
    })
}

/// `screenshotSiteSlug`.
fn site_slug(url: &str) -> String {
    let url = Url::parse(url).ok();
    let host = url.as_ref().and_then(Url::host_str).unwrap_or_default();
    let mut slug = String::new();
    for character in host.to_lowercase().chars() {
        if character.is_ascii_alphanumeric() {
            slug.push(character);
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    slug.truncate(MAX_SITE_SLUG_LENGTH);
    let slug = slug.trim_end_matches('-');
    let name = if slug.is_empty() { "site" } else { slug };
    name.to_owned()
}

fn base36(mut value: u64) -> String {
    let mut digits = Vec::new();
    while value > 0 || digits.is_empty() {
        digits.extend(char::from_digit((value % 36) as u32, 36));
        value /= 36;
    }
    digits.iter().rev().collect()
}

async fn save(state_dir: &Path, page_url: &str, png: &[u8]) -> Result<String, Refused> {
    let directory = state_dir.join("browser-artifacts");
    let millis = jiff::Timestamp::now().as_millisecond().unsigned_abs();
    let unique: String = uuid::Uuid::new_v4().to_string().chars().take(8).collect();
    let path: PathBuf = directory.join(format!(
        "browser-screenshot-{}-{}-{unique}.png",
        site_slug(page_url),
        base36(millis)
    ));
    let written = match tokio::fs::create_dir_all(&directory).await {
        Ok(()) => tokio::fs::write(&path, png).await,
        Err(error) => Err(error),
    };
    let path = path.to_string_lossy().into_owned();
    match written {
        Ok(()) => Ok(path),
        Err(error) => {
            tracing::warn!(%error, "a preview screenshot could not be saved");
            Err(Refused::new(
                format!("Could not save preview screenshot to {path}."),
                json!({ "_tag": "PreviewScreenshotSaveError", "screenshotPath": path }),
            ))
        }
    }
}

fn has_page_types(page: &Map<String, Value>) -> bool {
    let is = |key: &str, fits: fn(&Value) -> bool| page.get(key).is_some_and(fits);
    ["url", "title", "visibleText"]
        .iter()
        .all(|key| is(key, Value::is_string))
        && ["consoleEntries", "networkEntries", "actionTimeline"]
            .iter()
            .all(|key| is(key, Value::is_array))
}

pub(super) async fn answer(
    result: &Value,
    wanted: Wanted,
    state_dir: &Path,
) -> Result<ToolOutcome, Stop> {
    let mut page = picked(result, &PAGE)?;
    let screenshot = result.get("screenshot").unwrap_or(&Value::Null);
    let size = picked(screenshot, &["width", "height"])?;
    if !has_page_types(&page) {
        tracing::error!("the browser's snapshot is malformed");
        return Err(Stop::Defect);
    }
    let data = screenshot.get("data").and_then(Value::as_str);
    let is_png = screenshot.get("mimeType").and_then(Value::as_str) == Some("image/png");
    let png = data.filter(|data| is_png && !data.is_empty());
    let png = match png {
        Some(png) if wanted.image || wanted.save => Some(png),
        None if wanted.image || wanted.save => {
            let failure = OrchestratorMcpFailure {
                code: "invalid_request",
                message: "Preview snapshot did not contain requested PNG pixels.".to_owned(),
            };
            return Err(Refused::new(failure.message.clone(), failure).into());
        }
        _ => None,
    };
    let page_url = page.get("url").and_then(Value::as_str).unwrap_or_default();
    let short_url = cut_text(page_url, MAX_IDENTIFIER_CHARS);
    let saved = match png.filter(|_| wanted.save) {
        Some(png) => {
            let full = result
                .get("fullScreenshot")
                .and_then(|full| full.get("data"));
            let png = full.and_then(Value::as_str).unwrap_or(png);
            Some(save(state_dir, page_url, &base64_decode(png)).await?)
        }
        None => None,
    };
    // Providers replay images on later requests, and some reject them: only when asked for.
    if let Some(path) = saved.as_ref().filter(|_| !wanted.image) {
        let structured = json!({ "url": short_url, "screenshotPath": path });
        return Ok(ToolOutcome::Content {
            content: json!([{ "type": "text", "text": text(&structured)? }]),
            structured,
        });
    }
    let mut screenshot = Map::from_iter([("mimeType".to_owned(), json!("image/png"))]);
    screenshot.extend(size);
    page.insert("screenshot".to_owned(), Value::Object(screenshot));
    if let Some(path) = saved {
        page.insert("screenshotPath".to_owned(), path.into());
    }
    let Bounded {
        value: mut structured,
        text: bounded,
        omitted,
    } = bound(page)?;
    let mut content = vec![
        json!({ "type": "text", "text": text(&json!({ "url": short_url }))? }),
        json!({ "type": "text", "text": bounded }),
    ];
    if !omitted.is_empty() {
        let note = format!(
            "Snapshot text was bounded. Omitted: {}.",
            omitted.join("; ")
        );
        content.push(json!({ "type": "text", "text": note }));
        structured["omitted"] = omitted.into();
    }
    if let Some(png) = png.filter(|_| wanted.image) {
        content.push(json!({ "type": "image", "data": png, "mimeType": "image/png" }));
    }
    Ok(ToolOutcome::Content {
        content: content.into(),
        structured,
    })
}

/// `previewSnapshotFailure`. Some clients show only the text and others only the structured
/// content, so both carry the message.
pub(super) fn failure(refused: &Refused) -> ToolOutcome {
    let tag = refused.encoded.get("_tag").and_then(Value::as_str);
    let tag = tag.unwrap_or("PreviewSnapshotError");
    tracing::warn!(error_tag = tag, "preview snapshot failed");
    let text = format!("Preview snapshot failed: {}", refused.message);
    ToolOutcome::ContentError {
        content: json!([{ "type": "text", "text": text }]),
        structured: json!({
            "error": {
                "_tag": tag,
                "operation": "snapshot",
                "failureCount": 1,
                "message": refused.message,
            },
        }),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn snapshot() -> Value {
        json!({
            "url": "https://www.example.com/a",
            "title": "Example",
            "loading": false,
            "visibleText": "Hello",
            "accessibilityTree": "- button \"Go\" [ref=t3-1-e1]",
            "consoleEntries": [],
            "networkEntries": [],
            "actionTimeline": [],
            "screenshot": { "mimeType": "image/png", "data": "cG5n", "width": 10, "height": 20 },
        })
    }

    fn wanted(arguments: &Value) -> Wanted {
        Wanted::of(arguments.as_object().unwrap())
    }

    async fn answered(result: &Value, arguments: &Value, state_dir: &Path) -> (Value, Value) {
        match answer(result, wanted(arguments), state_dir).await.unwrap() {
            ToolOutcome::Content {
                content,
                structured,
            } => (content, structured),
            _ => panic!("the snapshot wrote no content"),
        }
    }

    #[tokio::test]
    async fn a_small_page_is_sent_whole_without_its_pixels() {
        let mut result = snapshot();
        result["screenshot"] = json!({ "width": 10, "height": 20 });
        let (content, structured) = answered(&result, &json!({}), Path::new("unused")).await;
        let mut expected = snapshot();
        expected["screenshot"] = json!({ "mimeType": "image/png", "width": 10, "height": 20 });
        assert_eq!(structured, expected);
        assert_eq!(content.as_array().unwrap().len(), 2);
        assert_eq!(content[0]["text"], r#"{"url":"https://www.example.com/a"}"#);
        let written: Value = serde_json::from_str(content[1]["text"].as_str().unwrap()).unwrap();
        assert_eq!(written, structured);
        let keys: Vec<&String> = written.as_object().unwrap().keys().collect();
        assert_eq!(keys.last().unwrap().as_str(), "accessibilityTree");
    }

    #[tokio::test]
    async fn an_image_is_sent_only_when_asked_for() {
        let asked = json!({ "includeImage": true });
        let (content, structured) = answered(&snapshot(), &asked, Path::new("unused")).await;
        assert_eq!(
            content[2],
            json!({ "type": "image", "data": "cG5n", "mimeType": "image/png" })
        );
        assert_eq!(structured["screenshot"].get("data"), None);

        let mut without = snapshot();
        without["screenshot"] = json!({ "width": 10, "height": 20 });
        let refused = answer(&without, wanted(&asked), Path::new("unused")).await;
        let Err(Stop::Refused(refused)) = refused else {
            panic!("the snapshot has pixels");
        };
        let ToolOutcome::ContentError {
            content,
            structured,
        } = failure(&refused)
        else {
            panic!("no failure");
        };
        let message = "Preview snapshot did not contain requested PNG pixels.";
        assert_eq!(
            structured,
            json!({ "error": {
                "_tag": "OrchestratorMcpFailure",
                "operation": "snapshot",
                "failureCount": 1,
                "message": message,
            } })
        );
        assert_eq!(
            content[0]["text"],
            format!("Preview snapshot failed: {message}")
        );
    }

    #[tokio::test]
    async fn the_saved_file_has_the_full_resolution() {
        let state = tempfile::tempdir().unwrap();
        let mut result = snapshot();
        result["fullScreenshot"] = json!({ "data": "ZnVsbA==", "width": 20, "height": 40 });
        let (content, structured) = answered(&result, &json!({ "save": true }), state.path()).await;
        let path = structured["screenshotPath"].as_str().unwrap();
        assert_eq!(std::fs::read(path).unwrap(), b"full");
        let name = Path::new(path).file_name().unwrap().to_str().unwrap();
        assert!(name.starts_with("browser-screenshot-www-example-com-"));
        assert_eq!(content.as_array().unwrap().len(), 1);
        assert_eq!(structured.as_object().unwrap().len(), 2);

        // A file is where the directory should be.
        let blocked = state.path().join("file");
        std::fs::write(&blocked, b"").unwrap();
        let failed = answer(&result, wanted(&json!({ "save": true })), &blocked).await;
        let Err(Stop::Refused(refused)) = failed else {
            panic!("the screenshot was saved");
        };
        assert_eq!(refused.encoded["_tag"], "PreviewScreenshotSaveError");
        assert!(
            refused
                .message
                .starts_with("Could not save preview screenshot to ")
        );
    }

    #[test]
    fn a_large_page_sheds_its_logs_first_and_its_tree_last() {
        let mut page = snapshot();
        page["visibleText"] = "v".repeat(9_000).into();
        page["accessibilityTree"] = "t".repeat(30_000).into();
        let entry = json!({ "level": "log", "text": "x".repeat(600), "timestamp": "now" });
        page["consoleEntries"] = vec![entry; 42].into();
        let bounded = bound(page.as_object().unwrap().clone()).unwrap();
        assert!(bounded.text.len() <= MAX_TEXT_BYTES);
        assert_eq!(bounded.value["consoleEntries"], json!([]));
        assert_eq!(
            bounded.omitted,
            [
                "2 older console entries",
                "console entries text after 500 characters",
                "visibleText after 2000 characters (use preview_evaluate for more)",
                "accessibilityTree after 10000 characters",
                "40 of 40 consoleEntries",
            ]
        );
    }

    #[test]
    fn keeps_console_problems_and_failed_requests_when_a_large_tree_fills_the_snapshot() {
        let problems = vec![
            json!({ "level": "error", "text": "boom-load", "timestamp": "t" }),
            json!({ "level": "warning", "text": "deprecated", "timestamp": "t" }),
        ];
        let request = |status: Value, failed: bool| {
            json!({
                "url": "http://localhost/", "method": "GET", "failed": failed,
                "status": status, "timestamp": "t",
            })
        };
        let failures = vec![request(json!(404), false), request(Value::Null, true)];
        let mut page = snapshot();
        page["accessibilityTree"] = "- button \"Order\" [ref=t3-snapshot-e0]\n"
            .repeat(2_000)
            .into();
        page["visibleText"] = "Order\n".repeat(2_000).into();
        let mut console = problems.clone();
        console.extend((0..30).map(|_| json!({ "level": "log", "text": "ok", "timestamp": "t" })));
        page["consoleEntries"] = console.into();
        let mut network = failures.clone();
        network.extend((0..30).map(|_| request(json!(200), false)));
        page["networkEntries"] = network.into();

        let bounded = bound(page.as_object().unwrap().clone()).unwrap();
        assert!(bounded.text.len() <= MAX_TEXT_BYTES);
        assert_eq!(bounded.value["consoleEntries"], json!(problems));
        assert_eq!(bounded.value["networkEntries"], json!(failures));
        let tree = bounded.value["accessibilityTree"].as_str().unwrap();
        assert!(tree.len() > 5_000, "{}", tree.len());
        assert!(
            bounded
                .omitted
                .iter()
                .any(|line| line.contains("consoleEntries")),
            "{:?}",
            bounded.omitted
        );
        assert!(
            bounded
                .omitted
                .iter()
                .any(|line| line.contains("networkEntries")),
            "{:?}",
            bounded.omitted
        );
    }

    #[test]
    fn a_tree_that_is_no_text_is_left_out() {
        let mut page = snapshot();
        page["accessibilityTree"] = json!({ "role": "document" });
        let bounded = bound(page.as_object().unwrap().clone()).unwrap();
        assert_eq!(bounded.value.get("accessibilityTree"), None);
        assert_eq!(
            bounded.omitted,
            ["accessibilityTree (use preview_evaluate)"]
        );
    }

    #[test]
    fn no_character_is_halved() {
        assert_eq!(cut_text("ab", 2), "ab");
        assert_eq!(cut_text("abc", 2), "ab…");
        assert_eq!(cut_text("a😀b", 2), "a…");
        assert_eq!(cut_text("a", 0), "…");
    }

    #[test]
    fn a_file_is_named_after_its_site() {
        assert_eq!(site_slug("http://LOCALHOST:5173/a"), "localhost");
        assert_eq!(site_slug("http://[::1]:80/"), "1");
        assert_eq!(site_slug("about:blank"), "site");
        assert_eq!(site_slug("no url"), "site");
        let long = format!("https://{}.{}.test", "a".repeat(39), "b".repeat(9));
        assert_eq!(site_slug(&long), "a".repeat(39));
        assert_eq!(base36(0), "0");
        assert_eq!(base36(1_777_593_600_000), "mom5c000");
    }
}
