//! `Locator`: finds its element anew for every action and waits until it can take it.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Weak};

use futures::FutureExt as _;
use futures::future::BoxFuture;
use serde_json::{Value, json};

use super::connection::CallError;
use super::files::InputFiles;
use super::frames::FrameHandle;
use super::page::Page;
use super::progress::{Progress, backoff, pause};
use super::script::{Failure, Held, NOT_CONNECTED, Scope, value};
use super::{CLOSED, js_error, lock, next_id};
use crate::preview::server_browser::ChooserFiles;
use crate::preview::server_browser_page::{Error, Locator};

/// Left, top, width and height.
pub(super) type Bounds = (f64, f64, f64, f64);

/// `Err` says what the element lacks yet, as Playwright's script does.
type Attempt<T> = Result<Result<T, Value>, Failure>;

const RETRY_WAITS: [u64; 5] = [0, 20, 100, 100, 500];

pub(super) struct ElementLocator {
    page: Weak<Page>,
    selector: String,
}

/// What a selector's last part is looked up in.
pub(super) struct Place {
    pub(super) scope: Scope,
    pub(super) part: Value,
    /// Every frame on the way there is shown.
    frame_visible: bool,
}

enum Acted<T> {
    Done(T),
    /// The page replaced the element.
    NotConnected,
}

#[derive(Clone, Copy)]
enum Pointer {
    Click { button: &'static str, count: u64 },
    Hover,
    Grab,
    Drop { steps: u32 },
}

impl Pointer {
    fn name(self) -> &'static str {
        match self {
            Self::Click { .. } => "click",
            Self::Hover => "hover",
            Self::Grab => "move and down",
            Self::Drop { .. } => "move and up",
        }
    }

    /// The events the page-side script checks the target of.
    fn events(self) -> &'static str {
        match self {
            Self::Click { .. } | Self::Grab => "mouse",
            Self::Hover => "hover",
            Self::Drop { .. } => "drag",
        }
    }

    async fn perform(self, page: &Page, point: (f64, f64)) -> Result<(), Error> {
        match self {
            Self::Click { button, count } => page.mouse_click(point, button, count).await,
            Self::Hover => page.mouse_move(point, 1).await,
            Self::Grab => {
                page.mouse_move(point, 1).await?;
                page.mouse_down().await
            }
            Self::Drop { steps } => {
                page.mouse_move(point, steps).await?;
                page.mouse_up().await
            }
        }
    }
}

/// Watches whether the input reaches its element, until dropped.
struct Interceptor(Held);

impl Drop for Interceptor {
    fn drop(&mut self) {
        self.0.tell("stop");
    }
}

/// `SignalBarrier`: notes the navigations of the main frame that an action asks for.
struct Barrier<'a> {
    page: &'a Page,
    id: usize,
}

impl<'a> Barrier<'a> {
    fn new(page: &'a Page) -> Self {
        let id = next_id();
        lock(&page.state).barriers.insert(id, false);
        Self { page, id }
    }

    async fn passed(&self) {
        // Chrome tells of the navigations an input asked for before it answers this.
        let _ = self.page.session.call("Page.enable", json!({})).await;
        let id = self.id;
        // A page that is gone has nothing left to wait for.
        let _ = self
            .page
            .until(|state| (state.barriers.get(&id) != Some(&true)).then_some(Ok(())))
            .await;
    }
}

impl Drop for Barrier<'_> {
    fn drop(&mut self) {
        lock(&self.page.state).barriers.remove(&self.id);
    }
}

/// The frame number in `f3e12`.
fn frame_of_ref(reference: &str) -> Option<u64> {
    let (frame, element) = reference.strip_prefix('f')?.split_once('e')?;
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    (digits(frame) && digits(element)).then(|| frame.parse().ok())?
}

/// `_jumpToAriaRefFrameIfNeeded`: a ref names the frame it was taken in.
async fn jump(page: &Page, selector: &str, scope: Scope, part: &Value) -> Result<Scope, Failure> {
    let first = &part["parts"][0];
    let reference = first["body"]
        .as_str()
        .filter(|_| first["name"] == "aria-ref");
    let Some(seq) = reference.and_then(frame_of_ref) else {
        return Ok(scope);
    };
    let frame = {
        let state = lock(&page.state);
        let mut frames = state.frames.values();
        let frame = frames.find(|frame| frame.seq == seq);
        frame.map(|frame| Arc::clone(&frame.handle))
    };
    match frame {
        Some(frame) => Scope::of(page, &frame).await,
        None => Err(Failure::Fatal(js_error(format!(
            "Invalid frame in aria-ref selector \"{selector}\""
        )))),
    }
}

