//! Where the cards and links of the canvas lie (`workflowEdgeRoute.ts`, `viewportFit.ts`). All of
//! it is in the canvas's own units; [`View`] turns them into pixels.

use std::collections::HashMap;

use serde_json::Value;

use super::super::workspace::document::{flag, number, some_text, text};

pub const NODE_WIDTH: f32 = 264.;
const NODE_HEIGHT: f32 = 168.;
const NODE_COLLAPSED_HEIGHT: f32 = 92.;
const GROUP_PADDING: f32 = 28.;
const VIEWPORT_PADDING: f32 = 64.;
pub const MIN_ZOOM: f32 = 0.25;
pub const MAX_ZOOM: f32 = 2.;
/// A card counts as on screen when this much of each side is inside.
const MIN_VISIBLE: f32 = 0.5;
/// Space a card needs from another before links run side by side rather than top to bottom.
const SIDE_GAP: f32 = 24.;
const CORNER_RADIUS: f32 = 10.;
const LANE_SPACING: f32 = 14.;
/// Half of the wide stroke that makes a thin link easy to hit.
const LINK_REACH: f32 = 9.;

pub type Spot = (f32, f32);

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    pub(super) fn right(self) -> f32 {
        self.x + self.width
    }

    pub(super) fn bottom(self) -> f32 {
        self.y + self.height
    }

    pub fn between(a: Spot, b: Spot) -> Self {
        Self {
            x: a.0.min(b.0),
            y: a.1.min(b.1),
            width: (a.0 - b.0).abs(),
            height: (a.1 - b.1).abs(),
        }
    }

    pub fn touches(self, other: Self) -> bool {
        self.x < other.right()
            && self.right() > other.x
            && self.y < other.bottom()
            && self.bottom() > other.y
    }

    pub fn contains(self, spot: Spot) -> bool {
        (self.x..=self.right()).contains(&spot.0) && (self.y..=self.bottom()).contains(&spot.1)
    }

    pub(super) fn around(rects: impl IntoIterator<Item = Self>) -> Option<Self> {
        rects.into_iter().reduce(|a, b| {
            let (x, y) = (a.x.min(b.x), a.y.min(b.y));
            Self {
                x,
                y,
                width: a.right().max(b.right()) - x,
                height: a.bottom().max(b.bottom()) - y,
            }
        })
    }
}

/// `agentBox`
pub fn card(agent: &Value) -> Rect {
    Rect {
        x: number(agent, "x") as f32,
        y: number(agent, "y") as f32,
        width: NODE_WIDTH,
        height: if flag(agent, "collapsed") {
            NODE_COLLAPSED_HEIGHT
        } else {
            NODE_HEIGHT
        },
    }
}

/// `groupBounds`
pub fn frame(cards: impl IntoIterator<Item = Rect>) -> Option<Rect> {
    Rect::around(cards).map(|inside| Rect {
        x: inside.x - GROUP_PADDING,
        y: inside.y - GROUP_PADDING - 26.,
        width: inside.width + GROUP_PADDING * 2.,
        height: inside.height + GROUP_PADDING * 2. + 26.,
    })
}

/// Which part of the canvas shows, and how large.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    pub x: f32,
    pub y: f32,
    pub zoom: f32,
}

impl View {
    pub fn saved(viewport: &Value) -> Self {
        let zoom = number(viewport, "zoom") as f32;
        Self {
            x: number(viewport, "x") as f32,
            y: number(viewport, "y") as f32,
            zoom: if zoom > 0. { zoom } else { 0.85 },
        }
    }

    pub fn inside(self, spot: Spot) -> Spot {
        ((spot.0 - self.x) / self.zoom, (spot.1 - self.y) / self.zoom)
    }

    pub fn on_screen(self, rect: Rect) -> Rect {
        Rect {
            x: self.x + rect.x * self.zoom,
            y: self.y + rect.y * self.zoom,
            width: rect.width * self.zoom,
            height: rect.height * self.zoom,
        }
    }

    pub fn zoomed(self, factor: f32) -> Self {
        Self {
            zoom: (self.zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM),
            ..self
        }
    }

    /// Zooms and keeps what lies under `pointer` there.
    pub fn zoomed_at(self, pointer: Spot, factor: f32) -> Self {
        let next = self.zoomed(factor);
        let part = next.zoom / self.zoom;
        Self {
            x: pointer.0 - (pointer.0 - self.x) * part,
            y: pointer.1 - (pointer.1 - self.y) * part,
            ..next
        }
    }

