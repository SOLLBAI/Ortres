//! Where everything on the map lies: `layoutFleetGraph` of `environmentsMap.logic.ts`, with its
//! measures. Links to machines seen only through a link run right of the environments, links
//! between two environments left of them, each on its own lane.

use std::collections::{BTreeMap, HashMap, HashSet};

use super::graph::{CLIENT, Edge, Graph, Node, Stack, compare_labels, level, route_id};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    pub fn center(self) -> Spot {
        (self.x + self.width / 2., self.y + self.height / 2.)
    }

    pub fn holds(self, (x, y): Spot) -> bool {
        x >= self.x && x <= self.x + self.width && y >= self.y && y <= self.y + self.height
    }

    /// Whether the two are less than `gap` apart.
    pub fn touches(self, other: Self, gap: f32) -> bool {
        self.x < other.x + other.width + gap
            && other.x < self.x + self.width + gap
            && self.y < other.y + other.height + gap
            && other.y < self.y + self.height + gap
    }
}

pub type Spot = (f32, f32);

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Step {
    Line(Spot),
    /// The corner it turns at, and where it ends.
    Turn(Spot, Spot),
    Curve(Spot, Spot, Spot),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Path {
    pub start: Spot,
    pub steps: Vec<Step>,
}

impl Path {
    fn from(start: Spot) -> Self {
        Self {
            start,
            steps: Vec::new(),
        }
    }

    fn line(mut self, to: Spot) -> Self {
        self.steps.push(Step::Line(to));
        self
    }

    fn curve(mut self, first: Spot, second: Spot, to: Spot) -> Self {
        self.steps.push(Step::Curve(first, second, to));
        self
    }

    /// How far a point is from the line.
    pub fn distance(&self, spot: Spot) -> f32 {
        let mut from = self.start;
        let mut nearest = f32::INFINITY;
        for step in &self.steps {
            let at = |t: f32| match *step {
                Step::Line(to) => (from.0 + (to.0 - from.0) * t, from.1 + (to.1 - from.1) * t),
                Step::Turn(_, to) if t == 1. => to,
                Step::Turn(corner, to) => bezier(&[from, corner, to], t),
                Step::Curve(first, second, to) => bezier(&[from, first, second, to], t),
            };
            let pieces: u8 = if matches!(step, Step::Line(_)) { 1 } else { 12 };
            let mut last = from;
            for piece in 1..=pieces {
                let next = at(f32::from(piece) / f32::from(pieces));
                nearest = nearest.min(to_segment(spot, last, next));
                last = next;
            }
            from = last;
        }
        nearest
    }
}

fn bezier(points: &[Spot], t: f32) -> Spot {
    let mut points = points.to_vec();
    while points.len() > 1 {
        points = points
            .windows(2)
            .map(|pair| {
                let ((ax, ay), (bx, by)) = (pair[0], pair[1]);
                (ax + (bx - ax) * t, ay + (by - ay) * t)
            })
            .collect();
    }
    points[0]
}

fn to_segment((x, y): Spot, (ax, ay): Spot, (bx, by): Spot) -> f32 {
    let (dx, dy) = (bx - ax, by - ay);
    let length = dx * dx + dy * dy;
    let t = if length == 0. {
        0.
    } else {
        (((x - ax) * dx + (y - ay) * dy) / length).clamp(0., 1.)
    };
    (x - ax - dx * t).hypot(y - ay - dy * t)
}

pub struct Badge {
    pub rect: Rect,
    /// It grows to the right of its lane, not to the left.
    pub is_right: bool,
    /// It has no clear place, so it shows only while its link is in focus.
    pub on_demand: bool,
}

pub struct LinkLine {
    pub path: Path,
    /// The tip of the arrowhead, which points right.
    pub arrow: Spot,
    /// A two-way link in halves: the one into the machine it reaches, the one back, and the tip
    /// of that one.
    pub two_way: Option<(Path, Path, Spot)>,
    pub badge: Option<Badge>,
}

pub struct StackLine {
    /// The environment and its access; `None` for the wire of this app.
    pub source: Option<(String, String)>,
    pub path: Path,
    pub arrow: Option<Spot>,
}

pub struct StackPlace {
    /// Its card. Opening the stack leaves it where it is and the tray grows out below.
    pub face: Rect,
    /// How wide the whole is.
    pub width: f32,
    pub lines: Vec<StackLine>,
    pub tray: Option<Rect>,
    /// In an open stack, the card for the machines it does not draw.
    pub more: Option<Rect>,
}

#[derive(Default)]
pub struct Layout {
    /// Every machine drawn on its own.
    pub nodes: HashMap<String, Rect>,
    pub stacks: HashMap<String, StackPlace>,
    /// The wire to an environment and where its kind is named, by the route's id.
    pub routes: HashMap<String, (Path, Rect)>,
    pub links: HashMap<String, LinkLine>,
    /// Where an environment's links leave it.
    pub handles: HashMap<String, Spot>,
    pub environments_x: Option<f32>,
    pub targets_x: Option<f32>,
    pub width: f32,
    pub height: f32,
}

const HEADER: f32 = 28.;
const CLIENT_HEIGHT: f32 = 44.;
const PILL_HEIGHT: f32 = 18.;
const CARD_HEIGHT: f32 = 56.;
const CARD_TWO_LINES: f32 = 68.;
/// The most characters of a name the narrowest card sets on one line.
const NAME_LINE: usize = 13;
const TARGET_HEIGHT: f32 = 44.;
const STACK_HEIGHT: f32 = 50.;
/// The room a card adds to say how many of its machines answer.
pub const STACK_PARTIAL: f32 = 20.;
const STACK_LIFT: f32 = 8.;
const CHIP_WIDTH: f32 = 124.;
pub const CHIP_HEIGHT: f32 = 26.;
const CHIP_GAP: f32 = 6.;
const FRAME_PAD: f32 = 8.;
const TRAY_GAP: f32 = 4.;
const CHIP_MIN_WIDTH: f32 = 60.;
const GROUP_GAP: f32 = 28.;
const BAY_GAP: f32 = 12.;
const LANE_STEP: f32 = 14.;
const LANE_CLEARANCE: f32 = 10.;
const ARROW_LENGTH: f32 = 6.;
const LINK_RUN_MIN: f32 = 20.;
const ENTRY_PITCH: f32 = 14.;
const BETWEEN_STEP: f32 = 14.;
const PORT_FIRST: f32 = 10.;
const PORT_PITCH: f32 = 12.;
const PORT_MARGIN: f32 = 4.;
const CORNER: f32 = 8.;
const BADGE_WIDTH: f32 = 120.;
const BADGE_HEIGHT: f32 = 20.;
const BADGE_OVERHANG: f32 = 5.;
const BADGE_GAP: f32 = 4.;

const MIN_SCALE: f32 = 0.3;
const MAX_SCALE: f32 = 2.;
const FIT_MAX_SCALE: f32 = 1.15;
pub const CANVAS_MIN: f32 = 180.;
const CANVAS_MAX: f32 = 840.;

/// Every horizontal measure the map can give up or take.
#[derive(Clone, Copy)]
struct Metrics {
    app: f32,
    wire: f32,
    pill: f32,
    pill_gap: f32,
    card: f32,
    target: f32,
    link_run: f32,
    lane_first: f32,
    between_first: f32,
    between_last: f32,
}

const REGULAR: Metrics = Metrics {
    app: 136.,
    wire: 72.,
    pill: 82.,
    pill_gap: 20.,
    card: 164.,
    target: 188.,
    link_run: 92.,
    lane_first: 24.,
    between_first: 16.,
    between_last: 6.,
};
const COMPACT: Metrics = Metrics {
    app: 124.,
    wire: 28.,
    pill: 72.,
    pill_gap: 14.,
    card: 148.,
    target: 146.,
    link_run: 36.,
    lane_first: 18.,
    between_first: 14.,
    between_last: 4.,
};
const ROOMY: Metrics = Metrics {
    app: 148.,
    wire: 112.,
    pill: 88.,
    pill_gap: 26.,
    card: 180.,
    target: 220.,
    link_run: 132.,
    lane_first: 24.,
    between_first: 16.,
    between_last: 6.,
};

impl Metrics {
    fn mix(self, to: Self, t: f32) -> Self {
        let at = |from: f32, to: f32| (from + (to - from) * t).floor();
        Self {
            app: at(self.app, to.app),
            wire: at(self.wire, to.wire),
            pill: at(self.pill, to.pill),
            pill_gap: at(self.pill_gap, to.pill_gap),
            card: at(self.card, to.card),
            target: at(self.target, to.target),
            link_run: at(self.link_run, to.link_run),
            lane_first: at(self.lane_first, to.lane_first),
            between_first: at(self.between_first, to.between_first),
            between_last: at(self.between_last, to.between_last),
        }
    }
}

/// What an open stack stays within, so that opening one moves no column.
struct Room {
    width: f32,
    bay_x: Option<f32>,
}

const NO_ROOM: Room = Room {
    width: f32::INFINITY,
    bay_x: None,
};

/// Horizontal, a vertical run at `via`, then horizontal again, with rounded turns.
fn elbow((x0, y0): Spot, via: f32, (x1, y1): Spot) -> Path {
    let [first, second] = elbow_halves((x0, y0), via, (x1, y1));
    let mut path = first;
    path.steps.extend(second.steps);
    path
}

/// `elbow` cut halfway along its vertical run.
fn elbow_halves((x0, y0): Spot, via: f32, (x1, y1): Spot) -> [Path; 2] {
    let down = y1 - y0;
    let middle = (via, (y0 + y1) / 2.);
    if down.abs() < 1. {
        return [
            Path::from((x0, y0)).line(middle),
            Path::from(middle).line((x1, y1)),
        ];
    }
    let radius = CORNER
        .min(down.abs() / 2.)
        .min((via - x0).abs())
        .min((x1 - via).abs());
    let turn = |path: Path, corner: Spot, to: Spot| {
        let mut path = path;
        path.steps.push(Step::Turn(corner, to));
        path
    };
    let sign = down.signum();
    let first = Path::from((x0, y0)).line((via - (via - x0).signum() * radius, y0));
    let first = turn(first, (via, y0), (via, y0 + sign * radius)).line(middle);
    let second = Path::from(middle).line((via, y1 - sign * radius));
    let second = turn(second, (via, y1), (via + (x1 - via).signum() * radius, y1)).line((x1, y1));
    [first, second]
}

/// Straight to `fan`, across any lanes, then a curve.
fn s_curve((x0, y0): Spot, (x1, y1): Spot, fan: f32) -> Path {
    let reach = 24_f32.min((x1 - fan) * 0.6).max((x1 - fan) / 2.);
    let path = Path::from((x0, y0));
    let path = if fan > x0 { path.line((fan, y0)) } else { path };
    path.curve((fan + reach, y0), (x1 - reach, y1), (x1, y1))
}

fn cells(stack: &Stack) -> usize {
    stack.shown().len() + usize::from(stack.members.len() > stack.shown().len())
}

fn tray_width(columns: usize) -> f32 {
    FRAME_PAD * 2. + columns as f32 * (CHIP_WIDTH + CHIP_GAP) - CHIP_GAP
}

fn tray_height(stack: &Stack, columns: usize) -> f32 {
    let rows = cells(stack).div_ceil(columns) as f32;
    TRAY_GAP + FRAME_PAD * 2. + rows * (CHIP_HEIGHT + CHIP_GAP) - CHIP_GAP
}

/// The map at the width it is given: it gives up gutters, wire runs and card width before the
/// fit has to shrink it, and takes more of each on a wide canvas.
pub fn layout(graph: &Graph, stacks: &[Stack], canvas: f32) -> Layout {
    let mut closed = stacks.to_vec();
    for stack in &mut closed {
        stack.is_open = false;
    }
    let (metrics, layout) = fit_metrics(graph, &closed, canvas);
    if !stacks.iter().any(|it| it.is_open) {
        return layout;
    }
    // How much of the map the closed fit shows across: the room a tray has at that scale.
    let room = canvas - padding(canvas) * 2.;
    let shown = room / FIT_MAX_SCALE.min(room / layout.width);
    let bay_x = layout.targets_x;
    let room = Room {
        width: shown - bay_x.unwrap_or(0.),
        bay_x,
    };
    layout_at(graph, stacks, metrics, &room)
}

fn fit_metrics(graph: &Graph, stacks: &[Stack], canvas: f32) -> (Metrics, Layout) {
    let regular = layout_at(graph, stacks, REGULAR, &NO_ROOM);
    let room = canvas - padding(canvas) * 2.;
    let is_narrow = room < regular.width;
    // Narrower than regular, the map fits at full size. Wider, it is enlarged first.
    let wanted = if is_narrow {
        room
    } else {
        room / FIT_MAX_SCALE
    };
    if !is_narrow && wanted <= regular.width {
        return (REGULAR, regular);
    }
    let limit = if is_narrow { COMPACT } else { ROOMY };
    let end = layout_at(graph, stacks, limit, &NO_ROOM);
    let is_short = if is_narrow {
        end.width >= wanted
    } else {
        end.width <= wanted
    };
    if is_short {
        return (limit, end);
    }
    let t = (wanted - regular.width) / (end.width - regular.width);
    let metrics = REGULAR.mix(limit, t);
    (metrics, layout_at(graph, stacks, metrics, &NO_ROOM))
}

/// One place right of the environments: a machine or a stack, with the lines into it.
struct Item<'a> {
    id: &'a str,
    label: &'a str,
    access: usize,
    stack: Option<&'a Stack>,
    /// The environments its lines come from, and the link when it is drawn on its own.
    entries: Vec<(&'a str, Option<&'a Edge>)>,
}