/// `_resolveChainedSelector`: enters the frames a selector names. `None` when one is not there.
pub(super) async fn place_of(
    page: &Page,
    start: &Arc<FrameHandle>,
    selector: &str,
    strict: bool,
) -> Result<Option<Place>, Failure> {
    let mut scope = Scope::of(page, start).await?;
    let mut split = scope.ask("split", vec![value(selector)]).await?;
    if let Some(error) = split["error"].as_str() {
        return Err(Failure::Fatal(js_error(error)));
    }
    let Value::Array(mut parts) = split["chunks"].take() else {
        return Ok(None);
    };
    let Some(last) = parts.pop() else {
        return Ok(None);
    };
    let mut frame_visible = true;
    for part in parts {
        scope = jump(page, selector, scope, &part).await?;
        let found = scope.hold("findFrame", vec![value(part), value(strict)]);
        let Ok(element) = found.await? else {
            return Ok(None);
        };
        frame_visible =
            frame_visible && element.ask("isVisible", Vec::new()).await? == Value::Bool(true);
        let Some(frame) = content_frame(page, &element).await? else {
            return Ok(None);
        };
        scope = Scope::of(page, &frame).await?;
    }
    scope = jump(page, selector, scope, &last).await?;
    Ok(Some(Place {
        scope,
        part: last,
        frame_visible,
    }))
}

/// `contentFrame()` of a frame element.
async fn content_frame(page: &Page, element: &Held) -> Result<Option<Arc<FrameHandle>>, Failure> {
    let session = &element.scope.world.session;
    let params = json!({ "objectId": element.id() });
    let described = session.call("DOM.describeNode", params).await?;
    let id = described["node"]["frameId"].as_str().unwrap_or_default();
    let state = lock(&page.state);
    let frame = state.frames.get(id);
    Ok(frame.map(|frame| Arc::clone(&frame.handle)))
}

/// `frameElement()`: the element that shows `frame`.
async fn frame_element(page: &Page, frame: &FrameHandle) -> Result<Held, Failure> {
    let gone = || Failure::Lost(js_error("Frame has been detached."));
    let parent = {
        let state = lock(&page.state);
        let parent = state.frame(frame).and_then(|frame| frame.parent.as_ref());
        let parent = parent.and_then(|parent| state.frames.get(parent));
        parent.map(|parent| Arc::clone(&parent.handle))
    };
    let parent = parent.ok_or_else(gone)?;
    let scope = Scope::of(page, &parent).await?;
    let session = &scope.world.session;
    let params = json!({ "frameId": frame.cdp_id });
    let owner = session.call("DOM.getFrameOwner", params).await?;
    let params = json!({
        "backendNodeId": owner["backendNodeId"],
        "executionContextId": scope.world.context_id,
    });
    let resolved = session.call("DOM.resolveNode", params).await?;
    let id = resolved["object"]["objectId"].as_str().ok_or_else(gone)?;
    Ok(scope.holding(id))
}

/// Where the page shows the frame whose process `frame` runs in.
async fn position_of(page: &Page, frame: &FrameHandle) -> Option<(f64, f64)> {
    let owner = {
        let state = lock(&page.state);
        let owner = state.owner_of(&frame.cdp_id)?;
        if owner == state.main {
            return Some((0.0, 0.0));
        }
        Arc::clone(&state.frames.get(&owner)?.handle)
    };
    let element = frame_element(page, &owner).await.ok()?;
    let (left, top, _, _) = bounds_of(page, &element).await?;
    Some((left, top))
}

