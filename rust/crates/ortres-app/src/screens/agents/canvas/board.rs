//! The canvas itself (`AgentCanvas.tsx`): cards to move, links between them, and a view to pan
//! and zoom. It is drawn again only after a change.

use std::cell::Cell;
use std::collections::HashSet;
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use super::super::kit::{self, pressable};
use super::super::strings::with;
use super::super::workspace::document::{
    self as document, Status, flag, list, number, some_text, text,
};
use super::super::workspace::providers::{harness_label, model_label};
use super::super::workspace::{Conversation, Workspace, new_id, runs, workflow};
use super::geometry::{self, Rect, Route, Spot, Step, View};
use super::strings as s;
use crate::theme::{AGENT_COLORS, Theme};

/// How long the view rests before it is saved.
const SAVE_VIEW_AFTER: Duration = Duration::from_millis(400);

/// Asked for by a double click or a button of a card.
pub struct Open(pub String);

/// What the held mouse button does.
enum Press {
    Card {
        id: String,
        from: Spot,
        at: Spot,
        to: Option<Spot>,
    },
    Pan {
        from: Spot,
        view: View,
    },
    /// A new link that follows the pointer, in canvas units.
    Wire {
        source: String,
        from: Spot,
        to: Spot,
    },
    Marquee {
        from: Spot,
        to: Spot,
        additive: bool,
    },
    Link(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Fit {
    Done,
    /// Only when the saved view shows no card.
    IfAway,
    Always,
}

pub struct Board {
    workspace: Entity<Workspace>,
    scope: Conversation,
    /// Another document to draw, which nothing can change.
    preview: Option<Rc<Value>>,
    pub locked: bool,
    pub connect: bool,
    pub dependencies_only: bool,
    /// Draws the keys of the designer too: Delete unlinks and Ctrl+A selects all.
    pub designs: bool,
    pub selected: HashSet<String>,
    pub active: Option<String>,
    source: Option<String>,
    view: View,
    size: Rc<Cell<Bounds<Pixels>>>,
    fit: Fit,
    press: Option<Press>,
    space: bool,
    over_link: bool,
    focus: FocusHandle,
    save: Option<Task<()>>,
    _workspace: Subscription,
}

impl EventEmitter<Open> for Board {}

struct Link {
    id: String,
    route: Route,
    color: Hsla,
    dash: Option<[f32; 2]>,
    opacity: f32,
    label: Option<String>,
    name: String,
}

pub(super) fn link_color(kind: &str, theme: &Theme) -> Hsla {
    let index = match kind {
        "dependency" => 2,
        "communication" => 4,
        "result" => 1,
        _ => 0,
    };
    kit::stored_color(AGENT_COLORS[index], theme)
}

impl Board {
    pub fn new(workspace: Entity<Workspace>, scope: Conversation, cx: &mut Context<Self>) -> Self {
        let follow = cx.observe(&workspace, |_, _, cx| cx.notify());
        let view = View::saved(&workspace.read(cx).doc()["viewport"]);
        Self {
            workspace,
            scope,
            preview: None,
            locked: false,
            connect: false,
            dependencies_only: false,
            designs: false,
            selected: HashSet::new(),
            active: None,
            source: None,
            view,
            size: Rc::default(),
            fit: Fit::IfAway,
            press: None,
            space: false,
            over_link: false,
            focus: cx.focus_handle(),
            save: None,
            _workspace: follow,
        }
    }

    /// Draws `doc` instead of the workspace, only to look at.
    pub fn preview(&mut self, doc: Rc<Value>, cx: &mut Context<Self>) {
        self.preview = Some(doc);
        self.locked = true;
        self.fit(cx);
    }

    pub fn zoom(&self) -> f32 {
        self.view.zoom
    }

    fn doc<'a>(&'a self, cx: &'a App) -> &'a Value {
        match &self.preview {
            Some(doc) => doc,
            None => self.workspace.read(cx).doc(),
        }
    }

    fn agents<'a>(&'a self, cx: &'a App) -> Vec<&'a Value> {
        workflow::agents_in(self.doc(cx), &self.scope)
    }

    /// The team of the canvas while its cards are folded into one.
    fn folded(&self, cx: &App) -> bool {
        matches!(&self.scope, Conversation::Team(id)
            if document::group(self.doc(cx), id).is_some_and(|group| flag(group, "collapsed")))
    }

    /// Where a card lies, with the place it is dragged to.
    fn card(&self, agent: &Value) -> Rect {
        let mut card = geometry::card(agent);
        if let Some(Press::Card {
            id, to: Some(to), ..
        }) = &self.press
            && id == text(agent, "id")
        {
            (card.x, card.y) = *to;
        }
        card
    }

    fn cards(&self, cx: &App) -> Vec<Rect> {
        if self.folded(cx) {
            return Vec::new();
        }
        self.agents(cx)
            .into_iter()
            .map(|agent| self.card(agent))
            .collect()
    }

    fn extent(&self) -> Spot {
        let size = self.size.get().size;
        (f32::from(size.width), f32::from(size.height))
    }

    fn local(&self, position: Point<Pixels>) -> Spot {
        let origin = self.size.get().origin;
        (
            f32::from(position.x - origin.x),
            f32::from(position.y - origin.y),
        )
    }

    pub fn fit(&mut self, cx: &mut Context<Self>) {
        self.fit = Fit::Always;
        self.laid_out(cx);
    }

    /// The canvas got a size; a fit that waited for it happens now.
    fn laid_out(&mut self, cx: &mut Context<Self>) {
        let size = self.extent();
        if size.0 > 0. && size.1 > 0. {
            let cards = self.cards(cx);
            let away = self.fit == Fit::Always
                || self.fit == Fit::IfAway && !self.view.shows_any(&cards, size);
            if away && let Some(view) = View::fitting(&cards, size) {
                self.set_view(view, cx);
            }
            self.fit = Fit::Done;
        }
        cx.notify();
    }

    pub fn zoom_by(&mut self, factor: f32, cx: &mut Context<Self>) {
        self.set_view(self.view.zoomed(factor), cx);
    }

    fn set_view(&mut self, view: View, cx: &mut Context<Self>) {
        self.view = view;
        cx.notify();
        if self.preview.is_some() {
            return;
        }
        self.save = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_VIEW_AFTER).await;
            let _ = this.update(cx, |this, cx| {
                let View { x, y, zoom } = this.view;
                let viewport = json!({ "x": x, "y": y, "zoom": zoom });
                this.workspace.update(cx, |workspace, cx| {
                    workspace.edit(move |doc| doc["viewport"] = viewport.clone(), cx);
                });
            });
        }));
    }

    /// `toggleSelected`
    pub fn select(&mut self, id: &str, additive: bool, cx: &mut Context<Self>) {
        if !additive {
            self.selected.clear();
            self.selected.insert(id.to_owned());
        } else if !self.selected.remove(id) {
            self.selected.insert(id.to_owned());
        }
        self.active = Some(id.to_owned());
        cx.notify();
    }

    pub fn select_only(&mut self, id: Option<&str>, cx: &mut Context<Self>) {
        self.selected = id.map(str::to_owned).into_iter().collect();
        self.active = id.map(str::to_owned);
        cx.notify();
    }

    pub fn set_connect(&mut self, on: bool, cx: &mut Context<Self>) {
        self.connect = on;
        self.source = None;
        cx.notify();
    }

    pub fn unlink_selected(&mut self, cx: &mut Context<Self>) {
        let Conversation::Team(team) = self.scope.clone() else {
            return;
        };
        if self.locked {
            return;
        }
        let selected = self.selected.clone();
        self.workspace.update(cx, |workspace, cx| {
            workspace.edit(move |doc| workflow::unlink(doc, &team, &selected), cx);
        });
    }

    fn link(&mut self, source: &str, target: &str, cx: &mut Context<Self>) {
        if self.locked || source == target {
            return;
        }
        let (id, source, target) = (new_id(), source.to_owned(), target.to_owned());
        self.workspace.update(cx, |workspace, cx| {
            workspace.edit(move |doc| workflow::connect(doc, &id, &source, &target), cx);
        });
    }

    fn remove_link(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.locked {
            return;
        }
        let id = id.to_owned();
        self.workspace.update(cx, |workspace, cx| {
            workspace.edit(move |doc| workflow::disconnect(doc, &id), cx);
        });
    }

    /// A card was picked to link from, or to.
    fn pick_end(&mut self, id: &str, cx: &mut Context<Self>) {
        match self.source.take() {
            None => {
                self.source = Some(id.to_owned());
                self.select(id, true, cx);
            }
            Some(source) if source == id => self.source = Some(source),
            Some(source) => self.link(&source, id, cx),
        }
        cx.notify();
    }

    fn press_card(&mut self, id: &str, event: &MouseDownEvent, cx: &mut Context<Self>) {
        if self.connect && !self.locked {
            self.pick_end(id, cx);
            return;
        }
        if event.click_count == 2 {
            self.press = None;
            self.select(id, false, cx);
            cx.emit(Open(id.to_owned()));
            return;
        }
        self.select(id, event.modifiers.shift, cx);
        let Some(agent) = document::agent(self.doc(cx), id) else {
            return;
        };
        let card = geometry::card(agent);
        self.press = Some(Press::Card {
            id: id.to_owned(),
            from: self.local(event.position),
            at: (card.x, card.y),
            to: None,
        });
    }

    fn press_canvas(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus, cx);
        let spot = self.local(event.position);
        if event.button == MouseButton::Middle || self.space {
            self.press = Some(Press::Pan {
                from: spot,
                view: self.view,
            });
            return;
        }
        let inside = self.view.inside(spot);
        let theme = Theme::installed(cx).clone();
        if let Some(link) = self
            .links(&theme, cx)
            .into_iter()
            .rfind(|link| link.route.is_hit(inside))
        {
            self.press = Some(Press::Link(link.id));
            return;
        }
        let additive = event.modifiers.shift;
        if !additive {
            self.select_only(None, cx);
        }
        self.press = Some(Press::Marquee {
            from: inside,
            to: inside,
            additive,
        });
    }

    fn moved(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let spot = self.local(position);
        let (view, locked) = (self.view, self.locked);
        let inside = view.inside(spot);
        match &mut self.press {
            None => {
                let theme = Theme::installed(cx).clone();
                let over = !locked
                    && self
                        .links(&theme, cx)
                        .iter()
                        .any(|link| link.route.is_hit(inside));
                if over != self.over_link {
                    self.over_link = over;
                    cx.notify();
                }
                return;
            }
            Some(Press::Card { from, at, to, .. }) => {
                let by = ((spot.0 - from.0) / view.zoom, (spot.1 - from.1) / view.zoom);
                if !locked && (to.is_some() || by.0.abs() > 2. || by.1.abs() > 2.) {
                    *to = Some((at.0 + by.0, at.1 + by.1));
                }
            }
            Some(Press::Pan { from, view }) => {
                self.view.x = view.x + spot.0 - from.0;
                self.view.y = view.y + spot.1 - from.1;
            }
            Some(Press::Wire { to, .. } | Press::Marquee { to, .. }) => *to = inside,
            Some(Press::Link(_)) => return,
        }
        cx.notify();
    }

    fn released(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let inside = self.view.inside(self.local(position));
        match self.press.take() {
            None => return,
            Some(Press::Card {
                id, to: Some(to), ..
            }) => {
                let patch = json!({ "x": to.0.round() as i64, "y": to.1.round() as i64 });
                self.workspace
                    .update(cx, |workspace, cx| workspace.update_agent(&id, patch, cx));
            }
            Some(Press::Card { .. }) => {}
            Some(Press::Pan { .. }) => self.set_view(self.view, cx),
            Some(Press::Wire { source, .. }) => {
                let target = self
                    .agents(cx)
                    .into_iter()
                    .rfind(|agent| self.card(agent).contains(inside))
                    .map(|agent| text(agent, "id").to_owned());
                if let Some(target) = target {
                    self.link(&source, &target, cx);
                }
            }
            Some(Press::Marquee { from, additive, .. }) => {
                let area = Rect::between(from, inside);
                let hits: Vec<String> = self
                    .agents(cx)
                    .into_iter()
                    .filter(|agent| self.card(agent).touches(area))
                    .map(|agent| text(agent, "id").to_owned())
                    .collect();
                for (index, id) in hits.iter().enumerate() {
                    self.select(id, index > 0 || additive, cx);
                }
            }
            Some(Press::Link(id)) => {
                let theme = Theme::installed(cx).clone();
                let still = self
                    .links(&theme, cx)
                    .iter()
                    .any(|link| link.id == id && link.route.is_hit(inside));
                if still {
                    self.remove_link(&id, cx);
                }
            }
        }
        cx.notify();
    }

    fn key_down(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        match key {
            "space" => self.space = true,
            "delete" | "backspace" if self.designs && !self.selected.is_empty() => {
                self.unlink_selected(cx);
            }
            "a" if self.designs && event.keystroke.modifiers.secondary(cx) => {
                self.selected = self
                    .agents(cx)
                    .into_iter()
                    .map(|agent| text(agent, "id").to_owned())
                    .collect();
                cx.notify();
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    fn links(&self, theme: &Theme, cx: &App) -> Vec<Link> {
        if self.folded(cx) {
            return Vec::new();
        }
        let doc = self.doc(cx);
        let agents = self.agents(cx);
        let links = workflow::links_of(doc, &agents);
        let lanes = geometry::lanes(&links);
        links
            .into_iter()
            .filter_map(|edge| {
                let end = |key: &str| {
                    agents
                        .iter()
                        .copied()
                        .find(|agent| text(agent, "id") == text(edge, key))
                };
                let (source, target) = (end("source")?, end("target")?);
                let id = text(edge, "id");
                let kind = text(edge, "kind");
                let names = with(s::REMOVE_LINK, "source", text(source, "name"));
                let dimmed = self.dependencies_only && !matches!(kind, "dependency" | "result");
                Some(Link {
                    id: id.to_owned(),
                    route: geometry::route(
                        self.card(source),
                        self.card(target),
                        lanes.get(id).copied().unwrap_or_default(),
                    ),
                    color: link_color(kind, theme),
                    dash: match kind {
                        "communication" => Some([5., 6.]),
                        "dependency" => Some([2., 5.]),
                        _ => None,
                    },
                    opacity: if dimmed { 0.18 } else { 0.95 },
                    label: geometry::link_label(edge),
                    name: with(&names, "target", text(target, "name")),
                })
            })
            .collect()
    }

    /// The team's frame, the links and what the mouse draws, under the cards.
    fn drawing(
        &self,
        frame: Option<(Rect, Hsla)>,
        links: &[Link],
        theme: &Theme,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let (view, primary) = (self.view, theme.colors.primary);
        let links: Vec<_> = links
            .iter()
            .map(|link| (link.route, link.color.opacity(link.opacity), link.dash))
            .collect();
        let wire = match &self.press {
            Some(Press::Wire { from, to, .. }) => Some((*from, *to)),
            _ => None,
        };
        let held = self.size.clone();
        let (sized, board) = (cx.weak_entity(), cx.weak_entity());
        canvas(
            move |bounds, window, cx| {
                if held.replace(bounds) != bounds {
                    window.defer(cx, move |_, cx| {
                        let _ = sized.update(cx, Self::laid_out);
                    });
                }
            },
            move |bounds, (), window, _| {
                let paint = Paint {
                    origin: bounds.origin,
                    view,
                };
                if let Some((frame, color)) = frame {
                    paint.frame(frame, color, window);
                }
                for (route, color, dash) in links {
                    paint.link(&route, color, dash, window);
                }
                if let Some((from, to)) = wire {
                    paint.wire(from, to, primary, window);
                }
                // A drag goes on outside the canvas, so it listens to the whole window.
                let released = board.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture {
                        let _ = board.update(cx, |board, cx| {
                            if board.press.is_some() {
                                board.moved(event.position, cx);
                            }
                        });
                    }
                });
                window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture {
                        let _ = released.update(cx, |board, cx| board.released(event.position, cx));
                    }
                });
            },
        )
        .absolute()
        .inset_0()
        .size_full()
    }

    fn draw_card(&self, agent: &Value, theme: &Theme, cx: &Context<Self>) -> AnyElement {
        let zoom = self.view.zoom;
        let z = |length: f32| px(length * zoom);
        let doc = self.doc(cx);
        let typography = &theme.typography;
        let (tiny, small) = (typography.text_4xs * zoom, typography.text_3xs * zoom);
        let muted = theme.colors.muted_foreground;
        let id = text(agent, "id").to_owned();
        let name = text(agent, "name").to_owned();
        let color = kit::stored_color(text(agent, "color"), theme);
        let place = self.view.on_screen(self.card(agent));
        let is_selected = self.selected.contains(&id);
        let is_active = self.active.as_deref() == Some(&id);
        let status = Status::parse(text(agent, "status"));
        let is_source = self.source.as_deref() == Some(&id);
        let head = div()
            .flex()
            .items_start()
            .gap(z(8.))
            .min_w_0()
            .px(z(12.))
            .pt(z(8.))
            .child(
                div()
                    .mt(z(2.))
                    .child(kit::card_avatar(agent, z(28.), zoom, theme)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(z(6.))
                            .min_w_0()
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(z(14.))
                                    .line_height(z(20.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(name.clone()),
                            )
                            .when(is_source, |this| {
                                this.child(
                                    div()
                                        .rounded(z(4.))
                                        .bg(theme.colors.muted)
                                        .px(z(4.))
                                        .text_size(tiny)
                                        .text_color(muted)
                                        .child(s::SOURCE),
                                )
                            }),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(small)
                            .line_height(z(14.))
                            .text_color(muted)
                            .child(text(agent, "role").to_owned()),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(z(4.))
                    .rounded_full()
                    .border_1()
                    .border_color(theme.colors.border)
                    .bg(theme.colors.muted.opacity(0.6))
                    .px(z(6.))
                    .py(z(2.))
                    .text_size(tiny)
                    .line_height(z(8.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.colors.foreground.opacity(0.75))
                    .child(kit::dot(status.color(theme)).size(z(6.)))
                    .child(status.label()),
            );
        let body = (!flag(agent, "collapsed")).then(|| {
            let about = some_text(agent, "specialization")
                .or_else(|| some_text(agent, "instructions"))
                .unwrap_or(s::NO_SPECIALIZATION)
                .to_owned();
            let done = number(agent, "progress") as f32;
            let bar = match status {
                Status::Failed | Status::Blocked => Status::Failed.color(theme),
                Status::Completed => Status::Completed.color(theme),
                _ => color,
            };
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .px(z(12.))
                .pt(z(8.))
                .text_color(muted)
                .child(
                    div()
                        .line_clamp(2)
                        .text_ellipsis()
                        .text_size(typography.text_2xs * zoom)
                        .line_height(relative(1.375))
                        .child(about),
                )
                .child(
                    div()
                        .mt(z(8.))
                        .flex()
                        .items_center()
                        .gap(z(8.))
                        .text_size(small)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(text(agent, "currentTask").to_owned()),
                        )
                        .child(div().flex_none().child(format!("{done}%"))),
                )
                .child(
                    div()
                        .mt(z(4.))
                        .h(z(4.))
                        .flex_none()
                        .overflow_hidden()
                        .rounded_full()
                        .bg(theme.colors.muted)
                        .child(
                            div()
                                .h_full()
                                .rounded_full()
                                .bg(bar)
                                .w(relative((done / 100.).clamp(0., 1.))),
                        ),
                )
                .child(div().flex_1())
                .child(self.draw_foot(agent, doc, theme, cx))
        });
        let (dragged, linked) = (id.clone(), id.clone());
        let handle = pressable(SharedString::from(format!("node-link-{id}")), theme)
            .aria_label(with(s::CONNECT_FROM, "agent", &name))
            .absolute()
            .right(z(-8.))
            .top(z(place.height / zoom / 2. - 10.))
            .size(z(20.))
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .border_color(theme.colors.border)
            .bg(theme.colors.card)
            .opacity(0.)
            .group_hover(id.clone(), |style| style.opacity(1.))
            .focus_visible(|style| style.opacity(1.))
            .child(kit::dot(color).size(z(6.)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    if this.locked {
                        return;
                    }
                    let Some(agent) = document::agent(this.doc(cx), &dragged) else {
                        return;
                    };
                    let card = this.card(agent);
                    this.press = Some(Press::Wire {
                        source: dragged.clone(),
                        from: (card.x + card.width, card.y + card.height / 2.),
                        to: this.view.inside(this.local(event.position)),
                    });
                    cx.notify();
                }),
            )
            .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                if matches!(event, ClickEvent::Keyboard(_)) && !this.locked {
                    this.pick_end(&linked, cx);
                }
            }));
        let pressed = id.clone();
        let face = div()
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .rounded(z(12.))
            .border_1()
            .border_color(if is_selected || is_active {
                color
            } else {
                theme.colors.border
            })
            .when(is_selected, |this| {
                this.shadow(vec![BoxShadow {
                    color,
                    offset: point(px(0.), px(0.)),
                    blur_radius: px(0.),
                    spread_radius: z(2.),
                    inset: false,
                }])
            })
            .when(!is_selected, |this| this.shadow_lg())
            .bg(theme.colors.card)
            .child(div().h(z(2.)).w_full().flex_none().bg(linear_gradient(
                90.,
                linear_color_stop(color, 0.),
                linear_color_stop(color.opacity(0.), 1.),
            )))
            .child(head)
            .children(body);
        div()
            .id(SharedString::from(format!("node-{id}")))
            .test_support()
            .group(id)
            .block_mouse_except_scroll()
            .absolute()
            .left(px(place.x))
            .top(px(place.y))
            .w(px(place.width))
            .h(px(place.height))
            .child(face)
            .when(self.preview.is_none(), |this| this.child(handle))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event, window, cx| {
                    cx.stop_propagation();
                    window.focus(&this.focus, cx);
                    this.press_card(&pressed, event, cx);
                }),
            )
            .into_any_element()
    }

    fn draw_foot(&self, agent: &Value, doc: &Value, theme: &Theme, cx: &Context<Self>) -> Div {
        let zoom = self.view.zoom;
        let z = |length: f32| px(length * zoom);
        let id = text(agent, "id");
        let children = list(doc, "agents")
            .iter()
            .filter(|other| some_text(other, "parentId") == Some(id))
            .count();
        let waits = list(doc, "edges")
            .iter()
            .filter(|edge| text(edge, "target") == id && text(edge, "kind") == "dependency")
            .count();
        let model = model_label(
            self.workspace.read(cx).providers(),
            text(agent, "providerInstanceId"),
            text(agent, "model"),
        );
        let model = if model.is_empty() {
            harness_label(agent).to_owned()
        } else {
            model
        };
        let counted = |icon: IconName, count: usize| {
            div()
                .flex()
                .items_center()
                .gap(z(4.))
                .child(Icon::new(icon).size(z(12.)))
                .child(count.to_string())
        };
        let button = |kind: &str, icon: IconName, name: &str| {
            let opened = id.to_owned();
            let bright = theme.colors.foreground;
            let hover = theme.colors.muted;
            pressable(SharedString::from(format!("node-{kind}-{id}")), theme)
                .aria_label(with(name, "agent", text(agent, "name")))
                .size(z(24.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(z(4.))
                .text_color(bright.opacity(0.6))
                .hover(move |style| style.bg(hover).text_color(bright))
                .opacity(0.)
                .group_hover(id.to_owned(), |style| style.opacity(1.))
                .focus_visible(|style| style.opacity(1.))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.select(&opened, false, cx);
                    cx.emit(Open(opened.clone()));
                }))
                .child(Icon::new(icon).size(z(14.)))
        };
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap(z(8.))
            .pt(z(8.))
            .pb(z(4.))
            .text_size(theme.typography.text_4xs * zoom)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(z(8.))
                    .min_w_0()
                    .child(counted(IconName::Waypoints, children))
                    .child(counted(IconName::Gauge, waits))
                    .child(div().min_w_0().truncate().child(model))
                    .when(runs::backup(doc, agent).is_some(), |this| {
                        this.child(
                            div()
                                .flex_none()
                                .rounded(z(4.))
                                .bg(theme.colors.warning.opacity(0.15))
                                .px(z(4.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.colors.warning)
                                .child(s::BACKUP),
                        )
                    }),
            )
            .when(self.preview.is_none(), |this| {
                this.child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(z(2.))
                        .child(button("inspect", IconName::MessageSquare, s::INSPECT))
                        .child(button("configure", IconName::Settings2, s::CONFIGURE)),
                )
            })
    }

    /// The name of the team on its frame; a click folds its cards into one.
    fn draw_group(
        &self,
        group: &Value,
        frame: Rect,
        count: usize,
        theme: &Theme,
        cx: &Context<Self>,
    ) -> Vec<AnyElement> {
        let zoom = self.view.zoom;
        let z = |length: f32| px(length * zoom);
        let place = self.view.on_screen(frame);
        let folded = flag(group, "collapsed");
        let name = text(group, "name").to_owned();
        let color = kit::stored_color(text(group, "color"), theme);
        let muted = theme.colors.muted_foreground;
        let small = theme.typography.text_3xs * zoom;
        let toggle = |id: &'static str| {
            let team = text(group, "id").to_owned();
            pressable(id, theme)
                .aria_label(name.clone())
                .aria_expanded(!folded)
                .absolute()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, _, cx| {
                    if this.locked {
                        return;
                    }
                    let patch = json!({ "collapsed": !folded });
                    this.workspace.update(cx, |workspace, cx| {
                        workspace.update_group(&team, patch, cx);
                    });
                }))
        };
        let label = toggle("canvas-team")
            .left(px(place.x) + z(14.))
            .top(px(place.y) + z(6.))
            .flex()
            .items_center()
            .gap(z(6.))
            .rounded_full()
            .border_color(theme.colors.border)
            .bg(theme.colors.muted.opacity(0.6))
            .px(z(8.))
            .py(z(2.))
            .text_size(small)
            .font_weight(FontWeight::MEDIUM)
            .text_color(theme.colors.foreground.opacity(0.75))
            .child(
                Icon::new(if folded {
                    IconName::ChevronRight
                } else {
                    IconName::ChevronDown
                })
                .size(z(12.)),
            )
            .child(name.clone())
            .child(div().text_color(muted).child(count.to_string()))
            .into_any_element();
        if !folded {
            return vec![label];
        }
        let card = toggle("canvas-team-folded")
            .left(px(place.x))
            .top(px(place.y) + z(22.))
            .w(z(256.))
            .h(z(64.))
            .flex()
            .flex_col()
            .justify_center()
            .rounded(z(12.))
            .border_color(theme.colors.border)
            .bg(theme.colors.card)
            .px(z(16.))
            .shadow_xl()
            .child(
                div()
                    .text_size(theme.typography.text_2xs * zoom)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(color)
                    .child(name.clone()),
            )
            .child(div().text_size(small).text_color(muted).child(with(
                s::COLLAPSED,
                "count",
                &count.to_string(),
            )))
            .into_any_element();
        vec![label, card]
    }

    /// What a link says, and the place where the keyboard takes it away.
    fn draw_link(&self, link: &Link, theme: &Theme, cx: &Context<Self>) -> AnyElement {
        let zoom = self.view.zoom;
        let letters = link.label.as_ref().map_or(0, |label| label.chars().count());
        let width = if letters == 0 {
            18.
        } else {
            letters as f32 * 5.6 + 12.
        };
        let place = self.view.on_screen(Rect {
            x: link.route.label.0 - width / 2.,
            y: link.route.label.1 - 9.,
            width,
            height: 18.,
        });
        let base = pressable(SharedString::from(format!("link-{}", link.id)), theme)
            .aria_label(link.name.clone())
            .absolute()
            .left(px(place.x))
            .top(px(place.y))
            .w(px(place.width))
            .h(px(place.height))
            .rounded_full()
            .opacity(link.opacity);
        let id = link.id.clone();
        base.when_some(link.label.clone(), |this, label| {
            this.flex()
                .items_center()
                .justify_center()
                .border_color(link.color)
                .bg(theme.colors.background)
                .text_size(px(10. * zoom))
                .font_weight(FontWeight::MEDIUM)
                .text_color(link.color)
                .child(label)
        })
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(cx.listener(move |this, _, _, cx| this.remove_link(&id, cx)))
        .into_any_element()
    }
}

