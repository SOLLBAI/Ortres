//! `EnvironmentsMap.tsx`: every machine this app knows, how it reaches each one, and which of them
//! are linked. It draws and is moved; the page around it holds the dialogs and the details.
//!
//! The canvas is one stop for Tab: the arrow keys walk its machines. What the small buttons on it
//! do is also in the details below, which Tab reaches.

mod details;
pub mod graph;
pub mod layout;
mod strings;
#[cfg(test)]
#[allow(clippy::panic, clippy::unwrap_used)]
mod tests;

use std::cell::Cell;
use std::collections::{BTreeSet, HashSet};
use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button as KitButton, ButtonVariants as _};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{Icon, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::rules::LinkState;
use super::strings as copy;
use super::{ConnectionsScreen, machine_icon};
use crate::theme::Theme;
use crate::ui::input::input_state;
use crate::ui::{Button, ButtonSize, ButtonVariant, IconButton, InputField, InputSize};
use graph::{
    Action, Body, CLIENT, Edge, Environment, Focus, Graph, Group, Linking, Lit, Node, Outgoing,
    Phase, RouteState, Stack, level, needs_attention, route_id, trouble,
};
use layout::{CANVAS_MIN, CHIP_HEIGHT, Layout, Path, Rect, STACK_PARTIAL, Spot, Step, View};
use strings as s;

pub use details::listed;

/// A machine that a search found is shown at a scale it can be read at.
const FOUND_MIN_SCALE: f32 = 0.85;
/// Half of the wide stroke that makes a thin link easy to hit.
const LINK_REACH: f32 = 7.;
/// How far the pointer goes before a press is a drag.
const DRAG_AFTER: f32 = 4.;
/// One ordinal scale for access, read only to full access.
const ACCESS_WIDTHS: [f32; 5] = [1.25, 1.75, 2.25, 2.75, 3.5];
const ACCESS_OPACITIES: [f32; 5] = [0.4, 0.5, 0.62, 0.76, 0.9];

/// What the page is asked to open. Machines are named by the ids of their nodes.
pub enum Wish {
    Link {
        source: String,
        target: Option<String>,
    },
    Several {
        source: String,
        machines: Vec<String>,
        /// The machines were dropped on or ticked for this link, so only they are listed.
        only: bool,
    },
}

enum Press {
    Pan {
        from: Spot,
        view: View,
        is_moved: bool,
    },
    /// The box that ticks machines, in canvas pixels.
    Box { from: Spot, to: Spot },
    /// A new link that follows the pointer, in the map's units.
    Wire {
        source: String,
        from: Spot,
        to: Spot,
        is_moved: bool,
    },
}

/// A view that is not the fit, with the height of its canvas.
type Held = (View, f32);

pub struct FleetMap {
    graph: Graph,
    stacks: Vec<Stack>,
    layout: Layout,
    /// What the layout was made for.
    shape: String,
    open: HashSet<String>,
    picked: Option<Focus>,
    ticked: BTreeSet<String>,
    /// A drop that cannot be linked in one go: its source and the machines.
    dropped: Option<(String, Vec<String>)>,
    hover: Option<Focus>,
    /// Where the arrow keys are.
    stop: String,
    query: Entity<InputState>,
    /// Narrows the list of a stack in the details.
    filter: Entity<InputState>,
    held: Option<Held>,
    /// The stack last opened or closed, and the view that doing it again returns to.
    undo: Option<(String, Option<Held>)>,
    width: Option<f32>,
    bounds: Rc<Cell<Bounds<Pixels>>>,
    press: Option<Press>,
    focus: FocusHandle,
    _inputs: [Subscription; 2],
}

impl EventEmitter<Wish> for FleetMap {}

fn health_label(state: LinkState) -> String {
    match state {
        LinkState::Expired => s::EXPIRED.to_owned(),
        LinkState::Unreachable => s::NOT_ANSWERING.to_owned(),
        LinkState::Failing => s::FAILING.to_owned(),
        LinkState::Reachable(None) => s::REACHABLE.to_owned(),
        LinkState::Reachable(Some(days)) => s::expires_in(days),
    }
}

/// A healthy link stays neutral so trouble stands out.
fn health_color(state: LinkState, theme: &Theme) -> Hsla {
    match state {
        LinkState::Expired | LinkState::Failing => theme.colors.destructive,
        LinkState::Unreachable => theme.colors.muted_foreground,
        LinkState::Reachable(Some(_)) => theme.colors.warning,
        LinkState::Reachable(None) => theme.colors.foreground.opacity(0.7),
    }
}

/// Dashes repeat a link's health without colour.
fn health_dash(state: LinkState) -> &'static [f32] {
    match state {
        LinkState::Expired => &[1., 5.],
        LinkState::Failing => &[8., 3., 1., 3.],
        LinkState::Unreachable => &[5., 4.],
        LinkState::Reachable(_) => &[],
    }
}

fn access_label(access: &str) -> &'static str {
    copy::ACCESS[level(access)].1
}

/// Five rising bars, filled up to the access a link grants.
fn access_meter(access: &str, scale: f32, color: Hsla) -> Div {
    let level = level(access);
    div()
        .flex()
        .flex_none()
        .items_end()
        .gap(px(scale))
        .h(px(12. * scale))
        .children((0..5_u8).map(|bar| {
            div()
                .w(px(3. * scale))
                .h(px((4. + 2. * f32::from(bar)) * scale))
                .rounded(px(0.75 * scale))
                .bg(color.opacity(if usize::from(bar) <= level { 1. } else { 0.22 }))
        }))
}

fn health_glyph(state: LinkState, scale: f32, theme: &Theme) -> AnyElement {
    let icon = |icon: IconName| {
        Icon::new(icon)
            .size(px(12. * scale))
            .flex_none()
            .text_color(health_color(state, theme))
            .into_any_element()
    };
    let dot = div().flex_none().size(px(8. * scale)).rounded_full();
    match state {
        LinkState::Expired => icon(IconName::X),
        LinkState::Failing => icon(IconName::TriangleAlert),
        LinkState::Reachable(Some(_)) => icon(IconName::ClockAlert),
        LinkState::Unreachable => dot
            .border_1()
            .border_color(theme.colors.muted_foreground)
            .into_any_element(),
        LinkState::Reachable(None) => dot.bg(theme.colors.success).into_any_element(),
    }
}

fn phase_color(environment: &Environment, theme: &Theme) -> Hsla {
    match environment.phase {
        _ if !environment.enabled => theme.colors.muted_foreground.opacity(0.4),
        Phase::Connected => theme.colors.success,
        Phase::Connecting | Phase::Reconnecting => theme.colors.warning,
        Phase::Failed => theme.colors.destructive,
        _ => theme.colors.muted_foreground.opacity(0.4),
    }
}

fn route_words(state: RouteState) -> &'static str {
    match state {
        RouteState::InUse => s::IN_USE,
        RouteState::Trying => s::CONNECTING,
        RouteState::Down => s::NOT_CONNECTED,
        RouteState::Idle => s::NOT_IN_USE,
    }
}

/// The colour, width and dashes of a route.
fn route_wire(state: RouteState, theme: &Theme) -> (Hsla, f32, &'static [f32]) {
    let muted = theme.colors.muted_foreground;
    match state {
        RouteState::InUse => (theme.colors.success, 1.75, &[]),
        RouteState::Trying => (theme.colors.warning, 1., &[1., 4.]),
        RouteState::Down => (muted.opacity(0.6), 1., &[4., 4.]),
        RouteState::Idle => (muted.opacity(0.4), 1., &[4., 4.]),
    }
}

fn state_words(environment: &Environment) -> &'static str {
    if !environment.enabled && environment.phase != Phase::Unsupported {
        return s::OFF;
    }
    match environment.phase {
        Phase::Connected => s::CONNECTED,
        Phase::Connecting => s::DIALLING,
        Phase::Reconnecting if environment.waits_for_approval => s::WAITING,
        Phase::Reconnecting => s::RECONNECTING,
        Phase::Unsupported => copy::UNSUPPORTED,
        Phase::Failed => s::FAILED,
        Phase::Offline => s::OFFLINE,
        Phase::Available => s::NOT_CONNECTED,
    }
}

