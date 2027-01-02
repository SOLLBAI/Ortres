//! The functions of `ServerBrowserPage.ts` that act on a page. `snapshot` has a file of its own.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use serde_json::{Value, json};
use tokio::time::{Instant, sleep, timeout};

use super::locator::ElementLocator;
use super::page::Page;
use super::script::{FOCUS_TEXT_TARGET, value};
use super::{js_error, shared, snapshot};
use crate::preview::server_browser::viewer_state::js_number;
use crate::preview::server_browser::{
    BrowserCdpSession, BrowserPage, OperationResult, PROVIDER_SEND_TURN_MAX_FILE_BYTES,
    ServerBrowserPageOperations, SharedError, SnapshotRendering,
};
use crate::preview::server_browser_page::page_answer::page_answer;
use crate::preview::server_browser_page::shrink_png::{is_timeout, named_target_timeout};
use crate::preview::server_browser_page::{
    DEFAULT_TIMEOUT_MS, Error, Locator as _, MAX_EVALUATION_BYTES, PointerReporter,
    SCREENSHOT_TIMEOUT_MS, ServerBrowserOperationError, TARGET_COUNT_MS, WAIT_POLL_MS,
    target_point, target_selector,
};

const UNRESPONSIVE_SCRIPT_PROBE_MS: f64 = 1_000.0;
const FRAME_ANSWER_MS: u64 = 1_000;
const RECORDING_ENCODER: &str = include_str!("recording_encoder.js.txt");
/// Lets finite transitions end, so a capture shows where they lead.
const SETTLED: &str = r#"(async () => {
  const paint = () => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
  await paint();
  await Promise.allSettled(document.getAnimations()
    .filter(animation => animation.playState === "running" && animation.effect?.getComputedTiming().iterations !== Infinity)
    .map(animation => animation.finished));
  await paint();
})()"#;
/// Keys cost about a millisecond each, so long text is sent in pieces that stop at the deadline.
const TYPED_PIECE: usize = 64;

pub(super) struct DevToolsPageOperations;

/// Starts an operation, as calling an async function does.
fn begun<T: Send + 'static>(
    work: impl Future<Output = Result<T, SharedError>> + Send + 'static,
) -> BoxFuture<'static, Result<T, SharedError>> {
    let work = tokio::spawn(work);
    async move {
        work.await
            .unwrap_or_else(|error| Err(shared(js_error(error.to_string()))))
    }
    .boxed()
}

fn on_page<T, Work>(
    page: &Arc<dyn BrowserPage>,
    work: impl FnOnce(Arc<Page>) -> Work,
) -> BoxFuture<'static, Result<T, SharedError>>
where
    T: Send + 'static,
    Work: Future<Output = Result<T, SharedError>> + Send + 'static,
{
    match Page::of(page.as_ref()) {
        Ok(page) => begun(work(page)),
        Err(error) => async move { Err(shared(error)) }.boxed(),
    }
}

/// One deadline across an operation's steps keeps the reply inside the broker's grace; Playwright
/// reads 0 as none.
#[derive(Clone, Copy)]
struct Deadline {
    timeout_ms: u64,
    at: Instant,
}

impl Deadline {
    fn of(input: &Value) -> Self {
        let timeout_ms = input["timeoutMs"].as_f64();
        let timeout_ms = timeout_ms.map_or(DEFAULT_TIMEOUT_MS, |timeout| timeout as u64);
        Self {
            timeout_ms,
            at: Instant::now() + Duration::from_millis(timeout_ms),
        }
    }

    fn remaining(&self) -> u64 {
        let left = self.at.saturating_duration_since(Instant::now());
        u64::try_from(left.as_millis()).unwrap_or(u64::MAX).max(1)
    }
}

fn text<'a>(input: &'a Value, name: &str) -> Option<&'a str> {
    input[name].as_str()
}