#[derive(Clone, Copy)]
enum Entry<'a> {
    Host(&'a Node),
    Fold(&'a Stack),
}

#[derive(Default)]
struct Row<'a> {
    entries: Vec<Entry<'a>>,
    items: Vec<Item<'a>>,
    is_shared: bool,
}

/// One host's vertical run to a row of shared machines.
struct Lane {
    from: f32,
    to: f32,
    branches: Vec<f32>,
    index: usize,
}

impl Lane {
    fn top(&self) -> f32 {
        self.from.min(self.to)
    }

    fn bottom(&self) -> f32 {
        self.from.max(self.to)
    }

    fn passes(&self, at: f32) -> bool {
        at > self.top() && at < self.bottom()
    }

    /// What this lane nearer the cards costs in crossings with `outer`.
    fn crossings(&self, outer: &Self) -> i32 {
        let turns = self.branches.iter().filter(|at| outer.passes(**at)).count();
        turns as i32 + i32::from(self.passes(outer.from))
    }
}

/// Which way `to` lies from `from` in the column.
fn side(from: usize, to: usize) -> i8 {
    if to > from { 1 } else { -1 }
}

fn card_height(label: &str) -> f32 {
    if label.chars().count() > NAME_LINE {
        CARD_TWO_LINES
    } else {
        CARD_HEIGHT
    }
}