fn card_status(environment: &Environment) -> String {
    if environment.phase != Phase::Connected {
        return state_words(environment).to_owned();
    }
    match &environment.outgoing {
        Outgoing::Loading => s::LOADING.to_owned(),
        Outgoing::Failed(_) => s::NOT_LOADED.to_owned(),
        Outgoing::Off => s::LINKS_OFF.to_owned(),
        Outgoing::Unknown => s::NOT_READABLE.to_owned(),
        Outgoing::Loaded(links) => s::links_out(links.len()),
    }
}

fn group_label(group: Group) -> &'static str {
    match group {
        Group::Offline => s::OFFLINE,
        Group::Off => s::SWITCHED_OFF,
        Group::Update => s::NEED_UPDATE,
    }
}

/// Changes exactly when the layout would.
fn shape_of(graph: &Graph, stacks: &[Stack]) -> String {
    let nodes = graph
        .nodes
        .iter()
        .map(|it| format!("{}\0{}", it.id, it.label));
    let edges = graph
        .edges
        .iter()
        .map(|it| format!("{}\0{}", it.id, it.link.access));
    let stacks = stacks.iter().map(|it| {
        let members = if it.group.is_some() {
            it.members.join(",")
        } else {
            String::new()
        };
        format!("{}\0{}\0{}\0{members}", it.id, it.is_open, it.is_partial())
    });
    let parts: Vec<String> = nodes.chain(edges).chain(stacks).collect();
    parts.join("\n")
}

impl FleetMap {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let query = input_state(window, cx, s::FIND);
        let filter = input_state(window, cx, s::FILTER);
        let inputs = [
            cx.subscribe_in(&query, window, |this, _, event, window, cx| match event {
                InputEvent::Change => cx.notify(),
                InputEvent::PressEnter { .. } => this.go_to_match(window, cx),
                _ => {}
            }),
            cx.subscribe(&filter, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
        ];
        Self {
            graph: Graph::default(),
            stacks: Vec::new(),
            layout: Layout::default(),
            shape: String::new(),
            open: HashSet::new(),
            picked: None,
            ticked: BTreeSet::new(),
            dropped: None,
            hover: None,
            stop: CLIENT.to_owned(),
            query,
            filter,
            held: None,
            undo: None,
            width: None,
            bounds: Rc::default(),
            press: None,
            focus: cx.focus_handle(),
            _inputs: inputs,
        }
    }

    /// Draws what the page knows now. Called while the page is drawn, so it asks for no redraw.
    pub fn show(&mut self, graph: Graph) {
        if self.graph == graph {
            return;
        }
        self.graph = graph;
        let is_there = |id: &String| self.graph.node(id).is_some();
        self.ticked.retain(is_there);
        if !is_there(&self.stop) && !self.open.contains(&self.stop) {
            CLIENT.clone_into(&mut self.stop);
        }
        self.arrange();
        let is_gone = match &self.picked {
            None => false,
            Some(Focus::Node(id)) => self.graph.node(id).is_none(),
            Some(Focus::Edge(id)) => self.graph.edge(id).is_none(),
            Some(Focus::Stack(id)) => !self.stacks.iter().any(|it| it.id == *id),
        };
        if is_gone {
            self.picked = None;
        }
    }

    /// Lays the map out again when its shape changed, which also drops a held view.
    fn arrange(&mut self) {
        self.stacks = graph::stacks(&self.graph, &self.open);
        let shape = shape_of(&self.graph, &self.stacks);
        if shape != self.shape {
            self.shape = shape;
            self.held = None;
            self.undo = None;
            self.lay_out();
        }
    }

    fn lay_out(&mut self) {
        if let Some(width) = self.width {
            // In steps, so dragging the edge of the window lays it out rarely.
            let width = (width / 16.).floor() * 16.;
            self.layout = layout::layout(&self.graph, &self.stacks, width);
        }
    }

    fn sized(&mut self, cx: &mut Context<Self>) {
        let width = f32::from(self.bounds.get().size.width);
        if width > 0. && self.width != Some(width) {
            self.width = Some(width);
            self.lay_out();
            cx.notify();
        }
    }

    /// The canvas and the view in it, once its width is known.
    fn frame(&self) -> Option<(f32, f32, View)> {
        let width = self.width?;
        let height = self
            .held
            .map_or_else(|| self.layout.canvas_height(width), |it| it.1);
        let view = self
            .held
            .map_or_else(|| View::fit(&self.layout, width, height), |it| it.0);
        Some((width, height, view))
    }

    fn hold(&mut self, view: View, cx: &mut Context<Self>) {
        if let Some((_, height, _)) = self.frame() {
            self.held = Some((view, height));
            self.undo = None;
            cx.notify();
        }
    }

    fn zoom(&mut self, factor: f32, anchor: Option<Spot>, cx: &mut Context<Self>) {
        if let Some((width, height, view)) = self.frame() {
            let anchor = anchor.unwrap_or((width / 2., height / 2.));
            let fit = View::fit(&self.layout, width, height).scale;
            self.hold(view.zoomed(factor, anchor, fit), cx);
        }
    }

    fn fit(&mut self, cx: &mut Context<Self>) {
        self.held = None;
        self.undo = None;
        cx.notify();
    }

    pub fn toggle_stack(&mut self, id: &str, cx: &mut Context<Self>) {
        let frame = self.frame();
        let before = self.layout.stacks.get(id).map(|it| it.face);
        let (held, undo) = (self.held, self.undo.take());
        if !self.open.remove(id) {
            self.open.insert(id.to_owned());
        }
        self.arrange();
        if let (Some((width, height, view)), Some(before), Some(after)) =
            (frame, before, self.layout.stacks.get(id))
        {
            self.held = match undo {
                Some((stack, held)) if stack == id => held,
                _ => {
                    self.undo = Some((id.to_owned(), held));
                    Some(view.anchored((width, height), before, after, &self.layout))
                }
            };
        }
        cx.notify();
    }

    fn select(&mut self, focus: Option<Focus>, window: &mut Window, cx: &mut Context<Self>) {
        self.picked = match focus {
            // Either link of a two-way link selects the one line drawn for both.
            Some(Focus::Edge(id)) => self.graph.drawn_id(&id).map(Focus::Edge),
            focus => focus,
        };
        self.filter
            .update(cx, |state, cx| state.set_value("", window, cx));
        cx.notify();
    }

    fn toggle(&mut self, focus: Focus, window: &mut Window, cx: &mut Context<Self>) {
        let focus = (self.picked.as_ref() != Some(&focus)).then_some(focus);
        self.select(focus, window, cx);
    }

    fn tick(&mut self, id: &str, cx: &mut Context<Self>) {
        if id != CLIENT && self.layout.nodes.contains_key(id) && !self.ticked.remove(id) {
            self.ticked.insert(id.to_owned());
        }
        cx.notify();
    }

    fn go_to_match(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let query = self.query.read(cx).value();
        let Some(first) = self.graph.search(&query).into_iter().next() else {
            return;
        };
        let stack = self.stacks.iter().find(|it| it.members.contains(&first));
        let (stop, focus) = match (self.layout.nodes.contains_key(&first), stack) {
            // Folded away: the list of its stack opens narrowed to it.
            (false, Some(stack)) => (stack.id.clone(), Focus::Stack(stack.id.clone())),
            _ => (first.clone(), Focus::Node(first.clone())),
        };
        let is_stack = matches!(focus, Focus::Stack(_));
        self.select(Some(focus), window, cx);
        if is_stack {
            let label = self.graph.label(&first).to_owned();
            self.filter
                .update(cx, |state, cx| state.set_value(label, window, cx));
        }
        if let (Some((width, height, view)), Some(rect)) = (self.frame(), self.layout.stop(&stop)) {
            let scale = view.scale.max(FOUND_MIN_SCALE);
            self.hold(View::centered(scale, rect, width, height), cx);
        }
        self.stop = stop;
        window.focus(&self.focus, cx);
    }

    /// One way in for every gesture: the handle, a drop, the details and the toolbar.
    pub fn ask(&mut self, source: &str, target: Option<&str>, cx: &mut Context<Self>) {
        let action = graph::link_action(&self.graph, &self.stacks, &self.ticked, source, target);
        self.dropped = None;
        let source = source.to_owned();
        match action {
            None => {}
            Some(Action::CodeOnly(machines)) => self.dropped = Some((source, machines)),
            Some(Action::Batch(machines)) => cx.emit(Wish::Several {
                source,
                machines,
                only: true,
            }),
            Some(Action::One { target, .. }) => cx.emit(Wish::Link { source, target }),
        }
        cx.notify();
    }