fn target_of(
    page: &Arc<Page>,
    locator: Option<&str>,
    selector: Option<&str>,
) -> Result<Option<ElementLocator>, SharedError> {
    let selector = target_selector(page.id, locator, selector).map_err(shared)?;
    Ok(selector.map(|selector| ElementLocator::new(Arc::downgrade(page), &selector)))
}

fn target(page: &Arc<Page>, input: &Value) -> Result<Option<ElementLocator>, SharedError> {
    target_of(page, text(input, "locator"), text(input, "selector"))
}

/// For the operations whose input always names an element.
fn required_target(page: &Arc<Page>, input: &Value) -> Result<ElementLocator, SharedError> {
    target(page, input)?.ok_or_else(|| shared(js_error("The input names no element.")))
}

async fn point_of(
    page: &Page,
    locator: Option<&ElementLocator>,
    input: &Value,
    deadline: Deadline,
) -> Result<(f64, f64), Error> {
    let (x, y) = (input["x"].as_f64(), input["y"].as_f64());
    target_point(page, locator, x, y, move || deadline.remaining()).await
}

/// Ends when a dialog opens too: waiting for the action would block until somebody answers it.
async fn click_target(
    page: &Arc<Page>,
    locator: Option<&ElementLocator>,
    input: &Value,
    deadline: Deadline,
    pointer: PointerReporter,
) -> Result<(f64, f64), Error> {
    let point = point_of(page, locator, input, deadline).await?;
    pointer(point, "click").await;
    let button = match text(input, "button") {
        Some("right") => "right",
        Some("middle") => "middle",
        _ => "left",
    };
    let count = input["clickCount"].as_f64().map_or(1, |count| count as u64);
    let mut dialogs = page.dialogs_opened.subscribe();
    let clicked = match locator {
        Some(locator) => locator.click(button, count, deadline.remaining()),
        None => page.run("mouse.click", 0.0, move |page, _| async move {
            page.mouse_click(point, button, count).await
        }),
    };
    tokio::select! {
        biased;
        clicked = clicked => clicked?,
        _ = dialogs.changed() => {}
    }
    Ok(point)
}

async fn click(page: Arc<Page>, input: Value, pointer: PointerReporter) -> OperationResult {
    let deadline = Deadline::of(&input);
    let locator = target(&page, &input)?;
    let clicked = click_target(&page, locator.as_ref(), &input, deadline, pointer).await;
    match (clicked, locator) {
        (Ok((x, y)), _) => Ok(Some(json!({ "x": js_number(x), "y": js_number(y) }))),
        // Playwright's timeout names neither the target nor why it waited. The count describes the
        // page after the timeout, not what the click did.
        (Err(error), Some(locator)) if is_timeout(&error) => {
            let limit = Duration::from_millis(TARGET_COUNT_MS);
            let count = timeout(limit, locator.count()).await;
            let count = count.ok().and_then(Result::ok);
            let count = count.map(|count| usize::try_from(count).unwrap_or(usize::MAX));
            let selector = text(&input, "locator").or_else(|| text(&input, "selector"));
            Err(shared(named_target_timeout(selector, &error, count)))
        }
        (Err(error), _) => Err(shared(error)),
    }
}

async fn hover(page: Arc<Page>, input: Value, pointer: PointerReporter) -> OperationResult {
    let deadline = Deadline::of(&input);
    let locator = target(&page, &input)?;
    let point = point_of(&page, locator.as_ref(), &input, deadline).await;
    let point = point.map_err(shared)?;
    pointer(point, "move").await;
    let hovered = match locator {
        Some(locator) => locator.hover(deadline.remaining()),
        None => page.run("mouse.move", 0.0, move |page, _| async move {
            page.mouse_move(point, 1).await
        }),
    };
    hovered.await.map_err(shared)?;
    Ok(None)
}

