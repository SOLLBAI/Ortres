use core::prelude::v1::test;

use gpui_kit::TestAppContext;
use serde_json::json;

use super::super::rules::Link;
use super::graph::Path as Way;
use super::*;

const NOW: &str = "2026-09-03T12:00:00.000Z";

fn link(to: &str, access: &str, status: &str) -> Link {
    serde_json::from_value(json!({
        "environmentId": to,
        "label": to,
        "urls": [format!("http://{to}.example.com:3773")],
        "access": access,
        "expiresAt": "2026-10-01T12:00:00.000Z",
        "linkedAt": NOW,
        "lastReachedAt": null,
        "lastError": null,
        "status": status,
    }))
    .unwrap()
}

fn host(name: &str, phase: Phase, links: Vec<Link>) -> (String, String, Environment) {
    let is_connected = phase == Phase::Connected;
    let environment = Environment {
        key: format!("key-{name}"),
        machine: "server".to_owned(),
        phase,
        enabled: true,
        waits_for_approval: false,
        route: "LAN",
        outgoing: if is_connected {
            Outgoing::Loaded(links)
        } else {
            Outgoing::Unknown
        },
        offers_links: is_connected,
        can_write: true,
        has_address: true,
    };
    (name.to_owned(), name.to_owned(), environment)
}

fn now() -> i64 {
    ortres_shared::date_parse::date_parse(NOW).unwrap()
}

/// Two hosts linked both ways, a third machine, and six behind the first host.
fn fleet() -> Graph {
    let mut links = vec![
        link("b", "full-access", "reachable"),
        link("far", "read-only", "unreachable"),
    ];
    links.extend((1..=6).map(|at| {
        let status = if at == 2 { "unreachable" } else { "reachable" };
        link(&format!("vm-{at}"), "approval-required", status)
    }));
    let back = vec![link("a", "full-access", "reachable")];
    graph::build(
        vec![
            host("a", Phase::Connected, links),
            host("b", Phase::Connected, back),
            host("c", Phase::Offline, Vec::new()),
        ],
        now(),
    )
}

fn stacked(graph: &Graph, open: bool) -> Vec<Stack> {
    let closed = graph::stacks(graph, &HashSet::new());
    if !open {
        return closed;
    }
    let ids = closed.iter().map(|it| it.id.clone()).collect();
    graph::stacks(graph, &ids)
}

#[test]
fn a_machine_named_twice_is_one_node() {
    let graph = fleet();
    assert_eq!(graph.nodes.len(), 1 + 3 + 7);
    assert_eq!(graph.edges.len(), 9);
    // The two-way link is one line, listed first from `a`.
    assert_eq!(graph.drawn().count(), 8);
    let drawn = graph.drawn_id("link:env:b>env:a");
    assert_eq!(drawn.as_deref(), Some("link:env:a>env:b"));
    assert_eq!(graph::summary(&graph), (10, Some(9), false));
    assert_eq!(graph.search("VM-1"), ["env:vm-1"]);
}

#[test]
fn numbers_in_names_sort_by_value() {
    use std::cmp::Ordering;
    assert_eq!(graph::compare_labels("vm-9", "VM-10"), Ordering::Less);
    assert_eq!(graph::compare_labels("a", "a1"), Ordering::Less);
    assert_eq!(graph::compare_labels("x", "X"), Ordering::Equal);
}

#[test]
fn machines_with_the_same_links_share_a_card() {
    let graph = fleet();
    let stacks = stacked(&graph, false);
    let [stack] = stacks.as_slice() else {
        panic!("one card for the six machines");
    };
    assert_eq!(stack.members.len(), 6);
    assert_eq!((stack.reachable, stack.is_partial()), (5, true));
    assert_eq!(stack.range, "vm-1 … vm-6");
}

#[test]
fn a_link_does_not_chain() {
    let graph = fleet();
    let lit = graph::neighborhood(&graph, &[], &Focus::Node("env:b".to_owned()));
    assert!(lit.nodes.contains("env:a") && lit.nodes.contains(CLIENT));
    assert!(!lit.nodes.contains("env:far"));
}