/// `boundingBox()`: `None` for an element that takes no space. Boxed, as frames nest.
fn bounds_of<'a>(page: &'a Page, element: &'a Held) -> BoxFuture<'a, Option<Bounds>> {
    async move {
        let session = &element.scope.world.session;
        let params = json!({ "objectId": element.id() });
        let model = session.call("DOM.getBoxModel", params).await.ok()?;
        let quad = numbers(&model["model"]["border"]);
        let of = |axis: usize| quad.iter().skip(axis).step_by(2).copied();
        let least = |axis| of(axis).fold(f64::INFINITY, f64::min);
        let most = |axis| of(axis).fold(f64::NEG_INFINITY, f64::max);
        if quad.len() < 8 {
            return None;
        }
        let (left, top) = position_of(page, &element.scope.frame).await?;
        let (x, y) = (least(0), least(1));
        Some((x + left, y + top, most(0) - x, most(1) - y))
    }
    .boxed()
}

fn numbers(values: &Value) -> Vec<f64> {
    let values = values.as_array().into_iter().flatten();
    values.filter_map(Value::as_f64).collect()
}

/// The middle of the first quad that shows in a viewport of this size.
pub(super) fn middle_of_visible(
    quads: &[Vec<f64>],
    (width, height): (f64, f64),
) -> Option<(f64, f64)> {
    quads.iter().find_map(|quad| {
        let points: Vec<(f64, f64)> = quad
            .as_chunks()
            .0
            .iter()
            .map(|&[x, y]| (x.clamp(0.0, width), y.clamp(0.0, height)))
            .collect();
        let next = points.iter().cycle().skip(1);
        let area: f64 = points
            .iter()
            .zip(next)
            .map(|(a, b)| (a.0 * b.1 - b.0 * a.1) / 2.0)
            .sum();
        if area.abs() <= 0.99 {
            return None;
        }
        let count = points.len() as f64;
        let round = |sum: f64| (sum / count * 100.0).trunc() / 100.0;
        Some((
            round(points.iter().map(|point| point.0).sum()),
            round(points.iter().map(|point| point.1).sum()),
        ))
    })
}

/// `_clickablePoint`.
async fn clickable_point(page: &Page, element: &Held) -> Attempt<(f64, f64)> {
    let not_visible = Ok(Err("error:notvisible".into()));
    let session = &element.scope.world.session;
    let params = json!({ "objectId": element.id() });
    let Ok(answer) = session.call("DOM.getContentQuads", params).await else {
        return not_visible;
    };
    let Some((left, top)) = position_of(page, &element.scope.frame).await else {
        return not_visible;
    };
    let quads: Vec<Vec<f64>> = answer["quads"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|quad| {
            let quad = numbers(quad).into_iter().enumerate();
            quad.map(|(at, number)| number + if at % 2 == 0 { left } else { top })
                .collect()
        })
        .collect();
    if quads.is_empty() {
        return not_visible;
    }
    let main = Scope::of(page, &page.main_frame_handle()).await?;
    let size = main.ask("viewport", Vec::new()).await?;
    let side = |name: &str| size[name].as_f64().unwrap_or_default();
    let point = middle_of_visible(&quads, (side("width"), side("height")));
    Ok(point.ok_or_else(|| "error:notinviewport".into()))
}

/// `scrollIntoViewIfNeeded`, or with `block` a scroll that puts the element there.
async fn scroll(element: &Held, block: Option<&str>) -> Result<Value, Failure> {
    if let Some(block) = block {
        let options = json!({ "block": block, "inline": block });
        return element.answer("scrollTo", vec![value(options)]).await;
    }
    let session = &element.scope.world.session;
    let params = json!({ "objectId": element.id() });
    let scrolled = session.call("DOM.scrollIntoViewIfNeeded", params).await;
    Ok(match scrolled {
        Ok(_) => "done".into(),
        Err(CallError::Protocol { message, .. })
            if message.contains("Node does not have a layout object") =>
        {
            "error:notvisible".into()
        }
        Err(CallError::Protocol { message, .. })
            if message.contains("Node is detached from document") =>
        {
            NOT_CONNECTED.into()
        }
        Err(error) => return Err(error.into()),
    })
}

