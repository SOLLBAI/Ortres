//! Takes the pictures: one PNG per screen, theme and width, plus `manifest.json`.
//!
//! Platform split (issue #4148):
//! - Linux and macOS use GPUI's real offscreen renderer through `HeadlessAppContext` and the
//!   driver's `screenshot` command (`capture_screenshot` path), so no desktop session is needed.
//! - Windows has no headless renderer in GPUI, so the same binary starts a native hidden window
//!   and receives `screenshot <path>` over the gpui-kit stdin driver. The parent waits for the
//!   driver's JSON reply, closes the child's stdin so it quits, and reads the PNG from disk.
//!
//! The `shots` feature is the only place that turns on `driver`/`driver-in-release`; the normal
//! application build does not include the driver.
//!
//! Output: `<screen-id>-<light|dark>-<wide|narrow>.png` and `manifest.json` (width, height, byte
//! size and SHA-256 per picture) in `--out <dir>`. The workflow uploads that directory as
//! `native-shots-<os>` and writes its manifest into the job summary.

use std::fs;
use std::path::{Path, PathBuf};

use gpui_kit::{
    AnyView, AppContext as _, Context, IntoElement, ParentElement as _, Render, Styled as _,
    TaskExt as _, Window, div,
};
use ortres_app::theme::{Theme, apply_to_gpui_kit};
use ortres_app::ui::Assets;
use serde_json::Value;

use crate::manifest;
use crate::registry::{self, ScreenShot};

/// The two themes and two widths the issue asks for.
pub const THEMES: [&str; 2] = ["light", "dark"];
pub const SIZES: [(&str, f32, f32); 2] = [("wide", 1280.0, 800.0), ("narrow", 720.0, 800.0)];

fn theme_for(name: &str) -> Result<Theme, String> {
    match name {
        "light" => Ok(Theme::light()),
        "dark" => Ok(Theme::dark()),
        other => Err(format!("unknown theme {other:?}")),
    }
}

fn size_for(name: &str) -> Result<(f32, f32), String> {
    SIZES
        .iter()
        .find(|(id, _, _)| *id == name)
        .map(|(_, width, height)| (*width, *height))
        .ok_or_else(|| format!("unknown size {name:?}"))
}

/// Command line: the parent takes pictures with `--out <dir>`; on Windows the parent starts the
/// same binary as `--child <screen> <theme> <size>` with the GPUI Kit stdin driver attached.
#[derive(Debug, PartialEq, Eq)]
pub enum Cli {
    Shots {
        out: PathBuf,
    },
    Child {
        id: String,
        theme: String,
        size: String,
    },
}

pub fn parse_cli(mut args: impl Iterator<Item = String>) -> Result<Cli, String> {
    match args.next().as_deref() {
        Some("--out") => {
            let out = args.next().ok_or("--out needs a directory")?;
            if args.next().is_some() {
                return Err("unexpected arguments after --out".to_owned());
            }
            Ok(Cli::Shots {
                out: PathBuf::from(out),
            })
        }
        Some("--child") => {
            let id = args.next().ok_or("--child needs a screen id")?;
            let theme = args.next().ok_or("--child needs a theme")?;
            let size = args.next().ok_or("--child needs a size")?;
            if args.next().is_some() {
                return Err("unexpected arguments after --child".to_owned());
            }
            Ok(Cli::Child { id, theme, size })
        }
        _ => Err("usage: shots --out <dir> | --child <screen> <theme> <size>".to_owned()),
    }
}

pub fn run_cli(args: impl Iterator<Item = String>) -> Result<(), String> {
    match parse_cli(args)? {
        Cli::Shots { out } => run_shots(&out),
        Cli::Child { id, theme, size } => run_child(&id, &theme, &size),
    }
}

fn run_shots(out_dir: &Path) -> Result<(), String> {
    fs::create_dir_all(out_dir)
        .map_err(|error| format!("create {}: {error}", out_dir.display()))?;
    let mut records = Vec::new();
    for shot in registry::SCREENSHOTS {
        for theme_name in THEMES {
            let theme = theme_for(theme_name)?;
            for (size_name, width, height) in SIZES {
                let file = manifest::screenshot_file_name(shot.id, theme_name, size_name);
                let path = out_dir.join(&file);
                let (width_px, height_px) =
                    capture(shot, &theme, theme_name, size_name, width, height, &path)?;
                records.push(manifest::record(
                    shot.id, theme_name, size_name, &file, &path, width_px, height_px,
                )?);
            }
        }
    }
    manifest::write_manifest(out_dir, std::env::consts::OS, &records)?;
    println!(
        "native shots: {} pictures and manifest.json in {}",
        records.len(),
        out_dir.display()
    );
    Ok(())
}

struct ShotWindow {
    view: AnyView,
}

