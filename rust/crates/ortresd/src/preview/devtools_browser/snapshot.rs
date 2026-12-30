//! `snapshot` and `snapshotMetadata`: the page's text, accessibility tree and picture, with the
//! values of its password fields hidden.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::Ordering;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use futures::FutureExt as _;
use futures::future::{BoxFuture, join_all, try_join_all};
use ortres_provider::acp_content::utf16_prefix;
use regex::{Captures, Regex};
use serde_json::{Value, json};
use tokio::sync::OnceCell;
use tokio::time::{Instant, timeout, timeout_at};

use super::connection::{CallError, Session};
use super::frames::FrameHandle;
use super::locator::{ElementLocator, place_of};
use super::operations::capture_viewport;
use super::page::Page;
use super::progress::pause;
use super::script::{Failure, Scope, value};
use super::{js_error, lock, shared};
use crate::preview::server_browser::{
    BrowserCdpSession, BrowserPage, RenderScale, SharedError, SnapshotRendering,
};
use crate::preview::server_browser_page::shrink_png::{
    CdpCallResult, CdpSession, VALUE_TOO_LONG, dotted_pattern, frame_unanswered, is_timeout,
    jpeg_size, mask_tree, png_size, scaled_size, shrink_png,
};
use crate::preview::server_browser_page::{
    DOTTED_SCRIPT, Error, FRAME_ANSWER_MS, MAX_SCREENSHOT_WIDTH, MAX_VISIBLE_TEXT_LENGTH,
    Page as _, SNAPSHOT_SCRIPT, SNAPSHOT_TIMEOUT_MS, SnapshotStages, begin_refs, page_changed,
    snapshot_timed_out, store_refs, without_data_payload, without_tree_data_payloads,
};

/// Before each try at a frame's tree.
const TREE_WAITS: [u64; 5] = [0, 1_000, 2_000, 4_000, 8_000];

/// An iframe of the tree with something in it.
static FILLED_IFRAME: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?m)^\s*- iframe (?:\[active\] )?\[ref=(\S+?)\].*:$").ok());
static NATIVE_REF: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"\[ref=((?:f\d+)?e\d+)\]").ok());

/// What a snapshot is waiting for, which its timeout names.
#[derive(Clone, Default)]
struct Stages(Arc<Mutex<SnapshotStages>>);

impl Stages {
    async fn track<T>(
        &self,
        stage: &str,
        work: impl Future<Output = Result<T, SharedError>>,
    ) -> Result<T, SharedError> {
        *lock(&self.0).running.entry(stage.to_owned()).or_default() += 1;
        let done = work.await;
        let mut stages = lock(&self.0);
        match &done {
            Ok(_) => {
                stages.timed_out.shift_remove(stage);
            }
            // The stage has stopped, but it is still the cause.
            Err(cause) if has_timed_out(cause) => {
                stages.timed_out.insert(stage.to_owned());
            }
            Err(_) => {}
        }
        if let Some(count) = stages.running.get_mut(stage) {
            *count -= 1;
            if *count == 0 {
                stages.running.shift_remove(stage);
            }
        }
        done
    }

    fn timed_out(&self) -> SharedError {
        shared(snapshot_timed_out(Some(&lock(&self.0))))
    }
}

fn has_timed_out(cause: &SharedError) -> bool {
    cause.downcast_ref::<Error>().is_some_and(is_timeout)
}

/// The frames of one session, whose hidden values are read together.
struct Reader {
    session: Arc<Session>,
    /// Frame handles' ids.
    frames: Vec<usize>,
    contexts: OnceCell<Vec<i64>>,
}