    /// `fit`
    pub fn fitting(cards: &[Rect], size: Spot) -> Option<Self> {
        let all = Rect::around(cards.iter().copied())?;
        let zoom = (size.0 / (all.width + VIEWPORT_PADDING * 2.))
            .min(size.1 / (all.height + VIEWPORT_PADDING * 2.))
            .clamp(MIN_ZOOM, 1.);
        Some(Self {
            zoom,
            x: (size.0 - all.width * zoom) / 2. - all.x * zoom,
            y: (size.1 - all.height * zoom) / 2. - all.y * zoom,
        })
    }

    /// `viewportShowsAnyAgent`
    pub fn shows_any(self, cards: &[Rect], size: Spot) -> bool {
        cards.iter().any(|card| {
            let card = self.on_screen(*card);
            let width = card.right().min(size.0) - card.x.max(0.);
            let height = card.bottom().min(size.1) - card.y.max(0.);
            width >= card.width * MIN_VISIBLE && height >= card.height * MIN_VISIBLE
        })
    }
}

/// The corners of a link, from the border of one card to the border of the other.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Route {
    pub corners: [Spot; 4],
    /// The middle, where a label goes.
    pub label: Spot,
}

fn within(lane: f32, side: f32) -> f32 {
    let most = side / 2. - 12.;
    lane.clamp(-most, most)
}

/// `routeEdge`: `lane` shifts a link sideways, so links between the same cards run in parallel.
pub fn route(source: Rect, target: Rect, lane: f32) -> Route {
    let source_y = source.y + source.height / 2.;
    let target_y = target.y + target.height / 2.;
    let is_right = target.x >= source.right() + SIDE_GAP;
    let is_left = target.right() + SIDE_GAP <= source.x;
    if is_right || is_left {
        let (sx, tx) = if is_right {
            (source.right(), target.x)
        } else {
            (source.x, target.right())
        };
        let sy = source_y + within(lane, source.height);
        let ty = target_y + within(lane, target.height);
        let mx = f32::midpoint(sx, tx) + lane;
        return Route {
            corners: [(sx, sy), (mx, sy), (mx, ty), (tx, ty)],
            label: (mx, f32::midpoint(sy, ty)),
        };
    }
    let (sy, ty) = if target_y >= source_y {
        (source.bottom(), target.y)
    } else {
        (source.y, target.bottom())
    };
    let sx = source.x + source.width / 2. + within(lane, source.width);
    let tx = target.x + target.width / 2. + within(lane, target.width);
    let my = f32::midpoint(sy, ty) + lane;
    Route {
        corners: [(sx, sy), (sx, my), (tx, my), (tx, ty)],
        label: (f32::midpoint(sx, tx), my),
    }
}

/// One step of the rounded line of a route.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Step {
    Line(Spot),
    /// Around a corner to a spot.
    Turn(Spot, Spot),
}

fn length(a: Spot, b: Spot) -> f32 {
    (b.0 - a.0).hypot(b.1 - a.1)
}

fn toward(from: Spot, to: Spot, distance: f32) -> Spot {
    let part = distance / length(from, to);
    (
        from.0 + (to.0 - from.0) * part,
        from.1 + (to.1 - from.1) * part,
    )
}

impl Route {
    /// `roundedPath`, after the first corner.
    pub fn steps(&self) -> Vec<Step> {
        let mut steps = Vec::new();
        for part in self.corners.windows(3) {
            let &[before, corner, after] = part else {
                continue;
            };
            let radius = CORNER_RADIUS
                .min(length(before, corner) / 2.)
                .min(length(corner, after) / 2.);
            if radius < 0.5 {
                steps.push(Step::Line(corner));
            } else {
                steps.push(Step::Line(toward(corner, before, radius)));
                steps.push(Step::Turn(corner, toward(corner, after, radius)));
            }
        }
        steps.push(Step::Line(self.corners[3]));
        steps
    }

    /// Which way the arrow at the end points: one of its sides is 0, the other 1 or -1.
    pub fn heading(&self) -> Spot {
        let end = self.corners[3];
        self.corners
            .iter()
            .rev()
            .find(|corner| length(**corner, end) > 0.5)
            .map_or((1., 0.), |from| {
                let far = length(*from, end);
                ((end.0 - from.0) / far, (end.1 - from.1) / far)
            })
    }