fn items<'a>(graph: &'a Graph, stacks: &'a [Stack]) -> Vec<Item<'a>> {
    let stacked: HashSet<&str> = stacks
        .iter()
        .flat_map(|it| it.edges.iter().map(String::as_str))
        .collect();
    let mut items: Vec<Item> = stacks
        .iter()
        .filter(|it| it.group.is_none())
        .map(|stack| Item {
            id: &stack.id,
            label: graph.label(&stack.members[0]),
            access: stack.sources.first().map_or(0, |it| level(&it.1)),
            stack: Some(stack),
            entries: stack
                .sources
                .iter()
                .map(|it| (it.0.as_str(), None))
                .collect(),
        })
        .collect();
    for node in graph.nodes.iter().filter(|it| it.is_target()) {
        // Links are listed host by host, so the upper line is the upper host's.
        let incoming: Vec<&Edge> = graph
            .edges
            .iter()
            .filter(|it| it.to == node.id && !stacked.contains(it.id.as_str()))
            .collect();
        if let Some(first) = incoming.first() {
            items.push(Item {
                id: &node.id,
                label: &node.label,
                access: level(&first.link.access),
                stack: None,
                entries: incoming
                    .iter()
                    .map(|it| (it.from.as_str(), Some(*it)))
                    .collect(),
            });
        }
    }
    items
}

