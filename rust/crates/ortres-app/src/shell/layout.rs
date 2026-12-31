//! Layout numbers of the shell frame, taken from `apps/web/src/index.css` and
//! `AppSidebarLayout.tsx` (F5, #4147).
//!
//! F2 (`theme.rs`) owns every shared colour, radius and type token; these are
//! the shell frame numbers the web layout itself fixes (40px title bar, rail
//! and sidebar widths). The helpers here are pure so sidebar sizing and
//! persistence behaviour are tested without a window.

pub const TITLEBAR_HEIGHT: f32 = 40.0;
pub const RAIL_WIDTH: f32 = 56.0;
/// The desktop app widens the web's 256px so that the brand and the arrows show whole.
pub const SIDEBAR_DEFAULT_WIDTH: f32 = 290.0;
pub const SIDEBAR_MIN_WIDTH: f32 = 208.0;
pub const MAIN_CONTENT_MIN_WIDTH: f32 = 640.0;
pub const TITLEBAR_CONTROL_SIZE: f32 = 28.0;

/// Clamp the sidebar width the way `AppSidebarLayout.tsx` does: at least 208px,
/// at least the brand width, and never leaving less than 640px for the main view
/// when the window is wide enough to satisfy both.
pub fn clamp_sidebar_width(requested: f32, viewport_width: f32, brand_width: f32) -> f32 {
    let minimum = SIDEBAR_MIN_WIDTH.max(brand_width.ceil());
    let wrapper_width = viewport_width - RAIL_WIDTH;
    let maximum = (wrapper_width.floor() - MAIN_CONTENT_MIN_WIDTH).max(minimum);
    requested.clamp(minimum, maximum)
}

/// Whether dragging the sidebar edge from `current` to `requested` is accepted.
/// Shrinking is always accepted; growing only when the main view still has its
/// 640px minimum (`shouldAcceptWidth` in the web layout).
pub fn accept_sidebar_width(
    current: f32,
    requested: f32,
    viewport_width: f32,
    _brand_width: f32,
) -> bool {
    requested <= current || viewport_width - RAIL_WIDTH - requested >= MAIN_CONTENT_MIN_WIDTH
}

/// `chat_thread_sidebar_width`, in memory for now; F4/desktop persistence can
/// load and store the value behind this type later.
#[derive(Clone, Debug, PartialEq)]
pub struct SidebarWidth {
    width: f32,
}

impl Default for SidebarWidth {
    fn default() -> Self {
        Self {
            width: SIDEBAR_DEFAULT_WIDTH,
        }
    }
}

impl SidebarWidth {
    pub fn get(&self) -> f32 {
        self.width
    }

    pub fn resize(&mut self, requested: f32, viewport_width: f32, brand_width: f32) {
        self.width = clamp_sidebar_width(requested, viewport_width, brand_width);
    }

    pub fn reset(&mut self) {
        self.width = SIDEBAR_DEFAULT_WIDTH;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamps_sidebar_against_minimum_and_main_content() {
        assert_eq!(clamp_sidebar_width(100.0, 1280.0, 120.0), 208.0);
        assert_eq!(clamp_sidebar_width(300.0, 1280.0, 120.0), 300.0);
        assert_eq!(clamp_sidebar_width(900.0, 1280.0, 120.0), 584.0);
        assert_eq!(clamp_sidebar_width(500.0, 700.0, 120.0), 208.0);
        assert_eq!(clamp_sidebar_width(200.0, 1280.0, 220.0), 220.0);
    }

    #[test]
    fn drag_accepts_all_shrinking_and_growing_only_with_main_space() {
        assert!(accept_sidebar_width(256.0, 230.0, 1280.0, 120.0));
        assert!(accept_sidebar_width(256.0, 280.0, 1280.0, 120.0));
        assert!(!accept_sidebar_width(256.0, 600.0, 1280.0, 120.0));
    }

    #[test]
    fn width_reset_returns_to_default() {
        let mut width = SidebarWidth::default();
        assert_eq!(width.get(), SIDEBAR_DEFAULT_WIDTH);
        width.resize(320.0, 1280.0, 120.0);
        assert_eq!(width.get(), 320.0);
        width.reset();
        assert_eq!(width.get(), SIDEBAR_DEFAULT_WIDTH);
    }
}
