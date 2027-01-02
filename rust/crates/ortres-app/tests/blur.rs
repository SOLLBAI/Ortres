//! The blurred page behind a dialog comes from the real screen, taken while the window draws: the
//! test platform has neither.

fn main() {
    #[cfg(windows)]
    windows::run();
}

#[cfg(windows)]
mod windows {
    use std::time::Duration;

    use gpui_kit::*;
    use ortres_app::ui::behind::{Soft, soft_page};

    /// Red on the left, blue on the right.
    struct Page {
        wants: bool,
        soft: Option<Soft>,
    }

    impl Render for Page {
        fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            if std::mem::take(&mut self.wants) {
                self.soft = soft_page(window);
            }
            div()
                .flex()
                .size_full()
                .child(div().h_full().w(relative(0.5)).bg(rgb(0xff0000)))
                .child(div().h_full().w(relative(0.5)).bg(rgb(0x0000ff)))
        }
    }

    pub fn run() {
        gpui_kit::application().run(|cx| {
            gpui_kit::init(cx);
            cx.spawn(async |cx| {
                let opened = cx.open_window(WindowOptions::default(), |_, cx| {
                    cx.new(|_| Page {
                        wants: false,
                        soft: None,
                    })
                });
                let Ok(window) = opened.await else {
                    fail("the window did not open");
                };
                for _ in 0..100 {
                    wait(cx).await;
                    let _ = window.update(cx, |page, window, cx| {
                        window.activate_window();
                        page.wants = true;
                        cx.notify();
                    });
                    wait(cx).await;
                    let soft = window.update(cx, |page, _, _| page.soft.take());
                    // The window may have no keyboard or no first frame yet.
                    if let Ok(Some(soft)) = soft
                        && soft.pixels.iter().any(|value| *value > 0)
                    {
                        check(&soft);
                        println!("a window of {} by {} is soft", soft.width, soft.height);
                        cx.update(|cx| cx.quit());
                        return;
                    }
                }
                fail("no picture of the window");
            })
            .detach();
        });
    }

    fn check(soft: &Soft) {
        let row = soft.height * 3 / 4 * soft.width;
        let pixel = |column: usize| {
            let at = (row + column) * 3;
            [soft.pixels[at], soft.pixels[at + 1], soft.pixels[at + 2]]
        };
        let (left, right) = (pixel(soft.width / 4), pixel(soft.width * 3 / 4));
        let middle = pixel(soft.width / 2);
        let is_mixed = middle[0] > 30 && middle[2] > 30;
        if left != [0, 0, 255] || right != [255, 0, 0] || !is_mixed {
            fail(&format!("{left:?} {middle:?} {right:?}"));
        }
    }

    async fn wait(cx: &mut AsyncApp) {
        let time = Duration::from_millis(100);
        cx.background_executor().timer(time).await;
    }

    /// A panic inside the app's loop need not fail the process, so this ends it.
    fn fail(why: &str) -> ! {
        eprintln!("{why}");
        std::process::exit(1);
    }
}