fn layout_at(graph: &Graph, stacks: &[Stack], metrics: Metrics, room: &Room) -> Layout {
    let mut layout = Layout::default();
    let folds: Vec<&Stack> = stacks.iter().filter(|it| it.group.is_some()).collect();
    let folded: HashSet<&str> = folds
        .iter()
        .flat_map(|it| it.members.iter().map(String::as_str))
        .collect();
    let hosts: Vec<&Node> = graph
        .nodes
        .iter()
        .filter(|it| it.is_host() && !folded.contains(it.id.as_str()))
        .collect();
    let host_index: HashMap<&str, usize> = hosts
        .iter()
        .enumerate()
        .map(|(index, it)| (it.id.as_str(), index))
        .collect();
    let index_of = |id: &str| host_index.get(id).copied().unwrap_or(0);

    let by_name = |left: &Item, right: &Item| {
        compare_labels(left.label, right.label).then_with(|| left.id.cmp(right.id))
    };
    let (mut single, mut several): (Vec<Item>, Vec<Item>) = items(graph, stacks)
        .into_iter()
        .partition(|it| it.entries.len() == 1);
    single.sort_by(|left, right| {
        (right.stack.is_some().cmp(&left.stack.is_some()))
            .then(right.access.cmp(&left.access))
            .then_with(|| by_name(left, right))
    });
    let mean = |item: &Item| {
        let sum: usize = item.entries.iter().map(|it| index_of(it.0)).sum();
        sum as f32 / item.entries.len() as f32
    };
    several.sort_by(|left, right| {
        mean(left)
            .total_cmp(&mean(right))
            .then_with(|| by_name(left, right))
    });
    let mut bays: HashMap<&str, Vec<Item>> = HashMap::new();
    for item in single {
        bays.entry(item.entries[0].0).or_default().push(item);
    }
    // Below the middle host of those linking to it: the shortest total reach.
    let mut bands: HashMap<&str, Vec<Item>> = HashMap::new();
    for item in several {
        let middle = item.entries[(item.entries.len() - 1) / 2].0;
        bands.entry(middle).or_default().push(item);
    }

    // A machine with no links rides beside a shared row instead of pushing the hosts apart.
    let linked: HashSet<&str> = graph
        .edges
        .iter()
        .flat_map(|it| [it.from.as_str(), it.to.as_str()])
        .collect();
    let mut rows: Vec<Row> = Vec::new();
    for host in &hosts {
        let id = host.id.as_str();
        if let Some(shared) = rows.last_mut().filter(|it| it.is_shared)
            && !linked.contains(id)
        {
            shared.entries.push(Entry::Host(host));
            continue;
        }
        rows.push(Row {
            entries: vec![Entry::Host(host)],
            items: bays.remove(id).unwrap_or_default(),
            is_shared: false,
        });
        if let Some(items) = bands.remove(id) {
            rows.push(Row {
                entries: Vec::new(),
                items,
                is_shared: true,
            });
        }
    }
    for stack in folds {
        match rows.last_mut().filter(|it| it.is_shared) {
            Some(shared) => shared.entries.push(Entry::Fold(stack)),
            None => rows.push(Row {
                entries: vec![Entry::Fold(stack)],
                ..Row::default()
            }),
        }
    }

    // Links between environments: shorter ones take the lanes nearer the cards, and two share a
    // lane when no host lies between both pairs.
    let ends = |it: &Edge| {
        let (from, to) = (index_of(&it.from), index_of(&it.to));
        (from.min(to), from.max(to))
    };
    let mut between: Vec<&Edge> = graph
        .drawn()
        .filter(|it| {
            host_index.contains_key(it.from.as_str()) && host_index.contains_key(it.to.as_str())
        })
        .collect();
    between.sort_by(|left, right| {
        let reach = |it: &Edge| ends(it).1 - ends(it).0;
        (reach(left).cmp(&reach(right))).then_with(|| left.id.cmp(&right.id))
    });
    let mut lanes_between: Vec<Vec<&Edge>> = Vec::new();
    let mut lane_between: HashMap<&str, usize> = HashMap::new();
    for link in &between {
        let (low, high) = ends(link);
        let is_free = |lane: &Vec<&Edge>| {
            !lane.iter().any(|other| {
                let (other_low, other_high) = ends(other);
                other_low.max(low) < other_high.min(high)
            })
        };
        let index = lanes_between
            .iter()
            .position(is_free)
            .unwrap_or(lanes_between.len());
        if index == lanes_between.len() {
            lanes_between.push(Vec::new());
        }
        lanes_between[index].push(link);
        lane_between.insert(&link.id, index);
    }
    // Such a link meets a card's left edge above its route when the other machine is above, and
    // below it when that is below. Each arrowhead has its own port; links out on a side share one.
    let mut leaves: HashSet<(&str, i8)> = HashSet::new();
    let mut arrivals: HashMap<(&str, i8), Vec<&Edge>> = HashMap::new();
    for link in &between {
        let way = side(index_of(&link.from), index_of(&link.to));
        if graph.back(link).is_some() {
            arrivals.entry((&link.from, way)).or_default().push(link);
        } else {
            leaves.insert((&link.from, way));
        }
        arrivals.entry((&link.to, -way)).or_default().push(link);
    }
    for ports in arrivals.values_mut() {
        ports.sort_by_key(|it| std::cmp::Reverse(lane_between[it.id.as_str()]));
    }

    let tray_shape = |stack: &Stack| {
        if stack.group.is_some() {
            return (1, metrics.card);
        }
        let closed = metrics.target + STACK_LIFT;
        let wanted = ((cells(stack) as f32 / 2.2).sqrt().ceil() as usize).clamp(2, 4);
        let fitting = ((room.width - FRAME_PAD * 2. + CHIP_GAP) / (CHIP_WIDTH + CHIP_GAP)).floor();
        if fitting >= 2. {
            let columns = wanted.min(fitting as usize);
            return (columns, closed.max(tray_width(columns)));
        }
        let width = closed.max(room.width.min(tray_width(2)));
        let is_tight = (width - FRAME_PAD * 2. - CHIP_GAP) / 2. < CHIP_MIN_WIDTH;
        (if is_tight { 1 } else { 2 }, width)
    };
    let entry_height = |entry: &Entry, is_open: bool| match entry {
        Entry::Host(host) => card_height(&host.label),
        Entry::Fold(stack) if is_open && stack.is_open => {
            STACK_HEIGHT + STACK_LIFT + tray_height(stack, tray_shape(stack).0)
        }
        Entry::Fold(_) => STACK_HEIGHT + STACK_LIFT,
    };
    let closed_height = |item: &Item| {
        let least = match item.stack {
            None => TARGET_HEIGHT,
            Some(stack) if stack.is_partial() => STACK_HEIGHT + STACK_PARTIAL,
            Some(_) => STACK_HEIGHT,
        };
        let face = least.max(20. + (item.entries.len() - 1) as f32 * ENTRY_PITCH);
        face + if item.stack.is_some() { STACK_LIFT } else { 0. }
    };
    let item_size = |item: &Item| {
        let height = closed_height(item);
        match item.stack {
            None => (metrics.target, height),
            Some(stack) if stack.is_open => {
                let (columns, width) = tray_shape(stack);
                (width, height + tray_height(stack, columns))
            }
            Some(_) => (metrics.target + STACK_LIFT, height),
        }
    };
    /// Places an open stack's machines in the tray below its card.
    fn open_tray(
        nodes: &mut HashMap<String, Rect>,
        stack: &Stack,
        face: Rect,
        (columns, width): (usize, f32),
    ) -> (Rect, Option<Rect>) {
        let tray = Rect {
            x: face.x,
            y: face.y + face.height + TRAY_GAP,
            width,
            height: tray_height(stack, columns) - TRAY_GAP,
        };
        let gaps = (columns - 1) as f32 * CHIP_GAP;
        let chip = (width - FRAME_PAD * 2. - gaps) / columns as f32;
        let cell = |index: usize| Rect {
            x: tray.x + FRAME_PAD + (index % columns) as f32 * (chip + CHIP_GAP),
            y: tray.y + FRAME_PAD + (index / columns) as f32 * (CHIP_HEIGHT + CHIP_GAP),
            width: chip,
            height: CHIP_HEIGHT,
        };
        let shown = stack.shown();
        for (index, member) in shown.iter().enumerate() {
            nodes.insert(member.clone(), cell(index));
        }
        let more = (stack.members.len() > shown.len()).then(|| cell(shown.len()));
        (tray, more)
    }

    let pill_x = metrics.app + metrics.wire;
    let channel = if lanes_between.is_empty() {
        0.
    } else {
        metrics.between_last
            + (lanes_between.len() - 1) as f32 * BETWEEN_STEP
            + metrics.between_first
    };
    let card_x = pill_x + metrics.pill + metrics.pill_gap + channel;
    let card_right = card_x + metrics.card;

    // Rows are spaced as if every stack were closed, so an open one grows down from where its
    // card was and moves only what its tray would otherwise cover.
    let mut placed: Vec<(Item, f32, usize)> = Vec::new();
    let mut column: Vec<(Entry, f32)> = Vec::new();
    let mut rest_centers: Vec<f32> = Vec::new();
    let mut centers: HashMap<&str, f32> = HashMap::new();
    let mut y = HEADER;
    let (mut card_floor, mut bay_floor) = (f32::NEG_INFINITY, f32::NEG_INFINITY);
    for (row_index, row) in rows.into_iter().enumerate() {
        let span = |heights: &mut dyn Iterator<Item = f32>, gap: f32| {
            heights.fold(-gap, |sum, height| sum + height + gap)
        };
        let cards = span(
            &mut row.entries.iter().map(|it| entry_height(it, false)),
            GROUP_GAP,
        );
        let bay = span(&mut row.items.iter().map(closed_height), BAY_GAP);
        let height = cards.max(bay);
        let mut rest_y = y + (height - cards) / 2.;
        for entry in row.entries {
            let rest = entry_height(&entry, false);
            let card_y = rest_y.max(card_floor);
            match entry {
                Entry::Host(host) => {
                    let center = card_y + rest / 2.;
                    let rect = Rect {
                        x: card_x,
                        y: card_y,
                        width: metrics.card,
                        height: rest,
                    };
                    layout.nodes.insert(host.id.clone(), rect);
                    layout.handles.insert(host.id.clone(), (card_right, center));
                    centers.insert(&host.id, center);
                    column.push((entry, center));
                    rest_centers.push(rest_y + rest / 2.);
                }
                Entry::Fold(stack) => {
                    let face = Rect {
                        x: card_x,
                        y: card_y + STACK_LIFT,
                        width: metrics.card - STACK_LIFT,
                        height: STACK_HEIGHT,
                    };
                    let shape = tray_shape(stack);
                    let opened = stack
                        .is_open
                        .then(|| open_tray(&mut layout.nodes, stack, face, shape));
                    layout.stacks.insert(
                        stack.id.clone(),
                        StackPlace {
                            face,
                            width: metrics.card,
                            lines: Vec::new(),
                            tray: opened.map(|it| it.0),
                            more: opened.and_then(|it| it.1),
                        },
                    );
                    column.push((entry, face.center().1));
                    rest_centers.push(rest_y + STACK_LIFT + face.height / 2.);
                }
            }
            card_floor = card_y + entry_height(&entry, true) + GROUP_GAP;
            rest_y += rest + GROUP_GAP;
        }
        let mut rest_y = y + (height - bay) / 2.;
        for item in row.items {
            let item_y = rest_y.max(bay_floor);
            bay_floor = item_y + item_size(&item).1 + BAY_GAP;
            rest_y += closed_height(&item) + BAY_GAP;
            placed.push((item, item_y, row_index));
        }
        y += height + GROUP_GAP;
    }
    layout.height = (HEADER + CLIENT_HEIGHT)
        .max(y - GROUP_GAP)
        .max(card_floor - GROUP_GAP)
        .max(bay_floor - BAY_GAP);
    let center_of = |id: &str| centers.get(id).copied().unwrap_or_default();

    // What the lines into an item point at: the machine, or the stack's card.
    let face_of = |item: &Item, y: f32| {
        let lift = if item.stack.is_some() { STACK_LIFT } else { 0. };
        (y + lift, closed_height(item) - lift)
    };
    let entry_y = |item: &Item, y: f32, index: usize| {
        let (top, height) = face_of(item, y);
        let offset = index as f32 - (item.entries.len() - 1) as f32 / 2.;
        top + height / 2. + offset * ENTRY_PITCH
    };

    // One lane per host for each shared row it reaches.
    let mut trunks: BTreeMap<(&str, usize), Lane> = BTreeMap::new();
    for (item, y, row) in placed.iter().filter(|it| it.0.entries.len() > 1) {
        for (index, (host, _)) in item.entries.iter().enumerate() {
            let from = center_of(host);
            let lane = trunks.entry((host, *row)).or_insert_with(|| Lane {
                from,
                to: from,
                branches: Vec::new(),
                index: 0,
            });
            let at = entry_y(item, *y, index);
            if (at - from).abs() > (lane.to - from).abs() {
                lane.to = at;
            }
            lane.branches.push(at);
        }
    }
    // Of two lanes the one that costs fewer crossings goes inside. The cost is no total order,
    // so the lanes are put in place one by one.
    let mut order: Vec<&(&str, usize)> = Vec::new();
    for (key, lane) in &trunks {
        let goes_before = |other: &&(&str, usize)| {
            let other = &trunks[*other];
            let cost = lane.crossings(other) - other.crossings(lane);
            let longer = (lane.bottom() - lane.top()) - (other.bottom() - other.top());
            cost < 0 || (cost == 0 && longer < 0.)
        };
        let at = order.iter().position(goes_before).unwrap_or(order.len());
        order.insert(at, key);
    }
    let mut taken: Vec<Vec<&Lane>> = Vec::new();
    let mut indexes: Vec<((&str, usize), usize)> = Vec::new();
    for key in order {
        let lane = &trunks[key];
        let is_free = |others: &Vec<&Lane>| {
            !others.iter().any(|other| {
                other.top() < lane.bottom() + LANE_CLEARANCE
                    && lane.top() - LANE_CLEARANCE < other.bottom()
            })
        };
        let index = taken.iter().position(is_free).unwrap_or(taken.len());
        if index == taken.len() {
            taken.push(Vec::new());
        }
        taken[index].push(lane);
        indexes.push((*key, index));
    }
    let lane_count = taken.len();
    for (key, index) in indexes {
        if let Some(lane) = trunks.get_mut(&key) {
            lane.index = index;
        }
    }
    let fan_x = if lane_count == 0 {
        card_right
    } else {
        card_right + metrics.lane_first + lane_count as f32 * LANE_STEP
    };
    let bay_x = match room.bay_x {
        None => fan_x + metrics.link_run,
        Some(rest) => rest.max(fan_x + metrics.link_run.min(LINK_RUN_MIN)),
    };
    let line_into = |item: &Item, y: f32, row: usize, index: usize| {
        let host = item.entries[index].0;
        let at = entry_y(item, y, index);
        let from = (card_right, center_of(host));
        let to = (bay_x - ARROW_LENGTH, at);
        let trunk = trunks.get(&(host, row)).filter(|_| item.entries.len() > 1);
        let path = match trunk {
            None => s_curve(from, to, fan_x),
            Some(lane) => {
                let x = card_right + metrics.lane_first + lane.index as f32 * LANE_STEP;
                elbow(from, x, to)
            }
        };
        (path, (bay_x, at))
    };
    layout.width = fan_x;
    for (item, y, row) in &placed {
        let (width, height) = item_size(item);
        layout.width = layout.width.max(bay_x + width);
        let Some(stack) = item.stack else {
            let rect = Rect {
                x: bay_x,
                y: *y,
                width,
                height,
            };
            layout.nodes.insert(item.id.to_owned(), rect);
            for (index, (_, link)) in item.entries.iter().enumerate() {
                let (path, arrow) = line_into(item, *y, *row, index);
                if let Some(link) = link {
                    let line = LinkLine {
                        path,
                        arrow,
                        two_way: None,
                        badge: None,
                    };
                    layout.links.insert(link.id.clone(), line);
                }
            }
            continue;
        };
        let (top, height) = face_of(item, *y);
        let face = Rect {
            x: bay_x,
            y: top,
            width: metrics.target,
            height,
        };
        let shape = tray_shape(stack);
        let opened = stack
            .is_open
            .then(|| open_tray(&mut layout.nodes, stack, face, shape));
        let lines = stack.sources.iter().enumerate().map(|(index, source)| {
            let (path, arrow) = line_into(item, *y, *row, index);
            StackLine {
                source: Some(source.clone()),
                path,
                arrow: Some(arrow),
            }
        });
        let place = StackPlace {
            face,
            width,
            lines: lines.collect(),
            tray: opened.map(|it| it.0),
            more: opened.and_then(|it| it.1),
        };
        layout.stacks.insert(stack.id.clone(), place);
    }

    let client_center = match (rest_centers.first(), rest_centers.last()) {
        (Some(first), Some(last)) => (first + last) / 2.,
        _ => HEADER + CLIENT_HEIGHT / 2.,
    };
    let client = Rect {
        x: 0.,
        y: client_center - CLIENT_HEIGHT / 2.,
        width: metrics.app,
        height: CLIENT_HEIGHT,
    };
    layout.nodes.insert(CLIENT.to_owned(), client);
    // Wires leave the app a little apart, in the order they arrive, so they never cross.
    let last = column.len().saturating_sub(1) as f32;
    let fan = (CLIENT_HEIGHT - 20.).min(last * 4.);
    let mut pills: Vec<Rect> = Vec::new();
    for (index, (entry, center)) in column.iter().enumerate() {
        let offset = if last == 0. {
            0.
        } else {
            (index as f32 / last - 0.5) * fan
        };
        let start = (metrics.app, client_center + offset);
        let path = s_curve(start, (pill_x, *center), metrics.app).line((card_x, *center));
        match entry {
            Entry::Host(host) => {
                let pill = Rect {
                    x: pill_x,
                    y: center - PILL_HEIGHT / 2.,
                    width: metrics.pill,
                    height: PILL_HEIGHT,
                };
                pills.push(pill);
                layout.routes.insert(route_id(&host.id), (path, pill));
            }
            Entry::Fold(stack) => {
                if let Some(place) = layout.stacks.get_mut(&stack.id) {
                    place.lines.push(StackLine {
                        source: None,
                        path,
                        arrow: None,
                    });
                }
            }
        }
    }

    // A link between environments names its access on its own lane, in a gap between two cards,
    // where that covers no other line or name.
    let port_y = |link: &Edge, host: &str| {
        let other = if link.from == host {
            &link.to
        } else {
            &link.from
        };
        let way = side(index_of(host), index_of(other));
        let key = (host, way);
        let into = arrivals.get(&key).map_or(&[][..], Vec::as_slice);
        let leaving = usize::from(leaves.contains(&key));
        let port = if link.from == host && graph.back(link).is_none() {
            0
        } else {
            leaving + into.iter().position(|it| it.id == link.id).unwrap_or(0)
        };
        let ports = leaving + into.len();
        let height = card_height(graph.label(host));
        let pitch = if ports < 2 {
            0.
        } else {
            let room = height / 2. - PORT_MARGIN - PORT_FIRST;
            PORT_PITCH.min(room / (ports - 1) as f32)
        };
        center_of(host) + f32::from(way) * (PORT_FIRST + port as f32 * pitch)
    };
    let runs: Vec<(&Edge, f32, f32, f32)> = between
        .iter()
        .map(|link| {
            let lane = lane_between[link.id.as_str()] as f32;
            let x = card_x - metrics.between_first - lane * BETWEEN_STEP;
            (*link, x, port_y(link, &link.from), port_y(link, &link.to))
        })
        .collect();
    let mut badges: Vec<Rect> = Vec::new();
    for (link, x, from, to) in &runs {
        let (low, high) = ends(link);
        let mut gaps: Vec<f32> = Vec::new();
        for pair in hosts[low..=high].windows(2) {
            let (above, below) = (&layout.nodes[&pair[0].id], &layout.nodes[&pair[1].id]);
            gaps.push(above.y + above.height + GROUP_GAP / 2.);
            gaps.push(below.y - GROUP_GAP / 2.);
        }
        if index_of(&link.to) < index_of(&link.from) {
            gaps.reverse();
        }
        let place = |at: f32, is_right: bool| Rect {
            x: if is_right {
                x - BADGE_OVERHANG
            } else {
                x + BADGE_OVERHANG - BADGE_WIDTH
            },
            y: at - BADGE_HEIGHT / 2.,
            width: BADGE_WIDTH,
            height: BADGE_HEIGHT,
        };
        let is_clear = |rect: Rect| {
            let is_crossed = runs.iter().any(|(other, x, from, to)| {
                other.id != link.id
                    && *x > rect.x
                    && *x < rect.x + rect.width
                    && from.min(*to) < rect.y + rect.height
                    && from.max(*to) > rect.y
            });
            !is_crossed
                && !badges.iter().any(|other| rect.touches(*other, BADGE_GAP))
                && !pills.iter().any(|pill| rect.touches(*pill, 0.))
        };
        let options: Vec<(Rect, bool)> = gaps
            .iter()
            .flat_map(|at| [(place(*at, true), true), (place(*at, false), false)])
            .collect();
        let clear = options.iter().find(|it| is_clear(it.0)).copied();
        if let Some((rect, _)) = clear {
            badges.push(rect);
        }
        let badge = clear
            .or(options.first().copied())
            .map(|(rect, is_right)| Badge {
                rect,
                is_right,
                on_demand: clear.is_none(),
            });
        let is_two_way = graph.back(link).is_some();
        let start = (
            if is_two_way {
                card_x - ARROW_LENGTH
            } else {
                card_x
            },
            *from,
        );
        let end = (card_x - ARROW_LENGTH, *to);
        let line = LinkLine {
            path: elbow(start, *x, end),
            arrow: (card_x, *to),
            two_way: is_two_way.then(|| {
                let [back, forward] = elbow_halves(start, *x, end);
                (forward, back, (card_x, *from))
            }),
            badge,
        };
        layout.links.insert(link.id.clone(), line);
    }
    layout.environments_x = (!column.is_empty()).then_some(card_x);
    layout.targets_x = (!placed.is_empty()).then_some(bay_x);
    layout
}