impl Reader {
    async fn open(&self) -> Result<Vec<i64>, CallError> {
        fn ids(tree: &Value, found: &mut Vec<String>) {
            found.extend(tree["frame"]["id"].as_str().map(str::to_owned));
            for child in tree["childFrames"].as_array().into_iter().flatten() {
                ids(child, found);
            }
        }
        let answer = self.session.call("Page.getFrameTree", json!({})).await?;
        let mut frames = Vec::new();
        ids(&answer["frameTree"], &mut frames);
        // A frame the page knows but this session doesn't would go unread.
        if frames.len() != self.frames.len() {
            return Err(CallError::Closed);
        }
        // An isolated world, as the page can fake what its own scripts see.
        let worlds = frames.into_iter().map(|frame| {
            let params = json!({ "frameId": frame, "worldName": "t3-preview" });
            self.session.call("Page.createIsolatedWorld", params)
        });
        let worlds = try_join_all(worlds).await?.into_iter();
        let ids = worlds.map(|world| world["executionContextId"].as_i64());
        ids.collect::<Option<_>>().ok_or(CallError::Closed)
    }

    /// Any failure means that the frames changed.
    async fn read(&self) -> Result<Vec<String>, CallError> {
        let contexts = self.contexts.get_or_try_init(|| self.open()).await?;
        let answers = contexts.iter().map(|context| {
            let params = json!({
                "contextId": context,
                "expression": DOTTED_SCRIPT,
                "returnByValue": true,
            });
            self.session.call("Runtime.evaluate", params)
        });
        let mut values = Vec::new();
        for answer in try_join_all(answers).await? {
            let read = answer["result"]["value"].as_array();
            let read = read.filter(|_| answer["exceptionDetails"].is_null());
            let read = read.ok_or(CallError::Closed)?.iter();
            values.extend(read.filter_map(Value::as_str).map(str::to_owned));
        }
        Ok(values)
    }
}

struct Readers {
    /// Every frame of the page when they were opened.
    frames: Vec<usize>,
    main: Reader,
    others: Vec<Reader>,
}

impl Readers {
    fn new(page: &Page) -> Self {
        let state = lock(&page.state);
        let frames = state.ordered_frames();
        let reader = |owner: &str, session: &Arc<Session>| Reader {
            session: Arc::clone(session),
            frames: frames
                .iter()
                .filter(|frame| state.owner_of(&frame.cdp_id).as_deref() == Some(owner))
                .map(|frame| frame.id)
                .collect(),
            contexts: OnceCell::new(),
        };
        let others = frames.iter().filter(|frame| frame.cdp_id != state.main);
        let others = others.filter_map(|frame| {
            let own = state.sessions.get(&frame.cdp_id)?;
            Some(reader(&frame.cdp_id, &own.session))
        });
        Self {
            main: reader(&state.main, &page.session),
            others: others.collect(),
            frames: frames.iter().map(|frame| frame.id).collect(),
        }
    }

    fn all(&self) -> impl Iterator<Item = &Reader> {
        std::iter::once(&self.main).chain(&self.others)
    }

    /// The hidden values by reader. `None` is a frame that gave no answer; one that gave none in
    /// `before` is not asked again.
    async fn read(
        &self,
        page: &Page,
        before: Option<&[Option<Vec<String>>]>,
    ) -> Result<Vec<Option<Vec<String>>>, SharedError> {
        let now = lock(&page.state).ordered_frames();
        if !now
            .iter()
            .map(|frame| frame.id)
            .eq(self.frames.iter().copied())
        {
            return Err(shared(page_changed()));
        }
        let main = async { self.main.read().await.map_err(|_| shared(page_changed())) };
        let asked = self.others.iter().enumerate().map(|(index, reader)| {
            let skipped = before.is_some_and(|before| matches!(before.get(index + 1), Some(None)));
            async move {
                if skipped {
                    return None;
                }
                let answer = timeout(Duration::from_millis(FRAME_ANSWER_MS), reader.read()).await;
                answer.ok().and_then(Result::ok)
            }
        });
        let asked: Vec<_> = asked.collect();
        let others = async { Ok(join_all(asked).await) };
        let (main, others) = tokio::try_join!(main, others)?;
        let mut values = vec![Some(main)];
        values.extend(others);
        Ok(values)
    }
}

