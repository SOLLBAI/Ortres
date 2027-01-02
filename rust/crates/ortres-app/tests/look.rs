fn main() {
    #[cfg(windows)]
    windows::run();
}
#[cfg(windows)]
mod windows {
    use std::time::Duration;
    use gpui_kit::component::WindowExt as _;
    use gpui_kit::*;

    fn save(name: &str) {
        let Some(it) = ortres_winfd::active_window_picture() else {
            println!("{name}: none");
            return;
        };
        let length = it.pixels.len() as u32;
        let mut file = b"BM".to_vec();
        for v in [54 + length, 0, 54, 40, it.width as u32] {
            file.extend(v.to_le_bytes());
        }
        file.extend((-(it.height as i32)).to_le_bytes());
        file.extend([1, 0, 32, 0]);
        for v in [0, length, 0, 0, 0, 0] {
            file.extend(u32::to_le_bytes(v));
        }
        file.extend(&it.pixels);
        let _ = std::fs::write(format!("look-{name}.bmp"), file);
        println!("{name}: {} {}", it.width, it.height);
    }
    async fn wait(cx: &mut AsyncApp, ms: u64) {
        cx.background_executor().timer(Duration::from_millis(ms)).await;
    }
    pub fn run() {
        gpui_kit::application().with_assets(ortres_app::ui::Assets).run(|cx| {
            gpui_kit::init(cx);
            ortres_app::theme::apply_to_gpui_kit(&ortres_app::theme::Theme::dark(), cx);
            cx.spawn(async |cx| {
                let opening = cx.update(ortres_app::open_app_window);
                let Ok((window, _)) = opening.await else { std::process::exit(1) };
                let _ = window.update(cx, |_, window, _| window.activate_window());
                wait(cx, 3000).await;
                save("page");
                cx.update(|cx| ortres_app::shell::navigate("/settings/general", cx));
                wait(cx, 2000).await;
                save("sheet");
                cx.update(ortres_app::shell::close_modal);
                wait(cx, 1000).await;
                save("closed");
                let _ = window.update(cx, |_, window, cx| {
                    window.open_dialog(cx, |dialog, _, _| dialog.title("A dialog").child("Some text"));
                });
                wait(cx, 1500).await;
                save("dialog");
                let at = std::time::Instant::now();
                let _ = ortres_winfd::active_window_picture();
                println!("one picture: {:?}", at.elapsed());
                cx.update(|cx| cx.quit());
            })
            .detach();
        });
    }
}
