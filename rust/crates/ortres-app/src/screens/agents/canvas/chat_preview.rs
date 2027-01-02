//! Compact, read-only workflow diagrams inside Team Chat messages.

use std::collections::{HashMap, HashSet};

use gpui_kit::*;
use ortres_shared::team_workflow::{
    WorkflowEdgeCondition, WorkflowEdgeKind, WorkflowExtractLink, parse_workflow_mermaid,
    workflow_extract::layout_workflow_nodes_with_rows,
};

use super::super::kit;
use super::board::{link_color, paint_preview_link};
use super::geometry::{Rect, Route, Spot, route};
use crate::theme::{AGENT_COLORS, Theme};

const CARD: (f32, f32) = (166., 36.);
const ROW_GAP: f32 = 48.;
const COLUMN_GAP: f32 = 326.;
const PADDING: f32 = 22.;

pub(in crate::screens::agents) struct Flowchart {
    nodes: Vec<Node>,
    links: Vec<Link>,
    size: Spot,
}

struct Node {
    id: String,
    name: SharedString,
    bounds: Rect,
    color: usize,
}

struct Link {
    route: Route,
    kind: WorkflowEdgeKind,
    label: String,
}

impl Flowchart {
    pub(in crate::screens::agents) fn parse(source: &str) -> Option<Self> {
        if source.len() > 128 * 1024 {
            return None;
        }
        let header = source
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty() && !line.starts_with("%%"))?
            .split_whitespace()
            .next()?;
        if !header.eq_ignore_ascii_case("flowchart") && !header.eq_ignore_ascii_case("graph") {
            return None;
        }
        let graph = parse_workflow_mermaid(source);
        if !graph.errors.is_empty()
            || graph.nodes.is_empty()
            || graph.nodes.len() > 48
            || graph.links.len() > 96
        {
            return None;
        }