impl Render for ShotWindow {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.view.clone())
    }
}

fn window_options(width: f32, height: f32) -> gpui_kit::WindowOptions {
    gpui_kit::WindowOptions {
        window_bounds: Some(gpui_kit::WindowBounds::Windowed(gpui_kit::Bounds {
            origin: Default::default(),
            size: gpui_kit::size(gpui_kit::px(width), gpui_kit::px(height)),
        })),
        focus: false,
        show: false,
        ..Default::default()
    }
}

/// Child process mode for Windows: opens a hidden native window on the requested screen and
/// leaves it for the GPUI Kit stdin driver set up by the parent (`GPUI_KIT_DRIVER=stdin`).
fn run_child(id: &str, theme_name: &str, size_name: &str) -> Result<(), String> {
    let screen = *registry::find(id).ok_or_else(|| format!("unknown screen {id:?}"))?;
    let theme = theme_for(theme_name)?;
    let (width, height) = size_for(size_name)?;
    gpui_kit::application().with_assets(Assets).run(move |cx| {
        gpui_kit::init(cx);
        ortres_app::theme::load_fonts(cx);
        apply_to_gpui_kit(&theme, cx);
        gpui_kit::open_window(window_options(width, height), cx, move |window, cx| {
            let view = (screen.build)(&theme, window, cx);
            cx.new(|_| ShotWindow { view })
        })
        .detach_and_log_err(cx);
    });
    Ok(())
}

fn absolute_path(path: &Path) -> Result<PathBuf, String> {
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    std::env::current_dir()
        .map(|cwd| cwd.join(path))
        .map_err(|error| format!("current directory: {error}"))
}

fn quote_driver_path(path: &Path) -> String {
    let text = path.to_string_lossy();
    let mut escaped = String::with_capacity(text.len() + 2);
    escaped.push('"');
    for character in text.chars() {
        match character {
            '\\' => escaped.push_str("\\\\"),
            '"' => escaped.push_str("\\\""),
            '\n' => escaped.push_str("\\n"),
            '\t' => escaped.push_str("\\t"),
            other => escaped.push(other),
        }
    }
    escaped.push('"');
    escaped
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn capture(
    shot: &ScreenShot,
    theme: &Theme,
    _theme_name: &str,
    _size_name: &str,
    width: f32,
    height: f32,
    path: &Path,
) -> Result<(u64, u64), String> {
    use std::sync::Arc;

    use gpui_kit::HeadlessAppContext;
    use gpui_kit::driver::Session;

    let mut cx = HeadlessAppContext::with_platform(
        gpui_kit::platform::current_platform(true).text_system(),
        Arc::new(Assets),
        gpui_kit::platform::current_headless_renderer,
    );
    cx.update(gpui_kit::init);
    cx.update(|cx| ortres_app::theme::load_fonts(cx));
    cx.update(|cx| apply_to_gpui_kit(theme, cx));
    let screen = *shot;
    let screen_theme = theme.clone();
    let opening = cx.update(|cx| {
        gpui_kit::open_window(window_options(width, height), cx, move |window, cx| {
            let view = (screen.build)(&screen_theme, window, cx);
            cx.new(|_| ShotWindow { view })
        })
    });
    cx.run_until_parked();
    let handle = cx
        .update(|cx| cx.windows().last().copied())
        .ok_or_else(|| format!("the window for {:?} did not open", shot.id))?;
    drop(opening);
    let mut session = Session::new();
    session.add_window(handle);
    for step in registry::steps(shot.id) {
        let reply = cx
            .update(|cx| session.execute(step, cx))
            .ok_or_else(|| format!("the driver gave no reply for {:?}", shot.id))?;
        if !reply.contains("\"ok\":true") {
            return Err(format!("{step:?} failed for {:?}: {reply}", shot.id));
        }
        cx.run_until_parked();
    }
    let absolute = absolute_path(path)?;
    let command = format!("screenshot {}", quote_driver_path(&absolute));
    let reply = cx
        .update(|cx| session.execute(&command, cx))
        .ok_or_else(|| format!("the driver gave no reply for {:?}", shot.id))?;
    let reply: Value = serde_json::from_str(&reply)
        .map_err(|error| format!("screenshot reply for {:?}: {error}", shot.id))?;
    if reply.get("ok").and_then(Value::as_bool) != Some(true) {
        return Err(format!("screenshot failed for {:?}: {reply}", shot.id));
    }
    let width = reply
        .get("width")
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("screenshot reply has no width: {reply}"))?;
    let height = reply
        .get("height")
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("screenshot reply has no height: {reply}"))?;
    cx.update(|cx| cx.quit());
    Ok((width, height))
}