/// `_checkFrameIsHitTarget`: the point within the element's own frame, `None` when a transform
/// hides where that is. `Err` when something else covers a frame there.
async fn point_in_frame(
    page: &Page,
    element: &Held,
    mut point: (f64, f64),
) -> Attempt<Option<(f64, f64)>> {
    let mut frame = Arc::clone(&element.scope.frame);
    // From the element's frame outwards.
    let mut frames = Vec::new();
    while frame.cdp_id != page.target_id {
        let owner = frame_element(page, &frame).await?;
        let bounds = bounds_of(page, &owner).await;
        let style = owner.answer("iframeStyle", Vec::new()).await?;
        let Some((left, top, _, _)) = bounds.filter(|_| style != NOT_CONNECTED) else {
            return Ok(Err(NOT_CONNECTED.into()));
        };
        if style == "transformed" {
            return Ok(Ok(None));
        }
        let border = |side: &str| style[side].as_f64().unwrap_or_default();
        let within = (
            point.0 - left - border("left"),
            point.1 - top - border("top"),
        );
        frame = Arc::clone(&owner.scope.frame);
        frames.push((owner, within));
    }
    // Each owner is hit at the point as its own document has it.
    let mut hit = point;
    for (owner, within) in frames.iter().rev() {
        let at = json!({ "x": hit.0, "y": hit.1 });
        let target = owner.answer("hit", vec![value(at)]).await?;
        if target != "done" {
            return Ok(Err(target));
        }
        hit = *within;
    }
    point = frames.first().map_or(point, |(_, within)| *within);
    Ok(Ok(Some(point)))
}

/// `_performPointerAction`.
async fn attempt(
    page: &Page,
    progress: &Progress,
    element: &Held,
    action: Pointer,
    retry: usize,
    frame_visible: bool,
) -> Attempt<()> {
    let block = [None, Some("end"), Some("center"), Some("start")][retry % 4];
    if element.scope.frame.cdp_id != page.target_id {
        let _ = scroll(element, block).await;
    }
    let (states, text) = if matches!(action, Pointer::Click { .. }) {
        (
            json!(["visible", "enabled", "stable"]),
            "visible, enabled and stable",
        )
    } else {
        (json!(["visible", "stable"]), "visible and stable")
    };
    progress.log(format!("  waiting for element to be {text}"));
    let ready = element
        .answer("states", vec![value(states), value(frame_visible)])
        .await?;
    if ready != "done" {
        return Ok(Err(ready));
    }
    progress.log(format!("  element is {text}"));
    progress.log("  scrolling into view if needed");
    let scrolled = scroll(element, block).await?;
    if scrolled != "done" {
        return Ok(Err(scrolled));
    }
    progress.log("  done scrolling");
    let point = match clickable_point(page, element).await? {
        Ok(point) => point,
        Err(reason) => return Ok(Err(reason)),
    };
    let hit = match point_in_frame(page, element, point).await? {
        Ok(hit) => hit.map_or(Value::Null, |(x, y)| json!({ "x": x, "y": y })),
        Err(reason) => return Ok(Err(reason)),
    };
    let held = element
        .hold("intercept", vec![value(action.events()), value(hit)])
        .await;
    let interceptor = match held {
        Ok(Ok(interceptor)) => Interceptor(interceptor),
        Ok(Err(reason)) if reason == NOT_CONNECTED => return Ok(Err(reason)),
        Ok(Err(reason)) => return Ok(Err(json!({ "hitTargetDescription": reason }))),
        Err(Failure::Lost(_)) => return Ok(Err(NOT_CONNECTED.into())),
        Err(error) => return Err(error),
    };
    let barrier = matches!(action, Pointer::Click { .. }).then(|| Barrier::new(page));
    let name = action.name();
    progress.log(format!("  performing {name} action"));
    action.perform(page, point).await.map_err(Failure::Fatal)?;
    let mut dialogs = page.dialogs_opened.subscribe();
    let has_dialog = !lock(&page.state).dialogs.is_empty();
    let stopped = tokio::select! {
        biased;
        // The page answers nothing until the dialog is closed.
        () = async {}, if has_dialog => "done".into(),
        stopped = interceptor.0.ask("stop", Vec::new()) => {
            stopped.unwrap_or_else(|_| "done".into())
        }
        _ = dialogs.changed() => "done".into(),
    };
    if stopped != "done" {
        return Ok(Err(stopped));
    }
    progress.log(format!("  {name} action done"));
    if let Some(barrier) = barrier {
        progress.log("  waiting for scheduled navigations to finish");
        barrier.passed().await;
        progress.log("  navigations have finished");
    }
    Ok(Ok(()))
}