        let ids: Vec<_> = graph.nodes.iter().map(|node| node.id.clone()).collect();
        let layout_links: Vec<_> = graph
            .links
            .iter()
            .map(|edge| WorkflowExtractLink {
                from: edge.from.clone(),
                to: edge.to.clone(),
            })
            .collect();
        let positions = layout_workflow_nodes_with_rows(&ids, &layout_links, Some((0, 0)), 8);
        let mut last_row = HashMap::<i32, i32>::new();
        for &(x, y) in positions.values() {
            let row = y / 170;
            last_row
                .entry(x)
                .and_modify(|last| *last = row.max(*last))
                .or_insert(row);
        }
        let max_row = last_row.values().copied().max().unwrap_or_default();
        let mut nodes = Vec::with_capacity(graph.nodes.len());
        let mut bounds_by_id = HashMap::with_capacity(graph.nodes.len());
        for (index, node) in graph.nodes.into_iter().enumerate() {
            let &(x, y) = positions.get(&node.id)?;
            let center = (max_row - last_row[&x]) as f32 * ROW_GAP / 2.;
            let bounds = Rect {
                x: PADDING + x as f32 / 300. * COLUMN_GAP,
                y: PADDING + y as f32 / 170. * ROW_GAP + center,
                width: CARD.0,
                height: CARD.1,
            };
            bounds_by_id.insert(node.id.clone(), bounds);
            nodes.push(Node {
                id: node.id,
                name: node.label.into(),
                bounds,
                color: index,
            });
        }
        let all = Rect::around(nodes.iter().map(|node| node.bounds))?;
        let size = (all.right() + PADDING, all.bottom() + PADDING);
        let mut labels = HashSet::new();
        let links = graph
            .links
            .into_iter()
            .filter_map(|edge| {
                let source = *bounds_by_id.get(&edge.from)?;
                let target = *bounds_by_id.get(&edge.to)?;
                let path = if edge.from == edge.to {
                    let x = source.right();
                    let y = source.y + source.height / 2.;
                    Route {
                        corners: [
                            (x, y - 8.),
                            (x + 16., y - 8.),
                            (x + 16., y + 8.),
                            (x, y + 8.),
                        ],
                        label: (x + 16., y - 8.),
                    }
                } else {
                    route(source, target, 0.)
                };
                let relation = match edge.kind {
                    WorkflowEdgeKind::Delegation => "delegates",
                    WorkflowEdgeKind::Dependency => "waits for",
                    WorkflowEdgeKind::Communication => "talks to",
                    WorkflowEdgeKind::Result => "reports to",
                };
                let mut label = edge.label.as_deref().unwrap_or(relation).to_owned();
                if edge.condition != WorkflowEdgeCondition::Always {
                    label.push_str(" ? on ");
                    label.push_str(edge.condition.as_str());
                }
                if let Some(limit) = edge.max_loops {
                    label.push_str(&format!(" ? max {limit}"));
                }
                let key = (
                    path.label.0.round() as i32,
                    path.label.1.round() as i32,
                    label.clone(),
                );
                if !labels.insert(key) {
                    label.clear();
                }
                Some(Link {
                    route: path,
                    kind: edge.kind,
                    label,
                })
            })
            .collect();
        Some(Self { nodes, links, size })
    }

    pub(in crate::screens::agents) fn element(&self, theme: &Theme) -> Div {
        let (width, height) = self.size;
        let arrows: Vec<_> = self
            .links
            .iter()
            .map(|link| (link.route, link_color(link.kind.as_str(), theme), link.kind))
            .collect();
        let background = theme.colors.background;
        div()
            .w_full()
            .flex()
            .justify_center()
            .bg(background)
            .p_2()
            .child(
                div()
                    .relative()
                    .w_full()
                    .max_w(px(width * 1.12))
                    .h(px((height * 1.05).clamp(110., 382.)))
                    .child(
                        canvas(
                            |_, _, _| (),
                            move |bounds, (), window, _| {
                                let project = |(x, y): Spot| {
                                    (
                                        x / width * f32::from(bounds.size.width),
                                        y / height * f32::from(bounds.size.height),
                                    )
                                };
                                for (route, color, kind) in arrows {
                                    let projected = Route {
                                        corners: route.corners.map(project),
                                        label: project(route.label),
                                    };
                                    paint_preview_link(
                                        &projected,
                                        bounds.origin,
                                        color.opacity(0.82),
                                        kind.as_str(),
                                        window,
                                    );
                                }
                            },
                        )
                        .absolute()
                        .inset_0()
                        .size_full(),
                    )
                    .children(
                        self.links
                            .iter()
                            .filter(|link| !link.label.is_empty())
                            .map(|link| {
                                let to = link.route.corners[3];
                                let (dx, dy) = link.route.heading();
                                let x = if dx == 0. {
                                    link.route.label.0
                                } else {
                                    to.0 - dx * 42.
                                };
                                let y = to.1 - dy * 24. - 15.;
                                div()
                                    .absolute()
                                    .left(relative((x - 36.) / width))
                                    .top(relative(y / height))
                                    .w(relative(72. / width))
                                    .px_1()
                                    .rounded_sm()
                                    .text_center()
                                    .text_size(px(10.))
                                    .line_height(px(12.))
                                    .truncate()
                                    .text_color(link_color(link.kind.as_str(), theme))
                                    .child(link.label.clone())
                            }),
                    )
                    .children(self.nodes.iter().map(|node| {
                        let color =
                            kit::stored_color(AGENT_COLORS[node.color % AGENT_COLORS.len()], theme);
                        let rect = node.bounds;
                        div()
                            .id(SharedString::from(format!("workflow-node-{}", node.id)))
                            .test_support()
                            .absolute()
                            .left(relative(rect.x / width))
                            .top(relative(rect.y / height))
                            .w(relative(rect.width / width))
                            .h(relative(rect.height / height))
                            .flex()
                            .items_center()
                            .gap_2()
                            .px_2()
                            .rounded(theme.sizes.radius_lg)
                            .border_1()
                            .border_color(color.opacity(0.60))
                            .bg(color.opacity(0.12))
                            .text_color(theme.colors.foreground)
                            .child(div().size(px(8.)).flex_none().rounded_full().bg(color))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(node.name.clone()),
                            )
                    })),
            )
    }
}
