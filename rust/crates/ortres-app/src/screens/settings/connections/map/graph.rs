//! `environmentsMap.logic.ts` without the drawing: which machines this app knows, how it reaches
//! them and which of them are linked. An environment has one route here, as this app saves one
//! address for each.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use super::super::rules::{Link, LinkState};
use super::super::strings as copy;

pub const CLIENT: &str = "client";

/// Below this many machines a group of link targets is clearer drawn one by one.
const STACK_MIN: usize = 5;
/// Environments fold only once the app knows more than this many.
const FOLD_OVER: usize = 12;
const FOLD_MIN: usize = 3;
/// An open stack draws this many machines at most, then one card for the rest.
const SHOWN_MAX: usize = 24;

/// `EnvironmentConnectionPhase`
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Available,
    Offline,
    Connecting,
    Reconnecting,
    Connected,
    Failed,
    Unsupported,
}

/// What this app knows of the links an environment holds.
#[derive(Clone, Debug, PartialEq)]
pub enum Outgoing {
    Loaded(Vec<Link>),
    Loading,
    Failed(String),
    /// Linked environments is off or unsupported there.
    Off,
    /// Not connected, or not allowed to read.
    Unknown,
}

/// Whether an environment can be the source of a new link.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Linking {
    Ready,
    Disconnected,
    Off,
    Forbidden,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RouteState {
    InUse,
    Trying,
    Down,
    Idle,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Environment {
    /// The name this app has for its connection.
    pub key: String,
    pub machine: String,
    pub phase: Phase,
    pub enabled: bool,
    pub waits_for_approval: bool,
    /// The kind of its one route, in words.
    pub route: &'static str,
    pub outgoing: Outgoing,
    pub offers_links: bool,
    pub can_write: bool,
    /// Another machine can reach it at an address this app has.
    pub has_address: bool,
}

impl Environment {
    pub fn route_state(&self) -> RouteState {
        if !self.enabled {
            return RouteState::Idle;
        }
        match self.phase {
            Phase::Connected => RouteState::InUse,
            Phase::Connecting => RouteState::Trying,
            Phase::Unsupported | Phase::Available => RouteState::Idle,
            Phase::Reconnecting | Phase::Failed | Phase::Offline => RouteState::Down,
        }
    }

    pub fn linking(&self) -> Linking {
        if self.phase != Phase::Connected {
            Linking::Disconnected
        } else if !self.offers_links {
            Linking::Off
        } else if self.can_write {
            Linking::Ready
        } else {
            Linking::Forbidden
        }
    }

    /// This app can get a pairing code there itself.
    fn is_mintable(&self) -> bool {
        self.phase == Phase::Connected && self.can_write && self.has_address
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Body {
    Client,
    Environment(Box<Environment>),
    /// Seen only as another environment's link target.
    Target {
        address: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    pub id: String,
    /// Empty for this app.
    pub environment_id: String,
    pub label: String,
    pub body: Body,
}

impl Node {
    pub fn environment(&self) -> Option<&Environment> {
        match &self.body {
            Body::Environment(environment) => Some(environment),
            _ => None,
        }
    }

    pub fn is_target(&self) -> bool {
        matches!(self.body, Body::Target { .. })
    }

    /// An environment with a route from this app.
    pub fn is_host(&self) -> bool {
        self.environment().is_some()
    }
}

/// A link from one environment to a machine.
#[derive(Clone, Debug, PartialEq)]
pub struct Edge {
    pub id: String,
    pub from: String,
    pub to: String,
    pub link: Link,
    pub state: LinkState,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Graph {
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
    /// Where each node and edge lies in its list.
    places: HashMap<String, usize>,
}

pub fn node_id(environment_id: &str) -> String {
    format!("env:{environment_id}")
}

pub fn route_id(node: &str) -> String {
    format!("route:{node}")
}

fn edge_id(from: &str, to: &str) -> String {
    format!("link:{from}>{to}")
}

/// Read only is 0, full access 4.
pub fn level(access: &str) -> usize {
    copy::ACCESS
        .iter()
        .position(|(value, _, _)| *value == access)
        .unwrap_or(0)
}

/// Worst first: expired, failing, not answering, expiring soon, fine.
pub fn trouble(state: LinkState) -> u8 {
    match state {
        LinkState::Expired => 0,
        LinkState::Failing => 1,
        LinkState::Unreachable => 2,
        LinkState::Reachable(Some(_)) => 3,
        LinkState::Reachable(None) => 4,
    }
}

pub fn needs_attention(state: LinkState) -> bool {
    state != LinkState::Reachable(None)
}

/// One node per machine however often it is named.
pub fn build(environments: Vec<(String, String, Environment)>, now: i64) -> Graph {
    let mut nodes = vec![Node {
        id: CLIENT.to_owned(),
        environment_id: String::new(),
        label: copy::THIS_DEVICE.to_owned(),
        body: Body::Client,
    }];
    let mut known = HashSet::new();
    for (environment_id, label, environment) in environments {
        let id = node_id(&environment_id);
        if known.insert(id.clone()) {
            nodes.push(Node {
                id,
                environment_id,
                label,
                body: Body::Environment(Box::new(environment)),
            });
        }
    }
    let mut edges: Vec<Edge> = Vec::new();
    let mut linked = HashSet::new();
    for source in nodes.clone() {
        let Some(Outgoing::Loaded(links)) = source.environment().map(|it| &it.outgoing) else {
            continue;
        };
        for link in links {
            let to = node_id(&link.environment_id);
            let id = edge_id(&source.id, &to);
            if to == source.id || !linked.insert(id.clone()) {
                continue;
            }
            if known.insert(to.clone()) {
                nodes.push(Node {
                    id: to.clone(),
                    environment_id: link.environment_id.clone(),
                    label: link.label.clone(),
                    body: Body::Target {
                        address: link.urls.first().cloned(),
                    },
                });
            }
            edges.push(Edge {
                id,
                from: source.id.clone(),
                to,
                state: link.state(now),
                link: link.clone(),
            });
        }
    }
    let nodes_at = nodes.iter().enumerate().map(|(at, it)| (it.id.clone(), at));
    let edges_at = edges.iter().enumerate().map(|(at, it)| (it.id.clone(), at));
    let places = nodes_at.chain(edges_at).collect();
    Graph {
        nodes,
        edges,
        places,
    }
}

impl Graph {
    pub fn node(&self, id: &str) -> Option<&Node> {
        self.nodes
            .get(*self.places.get(id)?)
            .filter(|it| it.id == id)
    }

    pub fn edge(&self, id: &str) -> Option<&Edge> {
        self.edges
            .get(*self.places.get(id)?)
            .filter(|it| it.id == id)
    }

    pub fn label(&self, id: &str) -> &str {
        self.node(id).map_or("", |it| &it.label)
    }

    /// The link the other way, when both have the same access: the two are drawn as one line.
    pub fn back(&self, edge: &Edge) -> Option<&Edge> {
        self.edge(&edge_id(&edge.to, &edge.from))
            .filter(|back| back.link.access == edge.link.access)
    }

    /// The links that get a line: of a two-way link the one listed first.
    pub fn drawn(&self) -> impl Iterator<Item = &Edge> {
        self.edges
            .iter()
            .enumerate()
            .filter(|(at, edge)| {
                self.back(edge)
                    .is_none_or(|back| self.places.get(&back.id) > Some(at))
            })
            .map(|(_, edge)| edge)
    }

    /// The link whose line stands for `id`.
    pub fn drawn_id(&self, id: &str) -> Option<String> {
        let edge = self.edge(id)?;
        let first = self
            .back(edge)
            .filter(|back| self.places.get(&back.id) < self.places.get(id));
        Some(first.unwrap_or(edge).id.clone())
    }

    /// `linkBackOffer`: the target can be linked back to the source with no pasted code.
    pub fn can_link_back(&self, edge: &Edge) -> bool {
        let environment = |id: &str| self.node(id).and_then(Node::environment);
        let (Some(source), Some(target)) = (environment(&edge.from), environment(&edge.to)) else {
            return false;
        };
        let Outgoing::Loaded(_) = target.outgoing else {
            return false;
        };
        let back = self.edge(&edge_id(&edge.to, &edge.from));
        source.is_mintable()
            && target.linking() == Linking::Ready
            && back.is_none_or(|it| it.link.is_expired())
    }

    /// Machines whose name holds the query, in name order.
    pub fn search(&self, query: &str) -> Vec<String> {
        let needle = query.trim().to_lowercase();
        if needle.is_empty() {
            return Vec::new();
        }
        let mut found: Vec<&Node> = self
            .nodes
            .iter()
            .filter(|it| it.body != Body::Client && it.label.to_lowercase().contains(&needle))
            .collect();
        found.sort_by(|left, right| compare_labels(&left.label, &right.label));
        found.into_iter().map(|it| it.id.clone()).collect()
    }
}

/// Machines, links (`None` while the total is not known) and whether a list is still loading.
pub fn summary(graph: &Graph) -> (usize, Option<usize>, bool) {
    let lists: Vec<&Outgoing> = graph
        .nodes
        .iter()
        .filter_map(Node::environment)
        .filter(|it| it.phase == Phase::Connected)
        .map(|it| &it.outgoing)
        .collect();
    let is_loading = lists.iter().any(|it| matches!(it, Outgoing::Loading));
    let is_known = !is_loading
        && lists.iter().any(|it| matches!(it, Outgoing::Loaded(_)))
        && !lists.iter().any(|it| matches!(it, Outgoing::Failed(_)));
    (
        graph.nodes.len() - 1,
        is_known.then_some(graph.edges.len()),
        is_loading,
    )
}

/// Letters without case, and digits by their value: `vm-9` comes before `vm-10`.
pub fn compare_labels(left: &str, right: &str) -> Ordering {
    let (left, right) = (left.to_lowercase(), right.to_lowercase());
    let (mut left, mut right) = (left.chars().peekable(), right.chars().peekable());
    let number = |chars: &mut std::iter::Peekable<std::str::Chars<'_>>| {
        let mut value = 0_u64;
        while let Some(digit) = chars.peek().and_then(|it| it.to_digit(10)) {
            value = value.saturating_mul(10).saturating_add(u64::from(digit));
            chars.next();
        }
        value
    };
    loop {
        let order = match (left.peek(), right.peek()) {
            (None, None) => return Ordering::Equal,
            (None, _) => return Ordering::Less,
            (_, None) => return Ordering::Greater,
            (Some(a), Some(b)) if a.is_ascii_digit() && b.is_ascii_digit() => {
                number(&mut left).cmp(&number(&mut right))
            }
            _ => left.next().cmp(&right.next()),
        };
        if order != Ordering::Equal {
            return order;
        }
    }
}

/// Why environments with no links are folded away.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    Offline,
    Off,
    Update,
}

/// Machines drawn as one card: link targets with the same links in, or environments with no
/// links that this app is not connected to.
#[derive(Clone, Debug, PartialEq)]
pub struct Stack {
    pub id: String,
    /// The environments linking to every member, uppermost first, with their access.
    pub sources: Vec<(String, String)>,
    /// `None` for link targets.
    pub group: Option<Group>,
    /// In name order.
    pub members: Vec<String>,
    /// The links, or routes, one line stands for.
    pub edges: Vec<String>,
    /// Members every one of whose links answers.
    pub reachable: usize,
    pub range: String,
    pub is_open: bool,
}

impl Stack {
    pub fn shown(&self) -> &[String] {
        &self.members[..self.members.len().min(SHOWN_MAX)]
    }

    /// Some of its linked machines do not answer.
    pub fn is_partial(&self) -> bool {
        self.group.is_none() && self.reachable < self.members.len()
    }
}

fn fold_group(environment: &Environment) -> Option<Group> {
    if environment.phase == Phase::Unsupported {
        return Some(Group::Update);
    }
    if !environment.enabled {
        return Some(Group::Off);
    }
    // One still dialling stays a card: it is about to change.
    matches!(
        environment.phase,
        Phase::Offline | Phase::Failed | Phase::Available
    )
    .then_some(Group::Offline)
}

pub fn stacks(graph: &Graph, open: &HashSet<String>) -> Vec<Stack> {
    let sorted = |mut members: Vec<String>| {
        members.sort_by(|left, right| {
            compare_labels(graph.label(left), graph.label(right)).then_with(|| left.cmp(right))
        });
        members
    };
    let range = |members: &[String]| {
        let label = |id: Option<&String>| id.map_or("", |id| graph.label(id)).to_owned();
        let (first, last) = (label(members.first()), label(members.last()));
        if first == last {
            first
        } else {
            format!("{first} … {last}")
        }
    };
    // Links are listed host by host, so the links into a machine are in the order of the hosts.
    let mut incoming: HashMap<&str, Vec<&Edge>> = HashMap::new();
    for edge in &graph.edges {
        incoming.entry(&edge.to).or_default().push(edge);
    }
    // By the exact links in, so every member is drawn by the same lines.
    let mut groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for node in graph.nodes.iter().filter(|it| it.is_target()) {
        let links = incoming.get(node.id.as_str()).into_iter().flatten();
        let links: Vec<String> = links
            .map(|it| format!("{}:{}", it.from, it.link.access))
            .collect();
        let id = format!("stack:{}", links.join("|"));
        groups.entry(id).or_default().push(node.id.clone());
    }
    let mut stacks = Vec::new();
    for (id, members) in groups {
        if members.len() < STACK_MIN {
            continue;
        }
        let members = sorted(members);
        let links_of = |member: &String| incoming.get(member.as_str()).into_iter().flatten();
        stacks.push(Stack {
            is_open: open.contains(&id),
            id,
            sources: links_of(&members[0])
                .map(|it| (it.from.clone(), it.link.access.clone()))
                .collect(),
            group: None,
            edges: members
                .iter()
                .flat_map(links_of)
                .map(|it| it.id.clone())
                .collect(),
            reachable: members
                .iter()
                .filter(|it| links_of(it).all(|it| matches!(it.state, LinkState::Reachable(_))))
                .count(),
            range: range(&members),
            members,
        });
    }
    if graph.nodes.iter().filter(|it| it.is_host()).count() <= FOLD_OVER {
        return stacks;
    }
    let linked: HashSet<&str> = graph
        .edges
        .iter()
        .flat_map(|it| [it.from.as_str(), it.to.as_str()])
        .collect();
    for (group, id) in [
        (Group::Offline, "fold:offline"),
        (Group::Off, "fold:off"),
        (Group::Update, "fold:update"),
    ] {
        let members = graph
            .nodes
            .iter()
            .filter(|it| {
                !linked.contains(it.id.as_str())
                    && it.environment().and_then(fold_group) == Some(group)
            })
            .map(|it| it.id.clone())
            .collect();
        let members: Vec<String> = sorted(members);
        if members.len() < FOLD_MIN {
            continue;
        }
        stacks.push(Stack {
            id: id.to_owned(),
            sources: Vec::new(),
            group: Some(group),
            edges: members.iter().map(|it| route_id(it)).collect(),
            reachable: 0,
            range: range(&members),
            is_open: open.contains(id),
            members,
        });
    }
    stacks
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Focus {
    Node(String),
    Edge(String),
    Stack(String),
}

/// What a focus lights up: machines, and links and routes by their ids.
#[derive(Default)]
pub struct Lit {
    pub nodes: HashSet<String>,
    pub edges: HashSet<String>,
}

/// One hop only, plus how this app gets there: a link does not chain.
pub fn neighborhood(graph: &Graph, stacks: &[Stack], focus: &Focus) -> Lit {
    let mut lit = Lit::default();
    let mut sources = HashSet::new();
    let stack = match focus {
        Focus::Stack(id) => stacks.iter().find(|it| it.id == *id),
        _ => None,
    };
    for edge in &graph.edges {
        let is_touched = match focus {
            Focus::Stack(_) => stack.is_some_and(|it| it.edges.contains(&edge.id)),
            Focus::Edge(id) => {
                edge.id == *id || graph.back(edge).is_some_and(|back| back.id == *id)
            }
            Focus::Node(id) => edge.from == *id || edge.to == *id,
        };
        if !is_touched {
            continue;
        }
        lit.edges.insert(edge.id.clone());
        lit.nodes.extend([edge.from.clone(), edge.to.clone()]);
        if !matches!(focus, Focus::Node(id) if edge.to != *id) {
            sources.insert(edge.from.as_str());
        }
    }
    for host in graph.nodes.iter().filter(|it| it.is_host()) {
        let route = route_id(&host.id);
        let is_touched = match focus {
            Focus::Stack(_) => stack.is_some_and(|it| it.edges.contains(&route)),
            Focus::Edge(_) => false,
            Focus::Node(id) => host.id == *id || id == CLIENT,
        };
        if is_touched {
            lit.nodes.insert(host.id.clone());
        }
        // This app reaches the focus through whichever environment holds the link to it.
        if is_touched || sources.contains(host.id.as_str()) {
            lit.nodes.insert(CLIENT.to_owned());
            lit.edges.insert(route);
        }
    }
    if let Focus::Node(id) = focus
        && graph.node(id).is_some()
    {
        lit.nodes.insert(id.clone());
    }
    lit
}

/// How a link to a machine gets its pairing code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Path {
    /// This app gets it there with its own session.
    CodeLess,
    /// The user brings one.
    PairingCode,
}

/// What pressing or dropping an environment's link handle starts, with the ids of nodes.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Batch(Vec<String>),
    /// This app has no session on any of them, so each needs a pairing code.
    CodeOnly(Vec<String>),
    One {
        /// `None` when no machine was named.
        target: Option<String>,
        path: Path,
        renews: bool,
    },
}

fn offer(graph: &Graph, source: &str, target: &str) -> Option<Action> {
    let node = graph.node(target)?;
    if source == target || node.body == Body::Client {
        return None;
    }
    let renews = graph
        .edge(&edge_id(source, target))
        .is_some_and(|it| it.state != LinkState::Expired);
    let path = if node.environment().is_some_and(Environment::is_mintable) {
        Path::CodeLess
    } else {
        Path::PairingCode
    };
    Some(Action::One {
        target: Some(target.to_owned()),
        path,
        renews,
    })
}

/// A drop on a stack links to its machines; a drop on a ticked machine, or a press of the handle
/// while others are ticked, links to those. Anything else is one link.
pub fn link_action(
    graph: &Graph,
    stacks: &[Stack],
    ticked: &BTreeSet<String>,
    source: &str,
    target: Option<&str>,
) -> Option<Action> {
    if graph.node(source)?.environment()?.linking() != Linking::Ready {
        return None;
    }
    let several = |picked: &mut dyn Iterator<Item = &String>| {
        let machines: Vec<&Node> = picked
            .filter(|id| *id != source)
            .filter_map(|id| graph.node(id))
            .filter(|it| it.body != Body::Client)
            .collect();
        let ids = || machines.iter().map(|it| it.id.clone()).collect();
        if machines.iter().any(|it| it.is_host()) {
            return Some(Action::Batch(ids()));
        }
        match machines.as_slice() {
            [] => None,
            [only] => offer(graph, source, &only.id),
            _ => Some(Action::CodeOnly(ids())),
        }
    };
    if let Some(stack) = target.and_then(|id| stacks.iter().find(|it| it.id == id)) {
        return several(&mut stack.members.iter());
    }
    if target.is_none_or(|id| ticked.contains(id))
        && let Some(action) = several(&mut ticked.iter())
    {
        return Some(action);
    }
    match target {
        Some(target) => offer(graph, source, target),
        None => Some(Action::One {
            target: None,
            path: Path::PairingCode,
            renews: false,
        }),
    }
}
