//! What the Agents page says in the corner of the window for a few seconds.

use std::rc::Rc;
use std::time::Duration;

use gpui_kit::*;

use crate::ui::{Toast, ToastAction, ToastData, ToastType};

const SHOWN_FOR: Duration = Duration::from_secs(5);

type Act = Rc<dyn Fn(&mut App)>;

#[derive(Default)]
pub struct PageToast {
    shown: Option<(ToastData, Option<Act>)>,
    timer: Option<Task<()>>,
}

impl PageToast {
    /// Says what was done, with something to do about it.
    pub fn offer(
        &mut self,
        title: impl Into<SharedString>,
        action: &'static str,
        act: impl Fn(&mut App) + 'static,
        cx: &mut Context<Self>,
    ) {
        let toast = ToastData::new("agents-toast", title)
            .type_(ToastType::Success)
            .action(ToastAction::new(action));
        self.show(toast, Some(Rc::new(act)), cx);
    }

    /// Says why something was not done, with something to do about it.
    pub fn refuse(
        &mut self,
        title: impl Into<SharedString>,
        action: &'static str,
        act: impl Fn(&mut App) + 'static,
        cx: &mut Context<Self>,
    ) {
        let toast = ToastData::new("agents-toast", title)
            .type_(ToastType::Error)
            .action(ToastAction::new(action));
        self.show(toast, Some(Rc::new(act)), cx);
    }

    pub fn done(&mut self, title: String, detail: String, cx: &mut Context<Self>) {
        let toast = ToastData::new("agents-toast", title)
            .type_(ToastType::Success)
            .description(detail);
        self.show(toast, None, cx);
    }

    pub fn error(&mut self, title: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.fail(title, None, cx);
    }

    pub fn fail(
        &mut self,
        title: impl Into<SharedString>,
        why: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let mut toast = ToastData::new("agents-toast", title).type_(ToastType::Error);
        if let Some(why) = why {
            toast = toast.description(why);
        }
        self.show(toast, None, cx);
    }

    fn show(&mut self, toast: ToastData, act: Option<Act>, cx: &mut Context<Self>) {
        self.shown = Some((toast, act));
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
        let Some((data, act)) = &self.shown else {
            return Empty.into_any_element();
        };
        let mut toast = Toast::new(data.clone());
        if let Some(act) = act.clone() {
            toast = toast.on_action(cx.listener(move |this, _, _, cx| {
                act(cx);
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
