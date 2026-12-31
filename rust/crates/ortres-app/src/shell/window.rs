//! The application window: how it opens, and what is remembered of its place, as the desktop
//! app's `DesktopWindow.ts` does it.

use std::time::Duration;

use gpui_kit::component::TitleBar;
use gpui_kit::*;
use serde_json::{Value, json};

use crate::live::{self, Live};

const PREFERENCE: &str = "windowBounds";
/// `DEFAULT_MAIN_WINDOW_SIZE` of the desktop app.
const SIZE: (f32, f32) = (1100., 780.);
/// `MIN_MAIN_WINDOW_SIZE`.
const LEAST_SIZE: (f32, f32) = (400., 360.);
/// `SAVED_BOUNDS_EDGE_TOLERANCE_PX`.
const EDGE: f32 = 1.;
const SAVE_AFTER: Duration = Duration::from_millis(500);

/// Where the window stands; while it is maximised, where it goes back to.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Place {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub maximized: bool,
}

/// The part of a display that windows may use.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Area {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Area {
    fn holds(&self, place: Place) -> bool {
        place.x >= self.x - EDGE
            && place.y >= self.y - EDGE
            && place.x + place.width <= self.x + self.width + EDGE
            && place.y + place.height <= self.y + self.height + EDGE
    }
}

/// Where to open, and on which of `displays`, the first of which is the main one: the saved place
/// if a display still holds it whole, else the usual size in the middle of the main one.
pub fn initial(saved: Option<Place>, displays: &[Area]) -> (Place, Option<usize>) {
    if let Some(saved) = saved
        && saved.width >= LEAST_SIZE.0
        && saved.height >= LEAST_SIZE.1
        && let Some(display) = displays.iter().position(|area| area.holds(saved))
    {
        return (saved, Some(display));
    }
    let maximized = saved.is_some_and(|saved| saved.maximized);
    let mut place = Place {
        x: 0.,
        y: 0.,
        width: SIZE.0,
        height: SIZE.1,
        maximized,
    };
    let Some(area) = displays.first() else {
        return (place, None);
    };
    place.width = place.width.min(area.width);
    place.height = place.height.min(area.height);
    place.x = area.x + (area.width - place.width) / 2.;
    place.y = area.y + (area.height - place.height) / 2.;
    (place, Some(0))
}

fn read(stored: &Value) -> Option<Place> {
    let held = stored.get(PREFERENCE)?;
    let number = |name: &str| Some(held.get(name)?.as_f64()? as f32);
    Some(Place {
        x: number("x")?,
        y: number("y")?,
        width: number("width")?,
        height: number("height")?,
        maximized: held.get("maximized") == Some(&Value::Bool(true)),
    })
}

fn save(window: WindowBounds, cx: &mut App) {
    let (bounds, maximized) = match window {
        WindowBounds::Windowed(bounds) => (bounds, false),
        WindowBounds::Maximized(bounds) => (bounds, true),
        WindowBounds::Fullscreen(bounds) => (bounds, false),
    };
    let value = json!({
        "x": f32::from(bounds.origin.x),
        "y": f32::from(bounds.origin.y),
        "width": f32::from(bounds.size.width),
        "height": f32::from(bounds.size.height),
        "maximized": maximized,
    });
    // The window stays as it is; only the next start would miss it.
    let _ = live::save_preferences(cx, &[(PREFERENCE, value)]);
}

/// How the application window opens.
pub fn options(cx: &App) -> WindowOptions {
    let mut displays = cx.displays();
    if let Some(main) = cx.primary_display() {
        displays.retain(|display| display.id() != main.id());
        displays.insert(0, main);
    }
    let areas: Vec<Area> = displays
        .iter()
        .map(|display| {
            let bounds = display.visible_bounds();
            Area {
                x: f32::from(bounds.origin.x),
                y: f32::from(bounds.origin.y),
                width: f32::from(bounds.size.width),
                height: f32::from(bounds.size.height),
            }
        })
        .collect();
    let saved = Live::get(cx).and_then(|live| read(live.preferences().values()));
    let (place, display) = initial(saved, &areas);
    let bounds = Bounds::new(
        point(px(place.x), px(place.y)),
        size(px(place.width), px(place.height)),
    );
    WindowOptions {
        window_bounds: Some(if place.maximized {
            WindowBounds::Maximized(bounds)
        } else {
            WindowBounds::Windowed(bounds)
        }),
        display_id: display.and_then(|ix| displays.get(ix).map(|display| display.id())),
        window_min_size: Some(size(px(LEAST_SIZE.0), px(LEAST_SIZE.1))),
        titlebar: Some(TitlebarOptions {
            title: Some("Ortres".into()),
            appears_transparent: true,
            // In the middle of the 40 px bar, at the web app's distance from the left.
            traffic_light_position: Some(point(px(16.), px(13.))),
        }),
        app_id: Some("com.sollbai.ortres".to_owned()),
        // Without it Linux keeps the system's title bar above ours.
        window_decorations: cfg!(target_os = "linux").then_some(WindowDecorations::Client),
        // The bar moves the window itself.
        ..TitleBar::window_options()
    }
}

/// Saves the window's place after it rests, and when it closes.
pub fn watch<V: 'static>(window: &mut Window, cx: &mut Context<V>) {
    let mut pending: Option<Task<()>> = None;
    cx.observe_window_bounds(window, move |_, window, cx| {
        let bounds = window.window_bounds();
        // A newer move drops the wait of the one before.
        drop(pending.take());
        pending = Some(cx.spawn(async move |_, cx| {
            cx.background_executor().timer(SAVE_AFTER).await;
            cx.update(|cx| save(bounds, cx));
        }));
    })
    .detach();
    window.on_window_should_close(cx, |window, cx| {
        save(window.window_bounds(), cx);
        crate::app::quit::should_close(window, cx)
    });
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    const SCREEN: Area = Area {
        x: 0.,
        y: 0.,
        width: 1366.,
        height: 728.,
    };

    fn place(x: f32, y: f32, width: f32, height: f32) -> Place {
        Place {
            x,
            y,
            width,
            height,
            maximized: false,
        }
    }

    #[test]
    fn a_first_start_stands_inside_the_visible_part() {
        let (opened, display) = initial(None, &[SCREEN]);
        assert_eq!(opened, place(133., 0., 1100., 728.));
        assert_eq!(display, Some(0));
    }

    #[test]
    fn a_saved_place_is_kept_only_while_a_display_holds_it() {
        let held = place(100., 50., 800., 600.);
        assert_eq!(initial(Some(held), &[SCREEN]), (held, Some(0)));
        let gone = place(2000., 50., 800., 600.);
        assert_eq!(initial(Some(gone), &[SCREEN]).0, initial(None, &[SCREEN]).0);
    }
}