/// `ariaSnapshotJSONForFrame`: the tree of the element `selector` finds, with those of its iframes
/// in place.
fn tree_of<'a>(
    page: &'a Page,
    start: Arc<FrameHandle>,
    selector: String,
) -> BoxFuture<'a, Result<(Scope, Vec<Value>), Error>> {
    async move {
        let mut tried = 0;
        let (scope, mut snapshot) = loop {
            pause(TREE_WAITS[tried.min(TREE_WAITS.len() - 1)]).await;
            tried += 1;
            let read = async {
                let root = if selector.is_empty() {
                    "body,frameset"
                } else {
                    selector.as_str()
                };
                let Some(place) = place_of(page, &start, root, false).await? else {
                    return Ok(None);
                };
                let snapshot = place.scope.ask("snapshot", vec![value(place.part)]).await?;
                Ok((!snapshot.is_null()).then_some((place.scope, snapshot)))
            };
            match read.await {
                Ok(Some(found)) => break found,
                // The page's own document may not have a body yet.
                Ok(None) if selector.is_empty() => {}
                Ok(None) => {
                    return Err(js_error(format!(
                        "Selector \"{selector}\" does not match any element"
                    )));
                }
                Err(Failure::Fatal(error)) => return Err(error),
                Err(Failure::Lost(error)) => {
                    if page.is_gone() || lock(&page.state).frame(&start).is_none() {
                        return Err(error);
                    }
                }
            }
        };
        let depths = &snapshot["iframeDepths"];
        let refs = snapshot["iframeRefs"].as_array().into_iter().flatten();
        let refs = refs.filter_map(Value::as_str);
        let refs: Vec<String> = refs
            .filter(|frame| depths.get(frame).is_some())
            .map(str::to_owned)
            .collect();
        let children = refs.iter().map(|frame| {
            let selector =
                format!("aria-ref={frame} >> internal:control=enter-frame >> body,frameset");
            tree_of(page, Arc::clone(&scope.frame), selector)
        });
        let children = join_all(children).await.into_iter();
        // A frame that cannot be read stays empty.
        let children = children.map(|child| child.map(|(_, nodes)| nodes).unwrap_or_default());
        let mut children: HashMap<String, Vec<Value>> = refs.into_iter().zip(children).collect();
        let mut nodes = match snapshot["json"].take() {
            Value::Array(nodes) => nodes,
            _ => Vec::new(),
        };
        for node in &mut nodes {
            fill_iframes(node, &mut children);
        }
        Ok((scope, nodes))
    }
    .boxed()
}

/// `mergeIframeChildren`.
pub(super) fn fill_iframes(node: &mut Value, trees: &mut HashMap<String, Vec<Value>>) {
    if !node.is_object() {
        return;
    }
    if node["role"] == "iframe"
        && let Some(frame) = node["ref"].as_str()
    {
        if let Some(tree) = trees.remove(frame).filter(|tree| !tree.is_empty()) {
            node["children"] = Value::Array(tree);
        }
        return;
    }
    let children = node.get_mut("children").and_then(Value::as_array_mut);
    for child in children.into_iter().flatten() {
        fill_iframes(child, trees);
    }
}

/// `page.ariaSnapshot({ mode: "ai", boxes: true, timeout })`.
fn aria_snapshot(page: &Arc<Page>, timeout_ms: u64) -> BoxFuture<'static, Result<String, Error>> {
    page.run(
        "page.ariaSnapshot",
        timeout_ms as f64,
        |page, _| async move {
            let main = page.main_frame_handle();
            let (scope, nodes) = tree_of(&page, main, String::new()).await?;
            let rendered = scope.ask("render", vec![value(nodes)]).await?;
            Ok(rendered.as_str().unwrap_or_default().to_owned())
        },
    )
}

async fn send(
    cdp: &dyn BrowserCdpSession,
    method: &str,
    params: Value,
) -> Result<Value, SharedError> {
    let answer = cdp.send(method, params).await;
    answer.map_err(|message| shared(js_error(message)))
}