    fn ask_several(&mut self, source: &str, cx: &mut Context<Self>) {
        let action = graph::link_action(&self.graph, &self.stacks, &self.ticked, source, None);
        self.dropped = None;
        cx.emit(Wish::Several {
            source: source.to_owned(),
            machines: match action {
                Some(Action::Batch(machines)) => machines,
                _ => Vec::new(),
            },
            only: false,
        });
        cx.notify();
    }

    fn local(&self, position: Point<Pixels>) -> Spot {
        let at = position - self.bounds.get().origin;
        (f32::from(at.x), f32::from(at.y))
    }

    /// What lies under a point of the map: a machine, a stack or a link.
    fn under(&self, spot: Spot) -> Option<Focus> {
        if let Some(id) = self.layout.at(spot) {
            return Some(if self.layout.stacks.contains_key(id) {
                Focus::Stack(id.clone())
            } else {
                Focus::Node(id.clone())
            });
        }
        let distance = |line: &layout::LinkLine| {
            let on_badge = line
                .badge
                .as_ref()
                .is_some_and(|it| !it.on_demand && it.rect.holds(spot));
            if on_badge {
                0.
            } else {
                line.path.distance(spot)
            }
        };
        self.layout
            .links
            .iter()
            .map(|(id, line)| (id, distance(line)))
            .filter(|(_, distance)| *distance <= LINK_REACH)
            .min_by(|left, right| left.1.total_cmp(&right.1).then_with(|| left.0.cmp(right.0)))
            .map(|(id, _)| Focus::Edge(id.clone()))
    }

    fn pressed(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        let Some((_, _, view)) = self.frame() else {
            return;
        };
        let from = self.local(event.position);
        self.press = Some(if event.modifiers.shift {
            Press::Box { from, to: from }
        } else {
            Press::Pan {
                from,
                view,
                is_moved: false,
            }
        });
        cx.notify();
    }

    fn moved(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let Some((_, _, view)) = self.frame() else {
            return;
        };
        let at = self.local(position);
        let spot = view.to_map(at);
        let mut panned = None;
        match &mut self.press {
            None => {
                let hover = self
                    .bounds
                    .get()
                    .contains(&position)
                    .then(|| self.under(spot))
                    .flatten();
                if hover != self.hover {
                    self.hover = hover;
                    cx.notify();
                }
                return;
            }
            Some(Press::Box { to, .. }) => *to = at,
            Some(Press::Pan {
                from,
                view,
                is_moved,
            }) => {
                let (dx, dy) = (at.0 - from.0, at.1 - from.1);
                if !*is_moved && dx.hypot(dy) < DRAG_AFTER {
                    return;
                }
                *is_moved = true;
                panned = Some(View {
                    x: view.x + dx,
                    y: view.y + dy,
                    ..*view
                });
            }
            Some(Press::Wire {
                from, to, is_moved, ..
            }) => {
                let far = (spot.0 - from.0).hypot(spot.1 - from.1) * view.scale;
                *is_moved = *is_moved || far >= DRAG_AFTER + 9.;
                *to = spot;
            }
        }
        if let Some(view) = panned {
            self.hold(view, cx);
        }
        cx.notify();
    }