async fn select(page: Arc<Page>, input: Value) -> OperationResult {
    let locator = required_target(&page, &input)?;
    let timeout_ms = Deadline::of(&input).timeout_ms;
    let options = locator.ask("options", Vec::new(), timeout_ms).await;
    let options = options.map_err(shared)?;
    let Some(options) = options.as_array() else {
        return Err(shared(ServerBrowserOperationError::new(
            "PreviewAutomationTargetNotEditableError",
            "This element is not a <select>. Click a custom dropdown, then click its option.",
        )));
    };
    let entries = input["values"].as_array().into_iter().flatten();
    let choices: Vec<Value> = entries
        .filter_map(Value::as_str)
        .map(|entry| {
            if options.iter().any(|option| option["value"] == entry) {
                return json!({ "value": entry });
            }
            let by_label = options
                .iter()
                .position(|option| option["label"] == entry)
                .or_else(|| {
                    options.iter().position(|option| {
                        option["label"]
                            .as_str()
                            .is_some_and(|label| label.trim() == entry.trim())
                    })
                });
            match by_label {
                Some(index) => json!({ "index": index }),
                None => json!({ "valueOrLabel": entry }),
            }
        })
        .collect();
    let selected = locator.select_option(choices, timeout_ms).await;
    Ok(Some(json!({ "selected": selected.map_err(shared)? })))
}

async fn drag(page: Arc<Page>, input: Value, pointer: PointerReporter) -> OperationResult {
    let deadline = Deadline::of(&input);
    let named = |name: &str| {
        let named = target_of(&page, text(&input, name), None)?;
        named.ok_or_else(|| shared(js_error("The input names no element.")))
    };
    let (source, target) = (named("source")?, named("target")?);
    let point = target_point(&*page, Some(&source), None, None, || deadline.remaining()).await;
    pointer(point.map_err(shared)?, "move").await;
    // Chromium delivers a single move before dragstart; steps give the page mousemoves during the drag.
    let dragged = source.drag_to(&target, 5, deadline.remaining());
    if let Ok(Some((left, top, width, height))) = target.bounding_box(deadline.remaining()).await {
        pointer((left + width / 2.0, top + height / 2.0), "move").await;
    }
    dragged.await.map_err(shared)?;
    Ok(None)
}

async fn press_keys(page: &Arc<Page>, keys: String) -> Result<(), SharedError> {
    let mut dialogs = page.dialogs();
    let pressed = page.run("keyboard.press", 0.0, move |page, _| async move {
        page.press_keys(&keys).await
    });
    tokio::select! {
        biased;
        result = pressed => result.map_err(shared),
        _ = dialogs.changed() => Err(page.dialog_error()),
    }
}

fn is_line_break(character: char) -> bool {
    matches!(character, '\r' | '\n')
}

/// Text in the pieces it is typed in, with whether each is line breaks.
pub(super) fn typed_pieces(text: &str) -> Vec<(bool, String)> {
    let characters: Vec<char> = text.chars().collect();
    characters
        .chunk_by(|a, b| is_line_break(*a) == is_line_break(*b))
        .flat_map(|run| {
            let breaks = run.first().is_some_and(|first| is_line_break(*first));
            let size = if breaks { run.len() } else { TYPED_PIECE };
            run.chunks(size)
                .map(move |piece| (breaks, piece.iter().collect()))
        })
        .collect()
}

/// Keys reach pages that build their value from keydown. Line breaks stay text: Enter would submit
/// the form.
async fn type_keys(page: &Arc<Page>, text: &str, deadline: Deadline) -> Result<(), SharedError> {
    let length = text.encode_utf16().count();
    let mut typed = 0;
    for (breaks, piece) in typed_pieces(text) {
        if Instant::now() >= deadline.at {
            let reason = format!(
                "Typing stopped after {typed} of {length} characters, which the field now holds. Type the rest in another call or raise timeoutMs."
            );
            return Err(shared(ServerBrowserOperationError::with_detail(
                "PreviewAutomationTimeoutError",
                &reason,
                Some(json!({ "timeoutMs": deadline.timeout_ms, "reason": reason })),
            )));
        }
        typed += piece.encode_utf16().count();
        let sent = if breaks {
            page.run("keyboard.insertText", 0.0, move |page, _| async move {
                page.insert_text(&piece).await
            })
        } else {
            page.run("keyboard.type", 0.0, move |page, _| async move {
                page.type_keys(&piece).await
            })
        };
        sent.await.map_err(shared)?;
    }
    Ok(())
}

