//! `EnvironmentsMapDetails.tsx`: what is selected on the map, with the controls the list keeps on
//! each row.

use std::ops::Range;

use super::super::linking::Machine;
use super::super::rules::{Link, machine_kind};
use super::super::{Question, row};
use super::*;
use crate::screens::settings::access::minute;
use crate::ui::Control as _;

const MEMBER_ROW: f32 = 28.;
const MEMBER_ROWS: usize = 9;

fn section() -> Div {
    div().flex().flex_col().px_4().py_3()
}

fn heading(title: String, detail: Option<String>, theme: &Theme) -> Div {
    div()
        .flex()
        .flex_wrap()
        .items_baseline()
        .gap_x_2()
        .gap_y_0p5()
        .mb_2()
        .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(title))
        .children(detail.map(|it| div().text_color(theme.colors.muted_foreground).child(it)))
}

fn summary(graph: &Graph, theme: &Theme) -> Div {
    let (machines, links, is_loading) = graph::summary(graph);
    let attention = graph.edges.iter().filter(|it| needs_attention(it.state));
    let attention = attention.count();
    let detail = if is_loading {
        Some(s::LOADING.to_owned())
    } else {
        (attention > 0).then(|| s::need_attention(attention))
    };
    section().child(heading(s::summary(machines, links), detail, theme))
}

/// How a link is doing, with the colour that says so.
fn condition(state: LinkState, words: String, theme: &Theme) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap_1p5()
        .text_color(if needs_attention(state) {
            health_color(state, theme)
        } else {
            theme.colors.muted_foreground
        })
        .child(health_glyph(state, 1., theme))
        .child(words)
}

fn cell(text: impl Into<SharedString>) -> Div {
    div().flex_1().min_w_0().truncate().child(text.into())
}

fn address_cell(text: String, theme: &Theme) -> Div {
    cell(text)
        .font_family(theme.typography.code_font_family.clone())
        .text_size(theme.typography.text_2xs)
        .text_color(theme.colors.muted_foreground)
}

fn detail_row(id: String, name: String, theme: &Theme, cx: &App) -> Stateful<Div> {
    let hovered = theme.colors.accent;
    div()
        .id(ElementId::Name(id.into()))
        .control(Role::Button, name, cx)
        .flex()
        .items_center()
        .gap_3()
        .h(px(MEMBER_ROW))
        .px_1p5()
        .rounded(theme.sizes.radius_md)
        .hover(move |it| it.bg(hovered))
}

/// One machine in the list of a stack.
#[derive(Clone)]
struct Member {
    id: String,
    label: String,
    detail: String,
    address: String,
    worst: Option<LinkState>,
}

fn members(graph: &Graph, stack: &Stack) -> Vec<Member> {
    let member = |id: &String| {
        let node = graph.node(id)?;
        let (detail, address, worst) = match &node.body {
            Body::Client => return None,
            Body::Environment(environment) => {
                (state_words(environment).to_owned(), String::new(), None)
            }
            Body::Target { address } => {
                let into: Vec<&Edge> = graph.edges.iter().filter(|it| it.to == *id).collect();
                let detail = match into.as_slice() {
                    [only] => access_label(&only.link.access).to_owned(),
                    _ => s::links_in(into.len()),
                };
                let worst = into.iter().map(|it| it.state).min_by_key(|it| trouble(*it));
                (detail, address.clone().unwrap_or_default(), worst)
            }
        };
        Some(Member {
            id: id.clone(),
            label: node.label.clone(),
            detail,
            address,
            worst,
        })
    };
    stack.members.iter().filter_map(member).collect()
}

fn links_note(label: &str, environment: &Environment) -> Option<String> {
    if environment.phase != Phase::Connected {
        return Some(s::LINKS_HIDDEN.to_owned());
    }
    match &environment.outgoing {
        Outgoing::Off => Some(s::turn_on_links(label)),
        Outgoing::Unknown => Some(s::may_not_read(label)),
        Outgoing::Failed(error) => Some(s::could_not_load(label, error)),
        Outgoing::Loading => Some(s::LINKS_LOADING.to_owned()),
        Outgoing::Loaded(_) => None,
    }
}