impl Layout {
    /// What the arrow keys move between and the pointer finds: machines, then stacks.
    pub fn stops(&self) -> impl Iterator<Item = (&String, Rect)> {
        let stacks = self.stacks.iter().map(|(id, place)| (id, place.face));
        self.nodes
            .iter()
            .map(|(id, rect)| (id, *rect))
            .chain(stacks)
    }

    pub fn stop(&self, id: &str) -> Option<Rect> {
        let face = || self.stacks.get(id).map(|it| it.face);
        self.nodes.get(id).copied().or_else(face)
    }

    pub fn at(&self, spot: Spot) -> Option<&String> {
        self.stops()
            .find(|(_, rect)| rect.holds(spot))
            .map(|(id, _)| id)
    }

    /// The nearest stop in a direction. Sideways distance counts double.
    pub fn next(&self, from: &str, (dx, dy): (i8, i8)) -> Option<String> {
        let origin = self.stop(from)?.center();
        let score = |rect: Rect| {
            let (x, y) = rect.center();
            let (x, y) = (x - origin.0, y - origin.1);
            let along = x * f32::from(dx) + y * f32::from(dy);
            let across = if dx == 0 { x.abs() } else { y.abs() };
            (along >= 1.).then_some(along + across * 2.)
        };
        self.stops()
            .filter(|(id, _)| *id != from)
            .filter_map(|(id, rect)| Some((id, score(rect)?)))
            .min_by(|left, right| left.1.total_cmp(&right.1).then_with(|| left.0.cmp(right.0)))
            .map(|(id, _)| id.clone())
    }

