#![allow(dead_code)]

//! Native window shell: layout, theme, and fonts (B3, #1458).
//!
//! Main window with sidebar, content, and right panel; light/dark theme;
//! Vietnamese text renders (diacritic-aware text measurement); no repaint
//! while idle (dirty-tracked layout — recompute only on change).
//!
//! This module is headless by design: it owns the layout/theme/font model and
//! the shell state machine. The egui front-end (B1) consumes `layout()` and
//! `paint_plan()`; when the window is idle and nothing is dirty, `paint_plan`
//! reports no work so the host does not repaint.

use serde::{Deserialize, Serialize};

/// Window chrome dimensions (CSS-pixel equivalents the web shell uses).
pub const SIDEBAR_WIDTH: f32 = 264.0;
pub const RIGHT_PANEL_WIDTH: f32 = 320.0;
pub const TITLEBAR_HEIGHT: f32 = 40.0;
pub const MIN_WINDOW_WIDTH: f32 = 720.0;
pub const MIN_WINDOW_HEIGHT: f32 = 480.0;

/// Theme variants the shell supports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    Light,
    Dark,
}

impl Theme {
    pub fn toggled(self) -> Self {
        match self {
            Self::Light => Self::Dark,
            Self::Dark => Self::Light,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }
}

/// One theme's color tokens (hex `RRGGBB`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemeTokens {
    pub background: &'static str,
    pub foreground: &'static str,
    pub card: &'static str,
    pub border: &'static str,
    pub muted: &'static str,
    pub accent: &'static str,
}

pub fn tokens(theme: Theme) -> ThemeTokens {
    match theme {
        Theme::Light => ThemeTokens {
            background: "#FFFFFF",
            foreground: "#18181B",
            card: "#FAFAFA",
            border: "#E4E4E7",
            muted: "#71717A",
            accent: "#2563EB",
        },
        Theme::Dark => ThemeTokens {
            background: "#09090B",
            foreground: "#FAFAFA",
            card: "#18181B",
            border: "#27272A",
            muted: "#A1A1AA",
            accent: "#3B82F6",
        },
    }
}

/// Resolves the active theme: explicit choice wins, else the system preference.
pub fn resolve_theme(choice: Option<Theme>, system_dark: bool) -> Theme {
    choice.unwrap_or(if system_dark {
        Theme::Dark
    } else {
        Theme::Light
    })
}

/// Font roles the shell uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FontRole {
    Ui,
    Mono,
}

pub const UI_FONT_FAMILY: &str = "Inter";
pub const MONO_FONT_FAMILY: &str = "JetBrains Mono";
pub const FALLBACK_UI_FONT: &str = "system-ui";

/// Whether `text` needs a font with full Vietnamese diacritic coverage
/// (combining marks or precomposed Latin letters). Inter and the system
/// fallbacks cover both; the check flags text the shaping layer must route to
/// those fonts rather than a Latin-only fallback.
pub fn needs_vietnamese_coverage(text: &str) -> bool {
    text.chars().any(|character| {
        let code = character as u32;
        // Combining diacritical marks.
        (0x0300..=0x036F).contains(&code)
            || (0x1AB0..=0x1AFF).contains(&code)
            || (0x1DC0..=0x1DFF).contains(&code)
            || (0x20D0..=0x20FF).contains(&code)
            || (0xFE20..=0xFE2F).contains(&code)
            // Latin-1 Supplement precomposed letters (à, á, â, ã, è, é, ê, ...).
            || (0x00C0..=0x00FF).contains(&code)
            // Latin Extended-A precomposed (đ, ă, ...).
            || (0x0100..=0x017F).contains(&code)
            // Latin Extended-B Vietnamese vowels (ơ, ư).
            || (0x01A0..=0x01B0).contains(&code)
            // Latin Extended Additional (Vietnamese tone-bearing precomposed letters).
            || (0x1E00..=0x1EFF).contains(&code)
    })
}

/// Approximate advance width in units of the role's font size hints: the shell
/// measures with the font it will shape with, so Vietnamese runs widen.
pub fn measure_text_width(text: &str, role: FontRole, size: f32) -> f32 {
    let base = match role {
        FontRole::Ui => 0.52,
        FontRole::Mono => 0.60,
    };
    let width: f32 = text
        .chars()
        .map(|character| {
            let code = character as u32;
            let combining = (0x0300..=0x036F).contains(&code)
                || (0x1AB0..=0x1AFF).contains(&code)
                || (0x1DC0..=0x1DFF).contains(&code)
                || (0x20D0..=0x20FF).contains(&code)
                || (0xFE20..=0xFE2F).contains(&code);
            if combining {
                0.0
            } else if code < 0x80 {
                base
            } else {
                // Wide/precomposed glyphs take a full em in both roles.
                base + 0.18
            }
        })
        .sum();
    width * size
}