impl ConnectionsScreen {
    pub(in crate::screens::settings::connections) fn fleet_details(
        &self,
        map: &Entity<FleetMap>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let (graph, picked, stack) = {
            let map = map.read(cx);
            let stack = match &map.picked {
                Some(Focus::Stack(id)) => map.stacks.iter().find(|it| it.id == *id).cloned(),
                _ => None,
            };
            (map.graph.clone(), map.picked.clone(), stack)
        };
        let body = match (&picked, stack) {
            (Some(Focus::Stack(_)), Some(stack)) => {
                self.stack_details(map, &graph, stack, theme, cx)
            }
            (Some(Focus::Edge(id)), _) => match graph.edge(id) {
                None => summary(&graph, theme),
                Some(edge) => {
                    let back = graph.back(edge);
                    let muted = theme.colors.muted_foreground;
                    section()
                        .gap_4()
                        .when(back.is_some(), |it| {
                            it.child(div().text_color(muted).child(s::TWO_LINKS))
                        })
                        .child(self.link_details(map, &graph, edge, true, theme, cx))
                        .children(
                            back.map(|it| self.link_details(map, &graph, it, true, theme, cx)),
                        )
                }
            },
            (Some(Focus::Node(id)), _) => match graph.node(id) {
                None => summary(&graph, theme),
                Some(node) => self.node_details(map, &graph, node, theme, cx),
            },
            _ => summary(&graph, theme),
        };
        div()
            .id("map-details")
            .role(Role::Group)
            .aria_label(s::DETAILS)
            .min_h(px(80.))
            .border_t_1()
            .border_color(theme.colors.border.opacity(0.6))
            .text_xs()
            .child(body)
    }

    fn link_rows(
        &self,
        map: &Entity<FleetMap>,
        graph: &Graph,
        edges: &[&Edge],
        names_source: bool,
        theme: &Theme,
        cx: &App,
    ) -> Stateful<Div> {
        let rows = edges.iter().map(|edge| {
            let other = if names_source { &edge.from } else { &edge.to };
            let label = graph.label(other).to_owned();
            let words = if needs_attention(edge.state) {
                health_label(edge.state)
            } else {
                s::expires_on(&minute(&edge.link.expires_at))
            };
            let access = access_label(&edge.link.access);
            let name = format!("{label}, {access}, {words}");
            let (map, focus) = (map.clone(), Focus::Edge(edge.id.clone()));
            detail_row(format!("detail-{}", edge.id), name, theme, cx)
                .child(access_meter(
                    &edge.link.access,
                    1.,
                    theme.colors.foreground.opacity(0.8),
                ))
                .child(cell(label).font_weight(FontWeight::MEDIUM))
                .child(cell(access))
                .child(address_cell(
                    edge.link.urls.first().cloned().unwrap_or_default(),
                    theme,
                ))
                .child(condition(edge.state, words, theme))
                .on_click(move |_, window, cx| {
                    map.update(cx, |map, cx| map.select(Some(focus.clone()), window, cx));
                })
        });
        let side = if names_source { "in" } else { "out" };
        div()
            .id(ElementId::Name(format!("detail-links-{side}").into()))
            .max_h(px(192.))
            .overflow_y_scroll()
            .children(rows)
    }