/// The scale a page renders at and its viewport in device-independent pixels.
async fn rendering_of(
    page: &Page,
    rendering: &SnapshotRendering,
) -> Result<(f64, f64), SharedError> {
    if let RenderScale::Fixed(scale) = rendering.render_scale {
        let (width, _) = page.viewport_size().unwrap_or((1280.0, 800.0));
        return Ok((scale, width));
    }
    // The display ratio a desktop page reports includes its page zoom, and its sizes are CSS
    // pixels. Page script can reassign both in its own world.
    let cdp = rendering.cdp.as_ref();
    let tree = send(cdp, "Page.getFrameTree", json!({})).await?;
    let params = json!({
        "frameId": tree["frameTree"]["frame"]["id"],
        "worldName": "t3-preview-metrics",
    });
    let world = send(cdp, "Page.createIsolatedWorld", params).await?;
    let zoom_of = |metrics: &Value| metrics["cssVisualViewport"]["zoom"].as_f64().unwrap_or(1.0);
    let mut zoom = zoom_of(&send(cdp, "Page.getLayoutMetrics", json!({})).await?);
    // Desktop zoom applies asynchronously; reading it before and after rejects a torn read.
    for _ in 0..3 {
        let params = json!({
            "expression": "({ ratio: devicePixelRatio, width: innerWidth })",
            "contextId": world["executionContextId"],
            "returnByValue": true,
        });
        let read = send(cdp, "Runtime.evaluate", params).await?;
        let after = zoom_of(&send(cdp, "Page.getLayoutMetrics", json!({})).await?);
        if after == zoom {
            let number = |name: &str| {
                let number = read["result"]["value"][name].as_f64();
                number.ok_or_else(|| shared(page_changed()))
            };
            return Ok((number("ratio")? / zoom, (number("width")? * zoom).round()));
        }
        zoom = after;
    }
    Err(shared(js_error(
        "The page's zoom kept changing while the snapshot read its size. Try the snapshot again.",
    )))
}

/// The session as `shrink_png` takes it.
struct Shrinking(Arc<dyn BrowserCdpSession>);

impl CdpSession for Shrinking {
    fn get_frame_tree<'a>(
        &'a self,
    ) -> Pin<Box<dyn Future<Output = Result<String, Error>> + Send + 'a>> {
        async move {
            let tree = self.0.send("Page.getFrameTree", json!({})).await;
            tree.map(|tree| tree.to_string()).map_err(js_error)
        }
        .boxed()
    }

    fn create_isolated_world<'a>(
        &'a self,
        frame_id: &'a str,
        world_name: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<i64, Error>> + Send + 'a>> {
        async move {
            let params = json!({ "frameId": frame_id, "worldName": world_name });
            let world = self.0.send("Page.createIsolatedWorld", params).await;
            let world = world.map_err(js_error)?;
            Ok(world["executionContextId"].as_i64().unwrap_or_default())
        }
        .boxed()
    }

    fn call_function_on<'a>(
        &'a self,
        function_declaration: &'a str,
        execution_context_id: i64,
        args: Vec<Value>,
    ) -> Pin<Box<dyn Future<Output = Result<CdpCallResult, Error>> + Send + 'a>> {
        async move {
            let params = json!({
                "functionDeclaration": function_declaration,
                "executionContextId": execution_context_id,
                "arguments": args.into_iter().map(value).collect::<Vec<_>>(),
                "awaitPromise": true,
                "returnByValue": true,
            });
            let answer = self.0.send("Runtime.callFunctionOn", params).await;
            let mut answer = answer.map_err(js_error)?;
            Ok(CdpCallResult {
                exception_details: !answer["exceptionDetails"].is_null(),
                value: Some(answer["result"]["value"].take()),
            })
        }
        .boxed()
    }
}

struct Screenshot {
    data: String,
    /// The picture before it was shrunk, when the caller wants it.
    full: Option<String>,
}