async fn type_text(page: Arc<Page>, input: Value) -> OperationResult {
    let deadline = Deadline::of(&input);
    let locator = target(&page, &input)?;
    let words = text(&input, "text").unwrap_or_default();
    let clear = input["clear"] == true;
    // Playwright's own timeout covers finding the element, not a page that stops answering.
    let answer = |answer: BoxFuture<'static, Result<Value, Error>>, limit: u64| async move {
        let answer = page_answer(async move { Ok(answer.await) }, limit).await;
        answer.map_err(shared)?.map_err(shared)
    };
    if let Some(locator) = locator.as_ref().filter(|_| clear) {
        // Pickers and sliders take a value such as 2026-01-31 only from fill, and some reject an
        // empty one.
        let limit = deadline.remaining();
        let is_picker = answer(locator.ask("isPicker", Vec::new(), limit), limit).await?;
        if is_picker == true {
            let filled = locator.fill(words, deadline.remaining()).await;
            return filled.map(|()| None).map_err(shared);
        }
        // fill follows a label to its control and leaves that control focused for the keys.
        let emptied = locator.fill("", deadline.remaining()).await;
        emptied.map_err(shared)?;
        type_keys(&page, words, deadline).await?;
        return Ok(None);
    }
    let limit = deadline.remaining();
    let focused = match &locator {
        // A `*:focus` locator needs the utility world, which some desktop tabs never get.
        None => {
            let focused = BrowserPage::evaluate(&*page, FOCUS_TEXT_TARGET, Some(Value::Null));
            answer(focused, limit).await?
        }
        Some(locator) => {
            let focused = locator.ask("focusText", Vec::new(), limit).await;
            focused.map_err(shared)?
        }
    };
    if focused != true {
        return Err(shared(ServerBrowserOperationError::new(
            "PreviewAutomationTargetNotEditableError",
            "The target is not an enabled text field, so no text was typed.",
        )));
    }
    if clear {
        press_keys(&page, "ControlOrMeta+A".to_owned()).await?;
        press_keys(&page, "Delete".to_owned()).await?;
    }
    type_keys(&page, words, deadline).await?;
    Ok(None)
}

async fn set_input_files(page: Arc<Page>, input: Value) -> Result<bool, SharedError> {
    let Some(locator) = target(&page, &input)? else {
        return Ok(false);
    };
    let paths = input["paths"].as_array().into_iter().flatten();
    let paths = paths.filter_map(Value::as_str).map(str::to_owned);
    let timeout_ms = Deadline::of(&input).timeout_ms;
    let set = locator.set_input_files(paths.collect(), timeout_ms).await;
    set.map(|()| true).map_err(shared)
}

async fn press(page: Arc<Page>, input: Value) -> OperationResult {
    let modifiers = input["modifiers"].as_array().into_iter().flatten();
    let keys = modifiers.chain([&input["key"]]).filter_map(Value::as_str);
    let keys: Vec<&str> = keys.collect();
    press_keys(&page, keys.join("+")).await?;
    Ok(None)
}

async fn scroll(page: Arc<Page>, input: Value) -> OperationResult {
    let delta = |name: &str| input[name].as_f64().unwrap_or_default();
    let (x, y) = (delta("deltaX"), delta("deltaY"));
    let scrolled = match target(&page, &input)? {
        None => BrowserPage::evaluate(&*page, &format!("scrollBy({x}, {y})"), None),
        Some(locator) => {
            let timeout_ms = page.timeout_ms() as u64;
            locator.ask("scrollBy", vec![value(x), value(y)], timeout_ms)
        }
    };
    scrolled.await.map_err(shared)?;
    Ok(None)
}