    fn node_details(
        &self,
        map: &Entity<FleetMap>,
        graph: &Graph,
        node: &Node,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let muted = theme.colors.muted_foreground;
        let note = |text: String| div().text_color(muted).child(text);
        let title = |text: String| {
            div()
                .flex()
                .items_center()
                .gap_3()
                .min_h_6()
                .child(div().font_weight(FontWeight::MEDIUM).child(text))
        };
        let incoming: Vec<&Edge> = graph.edges.iter().filter(|it| it.to == node.id).collect();
        let environment = match &node.body {
            Body::Client => {
                let hosts: Vec<&Environment> =
                    graph.nodes.iter().filter_map(Node::environment).collect();
                let connected = hosts.iter().filter(|it| it.phase == Phase::Connected);
                let detail = s::connected_of(connected.count(), hosts.len());
                return section()
                    .child(heading(node.label.clone(), Some(detail), theme))
                    .child(note(s::EACH_LINE.to_owned()));
            }
            Body::Target { address } => {
                let host = address.clone();
                let add = Button::new("detail-add")
                    .icon(IconName::Plus)
                    .label(copy::ADD)
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Xs)
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.show_add(host.clone(), None, window, cx);
                    }));
                let detail = Some(s::KNOWN_BY_LINK.to_owned());
                let links = incoming
                    .iter()
                    .map(|it| self.link_details(map, graph, it, false, theme, cx))
                    .collect::<Vec<_>>();
                return section()
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_start()
                            .justify_between()
                            .gap_2()
                            .child(heading(node.label.clone(), detail, theme))
                            .child(add),
                    )
                    .child(div().flex().flex_col().gap_4().children(links))
                    .child(note(s::LINKS_HIDDEN.to_owned()).mt_3());
            }
            Body::Environment(environment) => environment,
        };
        let place = self
            .places(cx)
            .into_iter()
            .find(|it| it.environment_id == node.environment_id);
        let is_saved = place.as_ref().is_some_and(|it| it.is_saved);
        let head = place.map(|place| {
            if place.is_saved {
                return self.environment(&place, theme, cx);
            }
            let version = place.config.as_ref().and_then(|config| {
                let version = config["environment"]["serverVersion"].as_str();
                version.map(str::to_owned)
            });
            let said = [
                Some(environment.route.to_owned()),
                Some(state_words(environment).to_owned()),
                version,
            ];
            let said: Vec<String> = said.into_iter().flatten().collect();
            let kind = machine_kind(place.config.as_deref());
            row(
                &kind,
                &place.label,
                false,
                div().child(said.join(" · ")),
                theme,
            )
        });
        let is_ready = environment.linking() == Linking::Ready;
        let reconnects = is_saved
            && environment.enabled
            && !matches!(environment.phase, Phase::Connected | Phase::Unsupported);
        let retried = environment.key.clone();
        let reconnect = reconnects.then(|| {
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(note(state_words(environment).to_owned()))
                .child(
                    Button::new("detail-reconnect")
                        .label(s::RECONNECT)
                        .variant(ButtonVariant::Outline)
                        .size(ButtonSize::Xs)
                        .disabled(environment.phase == Phase::Connecting)
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.retry(&retried, cx);
                        })),
                )
        });
        let outgoing: Vec<&Edge> = graph.edges.iter().filter(|it| it.from == node.id).collect();
        let is_loaded = matches!(environment.outgoing, Outgoing::Loaded(_));
        let link = is_ready.then(|| {
            let (map, source) = (map.clone(), node.id.clone());
            Button::new("detail-link")
                .icon(IconName::Plus)
                .label(copy::LINK)
                .size(ButtonSize::Xs)
                .on_click(move |_, _, cx| {
                    map.update(cx, |map, cx| map.ask(&source, None, cx));
                })
        });
        let out = (is_loaded || link.is_some()).then(|| {
            let words = is_loaded.then(|| s::links_to(outgoing.len()));
            div()
                .child(title(words.unwrap_or_default()).children(link))
                .child(self.link_rows(map, graph, &outgoing, false, theme, cx))
        });
        div().children(head).child(
            section()
                .gap_3()
                .border_t_1()
                .border_color(theme.colors.border.opacity(0.6))
                .children(reconnect)
                .children(links_note(&node.label, environment).map(note))
                .children(out)
                .child(
                    div()
                        .child(title(s::linked_from(incoming.len())))
                        .child(self.link_rows(map, graph, &incoming, true, theme, cx)),
                ),
        )
    }

    fn link_details(
        &self,
        map: &Entity<FleetMap>,
        graph: &Graph,
        edge: &Edge,
        offers_back: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let link: &Link = &edge.link;
        let muted = theme.colors.muted_foreground;
        let end = |id: &str, cx: &App| {
            let label = graph.label(id).to_owned();
            let (map, focus) = (map.clone(), Focus::Node(id.to_owned()));
            div()
                .id(ElementId::Name(format!("end-{}-{id}", edge.id).into()))
                .control(Role::Button, label.clone(), cx)
                .rounded_sm()
                .font_weight(FontWeight::MEDIUM)
                .hover(Styled::underline)
                .child(label)
                .on_click(move |_, window, cx| {
                    map.update(cx, |map, cx| map.select(Some(focus.clone()), window, cx));
                })
        };
        let source = graph.node(&edge.from).and_then(Node::environment);
        let back = (offers_back && graph.can_link_back(edge)).then(|| {
            let (map, from, to) = (map.clone(), edge.to.clone(), edge.from.clone());
            Button::new(format!("back-{}", edge.id))
                .label(s::LINK_BACK)
                .variant(ButtonVariant::Outline)
                .size(ButtonSize::Xs)
                .on_click(move |_, _, cx| {
                    map.update(cx, |_, cx| {
                        cx.emit(Wish::Link {
                            source: from.clone(),
                            target: Some(to.clone()),
                        });
                    });
                })
        });
        let forget = source.filter(|it| it.can_write).map(|source| {
            let busy = (source.key.clone(), link.environment_id.clone());
            let is_busy = self.forgetting.contains(&busy);
            let question = Question::Forget {
                key: busy.0,
                environment_id: busy.1,
                label: link.label.clone(),
            };
            Button::new(format!("detail-forget-{}", edge.id))
                .label(if is_busy {
                    copy::FORGETTING
                } else {
                    copy::FORGET
                })
                .variant(ButtonVariant::DestructiveOutline)
                .size(ButtonSize::Xs)
                .disabled(is_busy)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.question = Some(question.clone());
                    cx.notify();
                }))
        });
        let fact = |label: &'static str, value: Div| {
            div()
                .flex()
                .gap_4()
                .child(div().flex_none().w(px(88.)).text_color(muted).child(label))
                .child(value.flex_1().min_w_0())
        };
        let (_, access, meaning) = copy::ACCESS[level(&link.access)];
        let when = |date: &str| div().child(minute(date));
        let (_, status) = link.health(self.now);
        div()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .mb_2()
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_1p5()
                            .text_sm()
                            .child(end(&edge.from, cx))
                            .child(
                                Icon::new(IconName::ArrowRight)
                                    .size(px(14.))
                                    .text_color(muted),
                            )
                            .child(end(&edge.to, cx)),
                    )
                    .child(div().flex().gap_2().children(back).children(forget)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .max_w(px(672.))
                    .child(fact(
                        s::ACCESS,
                        div()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(access_meter(
                                        &link.access,
                                        1.,
                                        theme.colors.foreground.opacity(0.8),
                                    ))
                                    .child(access),
                            )
                            .child(div().text_color(muted).child(meaning)),
                    ))
                    .child(fact(
                        s::STATUS,
                        div().child(condition(edge.state, status, theme)),
                    ))
                    .child(fact(s::EXPIRES, when(&link.expires_at)))
                    .child(fact(
                        s::ADDRESSES,
                        div()
                            .font_family(theme.typography.code_font_family.clone())
                            .text_size(theme.typography.text_2xs)
                            .children(link.urls.iter().map(|url| div().child(url.clone()))),
                    ))
                    .children(
                        link.linked_at
                            .as_deref()
                            .map(|it| fact(s::LINKED, when(it))),
                    )
                    .children(
                        link.last_reached_at
                            .as_deref()
                            .map(|it| fact(s::LAST_REACHED, when(it))),
                    ),
            )
    }

    fn stack_details(
        &self,
        map: &Entity<FleetMap>,
        graph: &Graph,
        stack: Stack,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let filter = map.read(cx).filter.clone();
        let query = filter.read(cx).value().trim().to_lowercase();
        let all = members(graph, &stack);
        let total = all.len();
        let shown: Vec<Member> = all
            .into_iter()
            .filter(|it| it.label.to_lowercase().contains(&query))
            .collect();
        let detail = if stack.group.is_some() {
            vec![s::environments(total), s::NO_LINKS.to_owned()]
        } else {
            let sources: Vec<&str> = stack.sources.iter().map(|it| graph.label(&it.0)).collect();
            let mut detail = vec![s::machines(total), sources.join(", ")];
            if let [(_, access)] = stack.sources.as_slice() {
                detail.push(access_label(access).to_owned());
            }
            detail.push(s::answering(stack.reachable));
            detail
        };
        let toggle = {
            let (map, id) = (map.clone(), stack.id.clone());
            Button::new("detail-stack")
                .label(if stack.is_open {
                    s::COLLAPSE
                } else {
                    s::SHOW_ON_MAP
                })
                .variant(ButtonVariant::Outline)
                .size(ButtonSize::Xs)
                .on_click(move |_, _, cx| {
                    map.update(cx, |map, cx| map.toggle_stack(&id, cx));
                })
        };
        let count = shown.len();
        let height = px(count.min(MEMBER_ROWS) as f32 * MEMBER_ROW);
        let rows = {
            let (map, theme) = (map.clone(), theme.clone());
            uniform_list(
                "detail-members",
                count,
                move |range: Range<usize>, _, cx| {
                    let row = |member: &Member| {
                        let (map, focus) = (map.clone(), Focus::Node(member.id.clone()));
                        let name = format!("{}, {}", member.label, member.detail);
                        detail_row(format!("member-{}", member.id), name, &theme, cx)
                            .child(cell(member.label.clone()).font_weight(FontWeight::MEDIUM))
                            .child(cell(member.detail.clone()))
                            .child(address_cell(member.address.clone(), &theme))
                            .children(
                                member
                                    .worst
                                    .map(|it| condition(it, health_label(it), &theme)),
                            )
                            .on_click(move |_, window, cx| {
                                map.update(cx, |map, cx| {
                                    map.select(Some(focus.clone()), window, cx)
                                });
                            })
                    };
                    shown[range].iter().map(row).collect::<Vec<_>>()
                },
            )
            .h(height)
        };
        section()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_start()
                    .justify_between()
                    .gap_2()
                    .child(heading(
                        stack.range.clone(),
                        Some(detail.join(" · ")),
                        theme,
                    ))
                    .child(toggle),
            )
            .when(total > MEMBER_ROWS, |it| {
                it.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .mb_1p5()
                        .child(
                            div().w(px(224.)).child(
                                InputField::new("detail-filter", filter)
                                    .size(InputSize::Compact)
                                    .aria_label(s::FILTER_LABEL),
                            ),
                        )
                        .when(!query.is_empty(), |it| {
                            it.child(
                                div()
                                    .text_color(theme.colors.muted_foreground)
                                    .child(s::shown_of(count, total)),
                            )
                        }),
                )
            })
            .child(rows)
    }

    /// The dialog a gesture on the map asked for.
    pub(in crate::screens::settings::connections) fn grant(
        &mut self,
        map: &Entity<FleetMap>,
        wish: &Wish,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (source, targets, only) = match wish {
            Wish::Link { source, target } => (source, target.iter().cloned().collect(), None),
            Wish::Several {
                source,
                machines,
                only,
            } => (source, machines.clone(), Some(*only)),
        };
        let (key, picked) = {
            let graph = &map.read(cx).graph;
            let Some(key) = graph.node(source).and_then(Node::environment) else {
                return;
            };
            let picked: Vec<Node> = targets
                .iter()
                .filter_map(|id| graph.node(id).cloned())
                .collect();
            (key.key.clone(), picked)
        };
        let Some(source) = self.places(cx).into_iter().find(|it| it.key == key) else {
            return;
        };
        match only {
            Some(only) => {
                let ids: Vec<String> = picked.into_iter().map(|it| it.environment_id).collect();
                self.show_several(&source, &ids, only, cx);
            }
            None => {
                let target = picked.into_iter().next().map(|it| {
                    let address = match it.body {
                        Body::Target { address } => address,
                        _ => None,
                    };
                    (it.environment_id, address)
                });
                self.show_link(&source, target, window, cx);
            }
        }
    }
}

/// The machine a gesture named, as the link dialog lists it.
pub fn listed<'a>(machines: &'a [Machine], environment_id: &str) -> Option<&'a Machine> {
    machines
        .iter()
        .find(|it| it.environment_id == environment_id)
}