async fn screenshot(
    cdp: Arc<dyn BrowserCdpSession>,
    scale: f64,
    metadata_only: bool,
    wants_full: bool,
) -> Result<Screenshot, SharedError> {
    // A cheap real frame still sizes the screenshot; computing it from metrics drifted from the PNG.
    let quality = metadata_only.then_some(10);
    let data = capture_viewport(cdp.as_ref(), quality).await?;
    if metadata_only || scale >= 1.0 {
        return Ok(Screenshot { data, full: None });
    }
    let shrunk = shrink_png(&Shrinking(cdp), &data, scale).await;
    Ok(Screenshot {
        data: shrunk.map_err(shared)?,
        full: wants_full.then_some(data),
    })
}

fn picture(data: String) -> Value {
    let (width, height) = png_size(&data);
    json!({ "data": data, "width": width, "height": height })
}

async fn capture(
    page: &Arc<Page>,
    rendering: &SnapshotRendering,
    deadline: Instant,
    stages: &Stages,
    metadata_only: bool,
) -> Result<Value, SharedError> {
    let measured = stages.track("metrics", rendering_of(page, rendering));
    let (render_scale, width) = measured.await?;
    // A late metrics reply must not begin a capture after viewers have resumed.
    if Instant::now() >= deadline {
        return Err(shared(snapshot_timed_out(None)));
    }
    let scale = (f64::from(MAX_SCREENSHOT_WIDTH) / (width * render_scale)).min(1.0);
    let generation = begin_refs(&**page);
    let readers = Readers::new(page);
    let before = stages.track("frames", readers.read(page, None)).await?;
    // Goes on after a capture that failed, which a retry's stages then count.
    let page_and_screenshot = {
        let (stages, page, cdp) = (stages.clone(), Arc::clone(page), Arc::clone(&rendering.cdp));
        let wants_full = rendering.full_screenshot == Some(true);
        tokio::spawn(async move {
            let state = async {
                let state = BrowserPage::evaluate(&*page, SNAPSHOT_SCRIPT, None).await;
                state.map_err(shared)
            };
            let taken = screenshot(cdp, scale, metadata_only, wants_full);
            tokio::try_join!(
                stages.track("page state", state),
                stages.track("screenshot", taken)
            )
        })
    };
    // Reading the values before and after the tree detects changes. Leaves time for the second
    // read; a frame that never loads holds the tree until then.
    let left = deadline.saturating_duration_since(Instant::now());
    let left = u64::try_from(left.as_millis()).unwrap_or(u64::MAX);
    let tree = aria_snapshot(page, left.saturating_sub(2_000).max(1));
    let tree = async { tree.await.map_err(shared) };
    let tree = stages.track("accessibility tree", tree).await?;
    let after = readers.read(page, Some(&before));
    let after = stages.track("frames", after).await?;
    // A value that changed meanwhile may be in the tree under neither reading.
    let mut pairs = after.iter().zip(&before);
    if pairs.any(|(after, before)| after.is_some() && after != before) {
        return Err(shared(page_changed()));
    }
    let values: Vec<String> = after.iter().flatten().flatten().cloned().collect();
    let dotted = dotted_pattern(&values).map_err(shared)?;
    // Unread frames can expose values only if their content appears in the tree.
    let unread: HashSet<usize> = readers
        .all()
        .zip(&after)
        .filter(|(_, values)| values.is_none())
        .flat_map(|(reader, _)| reader.frames.iter().copied())
        .collect();
    if !unread.is_empty() {
        let pattern = FILLED_IFRAME.as_ref();
        let filled = pattern
            .into_iter()
            .flat_map(|each| each.captures_iter(&tree));
        let filled: Vec<String> = filled.map(|found| found[1].to_owned()).collect();
        for iframe in filled {
            let selector = format!("aria-ref={iframe}");
            let locator = ElementLocator::new(Arc::downgrade(page), &selector);
            let frame = async { locator.content_frame(2_000).await.map_err(shared) };
            let frame = stages.track("frames", frame).await?;
            if frame.is_some_and(|frame| unread.contains(&frame)) {
                return Err(shared(frame_unanswered()));
            }
        }
    }
    let taken = page_and_screenshot.await;
    let taken = taken.map_err(|error| shared(js_error(error.to_string())))?;
    let (mut snapshot, Screenshot { data, full }) = taken?;
    // Redacted before the cut, so a payload crossing it can't leave its start showing, and before
    // masking, which could hide the `data:` scheme behind a password value's dots.
    let tree = without_tree_data_payloads(&tree);
    let tree = dotted
        .as_ref()
        .map_or_else(|| tree.clone(), |dotted| mask_tree(&tree, dotted));
    let mut refs = HashMap::new();
    let tree = utf16_prefix(&tree, MAX_VISIBLE_TEXT_LENGTH);
    let tree = NATIVE_REF.as_ref().map(|pattern| {
        pattern.replace_all(tree, |found: &Captures<'_>| {
            let native = &found[1];
            let own = format!("t3-{generation}-{native}");
            let line = format!("[ref={own}]");
            refs.insert(own, native.to_owned());
            line
        })
    });
    let tree = tree.map(|tree| tree.into_owned()).unwrap_or_default();
    if !store_refs(page.id, &generation, refs) {
        return Err(shared(page_changed()));
    }
    // Masked before the cut, so a value crossing it cannot leak its start.
    let text = snapshot["visibleText"].as_str().unwrap_or_default();
    let text = dotted
        .as_ref()
        .map_or_else(|| text.to_owned(), |dotted| dotted.mask(text));
    let url = snapshot["url"].as_str().unwrap_or_default();
    let url = without_data_payload(url);
    let diagnostics = (rendering.diagnostics)();
    snapshot["url"] = url.into();
    snapshot["visibleText"] = utf16_prefix(&text, MAX_VISIBLE_TEXT_LENGTH).into();
    snapshot["accessibilityTree"] = tree.into();
    snapshot["consoleEntries"] = diagnostics.console_entries.into();
    snapshot["networkEntries"] = diagnostics.network_entries.into();
    snapshot["actionTimeline"] = diagnostics.action_timeline.into();
    snapshot["screenshot"] = if metadata_only {
        // The size the PNG would have been shrunk to.
        let size = jpeg_size(&data).map_err(shared)?;
        let (width, height) = scaled_size(size, scale);
        json!({ "width": width, "height": height })
    } else {
        let mut picture = picture(data);
        picture["mimeType"] = "image/png".into();
        picture
    };
    if let Some(full) = full {
        snapshot["fullScreenshot"] = picture(full);
    }
    Ok(snapshot)
}

pub(super) async fn run(
    page: Arc<Page>,
    rendering: SnapshotRendering,
    metadata_only: bool,
) -> Result<Value, SharedError> {
    let deadline = Instant::now() + Duration::from_millis(SNAPSHOT_TIMEOUT_MS);
    let stages = Stages::default();
    let turn = page.snapshots.fetch_add(1, Ordering::SeqCst) + 1;
    let captured = async {
        let cause = match capture(&page, &rendering, deadline, &stages, metadata_only).await {
            Ok(snapshot) => return Ok(snapshot),
            Err(cause) => cause,
        };
        // A retry after the next snapshot has begun would revoke its refs.
        if Instant::now() < deadline
            && page.snapshots.load(Ordering::SeqCst) == turn
            && cause.to_string() != VALUE_TOO_LONG
        {
            return capture(&page, &rendering, deadline, &stages, metadata_only).await;
        }
        Err(cause)
    };
    match timeout_at(deadline, captured).await {
        Ok(Err(cause)) if has_timed_out(&cause) => Err(stages.timed_out()),
        Ok(captured) => captured,
        Err(_) => Err(stages.timed_out()),
    }
}