/// Chromium can return handles for thrown objects even with returnByValue; release both the
/// result and exception handles as soon as a reply arrives.
async fn release_evaluation_objects(cdp: &Arc<dyn BrowserCdpSession>, answer: &Value) {
    let result = answer["result"]["objectId"].as_str();
    let exception = answer["exceptionDetails"]["exception"]["objectId"].as_str();
    for object_id in [result, exception].into_iter().flatten() {
        let _ = cdp
            .send("Runtime.releaseObject", json!({ "objectId": object_id }))
            .await;
    }
}

/// Not awaited: a renderer blocked on something other than script may never acknowledge it.
fn terminate(cdp: Arc<dyn BrowserCdpSession>) {
    tokio::spawn(async move { cdp.send("Runtime.terminateExecution", json!({})).await });
}

/// Terminates expired page scripts so a hung expression cannot block the tab's control queue.
async fn evaluate(
    page: Arc<Page>,
    cdp: Arc<dyn BrowserCdpSession>,
    input: Value,
    timeout_ms: u64,
) -> OperationResult {
    let expression = text(&input, "expression").unwrap_or_default();
    let mut params = json!({
        "expression": expression,
        "awaitPromise": input["awaitPromise"].as_bool().unwrap_or(true),
        "returnByValue": true,
    });
    let mut dialogs = page.dialogs();
    // The devtools console's replMode allows top-level await but returns a trailing promise
    // unawaited, so it only retries what the page's parser rejected. A parse error has a scriptId
    // but no stack and ran nothing; a browser-internal rejection has neither.
    let timed = async move {
        let evaluate_cdp = Arc::clone(&cdp);
        let evaluation = async {
            let classic = evaluate_cdp
                .send("Runtime.evaluate", params.clone())
                .await?;
            release_evaluation_objects(&evaluate_cdp, &classic).await;
            let failure = &classic["exceptionDetails"];
            let unparsed = failure["exception"]["className"] == "SyntaxError"
                && !failure["scriptId"].is_null()
                && failure["stackTrace"].is_null();
            if !unparsed || !expression.contains("await") {
                return Ok(classic);
            }
            params["replMode"] = true.into();
            let retried = evaluate_cdp.send("Runtime.evaluate", params).await?;
            release_evaluation_objects(&evaluate_cdp, &retried).await;
            Ok(retried)
        };
        let answer = timeout(Duration::from_millis(timeout_ms), evaluation).await;
        let Ok(answer) = answer else {
            // Stops a busy script; an awaited promise is abandoned and settles unread.
            terminate(cdp);
            return Err(shared(ServerBrowserOperationError::new(
                "PreviewAutomationTimeoutError",
                &format!("Evaluation did not finish within {timeout_ms}ms and was stopped."),
            )));
        };
        let answer = answer.map_err(|message: String| shared(js_error(message)))?;
        let failure = &answer["exceptionDetails"];
        if failure.is_object() {
            let description = failure["exception"]["description"].as_str();
            return Err(shared(ServerBrowserOperationError::new(
                "PreviewAutomationExecutionError",
                description.or(failure["text"].as_str()).unwrap_or_default(),
            )));
        }
        let result = &answer["result"];
        let value = result.get("value").unwrap_or(&result["description"]);
        let bytes = value.to_string().len();
        if bytes > MAX_EVALUATION_BYTES {
            return Err(shared(ServerBrowserOperationError::with_detail(
                "PreviewAutomationResultTooLargeError",
                &format!(
                    "Evaluation result is {bytes} bytes; the limit is {MAX_EVALUATION_BYTES}."
                ),
                Some(json!({ "maximumBytes": MAX_EVALUATION_BYTES })),
            )));
        }
        Ok(Some(value.clone()))
    };
    // A dialog ends the wait without stopping the script: its answer still has to be handled.
    tokio::select! {
        biased;
        result = timed => result,
        _ = dialogs.changed() => Err(page.dialog_error()),
    }
}