/// The three-pane layout for a window size.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindowLayout {
    pub sidebar: Rect,
    pub content: Rect,
    pub right_panel: Option<Rect>,
    pub titlebar_height: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    pub fn right(self) -> f32 {
        self.x + self.width
    }
    pub fn bottom(self) -> f32 {
        self.y + self.height
    }
}

/// Computes the three-pane layout. The right panel collapses when the window
/// is too narrow to hold sidebar + content + panel at their minimums.
pub fn layout(window_width: f32, window_height: f32, right_panel_open: bool) -> WindowLayout {
    let width = window_width.max(MIN_WINDOW_WIDTH);
    let height = window_height.max(MIN_WINDOW_HEIGHT);
    let body_height = height - TITLEBAR_HEIGHT;
    let show_panel = right_panel_open && width >= SIDEBAR_WIDTH + RIGHT_PANEL_WIDTH + 320.0;
    let panel_width = if show_panel { RIGHT_PANEL_WIDTH } else { 0.0 };
    WindowLayout {
        sidebar: Rect {
            x: 0.0,
            y: TITLEBAR_HEIGHT,
            width: SIDEBAR_WIDTH,
            height: body_height,
        },
        content: Rect {
            x: SIDEBAR_WIDTH,
            y: TITLEBAR_HEIGHT,
            width: (width - SIDEBAR_WIDTH - panel_width).max(0.0),
            height: body_height,
        },
        right_panel: show_panel.then_some(Rect {
            x: width - panel_width,
            y: TITLEBAR_HEIGHT,
            width: panel_width,
            height: body_height,
        }),
        titlebar_height: TITLEBAR_HEIGHT,
    }
}

/// Shell state: the pieces whose change dirties the layout/paint.
#[derive(Debug, Clone, PartialEq)]
pub struct WindowShell {
    theme: Theme,
    theme_choice: Option<Theme>,
    width: f32,
    height: f32,
    right_panel_open: bool,
    dirty: bool,
    last_layout: Option<WindowLayout>,
}

impl WindowShell {
    pub fn new(theme: Theme, width: f32, height: f32) -> Self {
        Self {
            theme,
            theme_choice: Some(theme),
            width,
            height,
            right_panel_open: true,
            dirty: true,
            last_layout: None,
        }
    }

    pub fn theme(&self) -> Theme {
        self.theme
    }

    pub fn tokens(&self) -> ThemeTokens {
        tokens(self.theme)
    }

    pub fn set_system_theme(&mut self, system_dark: bool) {
        let next = resolve_theme(self.theme_choice, system_dark);
        if next != self.theme {
            self.theme = next;
            self.dirty = true;
        }
    }

    pub fn set_theme_choice(&mut self, choice: Option<Theme>, system_dark: bool) {
        self.theme_choice = choice;
        self.set_system_theme(system_dark);
    }

    pub fn toggle_theme(&mut self) {
        self.theme_choice = Some(self.theme.toggled());
        self.theme = self.theme.toggled();
        self.dirty = true;
    }

    pub fn resize(&mut self, width: f32, height: f32) {
        if (width, height) != (self.width, self.height) {
            self.width = width;
            self.height = height;
            self.dirty = true;
        }
    }

    pub fn set_right_panel_open(&mut self, open: bool) {
        if open != self.right_panel_open {
            self.right_panel_open = open;
            self.dirty = true;
        }
    }

    /// Current layout; recomputed (and the dirty flag cleared) only when
    /// something changed, so an idle window never repaints.
    pub fn layout(&mut self) -> WindowLayout {
        let current = layout(self.width, self.height, self.right_panel_open);
        if self.dirty || self.last_layout != Some(current) {
            self.last_layout = Some(current);
            self.dirty = false;
        }
        current
    }

    /// Whether the host must repaint: false while idle with an unchanged layout.
    pub fn needs_paint(&self) -> bool {
        self.dirty || self.last_layout.is_none()
    }

    /// Marks content dirty (streaming output, selection change, ...).
    pub fn invalidate(&mut self) {
        self.dirty = true;
    }