#[cfg(windows)]
fn capture(
    shot: &ScreenShot,
    _theme: &Theme,
    theme_name: &str,
    size_name: &str,
    _width: f32,
    _height: f32,
    path: &Path,
) -> Result<(u64, u64), String> {
    use std::io::{BufRead, BufReader, Write as _};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    let exe = std::env::current_exe().map_err(|error| format!("current executable: {error}"))?;
    let absolute = absolute_path(path)?;
    let mut child = Command::new(exe)
        .args(["--child", shot.id, theme_name, size_name])
        .env("GPUI_KIT_DRIVER", "stdin")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|error| format!("start the Windows driver for {:?}: {error}", shot.id))?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| format!("the Windows driver for {:?} has no stdin", shot.id))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| format!("the Windows driver for {:?} has no stdout", shot.id))?;
    for step in registry::steps(shot.id) {
        writeln!(stdin, "{step}").map_err(|error| format!("write {step:?}: {error}"))?;
    }
    writeln!(stdin, "screenshot {}", quote_driver_path(&absolute))
        .map_err(|error| format!("write the screenshot command: {error}"))?;
    stdin
        .flush()
        .map_err(|error| format!("flush the screenshot command: {error}"))?;
    let (sender, receiver) = std::sync::mpsc::channel();
    let before = registry::steps(shot.id).len();
    let reader = std::thread::spawn(move || {
        let reader = BufReader::new(stdout);
        let mut skipped = 0;
        for line in reader.lines() {
            let Ok(line) = line else { break };
            if let Ok(value) = serde_json::from_str::<Value>(&line) {
                if skipped < before {
                    skipped += 1;
                    continue;
                }
                let _ = sender.send(value);
                return;
            }
        }
        let _ = sender.send(Value::Null);
    });
    let reply = match receiver.recv_timeout(Duration::from_secs(30)) {
        Ok(reply) => reply,
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!(
                "the Windows driver gave no reply for {:?}; the native window could not be captured",
                shot.id
            ));
        }
    };
    drop(stdin);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(error) => return Err(format!("wait for the Windows driver: {error}")),
        }
    }
    let _ = reader.join();
    if reply.get("ok").and_then(Value::as_bool) != Some(true) {
        return Err(format!("screenshot failed for {:?}: {reply}", shot.id));
    }
    let width = reply
        .get("width")
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("screenshot reply has no width: {reply}"))?;
    let height = reply
        .get("height")
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("screenshot reply has no height: {reply}"))?;
    Ok((width, height))
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn capture(
    shot: &ScreenShot,
    _theme: &Theme,
    _theme_name: &str,
    _size_name: &str,
    _width: f32,
    _height: f32,
    _path: &Path,
) -> Result<(u64, u64), String> {
    Err(format!(
        "native screenshots are not supported on this platform for {:?}",
        shot.id
    ))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn command_line_separates_the_parent_and_the_windows_child() {
        assert_eq!(
            parse_cli(["--out".to_owned(), "shots".to_owned()].into_iter()).expect("out"),
            Cli::Shots {
                out: PathBuf::from("shots")
            }
        );
        assert_eq!(
            parse_cli(
                [
                    "--child".to_owned(),
                    "shell".to_owned(),
                    "dark".to_owned(),
                    "narrow".to_owned(),
                ]
                .into_iter()
            )
            .expect("child"),
            Cli::Child {
                id: "shell".to_owned(),
                theme: "dark".to_owned(),
                size: "narrow".to_owned(),
            }
        );
        assert!(parse_cli(["nonsense".to_owned()].into_iter()).is_err());
        assert!(parse_cli(["--out".to_owned()].into_iter()).is_err());
    }

    #[test]
    fn themes_and_sizes_are_the_four_issue_axes() {
        assert_eq!(THEMES, ["light", "dark"]);
        assert!(theme_for("light").is_ok());
        assert!(theme_for("dark").is_ok());
        assert!(theme_for("blue").is_err());
        assert_eq!(size_for("wide").expect("wide").1, 800.0);
        assert_eq!(size_for("narrow").expect("narrow").1, 800.0);
        assert!(size_for("tiny").is_err());
    }

    #[test]
    fn driver_paths_quote_spaces_backslashes_and_quotes() {
        let quoted = quote_driver_path(Path::new(r#"C:\shots\a b\say "hi".png"#));
        assert_eq!(quoted, r#""C:\\shots\\a b\\say \"hi\".png""#);
    }

    #[test]
    fn every_screen_has_dark_and_light_in_both_widths() {
        for screen in registry::SCREENSHOTS {
            for theme in THEMES {
                for (size, _, _) in SIZES {
                    let file = manifest::screenshot_file_name(screen.id, theme, size);
                    assert_eq!(
                        file,
                        format!("{}-{theme}-{size}.png", screen.id),
                        "unexpected name"
                    );
                }
            }
        }
    }
}
