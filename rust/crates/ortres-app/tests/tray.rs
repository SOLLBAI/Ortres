//! Closing to the tray gives the graphics devices back, and every way back gets them again: the
//! tray icon and a second start call `open`, a notification calls `open_at`. On the real platform,
//! as the test platform cannot switch.

fn main() {
    #[cfg(windows)]
    windows::run();
}

#[cfg(windows)]
mod windows {
    use std::time::Duration;

    use gpui_kit::*;
    use ortres_app::app::{tray, window};

    pub fn run() {
        gpui_kit::application()
            .with_assets(ortres_app::ui::Assets)
            .run(|cx| {
                gpui_kit::init(cx);
                window::keep(cx);
                tray::start(cx);
                assert!(
                    tray::is_shown(cx),
                    "without an icon closing the window quits"
                );
                cx.spawn(async |cx| {
                    let ways: [(&str, fn(&mut App)); 3] = [
                        ("the start", window::open),
                        ("the tray icon or a second start", window::open),
                        ("a notification", |cx| {
                            window::open_at("/settings/general".into(), cx)
                        }),
                    ];
                    for (way, open) in ways {
                        cx.update(open);
                        until(cx, way, |cx| {
                            cx.windows().len() == 1 && cx.graphical_environment().is_some()
                        })
                        .await;
                        cx.update(|cx| {
                            let window = cx.windows()[0];
                            let _ = window.update(cx, |_, window, _| window.remove_window());
                        });
                        until(cx, "the rest after closing", |cx| {
                            cx.windows().is_empty() && cx.graphical_environment().is_none()
                        })
                        .await;
                        println!("{way}: opened and closed");
                    }
                    cx.update(|cx| cx.quit());
                })
                .detach();
            });
    }

    /// A panic inside the app's loop need not fail the process, so this ends it.
    async fn until(cx: &mut AsyncApp, what: &str, is_so: impl Fn(&mut App) -> bool) {
        for _ in 0..600 {
            if cx.update(|cx| is_so(cx)) {
                return;
            }
            cx.background_executor()
                .timer(Duration::from_millis(50))
                .await;
        }
        eprintln!("Timed out: {what}");
        std::process::exit(1);
    }
}