    fn released(&mut self, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, _, view)) = self.frame() else {
            return;
        };
        let at = self.local(position);
        let spot = view.to_map(at);
        match self.press.take() {
            None | Some(Press::Pan { is_moved: true, .. }) => {}
            Some(Press::Pan { .. }) => match self.under(spot) {
                Some(focus) => self.toggle(focus, window, cx),
                None => self.select(None, window, cx),
            },
            Some(Press::Box { from, to }) => {
                let (from, to) = (view.to_map(from), view.to_map(to));
                let area = Rect {
                    x: from.0.min(to.0),
                    y: from.1.min(to.1),
                    width: (from.0 - to.0).abs(),
                    height: (from.1 - to.1).abs(),
                };
                let inside = self
                    .layout
                    .nodes
                    .iter()
                    .filter(|(id, rect)| *id != CLIENT && rect.touches(area, 0.))
                    .map(|(id, _)| id.clone());
                self.ticked.extend(inside);
            }
            Some(Press::Wire {
                source,
                is_moved: false,
                ..
            }) => self.ask(&source, None, cx),
            Some(Press::Wire { source, .. }) => {
                if let Some(target) = self.layout.at(spot).cloned() {
                    self.ask(&source, Some(&target), cx);
                }
            }
        }
        cx.notify();
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let modifiers = event.keystroke.modifiers;
        if modifiers.control || modifiers.platform || modifiers.alt {
            return;
        }
        let way = match event.keystroke.key.as_str() {
            "up" => (0, -1),
            "down" => (0, 1),
            "left" => (-1, 0),
            "right" => (1, 0),
            other => {
                match other {
                    "+" | "=" => self.zoom(1.25, None, cx),
                    "-" => self.zoom(0.8, None, cx),
                    "0" => self.fit(cx),
                    "escape" if self.press.is_some() => self.press = None,
                    "escape" if self.picked.is_some() => self.select(None, window, cx),
                    "space" => self.tick(&self.stop.clone(), cx),
                    "enter" => {
                        let stop = self.stop.clone();
                        let focus = if self.layout.stacks.contains_key(&stop) {
                            Focus::Stack(stop)
                        } else {
                            Focus::Node(stop)
                        };
                        self.toggle(focus, window, cx);
                    }
                    _ => return,
                }
                cx.stop_propagation();
                cx.notify();
                return;
            }
        };
        cx.stop_propagation();
        if let Some(next) = self.layout.next(&self.stop, way) {
            self.stop = next;
            self.reveal(cx);
        }
        cx.notify();
    }

    /// Brings the machine the arrow keys reached into view.
    fn reveal(&mut self, cx: &mut Context<Self>) {
        let (Some((width, height, view)), Some(rect)) =
            (self.frame(), self.layout.stop(&self.stop))
        else {
            return;
        };
        let shown = view.to_screen(rect);
        let is_inside = shown.x >= 0.
            && shown.y >= 0.
            && shown.x + shown.width <= width
            && shown.y + shown.height <= height;
        if !is_inside {
            self.hold(View::centered(view.scale, rect, width, height), cx);
        }
    }

    /// The environments links can be made from.
    fn sources(&self) -> Vec<&Node> {
        self.graph
            .nodes
            .iter()
            .filter(|it| it.environment().map(Environment::linking) == Some(Linking::Ready))
            .collect()
    }

    fn toolbar(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let muted = theme.colors.muted_foreground;
        let query = self.query.read(cx).value();
        let found = (!query.trim().is_empty()).then(|| match self.graph.search(&query).len() {
            0 => s::NO_MATCH.to_owned(),
            count => s::matches(count),
        });
        let sources = self.sources();
        // The environment in the details is the one meant; a lone one needs no asking.
        let picked = sources
            .iter()
            .find(|it| self.picked == Some(Focus::Node(it.id.clone())));
        let several = || {
            Button::new("map-link-several")
                .label(copy::LINK_SEVERAL)
                .variant(ButtonVariant::Outline)
                .size(ButtonSize::Xs)
        };
        let link_several = match (picked, sources.as_slice()) {
            (_, []) => None,
            (Some(only), _) | (None, [only]) => {
                let source = only.id.clone();
                Some(
                    several()
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.ask_several(&source, cx);
                        }))
                        .into_any_element(),
                )
            }
            (None, all) => {
                let choices: Vec<(String, String)> = all
                    .iter()
                    .map(|it| (it.id.clone(), s::from(&it.label)))
                    .collect();
                let this = cx.weak_entity();
                Some(
                    KitButton::new("map-link-several-from")
                        .outline()
                        .xsmall()
                        .label(copy::LINK_SEVERAL)
                        .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                            choices.iter().fold(menu, |menu, (id, label)| {
                                let (this, id) = (this.clone(), id.clone());
                                menu.item(PopupMenuItem::new(label.clone()).on_click(
                                    move |_, _, cx| {
                                        let _ =
                                            this.update(cx, |this, cx| this.ask_several(&id, cx));
                                    },
                                ))
                            })
                        })
                        .into_any_element(),
                )
            }
        };
        let can_link = !sources.is_empty();
        let help = KitButton::new("map-help")
            .ghost()
            .xsmall()
            .icon(IconName::CircleQuestionMark)
            .accessibility_label(s::HELP)
            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                let menu = menu.label(s::HELP_SELECT);
                let menu = if can_link {
                    menu.label(s::HELP_DRAG).label(s::HELP_SEVERAL)
                } else {
                    menu
                };
                menu.label(s::HELP_ONE_HOP)
            });
        let ticked = (!self.ticked.is_empty()).then(|| {
            div()
                .flex()
                .items_center()
                .gap_1()
                .child(s::selected(self.ticked.len()))
                .child(
                    Button::new("map-clear")
                        .label(s::CLEAR)
                        .variant(ButtonVariant::GhostMuted)
                        .size(ButtonSize::Xs)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.ticked.clear();
                            cx.notify();
                        })),
                )
        });
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x_3()
            .gap_y_1p5()
            .px_3()
            .py_1p5()
            .border_b_1()
            .border_color(theme.colors.border.opacity(0.6))
            .text_size(theme.typography.text_2xs)
            .child(
                div().w(px(192.)).child(
                    InputField::new("map-find", self.query.clone())
                        .size(InputSize::Sm)
                        .icon(IconName::Search)
                        .aria_label(s::FIND_LABEL),
                ),
            )
            .children(found.map(|it| div().text_color(muted).child(it)))
            .child(
                div()
                    .ml_auto()
                    .flex()
                    .items_center()
                    .gap_2()
                    .children(ticked)
                    .children(link_several)
                    .child(help),
            )
    }

    /// Says in place why a drop cannot be linked in one go, and offers one machine at a time.
    fn code_notice(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<Div> {
        let (source, machines) = self.dropped.as_ref()?;
        let choices: Vec<(String, String)> = machines
            .iter()
            .filter_map(|id| self.graph.node(id))
            .map(|it| (it.id.clone(), it.label.clone()))
            .collect();
        if choices.is_empty() || self.graph.node(source).is_none() {
            return None;
        }
        let (this, source) = (cx.weak_entity(), source.clone());
        Some(
            div()
                .flex()
                .items_center()
                .gap_3()
                .px_3()
                .py_2()
                .border_b_1()
                .border_color(theme.colors.border.opacity(0.6))
                .text_xs()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_color(theme.colors.muted_foreground)
                        .child(s::need_codes(choices.len())),
                )
                .child(
                    KitButton::new("map-link-one")
                        .outline()
                        .xsmall()
                        .label(s::LINK_ONE)
                        .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                            choices.iter().fold(menu, |menu, (id, label)| {
                                let (this, id) = (this.clone(), id.clone());
                                let source = source.clone();
                                menu.item(PopupMenuItem::new(label.clone()).on_click(
                                    move |_, _, cx| {
                                        let _ = this.update(cx, |this, cx| {
                                            this.dropped = None;
                                            cx.emit(Wish::Link {
                                                source: source.clone(),
                                                target: Some(id.clone()),
                                            });
                                            cx.notify();
                                        });
                                    },
                                ))
                            })
                        }),
                )
                .child(
                    IconButton::new("map-dismiss", IconName::X)
                        .label(s::DISMISS)
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::IconXs)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.dropped = None;
                            cx.notify();
                        })),
                ),
        )
    }

    /// How the lines are read, and the zoom. Below the canvas, so nothing ends up under it.
    fn foot(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let sample = |path: Vec<(f32, &'static [f32])>, color: Hsla, arrows: u8| {
            canvas(
                |_, _, _| (),
                move |bounds, (), window, _| {
                    let paint = Paint {
                        origin: bounds.origin,
                        view: View {
                            x: 0.,
                            y: 0.,
                            scale: 1.,
                        },
                    };
                    let (width, y) = (f32::from(bounds.size.width), 4.);
                    for (stroke, dash) in path {
                        let line = [Step::Line((width, y))];
                        paint.line((0., y), &line, color, stroke, dash, window);
                    }
                    if arrows > 0 {
                        paint.arrow((width, y), color, window);
                    }
                    if arrows > 1 {
                        paint.tip([(0., y), (7., y - 4.), (7., y + 4.)], color, window);
                    }
                },
            )
            .w(px(22.))
            .h(px(8.))
        };
        let entry = |line: Canvas<()>, label: &'static str| {
            div()
                .flex()
                .items_center()
                .gap_1p5()
                .child(line)
                .child(label)
        };
        let route = |state: RouteState, label: &'static str| {
            let (color, width, dash) = route_wire(state, theme);
            entry(sample(vec![(width + 0.25, dash)], color, 0), label)
        };
        let link = theme.colors.foreground.opacity(0.7);
        let is_two_way = self
            .graph
            .edges
            .iter()
            .any(|it| self.graph.back(it).is_some());
        let button = |id: &'static str, icon: IconName, label: &'static str| {
            IconButton::new(id, icon)
                .label(label)
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::IconXs)
        };
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .px_3()
            .py_1()
            .text_size(theme.typography.text_2xs)
            .text_color(theme.colors.muted_foreground)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .child(route(RouteState::InUse, s::IN_USE))
                    .child(route(RouteState::Down, s::OFFLINE))
                    .child(entry(sample(vec![(1.75, &[])], link, 1), copy::LINK))
                    .when(is_two_way, |it| {
                        it.child(entry(sample(vec![(1.75, &[])], link, 2), s::TWO_WAY))
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_1()
                    .child(
                        button("map-zoom-out", IconName::Minus, s::ZOOM_OUT).on_click(
                            cx.listener(|this, _: &ClickEvent, _, cx| this.zoom(0.8, None, cx)),
                        ),
                    )
                    .child(button("map-zoom-in", IconName::Plus, s::ZOOM_IN).on_click(
                        cx.listener(|this, _: &ClickEvent, _, cx| this.zoom(1.25, None, cx)),
                    ))
                    .child(
                        button("map-fit", IconName::Maximize, s::FIT)
                            .disabled(self.held.is_none())
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.fit(cx))),
                    ),
            )
    }
}

/// Paints in the map's own units.
struct Paint {
    origin: Point<Pixels>,
    view: View,
}

impl Paint {
    fn at(&self, (x, y): Spot) -> Point<Pixels> {
        let View {
            x: left,
            y: top,
            scale,
        } = self.view;
        self.origin + point(px(left + x * scale), px(top + y * scale))
    }

    fn line(
        &self,
        start: Spot,
        steps: &[Step],
        color: Hsla,
        width: f32,
        dash: &[f32],
        window: &mut Window,
    ) {
        let scale = self.view.scale;
        let mut path = PathBuilder::stroke(px(width * scale));
        if !dash.is_empty() {
            let dash: Vec<Pixels> = dash.iter().map(|it| px(it * scale)).collect();
            path = path.dash_array(&dash);
        }
        path.move_to(self.at(start));
        for step in steps {
            match *step {
                Step::Line(to) => path.line_to(self.at(to)),
                Step::Turn(corner, to) => path.curve_to(self.at(to), self.at(corner)),
                Step::Curve(first, second, to) => {
                    path.cubic_bezier_to(self.at(to), self.at(first), self.at(second));
                }
            }
        }
        if let Ok(path) = path.build() {
            window.paint_path(path, color);
        }
    }

    fn tip(&self, [first, second, third]: [Spot; 3], color: Hsla, window: &mut Window) {
        let mut path = PathBuilder::fill();
        path.move_to(self.at(first));
        path.line_to(self.at(second));
        path.line_to(self.at(third));
        path.close();
        if let Ok(path) = path.build() {
            window.paint_path(path, color);
        }
    }

    /// An arrowhead that points right.
    fn arrow(&self, (x, y): Spot, color: Hsla, window: &mut Window) {
        self.tip([(x, y), (x - 7., y - 4.), (x - 7., y + 4.)], color, window);
    }
}

/// One line to paint, with its arrowheads.
struct Stroke {
    path: Path,
    color: Hsla,
    width: f32,
    dash: &'static [f32],
    arrow: Option<Spot>,
}

/// One drawing of the map.
struct Scene<'a> {
    map: &'a FleetMap,
    theme: &'a Theme,
    view: View,
    /// `None` when nothing is in focus.
    lit: Option<Lit>,
    /// Machines a search names; `None` when nothing is searched for.
    found: Option<HashSet<String>>,
    has_keys: bool,
}