#[test]
fn a_gesture_links_what_it_names() {
    let graph = fleet();
    let stacks = stacked(&graph, false);
    let none = BTreeSet::new();
    let act = |ticked: &BTreeSet<String>, source: &str, target: Option<&str>| {
        graph::link_action(&graph, &stacks, ticked, source, target)
    };
    let one = |target: &str, path, renews| {
        Some(Action::One {
            target: Some(target.to_owned()),
            path,
            renews,
        })
    };
    assert_eq!(
        act(&none, "env:a", Some("env:b")),
        one("env:b", Way::CodeLess, true)
    );
    assert_eq!(
        act(&none, "env:a", Some("env:c")),
        one("env:c", Way::PairingCode, false)
    );
    // Not connected, this app, and itself.
    assert_eq!(act(&none, "env:c", Some("env:a")), None);
    assert_eq!(act(&none, "env:a", Some(CLIENT)), None);
    assert_eq!(act(&none, "env:a", Some("env:a")), None);
    let ticked: BTreeSet<String> = ["env:a", "env:b", "env:far"].map(str::to_owned).into();
    assert_eq!(
        act(&ticked, "env:a", None),
        Some(Action::Batch(vec!["env:b".into(), "env:far".into()]))
    );
    let dropped = act(&none, "env:b", Some(&stacks[0].id));
    assert!(matches!(dropped, Some(Action::CodeOnly(machines)) if machines.len() == 6));
}

#[test]
fn nothing_on_the_map_overlaps() {
    let graph = fleet();
    for (is_open, width) in [(false, 1000.), (true, 1000.), (true, 700.)] {
        let stacks = stacked(&graph, is_open);
        let layout = layout::layout(&graph, &stacks, width);
        let folded = if is_open { 0 } else { 6 };
        assert_eq!(layout.nodes.len(), graph.nodes.len() - folded);
        let stops: Vec<_> = layout.stops().collect();
        for (at, (id, rect)) in stops.iter().enumerate() {
            assert!(
                rect.x >= 0. && rect.x + rect.width <= layout.width + 0.5,
                "{id}"
            );
            for (other, its) in &stops[at + 1..] {
                assert!(!rect.touches(*its, 0.), "{id} lies on {other}");
            }
        }
        for line in layout.links.values() {
            // The line stops where its arrowhead begins.
            assert!(line.path.distance(line.arrow) <= 7.1);
        }
    }
}

#[test]
fn every_machine_is_reached_with_the_arrow_keys() {
    let graph = fleet();
    let layout = layout::layout(&graph, &stacked(&graph, true), 1000.);
    let mut seen = HashSet::from([CLIENT.to_owned()]);
    let mut next = vec![CLIENT.to_owned()];
    while let Some(from) = next.pop() {
        for way in [(0, -1), (0, 1), (-1, 0), (1, 0)] {
            if let Some(to) = layout.next(&from, way)
                && seen.insert(to.clone())
            {
                next.push(to);
            }
        }
    }
    assert_eq!(seen.len(), layout.stops().count());
}

#[test]
fn zooming_keeps_the_point_under_the_pointer() {
    let layout = layout::layout(&fleet(), &[], 1000.);
    let view = View::fit(&layout, 1000., 400.);
    let anchor = (300., 120.);
    let before = view.to_map(anchor);
    let after = view.zoomed(1.25, anchor, view.scale).to_map(anchor);
    assert!((before.0 - after.0).abs() < 0.1 && (before.1 - after.1).abs() < 0.1);
}

#[gpui_kit::test]
fn the_keys_select_tick_and_zoom(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply_to_gpui_kit(&Theme::light(), cx);
    });
    let (map, window) = cx.add_window_view(FleetMap::new);
    map.update(window, |map, cx| {
        map.show(fleet());
        cx.notify();
    });
    window.run_until_parked();
    map.update_in(window, |map, window, cx| {
        assert!(map.frame().is_some(), "the canvas has a size");
        window.focus(&map.focus, cx);
    });
    window.simulate_keystrokes("right");
    map.update(window, |map, _| assert_ne!(map.stop, CLIENT));
    window.simulate_keystrokes("space enter +");
    map.update(window, |map, _| {
        assert_eq!(map.ticked.iter().collect::<Vec<_>>(), [&map.stop]);
        assert_eq!(map.picked, Some(Focus::Node(map.stop.clone())));
        assert!(map.held.is_some());
    });
    window.simulate_keystrokes("0 escape");
    map.update(window, |map, _| {
        assert_eq!(map.picked, None);
        assert!(map.held.is_none());
    });
}