async fn wait_for(page: Arc<Page>, input: Value) -> OperationResult {
    let timeout_ms = Deadline::of(&input).timeout_ms;
    let locator = target(&page, &input)?;
    let script = text(&input, "text").map(|text| {
        let text = Value::from(text);
        format!("(document.body?.innerText ?? \"\").includes({text})")
    });
    let wanted_url = text(&input, "urlIncludes");
    let has_element = || async {
        match &locator {
            Some(locator) => locator.count().await.map(|count| count > 0),
            None => Ok(true),
        }
    };
    // A navigation can destroy the context mid-check; that counts as not yet.
    let has_text = || async {
        match &script {
            Some(script) => {
                let found = BrowserPage::evaluate(&*page, script, None).await;
                found.is_ok_and(|found| found == true)
            }
            None => true,
        }
    };
    let holding = async {
        loop {
            let (has_element, has_text) = tokio::join!(has_element(), has_text());
            let has_url = wanted_url.is_none_or(|wanted| page.url().contains(wanted));
            if has_element? && has_text && has_url {
                return Ok(());
            }
            sleep(Duration::from_millis(WAIT_POLL_MS)).await;
        }
    };
    // The checks take no timeout; a stalled one would hold the tab's control queue.
    match timeout(Duration::from_millis(timeout_ms), holding).await {
        Ok(held) => held.map(|()| None).map_err(|error: Error| shared(error)),
        Err(_) => Err(shared(ServerBrowserOperationError::new(
            "PreviewAutomationTimeoutError",
            &format!("Waited {timeout_ms}ms without every condition holding."),
        ))),
    }
}

/// A same-site navigation reuses the renderer, so it never commits while a page script holds it.
/// Chrome does not deliver a terminate once a navigation is pending.
async fn stop_unresponsive_script(cdp: Arc<dyn BrowserCdpSession>, budget_ms: f64) {
    let limit = budget_ms.clamp(0.0, UNRESPONSIVE_SCRIPT_PROBE_MS);
    let probe = cdp.send("Runtime.evaluate", json!({ "expression": "0" }));
    let answered = timeout(Duration::from_secs_f64(limit / 1000.0), probe).await;
    if answered.is_err() {
        terminate(cdp);
    }
}

/// `captureViewport`: base64 data; PNG without a JPEG quality. Never pass a clip scale: Chromium
/// mirrors the top-left of the page into a `backdrop-filter` in any capture it shrinks.
pub(super) async fn capture_viewport(
    cdp: &dyn BrowserCdpSession,
    quality: Option<u32>,
) -> Result<String, SharedError> {
    let params = match quality {
        Some(quality) => json!({ "format": "jpeg", "quality": quality }),
        None => json!({ "format": "png" }),
    };
    let capture = cdp.send("Page.captureScreenshot", params);
    // Hidden native guests can leave captures pending forever. This deadline also releases a
    // viewer's still-capture lock, which an agent snapshot may be waiting for.
    let captured = timeout(Duration::from_millis(SCREENSHOT_TIMEOUT_MS), capture).await;
    let Ok(captured) = captured else {
        return Err(shared(ServerBrowserOperationError::new(
            "PreviewAutomationExecutionError",
            "The browser is not producing screenshot frames. For a desktop tab, show or restore the Ortres window and try again.",
        )));
    };
    let captured = captured.map_err(|message| shared(js_error(message)))?;
    Ok(captured["data"].as_str().unwrap_or_default().to_owned())
}