/// `_retryAction`: until the element can take the action.
async fn retry_action<T, Work>(
    progress: &Progress,
    name: &str,
    act: impl Fn(usize) -> Work,
) -> Result<Acted<T>, Failure>
where
    Work: Future<Output = Attempt<T>>,
{
    let mut retry = 0;
    loop {
        if retry == 0 {
            progress.log(format!("attempting {name} action"));
        } else {
            progress.log(format!("retrying {name} action"));
            let wait = RETRY_WAITS[(retry - 1).min(RETRY_WAITS.len() - 1)];
            if wait > 0 {
                progress.log(format!("  waiting {wait}ms"));
                pause(wait).await;
            }
        }
        let reason = match act(retry).await? {
            Ok(done) => return Ok(Acted::Done(done)),
            Err(reason) => reason,
        };
        retry += 1;
        let line = match reason.as_str() {
            Some("error:notvisible") => "  element is not visible".to_owned(),
            Some("error:notinviewport") => "  element is outside of the viewport".to_owned(),
            Some("error:optionsnotfound") => "  did not find some options".to_owned(),
            Some("error:optionnotenabled") => "  option being selected is not enabled".to_owned(),
            Some(_) => return Ok(Acted::NotConnected),
            None => match (&reason["hitTargetDescription"], &reason["missingState"]) {
                (Value::String(other), _) => format!("  {other} intercepts pointer events"),
                (_, Value::String(state)) => format!("  element is not {state}"),
                _ => return Ok(Acted::NotConnected),
            },
        };
        progress.log(line);
    }
}

/// `_retryWithProgressIfNotConnected`: finds the element, and again when the page replaces it.
async fn on_element<T, Work>(
    page: &Page,
    progress: &Progress,
    selector: &str,
    needs_visible_frame: bool,
    act: impl Fn(Arc<Held>, bool) -> Work,
) -> Result<T, Error>
where
    Work: Future<Output = Result<Acted<T>, Failure>>,
{
    progress.log(format!("waiting for {selector}"));
    let waits = backoff(progress.timeout);
    let mut tried = 0;
    loop {
        pause(waits[tried.min(waits.len() - 1)]).await;
        tried += 1;
        let acted = async {
            let main = page.main_frame_handle();
            let Some(place) = place_of(page, &main, selector, true).await? else {
                return Ok(None);
            };
            let found = place.scope.hold("find", vec![value(place.part)]).await?;
            let Ok(element) = found else {
                return Ok(None);
            };
            let preview = element.ask("preview", Vec::new()).await?;
            let preview = preview.as_str().unwrap_or_default();
            progress.log(format!("  locator resolved to {preview}"));
            if needs_visible_frame && !place.frame_visible {
                progress.log("  element is inside a hidden frame, retrying");
                return Ok(None);
            }
            act(Arc::new(element), place.frame_visible).await.map(Some)
        };
        match acted.await {
            Ok(Some(Acted::Done(done))) => return Ok(done),
            Ok(Some(Acted::NotConnected)) => {
                progress.log("element was detached from the DOM, retrying");
            }
            Ok(None) => {}
            Err(Failure::Fatal(error)) => return Err(error),
            Err(Failure::Lost(error)) => {
                if page.is_gone() {
                    return Err(error);
                }
            }
        }
    }
}

async fn point_at(
    page: &Page,
    progress: &Progress,
    selector: &str,
    action: Pointer,
) -> Result<(), Error> {
    on_element(
        page,
        progress,
        selector,
        true,
        |element, visible| async move {
            let element = &*element;
            retry_action(progress, action.name(), |retry| {
                attempt(page, progress, element, action, retry, visible)
            })
            .await
        },
    )
    .await
}

impl ElementLocator {
    pub(super) fn new(page: Weak<Page>, selector: &str) -> Self {
        Self {
            page,
            selector: selector.to_owned(),
        }
    }