/// Paints in the canvas's own units.
struct Paint {
    origin: Point<Pixels>,
    view: View,
}

impl Paint {
    fn at(&self, spot: Spot) -> Point<Pixels> {
        let View { x, y, zoom } = self.view;
        self.origin + point(px(x + spot.0 * zoom), px(y + spot.1 * zoom))
    }

    fn stroke(&self, width: f32, dash: Option<[f32; 2]>) -> PathBuilder {
        let builder = PathBuilder::stroke(px(width * self.view.zoom));
        match dash {
            Some(dash) => builder.dash_array(&dash.map(|length| px(length * self.view.zoom))),
            None => builder,
        }
    }

    fn frame(&self, frame: Rect, color: Hsla, window: &mut Window) {
        let radius = 18.;
        let (left, top) = (frame.x, frame.y);
        let (right, bottom) = (left + frame.width, top + frame.height);
        window.paint_quad(
            fill(
                Bounds::from_corners(self.at((left, top)), self.at((right, bottom))),
                color.opacity(0.07),
            )
            .corner_radii(px(radius * self.view.zoom)),
        );
        let mut path = self.stroke(1., Some([6., 8.]));
        path.move_to(self.at((left + radius, top)));
        for (line, corner, turn) in [
            ((right - radius, top), (right, top), (right, top + radius)),
            (
                (right, bottom - radius),
                (right, bottom),
                (right - radius, bottom),
            ),
            (
                (left + radius, bottom),
                (left, bottom),
                (left, bottom - radius),
            ),
            ((left, top + radius), (left, top), (left + radius, top)),
        ] {
            path.line_to(self.at(line));
            path.curve_to(self.at(turn), self.at(corner));
        }
        finish(path, color.opacity(0.34), window);
    }