    /// How tall the canvas wants to be at this width.
    pub fn canvas_height(&self, width: f32) -> f32 {
        let scale = FIT_MAX_SCALE.min(fit_scale(width, self.width, padding(width)));
        let wanted = self.height * scale + padding(width) * 2.;
        wanted.ceil().clamp(CANVAS_MIN, CANVAS_MAX)
    }
}

/// How the map is moved and scaled into its canvas.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    pub x: f32,
    pub y: f32,
    pub scale: f32,
}

fn padding(width: f32) -> f32 {
    if width < 720. { 16. } else { 28. }
}

fn fit_scale(available: f32, extent: f32, padding: f32) -> f32 {
    ((available - padding * 2.) / extent.max(1.)).max(0.01)
}

impl View {
    /// The whole map, centered, at the largest scale that shows all of it.
    pub fn fit(layout: &Layout, width: f32, height: f32) -> Self {
        let pad = padding(width);
        let scale = FIT_MAX_SCALE
            .min(fit_scale(width, layout.width, pad))
            .min(fit_scale(height, layout.height, pad));
        Self {
            scale,
            x: (width - layout.width * scale) / 2.,
            y: (height - layout.height * scale) / 2.,
        }
    }

    /// Keeps the point under `anchor` where it is. `fit` may lie below the least scale.
    pub fn zoomed(self, factor: f32, anchor: Spot, fit: f32) -> Self {
        let floor = MIN_SCALE.min(fit).min(self.scale);
        let scale = (self.scale * factor).clamp(floor, MAX_SCALE);
        let ratio = scale / self.scale;
        Self {
            scale,
            x: anchor.0 - (anchor.0 - self.x) * ratio,
            y: anchor.1 - (anchor.1 - self.y) * ratio,
        }
    }

