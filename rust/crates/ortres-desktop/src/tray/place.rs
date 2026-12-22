//! Where the window was, in physical pixels, so mixed display scales restore exactly.

use winit::dpi::{PhysicalPosition, PhysicalSize};
use winit::window::Window;

/// How much of the window's top edge must be on a display for the user to be able to drag it.
const REACHABLE_WIDTH: i64 = 100;
const REACHABLE_HEIGHT: i64 = 20;
const TITLE_BAR_HEIGHT: u32 = 40;

type Area = (PhysicalPosition<i32>, PhysicalSize<u32>);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Place {
    /// The place of the window when it was last neither maximized nor minimized.
    normal: Option<Area>,
    maximized: bool,
}

fn overlap(start: i32, length: u32, other_start: i32, other_length: u32) -> i64 {
    let end = i64::from(start) + i64::from(length);
    let other_end = i64::from(other_start) + i64::from(other_length);
    end.min(other_end) - i64::from(start.max(other_start))
}

fn is_reachable((position, size): Area, displays: impl IntoIterator<Item = Area>) -> bool {
    displays.into_iter().any(|(display, display_size)| {
        overlap(position.x, size.width, display.x, display_size.width) >= REACHABLE_WIDTH
            && overlap(position.y, TITLE_BAR_HEIGHT, display.y, display_size.height)
                >= REACHABLE_HEIGHT
    })
}

impl Place {
    pub fn observe(&mut self, window: &Window) {
        if window.is_minimized() == Some(true) || window.fullscreen().is_some() {
            return;
        }
        self.maximized = window.is_maximized();
        // Wayland never tells a window where it is.
        if !self.maximized
            && let Ok(position) = window.outer_position()
        {
            self.normal = Some((position, window.inner_size()));
        }
    }

    /// Moves a new window there, unless that display is gone.
    pub fn restore(self, window: &Window) {
        let Some((position, size)) = self.normal else {
            return;
        };
        let displays = window
            .available_monitors()
            .map(|display| (display.position(), display.size()));
        if is_reachable((position, size), displays) {
            window.set_outer_position(position);
        }
        // After the move: entering a display with another scale resizes the window. The answer
        // is only for systems that resize at once.
        let _ = window.request_inner_size(size);
    }

    pub fn maximized(self) -> bool {
        self.maximized
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area(x: i32, y: i32, width: u32, height: u32) -> Area {
        (
            PhysicalPosition::new(x, y),
            PhysicalSize::new(width, height),
        )
    }

    #[test]
    fn a_window_on_a_missing_display_is_not_reachable() {
        let laptop = area(0, 0, 1920, 1080);
        let left = area(-2560, 0, 2560, 1440);
        let window = area(-1500, 100, 1280, 800);
        assert!(is_reachable(window, [laptop, left]));
        assert!(!is_reachable(window, [laptop]));
        assert!(!is_reachable(window, []));
    }

    #[test]
    fn the_title_bar_must_be_on_a_display() {
        let laptop = area(0, 0, 1920, 1080);
        assert!(is_reachable(area(1800, 500, 1280, 800), [laptop]));
        assert!(!is_reachable(area(1850, 500, 1280, 800), [laptop]));
        assert!(!is_reachable(area(100, -400, 1280, 800), [laptop]));
        assert!(!is_reachable(area(100, 1070, 1280, 800), [laptop]));
        // A window against the top edge may start a few pixels above it.
        assert!(is_reachable(area(100, -8, 1280, 800), [laptop]));
    }
}