    fn link(&self, route: &Route, color: Hsla, dash: Option<[f32; 2]>, window: &mut Window) {
        let mut path = self.stroke(1.75, dash);
        path.move_to(self.at(route.corners[0]));
        for step in route.steps() {
            match step {
                Step::Line(to) => path.line_to(self.at(to)),
                Step::Turn(corner, to) => path.curve_to(self.at(to), self.at(corner)),
            }
        }
        finish(path, color, window);
        let (x, y) = route.corners[3];
        let (dx, dy) = route.heading();
        let back = (x - dx * 9., y - dy * 9.);
        let side = (-dy * 4.5, dx * 4.5);
        let mut arrow = PathBuilder::fill();
        arrow.move_to(self.at((x, y)));
        arrow.line_to(self.at((back.0 + side.0, back.1 + side.1)));
        arrow.line_to(self.at((back.0 - side.0, back.1 - side.1)));
        arrow.close();
        finish(arrow, color, window);
    }

    fn wire(&self, from: Spot, to: Spot, color: Hsla, window: &mut Window) {
        let mut path = self.stroke(2., Some([6., 5.]));
        path.move_to(self.at(from));
        path.cubic_bezier_to(
            self.at(to),
            self.at((from.0 + 80., from.1)),
            self.at((to.0 - 80., to.1)),
        );
        finish(path, color, window);
    }
}