    pub fn centered(scale: f32, rect: Rect, width: f32, height: f32) -> Self {
        let (x, y) = rect.center();
        Self {
            scale,
            x: width / 2. - x * scale,
            y: height / 2. - y * scale,
        }
    }

    pub fn to_screen(self, rect: Rect) -> Rect {
        Rect {
            x: rect.x * self.scale + self.x,
            y: rect.y * self.scale + self.y,
            width: rect.width * self.scale,
            height: rect.height * self.scale,
        }
    }

    pub fn to_map(self, (x, y): Spot) -> Spot {
        ((x - self.x) / self.scale, (y - self.y) / self.scale)
    }

    /// `anchorFleetView`: the view and the height of the canvas after a stack opened or closed.
    /// Its card stays where it was and the canvas grows for what it added.
    pub fn anchored(
        self,
        (width, height): (f32, f32),
        before: Rect,
        after: &StackPlace,
        layout: &Layout,
    ) -> (Self, f32) {
        let pad = padding(width);
        let scale = self.scale.min(fit_scale(width, after.width, pad));
        let face = after.face;
        let view = if scale < self.scale {
            Self {
                scale,
                x: pad - face.x * scale,
                y: before.y * self.scale + self.y - face.y * scale,
            }
        } else {
            Self {
                scale,
                x: self.x + (before.x - face.x) * scale,
                y: self.y + (before.y - face.y) * scale,
            }
        };
        let wanted = (view.y + layout.height * scale + pad).ceil();
        let height = if after.tray.is_some() {
            height.max(wanted)
        } else {
            height.min(wanted)
        };
        (view, height.clamp(CANVAS_MIN, CANVAS_MAX))
    }
}