    pub fn is_hit(&self, spot: Spot) -> bool {
        self.corners.windows(2).any(|part| {
            let &[a, b] = part else {
                return false;
            };
            let long = length(a, b).powi(2);
            let along = if long == 0. {
                0.
            } else {
                (((spot.0 - a.0) * (b.0 - a.0) + (spot.1 - a.1) * (b.1 - a.1)) / long).clamp(0., 1.)
            };
            let near = (a.0 + (b.0 - a.0) * along, a.1 + (b.1 - a.1) * along);
            length(near, spot) <= LINK_REACH
        })
    }
}

/// `edgeLanes`: the lane of each link, so those between the same two cards spread out.
pub fn lanes(edges: &[&Value]) -> HashMap<String, f32> {
    let mut pairs: HashMap<(&str, &str), Vec<(bool, &str)>> = HashMap::new();
    for edge in edges {
        let (source, target) = (text(edge, "source"), text(edge, "target"));
        let forward = source < target;
        let key = if forward {
            (source, target)
        } else {
            (target, source)
        };
        pairs
            .entry(key)
            .or_default()
            .push((!forward, text(edge, "id")));
    }
    let mut lanes = HashMap::new();
    for pair in pairs.values_mut() {
        pair.sort_unstable();
        let middle = (pair.len() - 1) as f32 / 2.;
        for (index, (_, id)) in pair.iter().enumerate() {
            lanes.insert((*id).to_owned(), (index as f32 - middle) * LANE_SPACING);
        }
    }
    lanes
}

/// The words on a link: its condition and how often its loop may repeat.
pub fn link_label(edge: &Value) -> Option<String> {
    use super::strings as s;
    let condition = match some_text(edge, "condition") {
        Some("failure") => Some(s::ON_FAILURE.to_owned()),
        Some("success") => Some(s::ON_SUCCESS.to_owned()),
        Some("approval") => Some(s::ON_APPROVAL.to_owned()),
        _ => None,
    };
    let most = edge
        .get("maxLoops")
        .map(|most| s::MAX.replace("{count}", &most.to_string()));
    let parts: Vec<String> = condition.into_iter().chain(most).collect();
    (!parts.is_empty()).then(|| parts.join(" · "))
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use serde_json::json;

    use super::*;

    fn at(x: f32, y: f32) -> Rect {
        Rect {
            x,
            y,
            width: NODE_WIDTH,
            height: NODE_HEIGHT,
        }
    }

    #[test]
    fn a_link_leaves_the_side_that_faces_the_other_card() {
        let right = route(at(0., 0.), at(400., 200.), 0.);
        assert_eq!(right.corners[0], (264., 84.));
        assert_eq!(right.corners[3], (400., 284.));
        assert_eq!(right.heading(), (1., 0.));
        let above = route(at(0., 400.), at(0., 0.), 0.);
        assert_eq!(above.corners[3], (132., 168.));
        assert_eq!(above.heading(), (0., -1.));
        assert!(right.is_hit((332., 150.)));
        assert!(!right.is_hit((300., 150.)));
    }

    #[test]
    fn links_between_two_cards_run_side_by_side() {
        let there = json!({ "id": "b", "source": "a", "target": "z" });
        let back = json!({ "id": "a", "source": "z", "target": "a" });
        let lanes = lanes(&[&back, &there]);
        assert_eq!(lanes["b"], -7.);
        assert_eq!(lanes["a"], 7.);
    }

    #[test]
    fn fitting_shows_every_card() {
        let cards = [at(0., 0.), at(2000., 900.)];
        let size = (800., 600.);
        let off = View {
            x: 5000.,
            y: 0.,
            zoom: 1.,
        };
        assert!(!off.shows_any(&cards, size));
        let view = View::fitting(&cards, size).unwrap_or(off);
        for card in cards {
            assert!(view.shows_any(&[card], size));
        }
    }

    #[test]
    fn the_wheel_keeps_what_is_under_the_pointer() {
        let view = View {
            x: 20.,
            y: 60.,
            zoom: 1.,
        };
        let pointer = (300., 200.);
        let (before, after) = (
            view.inside(pointer),
            view.zoomed_at(pointer, 1.5).inside(pointer),
        );
        assert!((before.0 - after.0).abs() < 0.01 && (before.1 - after.1).abs() < 0.01);
    }
}