pub(super) fn paint_preview_link(
    route: &Route,
    origin: Point<Pixels>,
    color: Hsla,
    kind: &str,
    window: &mut Window,
) {
    let dash = match kind {
        "communication" => Some([5., 6.]),
        "dependency" => Some([2., 5.]),
        _ => None,
    };
    Paint {
        origin,
        view: View {
            x: 0.,
            y: 0.,
            zoom: 1.,
        },
    }
    .link(route, color, dash, window);
}

fn finish(path: PathBuilder, color: Hsla, window: &mut Window) {
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

impl Render for Board {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let zoom = self.view.zoom;
        let doc = self.doc(cx);
        let agents = self.agents(cx);
        let folded = self.folded(cx);
        let group = match &self.scope {
            Conversation::Team(id) => document::group(doc, id),
            Conversation::Agent(_) => None,
        };
        let frame = group.and_then(|group| {
            let frame = geometry::frame(agents.iter().map(|agent| self.card(agent)))?;
            Some((group, frame))
        });
        let links = self.links(&theme, cx);
        let drawing = self.drawing(
            frame.map(|(group, frame)| (frame, kit::stored_color(text(group, "color"), &theme))),
            &links,
            &theme,
            cx,
        );
        let size = self.extent();
        let shown = Rect {
            x: 0.,
            y: 0.,
            width: size.0,
            height: size.1,
        };
        let cards: Vec<AnyElement> = agents
            .iter()
            .filter(|agent| !folded && self.view.on_screen(self.card(agent)).touches(shown))
            .map(|agent| self.draw_card(agent, &theme, cx))
            .collect();
        let team = frame
            .map(|(group, frame)| self.draw_group(group, frame, agents.len(), &theme, cx))
            .unwrap_or_default();
        let marks: Vec<AnyElement> = if self.preview.is_none() {
            links
                .iter()
                .map(|link| self.draw_link(link, &theme, cx))
                .collect()
        } else {
            Vec::new()
        };
        let marquee = match &self.press {
            Some(Press::Marquee { from, to, .. }) => {
                let area = self.view.on_screen(Rect::between(*from, *to));
                Some(
                    div()
                        .absolute()
                        .left(px(area.x))
                        .top(px(area.y))
                        .w(px(area.width))
                        .h(px(area.height))
                        .rounded(px(6. * zoom))
                        .border_1()
                        .border_color(theme.colors.primary)
                        .bg(theme.colors.primary.opacity(0.14)),
                )
            }
            _ => None,
        };
        div()
            .id("workflow-canvas")
            .test_support()
            .track_focus(&self.focus)
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_hidden()
            .bg(theme.colors.background)
            .map(|this| match (&self.press, self.over_link) {
                (Some(Press::Pan { .. }), _) => this.cursor(CursorStyle::ClosedHand),
                (None, true) => this.cursor_pointer(),
                _ => this,
            })
            .on_mouse_down(MouseButton::Left, cx.listener(Self::press_and_draw))
            .on_mouse_down(MouseButton::Middle, cx.listener(Self::press_and_draw))
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                if this.press.is_none() {
                    this.moved(event.position, cx);
                }
            }))
            .on_scroll(cx.listener(|this, event: &ScrollEvent, _, cx| {
                cx.stop_propagation();
                let by = event.delta.pixel_delta(px(20.)).y;
                if by == px(0.) {
                    return;
                }
                let factor = if by > px(0.) { 1.08 } else { 1. / 1.08 };
                let view = this.view.zoomed_at(this.local(event.position), factor);
                this.set_view(view, cx);
            }))
            .on_key_down(cx.listener(|this, event, _, cx| this.key_down(event, cx)))
            .on_key_up(cx.listener(|this, event: &KeyUpEvent, _, _| {
                if event.keystroke.key == "space" {
                    this.space = false;
                }
            }))
            .child(drawing)
            .children(team)
            .children(marks)
            .children(cards)
            .children(marquee)
            .when(self.preview.is_none(), |this| {
                this.child(
                    div()
                        .absolute()
                        .bottom(px(12.))
                        .left(px(12.))
                        .rounded(theme.sizes.radius_md)
                        .border_1()
                        .border_color(theme.colors.border)
                        .bg(theme.colors.muted.opacity(0.6))
                        .px_2()
                        .py_1()
                        .text_size(theme.typography.text_3xs)
                        .line_height(px(14.))
                        .text_color(theme.colors.muted_foreground)
                        .child(s::HOW_TO),
                )
            })
    }
}

impl Board {
    fn press_and_draw(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.press_canvas(event, window, cx);
        cx.notify();
    }
}