impl ServerBrowserPageOperations for DevToolsPageOperations {
    fn click(
        &self,
        page: Arc<dyn BrowserPage>,
        input: Value,
        pointer: PointerReporter,
    ) -> BoxFuture<'static, OperationResult> {
        on_page(&page, |page| click(page, input, pointer))
    }

    fn hover(
        &self,
        page: Arc<dyn BrowserPage>,
        input: Value,
        pointer: PointerReporter,
    ) -> BoxFuture<'static, OperationResult> {
        on_page(&page, |page| hover(page, input, pointer))
    }

    fn select(
        &self,
        page: Arc<dyn BrowserPage>,
        input: Value,
    ) -> BoxFuture<'static, OperationResult> {
        on_page(&page, |page| select(page, input))
    }

    fn drag(
        &self,
        page: Arc<dyn BrowserPage>,
        input: Value,
        pointer: PointerReporter,
    ) -> BoxFuture<'static, OperationResult> {
        on_page(&page, |page| drag(page, input, pointer))
    }

    fn set_input_files(
        &self,
        page: Arc<dyn BrowserPage>,
        input: Value,
    ) -> BoxFuture<'static, Result<bool, SharedError>> {
        on_page(&page, |page| set_input_files(page, input))
    }

    fn type_text(
        &self,
        page: Arc<dyn BrowserPage>,
        input: Value,
    ) -> BoxFuture<'static, OperationResult> {
        on_page(&page, |page| type_text(page, input))
    }

    fn press(
        &self,
        page: Arc<dyn BrowserPage>,
        input: Value,
    ) -> BoxFuture<'static, OperationResult> {
        on_page(&page, |page| press(page, input))
    }

    fn scroll(
        &self,
        page: Arc<dyn BrowserPage>,
        input: Value,
    ) -> BoxFuture<'static, OperationResult> {
        on_page(&page, |page| scroll(page, input))
    }

    fn evaluate(
        &self,
        page: Arc<dyn BrowserPage>,
        cdp: Arc<dyn BrowserCdpSession>,
        input: Value,
        timeout_ms: u64,
    ) -> BoxFuture<'static, OperationResult> {
        on_page(&page, move |page| evaluate(page, cdp, input, timeout_ms))
    }

    fn wait_for(
        &self,
        page: Arc<dyn BrowserPage>,
        input: Value,
    ) -> BoxFuture<'static, OperationResult> {
        on_page(&page, |page| wait_for(page, input))
    }

    fn snapshot(
        &self,
        rendering: SnapshotRendering,
    ) -> BoxFuture<'static, Result<Value, SharedError>> {
        let page = Arc::clone(&rendering.page);
        on_page(&page, |page| snapshot::run(page, rendering, false))
    }

    fn snapshot_metadata(
        &self,
        rendering: SnapshotRendering,
    ) -> BoxFuture<'static, Result<Value, SharedError>> {
        let page = Arc::clone(&rendering.page);
        on_page(&page, |page| snapshot::run(page, rendering, true))
    }

    fn stop_unresponsive_script(
        &self,
        cdp: Arc<dyn BrowserCdpSession>,
        budget_ms: Option<f64>,
    ) -> BoxFuture<'static, Result<(), SharedError>> {
        begun(async move {
            stop_unresponsive_script(cdp, budget_ms.unwrap_or(f64::INFINITY)).await;
            Ok(())
        })
    }

    fn capture_viewport(
        &self,
        cdp: Arc<dyn BrowserCdpSession>,
        quality: u32,
    ) -> BoxFuture<'static, Result<String, SharedError>> {
        begun(async move { capture_viewport(cdp.as_ref(), Some(quality)).await })
    }

    fn capture_final_recording_frame(
        &self,
        cdp: Arc<dyn BrowserCdpSession>,
        quality: u32,
    ) -> BoxFuture<'static, Result<Option<String>, SharedError>> {
        begun(async move {
            let captured = async {
                let settled = json!({ "expression": SETTLED, "awaitPromise": true });
                cdp.send("Runtime.evaluate", settled).await.ok()?;
                capture_viewport(cdp.as_ref(), Some(quality)).await.ok()
            };
            let captured = timeout(Duration::from_millis(FRAME_ANSWER_MS), captured).await;
            Ok(captured.ok().flatten())
        })
    }

    fn recording_encoder_script(&self, frame_rate: u32) -> String {
        RECORDING_ENCODER
            .replace("@FRAME_RATE@", &frame_rate.to_string())
            .replace(
                "@MAX_BYTES@",
                &PROVIDER_SEND_TURN_MAX_FILE_BYTES.to_string(),
            )
    }
}
