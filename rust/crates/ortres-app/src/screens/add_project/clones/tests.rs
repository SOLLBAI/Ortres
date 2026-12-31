use core::prelude::v1::test;
use std::collections::HashMap;
use std::time::Duration;

use gpui_kit::component::WindowExt as _;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::*;
use serde_json::{Value, json};

use super::Watcher;
use crate::open_app_window;

struct Notices {
    window: AnyWindowHandle,
    watcher: Entity<Watcher>,
}

impl Notices {
    fn open(cx: &mut TestAppContext) -> Self {
        cx.update(gpui_kit::init);
        let _opening = cx.update(open_app_window);
        cx.run_until_parked();
        let window = cx.update(|cx| cx.windows().into_iter().next());
        let window = window.expect("the window is open");
        let watcher = cx.new(|_| Watcher {
            window,
            shown: HashMap::new(),
            closed: HashMap::new(),
            follow: None,
        });
        Self { window, watcher }
    }

    fn hear(&self, clones: Value, cx: &mut TestAppContext) {
        self.watcher
            .update(cx, |watcher, cx| watcher.show(&clones, cx));
        self.pass(cx);
    }

    /// Lets notices slide in and out.
    fn pass(&self, cx: &mut TestAppContext) {
        for _ in 0..20 {
            cx.run_until_parked();
            cx.update_window(self.window, |_, window, cx| window.render_frame(cx))
                .expect("the window is open");
            cx.executor().advance_clock(Duration::from_millis(100));
        }
    }

    fn count(&self, cx: &mut TestAppContext) -> usize {
        cx.update_window(self.window, |_, window, cx| window.notifications(cx).len())
            .expect("the window is open")
    }
}

fn failed(project: &str) -> Value {
    json!({
        "projectId": project,
        "phase": "failed",
        "startedAt": "2026-12-31T00:00:00.000Z",
        "destinationPath": "/srv/website",
        "error": "No access.",
    })
}

#[gpui_kit::test]
fn a_failed_clone_loses_its_notice_with_its_project(cx: &mut TestAppContext) {
    let notices = Notices::open(cx);
    notices.hear(json!([failed("p1"), failed("p2")]), cx);
    assert_eq!(notices.count(cx), 2);

    notices.hear(json!([failed("p2")]), cx);
    assert_eq!(notices.count(cx), 1);
}

#[gpui_kit::test]
fn a_notice_that_stays_has_a_close_button_in_sight(cx: &mut TestAppContext) {
    let notices = Notices::open(cx);
    notices.hear(json!([failed("p1")]), cx);
    cx.update_window(notices.window, |_, window, cx| {
        window.click("clone-dismiss", cx);
    })
    .expect("the window is open");
    notices.pass(cx);
    assert_eq!(notices.count(cx), 0);
}