    /// One paint pass: `Some(layout)` when a repaint is required, `None` when idle.
    pub fn paint_plan(&mut self) -> Option<WindowLayout> {
        if self.needs_paint() {
            Some(self.layout())
        } else {
            None
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    // TS/native shell branches (no TS test exists): layout, theme, Vietnamese text, idle paint
    #[test]
    fn layout_three_panes_and_narrow_collapse() {
        let wide = layout(1440.0, 900.0, true);
        assert_eq!(wide.sidebar.width, SIDEBAR_WIDTH);
        assert_eq!(wide.sidebar.y, TITLEBAR_HEIGHT);
        assert_eq!(wide.content.x, SIDEBAR_WIDTH);
        assert_eq!(
            wide.content.width,
            1440.0 - SIDEBAR_WIDTH - RIGHT_PANEL_WIDTH
        );
        let panel = wide.right_panel.expect("panel");
        assert_eq!(panel.x, 1440.0 - RIGHT_PANEL_WIDTH);
        assert_eq!(panel.right(), 1440.0);
        assert_eq!(wide.content.bottom(), 900.0);

        // Narrow windows collapse the panel.
        assert_eq!(layout(800.0, 600.0, true).right_panel, None);
        // Closed panel never shows.
        assert_eq!(layout(1440.0, 900.0, false).right_panel, None);
        // Minimum window size is enforced.
        let tiny = layout(100.0, 100.0, false);
        assert_eq!(tiny.content.width + tiny.sidebar.width, MIN_WINDOW_WIDTH);
        assert_eq!(tiny.sidebar.height, MIN_WINDOW_HEIGHT - TITLEBAR_HEIGHT);
    }

    #[test]
    fn theme_resolution_and_tokens() {
        assert_eq!(resolve_theme(None, true), Theme::Dark);
        assert_eq!(resolve_theme(None, false), Theme::Light);
        assert_eq!(resolve_theme(Some(Theme::Light), true), Theme::Light);
        assert_eq!(Theme::Light.toggled(), Theme::Dark);
        assert_eq!(tokens(Theme::Light).background, "#FFFFFF");
        assert_eq!(tokens(Theme::Dark).background, "#09090B");
        assert_eq!(Theme::Dark.as_str(), "dark");
        assert_eq!(UI_FONT_FAMILY, "Inter");
        assert_eq!(MONO_FONT_FAMILY, "JetBrains Mono");
        assert_eq!(FALLBACK_UI_FONT, "system-ui");
    }

    #[test]
    fn vietnamese_text_needs_coverage_and_measures() {
        assert!(needs_vietnamese_coverage("Tiếng Việt"));
        assert!(needs_vietnamese_coverage("Xin chào"));
        assert!(needs_vietnamese_coverage("e\u{301}")); // combining acute
        assert!(needs_vietnamese_coverage("ơ"));
        assert!(needs_vietnamese_coverage("ư"));
        assert!(needs_vietnamese_coverage("đường"));
        assert!(!needs_vietnamese_coverage("Hello world"));
        assert!(!needs_vietnamese_coverage(""));
        // Combining marks add no width; precomposed letters do.
        let plain = measure_text_width("tieng", FontRole::Ui, 14.0);
        let accented = measure_text_width("tiếng", FontRole::Ui, 14.0);
        assert!(accented > plain, "{accented} > {plain}");
        assert_eq!(
            measure_text_width("e\u{301}", FontRole::Mono, 10.0),
            measure_text_width("e", FontRole::Mono, 10.0)
        );
    }

    #[test]
    fn shell_paints_only_when_dirty() {
        let mut shell = WindowShell::new(Theme::Light, 1280.0, 800.0);
        assert!(shell.needs_paint());
        let first = shell.paint_plan().expect("initial paint");
        assert_eq!(
            first.content.width,
            1280.0 - SIDEBAR_WIDTH - RIGHT_PANEL_WIDTH
        );
        // Idle: no repaint until something changes.
        assert_eq!(shell.paint_plan(), None);
        assert!(!shell.needs_paint());

        shell.set_right_panel_open(false);
        assert!(shell.needs_paint());
        let second = shell.paint_plan().expect("repaint after panel toggle");
        assert_eq!(second.content.width, 1280.0 - SIDEBAR_WIDTH);
        assert_eq!(shell.paint_plan(), None);

        shell.resize(1280.0, 800.0);
        assert_eq!(shell.paint_plan(), None, "same size is not dirty");
        shell.resize(1024.0, 768.0);
        assert!(shell.paint_plan().is_some());

        shell.toggle_theme();
        assert_eq!(shell.theme(), Theme::Dark);
        assert_eq!(shell.tokens().background, "#09090B");
        shell.set_system_theme(true);
        assert_eq!(
            shell.theme(),
            Theme::Dark,
            "explicit choice wins over system"
        );
        shell.set_theme_choice(None, false);
        assert_eq!(shell.theme(), Theme::Light);
        shell.invalidate();
        assert!(shell.needs_paint());
    }

    #[test]
    fn layout_constants_match_the_web_shell() {
        assert_eq!(SIDEBAR_WIDTH, 264.0);
        assert_eq!(RIGHT_PANEL_WIDTH, 320.0);
        assert_eq!(TITLEBAR_HEIGHT, 40.0);
        assert_eq!(MIN_WINDOW_WIDTH, 720.0);
        assert_eq!(MIN_WINDOW_HEIGHT, 480.0);
    }
}
