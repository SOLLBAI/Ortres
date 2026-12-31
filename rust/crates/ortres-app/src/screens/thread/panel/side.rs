//! The side chat tab: a second chat on the thread page's timeline and message box.

use gpui_kit::*;

use super::super::page::{ThreadContext, ThreadEvent};
use super::super::{banners, composer, queue, requests, timeline};
use crate::shell::route::Route;

pub struct SideChat {
    context: Entity<ThreadContext>,
    banners: Option<AnyView>,
    timeline: Option<AnyView>,
    requests: Option<AnyView>,
    queue: Option<AnyView>,
    composer: Option<AnyView>,
    _events: Subscription,
}

impl SideChat {
    pub fn new(
        parent: &Entity<ThreadContext>,
        thread: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let environment = parent
            .read(cx)
            .environment_id()
            .unwrap_or("local")
            .to_owned();
        let route = Route::parse(&format!("/{environment}/{thread}"));
        let context = cx.new(|cx| ThreadContext::new(&route, cx));
        // What it asks to open shows in the panel it is in.
        let parent = parent.downgrade();
        let events = cx.subscribe(&context, move |_, _, event, cx| {
            if let ThreadEvent::OpenPanel(tab) = event {
                let event = ThreadEvent::OpenPanel(tab.clone());
                let _ = parent.update(cx, |_, cx| cx.emit(event));
            }
        });
        Self {
            banners: banners::part(&context, window, cx),
            timeline: timeline::part(&context, window, cx),
            requests: requests::part(&context, window, cx),
            queue: queue::part(&context, window, cx),
            composer: composer::part(&context, window, cx),
            context,
            _events: events,
        }
    }
}

impl Render for SideChat {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id(("side-chat", self.context.entity_id()))
            .size_full()
            .flex()
            .flex_col()
            .children(self.banners.clone())
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .relative()
                    .children(self.timeline.clone()),
            )
            .children(self.requests.clone())
            .children(self.queue.clone())
            .children(self.composer.clone())
    }
}