    fn run<T, Work>(
        &self,
        api: &'static str,
        timeout_ms: u64,
        work: impl FnOnce(Arc<Page>, Progress, String) -> Work,
    ) -> BoxFuture<'static, Result<T, Error>>
    where
        T: Send + 'static,
        Work: Future<Output = Result<T, Error>> + Send + 'static,
    {
        let Some(page) = self.page.upgrade() else {
            return async move { Err(js_error(format!("{api}: {CLOSED}"))) }.boxed();
        };
        let selector = self.selector.clone();
        page.run(api, timeout_ms as f64, |page, progress| {
            work(page, progress, selector)
        })
    }

    pub(super) fn click(
        &self,
        button: &'static str,
        count: u64,
        timeout_ms: u64,
    ) -> BoxFuture<'static, Result<(), Error>> {
        self.run(
            "locator.click",
            timeout_ms,
            move |page, progress, selector| async move {
                let action = Pointer::Click { button, count };
                point_at(&page, &progress, &selector, action).await
            },
        )
    }

    pub(super) fn hover(&self, timeout_ms: u64) -> BoxFuture<'static, Result<(), Error>> {
        self.run(
            "locator.hover",
            timeout_ms,
            |page, progress, selector| async move {
                point_at(&page, &progress, &selector, Pointer::Hover).await
            },
        )
    }

    /// `dragTo(target, { steps })`.
    pub(super) fn drag_to(
        &self,
        target: &Self,
        steps: u32,
        timeout_ms: u64,
    ) -> BoxFuture<'static, Result<(), Error>> {
        let target = target.selector.clone();
        self.run(
            "locator.dragTo",
            timeout_ms,
            move |page, progress, source| async move {
                point_at(&page, &progress, &source, Pointer::Grab).await?;
                point_at(&page, &progress, &target, Pointer::Drop { steps }).await
            },
        )
    }

    pub(super) fn fill(
        &self,
        text: &str,
        timeout_ms: u64,
    ) -> BoxFuture<'static, Result<(), Error>> {
        let text = text.to_owned();
        self.run(
            "locator.fill",
            timeout_ms,
            move |page, progress, selector| async move {
                let (page, progress, text) = (&*page, &progress, &*text);
                on_element(
                    page,
                    progress,
                    &selector,
                    true,
                    |element, visible| async move {
                        let element = &*element;
                        progress.log(format!("  fill(\"{text}\")"));
                        retry_action(progress, "fill", |_| async move {
                            progress
                                .log("  waiting for element to be visible, enabled and editable");
                            let arguments = vec![value(text), value(visible)];
                            let filled = element.answer("fill", arguments).await?;
                            if filled == "needsinput" {
                                let typed = if text.is_empty() {
                                    page.press_keys("Delete").await
                                } else {
                                    page.insert_text(text).await
                                };
                                return typed.map(Ok).map_err(Failure::Fatal);
                            }
                            Ok(if filled == "done" {
                                Ok(())
                            } else {
                                Err(filled)
                            })
                        })
                        .await
                    },
                )
                .await
            },
        )
    }

    /// `selectOption(values)`: the values selected then.
    pub(super) fn select_option(
        &self,
        values: Vec<String>,
        timeout_ms: u64,
    ) -> BoxFuture<'static, Result<Value, Error>> {
        let wanted: Value = values
            .into_iter()
            .map(|value| json!({ "valueOrLabel": value }))
            .collect();
        self.run(
            "locator.selectOption",
            timeout_ms,
            move |page, progress, selector| async move {
                let (page, progress, wanted) = (&*page, &progress, &wanted);
                on_element(
                    page,
                    progress,
                    &selector,
                    true,
                    |element, visible| async move {
                        let element = &*element;
                        retry_action(progress, "select option", |_| async move {
                            progress.log("  waiting for element to be visible and enabled");
                            let arguments = vec![value(wanted.clone()), value(visible)];
                            let selected = element.answer("select", arguments).await?;
                            Ok(if selected.is_array() {
                                Ok(selected)
                            } else {
                                Err(selected)
                            })
                        })
                        .await
                    },
                )
                .await
            },
        )
    }

    pub(super) fn set_input_files(
        &self,
        paths: Vec<String>,
        timeout_ms: u64,
    ) -> BoxFuture<'static, Result<(), Error>> {
        self.run(
            "locator.setInputFiles",
            timeout_ms,
            move |page, progress, selector| async move {
                let files = ChooserFiles::Paths {
                    paths,
                    timeout: timeout_ms,
                };
                let files = InputFiles::read(files).await?;
                let files = &files;
                on_element(
                    &page,
                    &progress,
                    &selector,
                    false,
                    |element, _| async move {
                        Ok(if files.put_into(&element).await? {
                            Acted::Done(())
                        } else {
                            Acted::NotConnected
                        })
                    },
                )
                .await
            },
        )
    }

    /// `evaluate`, of a method of the page-side helper.
    pub(super) fn ask(
        &self,
        method: &'static str,
        arguments: Vec<Value>,
        timeout_ms: u64,
    ) -> BoxFuture<'static, Result<Value, Error>> {
        self.run(
            "locator.evaluate",
            timeout_ms,
            move |page, progress, selector| async move {
                let arguments = &arguments;
                on_element(
                    &page,
                    &progress,
                    &selector,
                    false,
                    |element, _| async move {
                        let answer = element.ask(method, arguments.clone()).await;
                        let answer = answer.map_err(|failure| Failure::Fatal(failure.into()))?;
                        Ok(Acted::Done(answer))
                    },
                )
                .await
            },
        )
    }

    /// `count()`, which waits for nothing but a document.
    pub(super) fn count(&self) -> BoxFuture<'static, Result<u64, Error>> {
        self.run("locator.count", 0, |page, _, selector| async move {
            let main = page.main_frame_handle();
            let Some(place) = place_of(&page, &main, &selector, false).await? else {
                return Ok(0);
            };
            let count = place.scope.ask("count", vec![value(place.part)]).await?;
            Ok(count.as_u64().unwrap_or_default())
        })
    }

    /// `elementHandle()` and its `contentFrame()`.
    pub(super) fn content_frame(
        &self,
        timeout_ms: u64,
    ) -> BoxFuture<'static, Result<Option<usize>, Error>> {
        self.run(
            "locator.elementHandle",
            timeout_ms,
            |page, progress, selector| async move {
                let page = &*page;
                on_element(page, &progress, &selector, false, |element, _| async move {
                    let frame = content_frame(page, &element).await?;
                    Ok(Acted::Done(frame.map(|frame| frame.id)))
                })
                .await
            },
        )
    }

    fn bounds(&self, timeout_ms: u64) -> BoxFuture<'static, Result<Option<Bounds>, Error>> {
        self.run(
            "locator.boundingBox",
            timeout_ms,
            |page, progress, selector| async move {
                let page = &*page;
                on_element(page, &progress, &selector, false, |element, _| async move {
                    Ok(Acted::Done(bounds_of(page, &element).await))
                })
                .await
            },
        )
    }

    fn scroll_into_view(&self, timeout_ms: u64) -> BoxFuture<'static, Result<(), Error>> {
        self.run(
            "locator.scrollIntoViewIfNeeded",
            timeout_ms,
            |page, progress, selector| async move {
                let progress = &progress;
                on_element(&page, progress, &selector, false, |element, _| async move {
                    let element = &*element;
                    let scrolled = retry_action(progress, "scroll into view", |_| async move {
                        progress.log("  waiting for element to be stable");
                        let states = vec![value(json!(["stable"])), value(true)];
                        let ready = element.answer("states", states).await?;
                        if ready != "done" {
                            return Ok(Err(ready));
                        }
                        let scrolled = scroll(element, None).await?;
                        Ok(if scrolled == "done" {
                            Ok(())
                        } else {
                            Err(scrolled)
                        })
                    });
                    match scrolled.await? {
                        Acted::Done(()) => Ok(Acted::Done(())),
                        Acted::NotConnected => Err(Failure::Fatal(js_error(
                            "Element is not attached to the DOM",
                        ))),
                    }
                })
                .await
            },
        )
    }
}

impl Locator for ElementLocator {
    fn scroll_into_view_if_needed<'a>(
        &'a self,
        timeout_ms: u64,
    ) -> Pin<Box<dyn Future<Output = Result<(), Error>> + Send + 'a>> {
        self.scroll_into_view(timeout_ms)
    }

    fn bounding_box<'a>(
        &'a self,
        timeout_ms: u64,
    ) -> Pin<Box<dyn Future<Output = Result<Option<Bounds>, Error>> + Send + 'a>> {
        self.bounds(timeout_ms)
    }
}