impl Scene<'_> {
    fn z(&self, length: f32) -> Pixels {
        px(length * self.view.scale)
    }

    fn place(&self, rect: Rect) -> Div {
        let shown = self.view.to_screen(rect);
        div()
            .absolute()
            .left(px(shown.x))
            .top(px(shown.y))
            .w(px(shown.width))
            .h(px(shown.height))
    }

    fn is_lit(&self, edge: &str) -> bool {
        self.lit.as_ref().is_none_or(|it| it.edges.contains(edge))
    }

    fn is_picked(&self, focus: &Focus) -> bool {
        self.map.picked.as_ref() == Some(focus)
    }

    /// While a link is dragged, what a drop on `target` would do.
    fn drop_action(&self, target: &str) -> Option<Action> {
        match &self.map.press {
            Some(Press::Wire { source, .. }) => graph::link_action(
                &self.map.graph,
                &self.map.stacks,
                &self.map.ticked,
                source,
                Some(target),
            ),
            _ => None,
        }
    }

    fn dragged_from(&self) -> Option<&str> {
        match &self.map.press {
            Some(Press::Wire {
                source,
                is_moved: true,
                ..
            }) => Some(source),
            _ => None,
        }
    }

    fn node_opacity(&self, id: &str) -> f32 {
        let is_dimmed = match self.dragged_from() {
            Some(source) => id != source && self.drop_action(id).is_none(),
            None => {
                self.lit.as_ref().is_some_and(|it| !it.nodes.contains(id))
                    || self.found.as_ref().is_some_and(|it| !it.contains(id))
            }
        };
        if is_dimmed { 0.4 } else { 1. }
    }

    fn stack_opacity(&self, stack: &Stack) -> f32 {
        let is_lit = self.lit.is_none() || stack.edges.iter().any(|it| self.is_lit(it));
        let is_found = self
            .found
            .as_ref()
            .is_none_or(|it| stack.members.iter().any(|id| it.contains(id)));
        if self.dragged_from().is_some() || (is_lit && is_found) {
            1.
        } else {
            0.4
        }
    }

    /// Every line, with the ones in focus last so they lie over the others.
    fn strokes(&self) -> Vec<Stroke> {
        let (map, theme) = (self.map, self.theme);
        let mut strokes: Vec<(bool, u8, Stroke)> = Vec::new();
        let has_focus = self.lit.is_some();
        for node in &map.graph.nodes {
            let id = route_id(&node.id);
            let (Some(environment), Some((path, _))) =
                (node.environment(), map.layout.routes.get(&id))
            else {
                continue;
            };
            let (color, width, dash) = route_wire(environment.route_state(), theme);
            let is_lit = self.is_lit(&id);
            let stroke = Stroke {
                path: path.clone(),
                color: if is_lit { color } else { color.opacity(0.25) },
                width,
                dash,
                arrow: None,
            };
            strokes.push((is_lit, 0, stroke));
        }
        for stack in &map.stacks {
            let Some(place) = map.layout.stacks.get(&stack.id) else {
                continue;
            };
            let is_on = !has_focus || stack.edges.iter().any(|it| self.is_lit(it));
            for line in &place.lines {
                let (color, width, dash, is_lit) = match &line.source {
                    // One wire for all the routes, none of them in use.
                    None => {
                        let (color, width, dash) = route_wire(RouteState::Idle, theme);
                        (color, width, dash, is_on)
                    }
                    Some((source, access)) => {
                        let level = level(access);
                        let is_lit =
                            is_on && self.lit.as_ref().is_none_or(|it| it.nodes.contains(source));
                        let opacity = if has_focus && is_lit {
                            1.
                        } else {
                            ACCESS_OPACITIES[level]
                        };
                        let color = theme.colors.foreground.opacity(opacity);
                        (color, ACCESS_WIDTHS[level], &[][..], is_lit)
                    }
                };
                let stroke = Stroke {
                    path: line.path.clone(),
                    color: if is_lit { color } else { color.opacity(0.25) },
                    width,
                    dash,
                    arrow: line.arrow,
                };
                strokes.push((is_lit, 1, stroke));
            }
        }
        for edge in &map.graph.edges {
            let Some(line) = map.layout.links.get(&edge.id) else {
                continue;
            };
            let is_picked = self.is_picked(&Focus::Edge(edge.id.clone()));
            let is_lit = is_picked || self.is_lit(&edge.id);
            let level = level(&edge.link.access);
            let opacity = match (has_focus, is_lit) {
                (true, true) => 1.,
                (true, false) => 0.25 * ACCESS_OPACITIES[level],
                (false, _) => ACCESS_OPACITIES[level],
            };
            let back = map.graph.back(edge);
            // A two-way link is drawn in halves, so a direction in trouble shows at its own end.
            let parts = match (&line.two_way, back) {
                (Some((forward, back_path, tip)), Some(back)) => vec![
                    (forward, line.arrow, edge.state),
                    (back_path, *tip, back.state),
                ],
                _ => vec![(&line.path, line.arrow, edge.state)],
            };
            for (path, arrow, state) in parts {
                let color = if is_picked {
                    theme.colors.primary
                } else if needs_attention(state) {
                    health_color(state, theme)
                } else {
                    theme.colors.foreground
                };
                let stroke = Stroke {
                    path: path.clone(),
                    color: color.opacity(opacity),
                    width: ACCESS_WIDTHS[level] + if is_picked { 1. } else { 0. },
                    dash: health_dash(state),
                    arrow: Some(arrow),
                };
                strokes.push((has_focus && is_lit, 2, stroke));
            }
        }
        strokes.sort_by_key(|(is_lit, kind, _)| (*kind, *is_lit));
        strokes.into_iter().map(|it| it.2).collect()
    }

    /// The names of the routes, on their wires.
    fn pills(&self) -> Vec<Div> {
        let theme = self.theme;
        let mut pills = Vec::new();
        for node in &self.map.graph.nodes {
            let id = route_id(&node.id);
            let (Some(environment), Some((_, pill))) =
                (node.environment(), self.map.layout.routes.get(&id))
            else {
                continue;
            };
            let state = environment.route_state();
            let is_lit = self.is_lit(&id);
            let muted = theme.colors.muted_foreground;
            let border = match state {
                RouteState::InUse => theme.colors.success.opacity(0.7),
                RouteState::Trying => theme.colors.warning.opacity(0.6),
                RouteState::Down | RouteState::Idle => theme.colors.border,
            };
            pills.push(
                self.place(*pill)
                    .flex()
                    .items_center()
                    .justify_center()
                    .px(self.z(6.))
                    .rounded_full()
                    .border_1()
                    .border_color(if is_lit { border } else { border.opacity(0.5) })
                    .when(
                        matches!(state, RouteState::Down | RouteState::Idle),
                        Styled::border_dashed,
                    )
                    .bg(theme.colors.background)
                    .text_size(self.z(11.))
                    .line_height(self.z(11.))
                    .text_color(match (is_lit, state) {
                        (false, _) => muted.opacity(0.45),
                        (true, RouteState::InUse) => theme.colors.foreground,
                        (true, _) => muted,
                    })
                    .child(div().truncate().child(environment.route)),
            );
        }
        pills
    }

    /// The access of links between two environments, on their lanes.
    fn badges(&self) -> Vec<Div> {
        let (map, theme) = (self.map, self.theme);
        let mut badges = Vec::new();
        for edge in &map.graph.edges {
            let line = map.layout.links.get(&edge.id);
            let Some(badge) = line.and_then(|it| it.badge.as_ref()) else {
                continue;
            };
            let focus = Focus::Edge(edge.id.clone());
            let is_picked = self.is_picked(&focus);
            if badge.on_demand && !is_picked && map.hover.as_ref() != Some(&focus) {
                continue;
            }
            let back = map.graph.back(edge);
            let state = match back {
                Some(back) if trouble(back.state) < trouble(edge.state) => back.state,
                _ => edge.state,
            };
            let is_lit = self.is_lit(&edge.id);
            let color = if is_picked {
                theme.colors.primary
            } else if is_lit {
                health_color(state, theme)
            } else {
                theme.colors.muted_foreground.opacity(0.45)
            };
            let chip = div()
                .flex()
                .items_center()
                .gap(self.z(6.))
                .h_full()
                .max_w_full()
                .px(self.z(6.))
                .rounded_full()
                .border_1()
                .border_color(if is_picked {
                    theme.colors.primary
                } else {
                    theme.colors.border
                })
                .bg(theme.colors.card)
                .text_size(self.z(11.))
                .line_height(self.z(11.))
                .text_color(color)
                .when(back.is_some(), |it| {
                    it.child(
                        Icon::new(IconName::ArrowUpDown)
                            .size(self.z(12.))
                            .flex_none(),
                    )
                })
                .child(access_meter(&edge.link.access, self.view.scale, color))
                .child(div().truncate().child(access_label(&edge.link.access)));
            badges.push(
                self.place(badge.rect)
                    .flex()
                    .when(!badge.is_right, Styled::justify_end)
                    .child(chip),
            );
        }
        badges
    }

    /// What every machine and stack shares: its place, its ring and what a click does.
    fn stop(
        &self,
        id: &str,
        focus: Focus,
        rect: Rect,
        name: String,
        cx: &mut Context<FleetMap>,
    ) -> Stateful<Div> {
        let theme = self.theme;
        let is_over = self.dragged_from().is_some()
            && self.drop_action(id).is_some()
            && match &self.map.press {
                Some(Press::Wire { to, .. }) => rect.holds(*to),
                _ => false,
            };
        let ring = if self.is_picked(&focus) || is_over {
            Some(theme.colors.primary)
        } else {
            (self.has_keys && self.map.stop == id).then_some(theme.colors.ring)
        };
        let stop = id.to_owned();
        self.place(rect)
            .id(ElementId::Name(format!("map-{id}").into()))
            .role(Role::Button)
            .aria_label(name)
            .flex()
            .items_center()
            .cursor_pointer()
            .border_1()
            .bg(theme.colors.card)
            .when_some(ring, |it, color| {
                it.shadow(vec![BoxShadow {
                    color,
                    offset: point(px(0.), px(0.)),
                    blur_radius: px(0.),
                    spread_radius: px(2.),
                    inset: false,
                }])
            })
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                window.focus(&this.focus, cx);
                this.stop.clone_from(&stop);
                let modifiers = event.modifiers();
                if modifiers.shift || modifiers.control || modifiers.platform {
                    this.tick(&stop, cx);
                } else {
                    this.toggle(focus.clone(), window, cx);
                }
            }))
    }

    fn node(&self, node: &Node, cx: &mut Context<FleetMap>) -> Option<AnyElement> {
        let rect = self.map.layout.nodes.get(&node.id).copied()?;
        let theme = self.theme;
        let focus = Focus::Node(node.id.clone());
        let (foreground, muted) = (theme.colors.foreground, theme.colors.muted_foreground);
        let opacity = self.node_opacity(&node.id);
        let is_chip = rect.height <= CHIP_HEIGHT;
        let environment = match &node.body {
            Body::Client => {
                let element = self
                    .stop(&node.id, focus, rect, node.label.clone(), cx)
                    .gap(self.z(8.))
                    .px(self.z(14.))
                    .rounded_full()
                    .border_color(foreground.opacity(0.25))
                    .text_size(self.z(12.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(
                        Icon::new(IconName::AppWindow)
                            .size(self.z(16.))
                            .flex_none()
                            .text_color(muted),
                    )
                    .child(div().truncate().child(node.label.clone()));
                return Some(element.opacity(opacity).into_any_element());
            }
            Body::Target { .. } => {
                return Some(
                    self.target(node, rect, cx)
                        .opacity(opacity)
                        .into_any_element(),
                );
            }
            Body::Environment(environment) => environment,
        };
        let status = if is_chip {
            state_words(environment).to_owned()
        } else {
            card_status(environment)
        };
        let route = route_words(environment.route_state());
        let name = format!("{}, {status}, {}: {route}", node.label, environment.route);
        let is_off = !environment.enabled || environment.phase == Phase::Unsupported;
        let is_fault = matches!(environment.outgoing, Outgoing::Failed(_))
            && environment.phase == Phase::Connected;
        let dot = div().rounded_full().bg(phase_color(environment, theme));
        let card = self
            .stop(&node.id, focus, rect, name, cx)
            .border_color(foreground.opacity(if is_off { 0.25 } else { 0.2 }))
            .opacity(opacity);
        if is_chip {
            return Some(
                card.gap(self.z(6.))
                    .px(self.z(8.))
                    .rounded(self.z(6.))
                    .border_dashed()
                    .text_size(self.z(11.))
                    .child(dot.flex_none().size(self.z(8.)))
                    .child(div().truncate().child(node.label.clone()))
                    .into_any_element(),
            );
        }
        let dimmed = if is_off { 0.7 } else { 1. };
        let card = card
            .gap(self.z(8.))
            .px(self.z(10.))
            .rounded(self.z(8.))
            .when(is_off, Styled::border_dashed)
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(self.z(24.))
                    .rounded(self.z(6.))
                    .bg(theme.colors.muted)
                    .opacity(dimmed)
                    .child(
                        Icon::new(machine_icon(&environment.machine))
                            .size(self.z(14.))
                            .text_color(foreground.opacity(0.8)),
                    )
                    .child(
                        dot.absolute()
                            .right(self.z(-4.))
                            .bottom(self.z(-4.))
                            .size(self.z(10.))
                            .border_2()
                            .border_color(theme.colors.card),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .pr(self.z(6.))
                    .opacity(dimmed)
                    .child(
                        div()
                            .line_clamp(2)
                            .text_ellipsis()
                            .text_size(self.z(12.))
                            .line_height(self.z(16.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(node.label.clone()),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(self.z(11.))
                            .line_height(self.z(16.))
                            .text_color(if is_fault {
                                theme.colors.destructive
                            } else {
                                muted
                            })
                            .child(status),
                    ),
            );
        Some(card.into_any_element())
    }

    fn target(&self, node: &Node, rect: Rect, cx: &mut Context<FleetMap>) -> Stateful<Div> {
        let theme = self.theme;
        let incoming: Vec<&Edge> = self
            .map
            .graph
            .edges
            .iter()
            .filter(|it| it.to == node.id)
            .collect();
        // One link in names its access here. Several are told apart by the one in focus.
        let in_focus: Vec<&&Edge> = incoming
            .iter()
            .filter(|it| self.lit.is_some() && self.is_lit(&it.id))
            .collect();
        let shown = match (incoming.as_slice(), in_focus.as_slice()) {
            ([only], _) => Some(*only),
            (_, [only]) => Some(**only),
            _ => None,
        };
        let worst = incoming.iter().min_by_key(|it| trouble(it.state)).copied();
        let state = shown
            .or(worst)
            .map_or(LinkState::Reachable(None), |it| it.state);
        let is_fine = !needs_attention(state);
        let border = match state {
            LinkState::Expired | LinkState::Failing => theme.colors.destructive.opacity(0.7),
            LinkState::Unreachable => theme.colors.foreground.opacity(0.35),
            LinkState::Reachable(Some(_)) => theme.colors.warning.opacity(0.7),
            LinkState::Reachable(None) => theme.colors.border,
        };
        let detail = match shown {
            None => s::links_in(incoming.len()),
            Some(link) if is_fine => access_label(&link.link.access).to_owned(),
            Some(link) => format!(
                "{} · {}",
                access_label(&link.link.access),
                health_label(state)
            ),
        };
        let is_chip = rect.height <= CHIP_HEIGHT;
        let sources = incoming.iter().map(|it| {
            let access = access_label(&it.link.access);
            let source = self.map.graph.label(&it.from);
            format!("from {source}: {access}, {}", health_label(it.state))
        });
        let sources: Vec<String> = sources.collect();
        let name = format!(
            "{}, {}, {}",
            node.label,
            s::KNOWN_BY_LINK,
            sources.join(", ")
        );
        let focus = Focus::Node(node.id.clone());
        self.stop(&node.id, focus, rect, name, cx)
            .gap(self.z(8.))
            .px(self.z(if is_chip { 8. } else { 10. }))
            .rounded(self.z(if is_chip { 6. } else { 8. }))
            .border_color(border)
            .when(
                matches!(state, LinkState::Expired | LinkState::Unreachable),
                Styled::border_dashed,
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .justify_center()
                    .w(self.z(12.))
                    .child(health_glyph(state, self.view.scale, theme)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .truncate()
                            .text_size(self.z(if is_chip { 11. } else { 12. }))
                            .line_height(self.z(16.))
                            .when(!is_chip, |it| it.font_weight(FontWeight::MEDIUM))
                            .child(node.label.clone()),
                    )
                    .when(!is_chip, |it| {
                        it.child(
                            div()
                                .truncate()
                                .text_size(self.z(11.))
                                .line_height(self.z(16.))
                                .text_color(if is_fine {
                                    theme.colors.muted_foreground
                                } else {
                                    health_color(state, theme)
                                })
                                .child(detail),
                        )
                    }),
            )
            .children(shown.filter(|_| !is_chip).map(|link| {
                let color = theme.colors.foreground.opacity(0.7);
                access_meter(&link.link.access, self.view.scale, color)
            }))
    }

    fn stack(&self, stack: &Stack, cx: &mut Context<FleetMap>) -> Option<Div> {
        let place = self.map.layout.stacks.get(&stack.id)?;
        let theme = self.theme;
        let face = place.face;
        let (foreground, muted) = (theme.colors.foreground, theme.colors.muted_foreground);
        let count = stack.members.len();
        let group = stack.group.map(group_label);
        let title = group.map_or_else(|| stack.range.clone(), str::to_owned);
        let holds_picked = matches!(
            &self.map.picked,
            Some(Focus::Node(id)) if stack.members.contains(id)
                && !self.map.layout.nodes.contains_key(id)
        );
        let small = |text: String| {
            div()
                .truncate()
                .text_size(self.z(11.))
                .line_height(self.z(16.))
                .text_color(muted)
                .child(text)
        };
        let is_partial = stack.is_partial();
        let border = if is_partial {
            theme.colors.warning.opacity(0.6)
        } else if holds_picked {
            theme.colors.primary
        } else {
            foreground.opacity(0.25)
        };
        let detail = match (group, stack.sources.as_slice()) {
            (Some(_), _) => small(stack.range.clone()),
            (None, [(_, access)]) => div()
                .flex()
                .items_center()
                .gap(self.z(6.))
                .child(access_meter(
                    access,
                    self.view.scale,
                    foreground.opacity(0.7),
                ))
                .child(small(s::machines(count))),
            _ => small(s::machines(count)),
        };
        let share = stack.reachable as f32 / count as f32;
        let partial = is_partial.then(|| {
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(self.z(6.))
                .h(self.z(STACK_PARTIAL))
                .px(self.z(10.))
                .bg(theme.colors.warning.opacity(0.16))
                .text_size(self.z(11.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(
                    Icon::new(IconName::TriangleAlert)
                        .size(self.z(12.))
                        .flex_none()
                        .text_color(theme.colors.warning),
                )
                .child(div().flex_none().child(s::answering(stack.reachable)))
                .child(
                    div()
                        .flex_1()
                        .h(self.z(4.))
                        .rounded_full()
                        .bg(theme.colors.warning.opacity(0.25))
                        .child(
                            div()
                                .h_full()
                                .w(relative(share))
                                .rounded_full()
                                .bg(theme.colors.warning),
                        ),
                )
        });
        let name = format!("{title}, {}", s::machines(count));
        let card = self
            .stop(&stack.id, Focus::Stack(stack.id.clone()), face, name, cx)
            .flex_col()
            .items_stretch()
            .overflow_hidden()
            .rounded(self.z(8.))
            .border_color(border)
            .when(group.is_some(), Styled::border_dashed)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .justify_center()
                    .pl(self.z(10.))
                    .pr(self.z(32.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(self.z(6.))
                            .text_size(self.z(12.))
                            .line_height(self.z(16.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(div().truncate().child(title))
                            .when(group.is_some(), |it| {
                                it.child(
                                    div()
                                        .flex_none()
                                        .px(self.z(6.))
                                        .rounded_full()
                                        .bg(theme.colors.muted)
                                        .text_size(self.z(11.))
                                        .text_color(muted)
                                        .child(count.to_string()),
                                )
                            }),
                    )
                    .child(detail),
            )
            .children(partial);
        // The sheets behind a closed stack.
        let sheets = [8., 4.].into_iter().filter(|_| !stack.is_open).map(|lift| {
            let sheet = Rect {
                x: face.x + lift,
                y: face.y - lift,
                ..face
            };
            self.place(sheet)
                .rounded(self.z(8.))
                .border_1()
                .border_color(theme.colors.border)
                .bg(theme.colors.card)
                .when(group.is_some(), Styled::border_dashed)
        });
        let tray = place.tray.map(|tray| {
            self.place(tray)
                .rounded(self.z(12.))
                .border_1()
                .border_color(theme.colors.border.opacity(0.7))
                .bg(foreground.opacity(0.03))
        });
        let height = face.height - if is_partial { STACK_PARTIAL } else { 0. };
        let button = Rect {
            x: face.x + face.width - 28.,
            y: face.y + height / 2. - 11.,
            width: 22.,
            height: 22.,
        };
        let (icon, label) = if stack.is_open {
            (IconName::FoldVertical, s::COLLAPSE)
        } else {
            (IconName::UnfoldVertical, s::SHOW_ON_MAP)
        };
        let id = stack.id.clone();
        let toggle = self
            .place(button)
            .id(ElementId::Name(format!("map-toggle-{id}").into()))
            .role(Role::Button)
            .aria_label(label)
            .aria_expanded(stack.is_open)
            .flex()
            .items_center()
            .justify_center()
            .rounded(self.z(6.))
            .cursor_pointer()
            .text_color(muted)
            .hover(|it| it.bg(theme.colors.accent).text_color(foreground))
            .child(Icon::new(icon).size(self.z(14.)))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_stack(&id, cx)));
        // The rest are never drawn: the details list every machine.
        let more = place.more.map(|rect| {
            let focus = Focus::Stack(stack.id.clone());
            self.place(rect)
                .id(ElementId::Name(format!("map-more-{}", stack.id).into()))
                .role(Role::Button)
                .flex()
                .items_center()
                .px(self.z(8.))
                .rounded(self.z(6.))
                .border_1()
                .border_dashed()
                .border_color(foreground.opacity(0.3))
                .cursor_pointer()
                .text_size(self.z(11.))
                .text_color(muted)
                .child(s::more(count - stack.shown().len()))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.select(Some(focus.clone()), window, cx);
                }))
        });
        Some(
            div()
                .opacity(self.stack_opacity(stack))
                .children(sheets)
                .children(tray)
                .child(card)
                .child(toggle)
                .children(more),
        )
    }

    /// The plus that starts a link, on the right edge of an environment.
    fn handle(&self, node: &Node, cx: &mut Context<FleetMap>) -> Option<Stateful<Div>> {
        let environment = node.environment()?;
        let (x, y) = *self.map.layout.handles.get(&node.id)?;
        if environment.linking() != Linking::Ready {
            return None;
        }
        let rect = Rect {
            x: x - 9.,
            y: y - 9.,
            width: 18.,
            height: 18.,
        };
        let source = node.id.clone();
        let theme = self.theme;
        Some(
            self.place(rect)
                .id(ElementId::Name(format!("map-handle-{}", node.id).into()))
                .role(Role::Button)
                .aria_label(s::link_from(&node.label))
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .cursor(CursorStyle::Crosshair)
                .bg(theme.colors.primary)
                .text_color(theme.colors.primary_foreground)
                .opacity(self.node_opacity(&node.id))
                .child(Icon::new(IconName::Plus).size(self.z(12.)))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        this.press = Some(Press::Wire {
                            source: source.clone(),
                            from: (x, y),
                            to: (x, y),
                            is_moved: false,
                        });
                        cx.notify();
                    }),
                ),
        )
    }

    fn ticks(&self) -> Vec<Div> {
        let color = self.theme.colors.primary;
        let nodes = &self.map.layout.nodes;
        let rects = self.map.ticked.iter().filter_map(|id| nodes.get(id));
        rects
            .map(|rect| {
                let around = Rect {
                    x: rect.x - 3.,
                    y: rect.y - 3.,
                    width: rect.width + 6.,
                    height: rect.height + 6.,
                };
                self.place(around)
                    .rounded(self.z(12.))
                    .border_2()
                    .border_color(color)
                    .bg(color.opacity(0.06))
                    .child(
                        div()
                            .absolute()
                            .top(self.z(-8.))
                            .left(self.z(-8.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(self.z(16.))
                            .rounded_full()
                            .bg(color)
                            .text_color(self.theme.colors.primary_foreground)
                            .child(Icon::new(IconName::Check).size(self.z(10.))),
                    )
            })
            .collect()
    }

    /// What a drop would do, beside the pointer.
    fn hint(&self) -> Option<Div> {
        self.dragged_from()?;
        let Some(Press::Wire { to, .. }) = &self.map.press else {
            return None;
        };
        let target = self.map.layout.at(*to);
        let label = target.map_or("", |id| self.map.graph.label(id));
        let words = match target.and_then(|id| self.drop_action(id)) {
            None => s::DROP.to_owned(),
            Some(Action::Batch(machines)) => s::link_to_several(machines.len()),
            Some(Action::CodeOnly(machines)) => s::need_codes(machines.len()),
            Some(Action::One { path, renews, .. }) => {
                s::link_to(label, renews, path == graph::Path::PairingCode)
            }
        };
        let at = self.view.to_screen(Rect {
            x: to.0,
            y: to.1,
            ..Rect::default()
        });
        let theme = self.theme;
        Some(
            div()
                .absolute()
                .left(px(at.x + 14.))
                .top(px(at.y + 14.))
                .rounded(theme.sizes.radius_md)
                .border_1()
                .border_color(theme.colors.border)
                .bg(theme.colors.popover)
                .px_2()
                .py_1()
                .whitespace_nowrap()
                .text_size(theme.typography.text_2xs)
                .child(words),
        )
    }

    fn titles(&self) -> Vec<Div> {
        let layout = &self.map.layout;
        [
            (Some(0.), s::THIS_APP),
            (layout.environments_x, s::ENVIRONMENTS),
            (layout.targets_x, s::LINKED_MACHINES),
        ]
        .into_iter()
        .filter_map(|(x, title)| {
            let rect = Rect {
                x: x?,
                y: 0.,
                width: 160.,
                height: 16.,
            };
            Some(
                self.place(rect)
                    .whitespace_nowrap()
                    .text_size(self.z(11.))
                    .line_height(self.z(16.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(self.theme.colors.muted_foreground)
                    .child(title),
            )
        })
        .collect()
    }
}

impl Render for FleetMap {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let frame = self.frame();
        let query = self.query.read(cx).value();
        let scene = frame.map(|(_, _, view)| {
            let focus = match self.press {
                Some(Press::Wire { .. }) => None,
                _ => self.hover.as_ref().or(self.picked.as_ref()),
            };
            Scene {
                map: self,
                theme: &theme,
                view,
                lit: focus.map(|it| graph::neighborhood(&self.graph, &self.stacks, it)),
                found: (!query.trim().is_empty())
                    .then(|| self.graph.search(&query).into_iter().collect()),
                has_keys: self.focus.is_focused(window),
            }
        });
        let strokes = scene.as_ref().map(Scene::strokes).unwrap_or_default();
        let mut parts: Vec<AnyElement> = Vec::new();
        if let Some(scene) = &scene {
            parts.extend(
                scene
                    .titles()
                    .into_iter()
                    .map(IntoElement::into_any_element),
            );
            parts.extend(scene.pills().into_iter().map(IntoElement::into_any_element));
            parts.extend(
                scene
                    .badges()
                    .into_iter()
                    .map(IntoElement::into_any_element),
            );
            for stack in &self.stacks {
                parts.extend(scene.stack(stack, cx).map(IntoElement::into_any_element));
            }
            for node in &self.graph.nodes {
                parts.extend(scene.node(node, cx));
                parts.extend(scene.handle(node, cx).map(IntoElement::into_any_element));
            }
            parts.extend(scene.ticks().into_iter().map(IntoElement::into_any_element));
            parts.extend(scene.hint().map(IntoElement::into_any_element));
        }
        if let Some(Press::Box { from, to }) = &self.press {
            let color = theme.colors.primary;
            let area = div()
                .absolute()
                .left(px(from.0.min(to.0)))
                .top(px(from.1.min(to.1)))
                .w(px((from.0 - to.0).abs()))
                .h(px((from.1 - to.1).abs()))
                .rounded_sm()
                .border_1()
                .border_color(color)
                .bg(color.opacity(0.1));
            parts.push(area.into_any_element());
        }
        let wire = match &self.press {
            Some(Press::Wire {
                from,
                to,
                is_moved: true,
                ..
            }) => Some((*from, *to)),
            _ => None,
        };
        let view = frame.map(|it| it.2);
        let held = self.bounds.clone();
        let (sized, moved, released) = (cx.weak_entity(), cx.weak_entity(), cx.weak_entity());
        let (dots, primary) = (theme.colors.border, theme.colors.primary);
        let drawing = canvas(
            move |bounds, window, cx| {
                if held.replace(bounds).size != bounds.size {
                    window.defer(cx, move |_, cx| {
                        let _ = sized.update(cx, Self::sized);
                    });
                }
            },
            move |bounds, (), window, _| {
                let Some(view) = view else {
                    return;
                };
                let paint = Paint {
                    origin: bounds.origin,
                    view,
                };
                paint.grid(bounds.size, dots, window);
                for stroke in &strokes {
                    let Stroke {
                        path,
                        color,
                        width,
                        dash,
                        arrow,
                    } = stroke;
                    paint.line(path.start, &path.steps, *color, *width, dash, window);
                    if let Some(tip) = arrow {
                        paint.arrow(*tip, *color, window);
                    }
                }
                if let Some((from, to)) = wire {
                    let curve = Step::Curve((from.0 + 48., from.1), (to.0 - 48., to.1), to);
                    paint.line(from, &[curve], primary, 1.75, &[5., 4.], window);
                }
                // A drag goes on outside the canvas, so it listens to the whole window.
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture {
                        let _ = moved.update(cx, |this, cx| this.moved(event.position, cx));
                    }
                });
                window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                    if phase == DispatchPhase::Capture {
                        let _ = released.update(cx, |this, cx| {
                            if this.press.is_some() {
                                this.released(event.position, window, cx);
                            }
                        });
                    }
                });
            },
        )
        .absolute()
        .inset_0()
        .size_full();
        let cursor = match (&self.press, &self.hover) {
            (Some(Press::Pan { is_moved: true, .. }), _) => CursorStyle::ClosedHand,
            (Some(Press::Wire { .. }), _) => CursorStyle::Crosshair,
            (None, Some(_)) => CursorStyle::PointingHand,
            _ => CursorStyle::OpenHand,
        };
        let height = frame.map_or(CANVAS_MIN, |it| it.1);
        div()
            .flex()
            .flex_col()
            .w_full()
            .child(self.toolbar(&theme, cx))
            .children(self.code_notice(&theme, cx))
            .child(
                div()
                    .id("environments-map")
                    .test_support()
                    .track_focus(&self.focus)
                    .tab_index(0)
                    .role(Role::Group)
                    .aria_label(format!("{}. {}", s::NAME, s::HOW_TO))
                    .relative()
                    .w_full()
                    .h(px(height))
                    .overflow_hidden()
                    .bg(theme.colors.background.opacity(0.5))
                    .cursor(cursor)
                    .on_mouse_down(MouseButton::Left, cx.listener(Self::pressed))
                    .on_scroll(cx.listener(|this, event: &ScrollEvent, _, cx| {
                        // Plain scrolling stays the page's.
                        if !event.modifiers.control && !event.modifiers.platform {
                            return;
                        }
                        cx.stop_propagation();
                        let by = f32::from(event.delta.pixel_delta(px(20.)).y);
                        let anchor = this.local(event.position);
                        this.zoom((by * 0.01).exp(), Some(anchor), cx);
                    }))
                    .on_key_down(cx.listener(Self::key_down))
                    .child(drawing)
                    .children(parts),
            )
            .child(self.foot(&theme, cx))
    }
}

impl Paint {
    /// The dots behind the map, which move and scale with it.
    fn grid(&self, size: Size<Pixels>, color: Hsla, window: &mut Window) {
        let step = 24. * self.view.scale;
        let (width, height) = (f32::from(size.width), f32::from(size.height));
        let mut y = self.view.y.rem_euclid(step);
        while y < height {
            let mut x = self.view.x.rem_euclid(step);
            while x < width {
                let dot = Bounds {
                    origin: self.origin + point(px(x - 1.), px(y - 1.)),
                    size: gpui_kit::size(px(2.), px(2.)),
                };
                window.paint_quad(fill(dot, color).corner_radii(px(1.)));
                x += step;
            }
            y += step;
        }
    }
}
