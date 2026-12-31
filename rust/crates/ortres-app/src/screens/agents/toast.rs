//! What the Agents page says in the corner of the window for a few seconds.

use std::rc::Rc;
use std::time::Duration;

use gpui_kit::*;

use super::strings as s;
use crate::ui::{Toast, ToastAction, ToastData, ToastType};

const SHOWN_FOR: Duration = Duration::from_secs(5);

type Undo = Rc<dyn Fn(&mut App)>;

#[derive(Default)]
pub struct PageToast {
    shown: Option<(ToastData, Option<Undo>)>,
    timer: Option<Task<()>>,
}

impl PageToast {
    /// Says what was done, with a way to undo it.
    pub fn offer_undo(
        &mut self,
        title: impl Into<SharedString>,
        undo: impl Fn(&mut App) + 'static,
        cx: &mut Context<Self>,
    ) {
        let toast = ToastData::new("agents-toast", title)
            .type_(ToastType::Success)
            .action(ToastAction::new(s::UNDO));
        self.show(toast, Some(Rc::new(undo)), cx);
    }

    pub fn error(&mut self, title: impl Into<SharedString>, cx: &mut Context<Self>) {
        let toast = ToastData::new("agents-toast", title).type_(ToastType::Error);
        self.show(toast, None, cx);
    }

    fn show(&mut self, toast: ToastData, undo: Option<Undo>, cx: &mut Context<Self>) {
        self.shown = Some((toast, undo));
        self.timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SHOWN_FOR).await;
            let _ = this.update(cx, |this, cx| {
                this.shown = None;
                cx.notify();
            });
        }));
        cx.notify();
    }
}

impl Render for PageToast {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some((data, undo)) = &self.shown else {
            return Empty.into_any_element();
        };
        let mut toast = Toast::new(data.clone());
        if let Some(undo) = undo.clone() {
            toast = toast.on_action(cx.listener(move |this, _, _, cx| {
                undo(cx);
                this.shown = None;
                cx.notify();
            }));
        }
        let size = window.viewport_size();
        let corner = point(size.width - px(16.), size.height - px(16.));
        deferred(
            anchored()
                .anchor(Anchor::BottomRight)
                .position(corner)
                .child(toast),
        )
        .with_priority(20)
        .into_any_element()
    }
}
