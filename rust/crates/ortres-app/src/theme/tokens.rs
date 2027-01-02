//! Every colour, size, font and motion token of the web app, ported from
//! `apps/web/src/index.css` for the native GPUI app.
//!
//! This is the only file of `ortres-app` that names a colour or a font. Controls in `ui/` read
//! these semantic fields; `apply_to_gpui_kit` projects the fields GPUI Kit owns onto its global
//! `Theme` for the components that need them.
//!
//! Besides the root semantic roles, `Theme::components` carries the component-scoped tokens of
//! `index.css`: composer shadows/seams, alert-glass tints, diff/file-preview hooks (Diffs and
//! trees), find highlights and control icon colours. Workflow, preview and markdown surfaces in
//! `index.css` have no `--workflow-*`, `--preview-*` or `--markdown-*` colour variables of their
//! own; they read the semantic roles above (plus the diff tokens below for code surfaces).
//! Built-in `data-theme-id` palette files are expressed in the 51 `--app-theme-*` roles and are
//! applied through `ThemeIdPalette`; the stage-art palettes under `@layer components` are
//! artwork, not app theme roles, and stay out of the control palette.

use std::collections::BTreeMap;

use gpui_kit::{Hsla, Pixels, Rems, Rgba, hsla, px, rems, rgb};

/// The colours a new agent or team can take (`ROLE_COLORS`). They are stored with it.
pub const AGENT_COLORS: [&str; 8] = [
    "#5b8cff", "#53d69a", "#f2b84b", "#ff8a65", "#b085ff", "#40c4ff", "#ff6b7a", "#7cd6c8",
];

/// Reads a stored `#rrggbb` colour.
pub fn stored_color(color: &str) -> Option<Hsla> {
    color
        .strip_prefix('#')
        .filter(|hex| hex.len() == 6)
        .and_then(|hex| u32::from_str_radix(hex, 16).ok())
        .map(|hex| rgb(hex).into())
}

pub const MIN_CONTRAST: u16 = 50;
pub const DEFAULT_CONTRAST: u16 = 100;
pub const MAX_CONTRAST: u16 = 200;

pub const DEFAULT_SANS_FONT_STACK: &str =
    "-apple-system, BlinkMacSystemFont, \"Inter Variable\", \"Segoe UI\", system-ui, sans-serif";
pub const DEFAULT_CODE_FONT_STACK: &str = "ui-monospace, \"SF Mono\", \"SFMono-Regular\", Menlo, Consolas, \"Liberation Mono\", monospace";

/// Every `--app-theme-*` role a theme file may override (the 51 roles of index.css).
pub const THEME_ID_ROLES: [&str; 51] = [
    "accent-surface",
    "accent-surface-foreground",
    "border",
    "canvas",
    "chrome",
    "code-background",
    "code-foreground",
    "error",
    "error-foreground",
    "error-surface",
    "focus",
    "icon-muted",
    "input",
    "message-action",
    "message-action-foreground",
    "message-action-hover",
    "message-foreground",
    "message-surface",
    "muted",
    "muted-foreground",
    "placeholder",
    "secondary",
    "secondary-foreground",
    "secondary-label",
    "sidebar",
    "sidebar-border",
    "sidebar-control-surface",
    "sidebar-foreground",
    "sidebar-muted-foreground",
    "sidebar-row-active",
    "sidebar-row-hover",
    "sidebar-row-selected",
    "surface",
    "surface-overlay",
    "surface-raised",
    "terminal-background",
    "terminal-cursor",
    "terminal-foreground",
    "terminal-selection-background",
    "text",
    "toolbar",
    "toolbar-border",
    "toolbar-control",
    "toolbar-control-foreground",
    "toolbar-control-hover",
    "toolbar-foreground",
    "update",
    "update-foreground",
    "warning",
    "warning-foreground",
    "warning-surface",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Appearance {
    Light,
    Dark,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DarkStyle {
    Oled,
    Gray,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffColorScheme {
    Default,
    BlueOrange,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Contrast(pub u16);

impl Default for Contrast {
    fn default() -> Self {
        Self(DEFAULT_CONTRAST)
    }
}

impl Contrast {
    pub fn clamped(value: u16) -> Self {
        Self(value.clamp(MIN_CONTRAST, MAX_CONTRAST))
    }

    pub fn base_percent(self) -> f32 {
        f32::from(self.0.min(100)) / 100.0
    }

    pub fn boost_percent(self) -> f32 {
        f32::from(self.0.saturating_sub(100)) / 100.0
    }

    pub fn border_boost_percent(self) -> f32 {
        self.boost_percent() / 4.0
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct FontPreferences {
    pub interface_font_size: f32,
    pub prompt_font_size: f32,
    pub code_font_size: f32,
    pub terminal_font_size: f32,
    pub interface_font_family: Option<String>,
    pub code_font_family: Option<String>,
    pub terminal_font_family: Option<String>,
}

impl Default for FontPreferences {
    fn default() -> Self {
        Self {
            interface_font_size: 16.0,
            prompt_font_size: 14.0,
            code_font_size: 13.0,
            terminal_font_size: 12.0,
            interface_font_family: None,
            code_font_family: None,
            terminal_font_family: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Typography {
    /// The lists of the web app. The text system takes one name: draw with the families below.
    pub sans_stack: String,
    pub mono_stack: String,
    pub interface_font_family: String,
    pub code_font_family: String,
    pub terminal_font_family: String,
    pub interface_size: Pixels,
    pub prompt_size: Rems,
    pub prompt_touch_size: Pixels,
    pub code_size: Pixels,
    pub terminal_size: Pixels,
    pub text_2xs: Rems,
    pub text_3xs: Rems,
    pub text_4xs: Rems,
    pub text_5xs: Rems,
    pub line_height_2xs: f32,
    pub line_height_3xs: f32,
    pub line_height_4xs: f32,
    pub line_height_5xs: f32,
    pub line_height_prompt: f32,
}

impl Typography {
    pub fn resolve(preferences: &FontPreferences) -> Self {
        let interface_size = preferences.interface_font_size.clamp(12.0, 20.0);
        let prompt_size = preferences.prompt_font_size.clamp(12.0, 20.0);
        let code_size = preferences.code_font_size.clamp(10.0, 18.0);
        let terminal_size = preferences.terminal_font_size.clamp(8.0, 20.0);
        let interface_family = preferences
            .interface_font_family
            .as_deref()
            .map(str::trim)
            .filter(|family| !family.is_empty())
            .unwrap_or_else(|| platform_interface_font())
            .to_owned();
        let code_family = preferences
            .code_font_family
            .as_deref()
            .map(str::trim)
            .filter(|family| !family.is_empty())
            .unwrap_or_else(|| platform_code_font())
            .to_owned();
        let terminal_family = preferences
            .terminal_font_family
            .as_deref()
            .map(str::trim)
            .filter(|family| !family.is_empty())
            .unwrap_or_else(|| platform_code_font())
            .to_owned();
        Self {
            sans_stack: DEFAULT_SANS_FONT_STACK.to_owned(),
            mono_stack: DEFAULT_CODE_FONT_STACK.to_owned(),
            interface_font_family: interface_family,
            code_font_family: code_family,
            terminal_font_family: terminal_family,
            interface_size: px(interface_size),
            prompt_size: rems(prompt_size / interface_size),
            prompt_touch_size: px(prompt_size.max(16.0)),
            code_size: px(code_size),
            terminal_size: px(terminal_size),
            text_2xs: rems(0.6875),
            text_3xs: rems(0.625),
            text_4xs: rems(0.5),
            text_5xs: rems(0.4375),
            line_height_2xs: 16.0,
            line_height_3xs: 14.0,
            line_height_4xs: 8.0,
            line_height_5xs: 7.0,
            line_height_prompt: 20.0,
        }
    }
}

impl Default for Typography {
    fn default() -> Self {
        Self::resolve(&FontPreferences::default())
    }
}

/// The web app's stack: the font of the system on a Mac, elsewhere the Inter that comes along.
pub fn platform_interface_font() -> &'static str {
    if cfg!(target_os = "macos") {
        ".SystemUIFont"
    } else {
        "Inter"
    }
}

impl Theme {
    /// Takes the first installed family of each list that the user wrote, such as
    /// `Fira Code, Menlo`, or its last one. The text system takes one name, and draws one it does
    /// not know with letters of unequal width.
    #[must_use]
    pub fn with_installed_fonts(mut self, cx: &gpui_kit::App) -> Self {
        let fonts = &mut self.typography;
        let families = [
            &mut fonts.interface_font_family,
            &mut fonts.code_font_family,
            &mut fonts.terminal_font_family,
        ];
        if families.iter().any(|family| family.contains(',')) {
            let installed = cx.text_system().all_font_names();
            for family in families {
                *family = first_installed(family, &installed);
            }
        }
        self
    }
}

pub(super) fn first_installed(list: &str, installed: &[String]) -> String {
    let mut names = list
        .split(',')
        .map(|name| name.trim().trim_matches(['"', '\'']));
    let last = names.clone().next_back().unwrap_or(list);
    names
        .find_map(|name| installed.iter().find(|it| it.eq_ignore_ascii_case(name)))
        .map_or_else(|| last.to_owned(), Clone::clone)
}

/// Makes Inter known to the text system, before the first window is drawn. The files are the web
/// app's `@fontsource-variable/inter`, one per weight it uses, with all its scripts in each.
pub fn load_fonts(cx: &gpui_kit::App) {
    let fonts = [
        include_bytes!("../../assets/fonts/Inter-Regular.ttf").as_slice(),
        include_bytes!("../../assets/fonts/Inter-Medium.ttf").as_slice(),
        include_bytes!("../../assets/fonts/Inter-SemiBold.ttf").as_slice(),
        include_bytes!("../../assets/fonts/Inter-Bold.ttf").as_slice(),
    ];
    // Without it the text system falls back to a font of the system.
    if let Err(error) = cx.text_system().add_fonts(fonts.map(Into::into).to_vec()) {
        eprintln!("The interface font could not be loaded: {error:#}");
    }
}

/// macOS keeps "SF Mono", the web app's first choice, to Apple's own apps.
pub fn platform_code_font() -> &'static str {
    if cfg!(target_os = "windows") {
        "Consolas"
    } else if cfg!(target_os = "macos") {
        "Menlo"
    } else {
        "monospace"
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sizes {
    pub radius: Pixels,
    pub radius_sm: Pixels,
    pub radius_md: Pixels,
    pub radius_lg: Pixels,
    pub radius_xl: Pixels,
    pub radius_2xl: Pixels,
    pub radius_3xl: Pixels,
    pub control_radius: Pixels,
    pub sidebar_content_inset: Pixels,
    pub sidebar_control_gap: Pixels,
    pub sidebar_row_content_inset: Pixels,
    pub command_shell_inset: Pixels,
    pub command_content_inset: Pixels,
    pub floating_content_inset: Pixels,
    pub floating_content_radius: Pixels,
    pub workspace_topbar_height: Pixels,
    pub app_rail_width: Pixels,
    pub titlebar_control_size: Pixels,
    pub titlebar_control_gap: Pixels,
    pub titlebar_scroll_fade: Pixels,
    pub chat_content_max_width: Pixels,
    pub chat_content_wide_max_width: Pixels,
    pub preview_max_width: Pixels,
    pub preview_wide_max_width: Pixels,
    pub html_preview_max_width: Pixels,
    pub thread_details_panel_width: Pixels,
    pub workspace_gutter: Pixels,
    pub workspace_gutter_sm: Pixels,
    pub scrollbar_size: Pixels,
    pub composer_seam_height: Pixels,
    pub glass_blur: Pixels,
    pub glass_blur_dark: Pixels,
    pub glass_opacity: f32,
    pub glass_saturation: f32,
    pub glass_saturation_dark: f32,
    pub z_sheet: i32,
}

impl Sizes {
    pub fn resolve(appearance: Appearance) -> Self {
        let dark = appearance == Appearance::Dark;
        Self {
            radius: px(8.0),
            radius_sm: px(4.0),
            radius_md: px(6.0),
            radius_lg: px(8.0),
            radius_xl: px(12.0),
            radius_2xl: px(16.0),
            radius_3xl: px(20.0),
            control_radius: px(8.0),
            sidebar_content_inset: px(8.0),
            sidebar_control_gap: px(8.0),
            sidebar_row_content_inset: px(10.0),
            command_shell_inset: px(8.0),
            command_content_inset: px(16.0),
            floating_content_inset: px(12.0),
            floating_content_radius: px(12.0),
            workspace_topbar_height: px(40.0),
            app_rail_width: px(56.0),
            titlebar_control_size: px(28.0),
            titlebar_control_gap: px(12.0),
            titlebar_scroll_fade: px(24.0),
            chat_content_max_width: px(736.0),
            chat_content_wide_max_width: px(1152.0),
            preview_max_width: px(736.0),
            preview_wide_max_width: px(1152.0),
            html_preview_max_width: px(736.0),
            thread_details_panel_width: px(280.0),
            workspace_gutter: px(12.0),
            workspace_gutter_sm: px(20.0),
            scrollbar_size: px(6.0),
            composer_seam_height: px(15.0),
            glass_blur: px(12.0),
            glass_blur_dark: px(16.0),
            glass_opacity: 0.8,
            glass_saturation: if dark { 1.08 } else { 1.14 },
            glass_saturation_dark: 1.08,
            z_sheet: 46,
        }
    }
}

impl Default for Sizes {
    fn default() -> Self {
        Self::resolve(Appearance::Light)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Motion {
    pub ease_drawer: [f32; 4],
    pub duration_fast_ms: u64,
    pub duration_normal_ms: u64,
    pub duration_slow_ms: u64,
}

impl Default for Motion {
    fn default() -> Self {
        Self {
            ease_drawer: [0.32, 0.72, 0.0, 1.0],
            duration_fast_ms: 120,
            duration_normal_ms: 200,
            duration_slow_ms: 320,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DiffColors {
    pub addition: Hsla,
    pub deletion: Hsla,
    pub addition_foreground: Hsla,
    pub deletion_foreground: Hsla,
    pub added_icon: Hsla,
    pub modified_icon: Hsla,
}

/// `@utility alert-glass`: the 4% tint layered over the dimmed background.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AlertGlassTints {
    pub neutral: Hsla,
    pub error: Hsla,
    pub info: Hsla,
    pub success: Hsla,
    pub warning: Hsla,
}

/// Composer elevation/seam and inset control shadow colours from the inline theme.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ComposerEffects {
    pub shadow: Hsla,
    pub shadow_dark: Hsla,
    pub attached_seam: Hsla,
    pub seam_below_tint: Hsla,
    pub control_highlight: Hsla,
    pub control_pressed: Hsla,
}

/// `--diffs-*` and `--trees-*` hooks read inside Pierre diff/file-preview shadow roots.
#[derive(Clone, Debug, PartialEq)]
pub struct DiffsTokens {
    pub bg: Hsla,
    pub light_bg: Hsla,
    pub dark_bg: Hsla,
    pub search_panel_bg: Hsla,
    pub search_panel_fg: Hsla,
    pub search_panel_modified: Hsla,
    pub search_panel_inset_top: Pixels,
    pub font_family: String,
    pub header_font_family: String,
    pub header_font_fallback: String,
    pub addition_color_override: Hsla,
    pub deletion_color_override: Hsla,
    pub trees_status_added_override: Hsla,
    pub trees_status_deleted_override: Hsla,
    pub trees_status_untracked_override: Hsla,
    pub trees_git_added_color_override: Hsla,
    pub trees_git_deleted_color_override: Hsla,
    pub trees_git_untracked_color_override: Hsla,
}

/// Thread find highlights (`::highlight(t3-thread-find*)`) with their CSS fallback OKLCH colours.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SearchMatchColors {
    pub foreground: Hsla,
    pub background: Hsla,
    pub active_foreground: Hsla,
    pub active_background: Hsla,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ComponentTokens {
    pub alert_glass: AlertGlassTints,
    pub composer: ComposerEffects,
    pub diffs: DiffsTokens,
    pub search_match: SearchMatchColors,
    pub control_icon_color: Hsla,
    pub titlebar_control_icon_color: Hsla,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Colors {
    pub background: Hsla,
    pub foreground: Hsla,
    pub app_chrome_background: Hsla,
    pub card: Hsla,
    pub card_foreground: Hsla,
    pub popover: Hsla,
    pub popover_foreground: Hsla,
    pub surface_raised: Hsla,
    pub primary: Hsla,
    pub primary_foreground: Hsla,
    pub primary_hover: Hsla,
    pub secondary: Hsla,
    pub secondary_foreground: Hsla,
    pub muted: Hsla,
    pub muted_foreground: Hsla,
    pub placeholder: Hsla,
    pub secondary_label: Hsla,
    pub icon_muted: Hsla,
    pub accent: Hsla,
    pub accent_foreground: Hsla,
    pub border: Hsla,
    pub input: Hsla,
    pub ring: Hsla,
    pub message_surface: Hsla,
    pub message_foreground: Hsla,
    pub message_action: Hsla,
    pub message_action_foreground: Hsla,
    pub message_action_hover: Hsla,
    pub code_background: Hsla,
    pub code_foreground: Hsla,
    pub terminal_background: Hsla,
    pub terminal_frame_background: Hsla,
    pub terminal_foreground: Hsla,
    pub terminal_cursor: Hsla,
    pub terminal_selection_background: Hsla,
    pub toolbar_background: Hsla,
    pub toolbar_foreground: Hsla,
    pub toolbar_border: Hsla,
    pub toolbar_control: Hsla,
    pub toolbar_control_foreground: Hsla,
    pub toolbar_control_hover: Hsla,
    pub sidebar: Hsla,
    pub sidebar_foreground: Hsla,
    pub sidebar_muted_foreground: Hsla,
    pub sidebar_control_surface: Hsla,
    pub sidebar_row_hover: Hsla,
    pub sidebar_row_active: Hsla,
    pub sidebar_row_selected: Hsla,
    pub sidebar_border: Hsla,
    pub sidebar_stage_fade: Hsla,
    pub title_bar: Hsla,
    pub title_bar_border: Hsla,
    pub error: Hsla,
    pub error_foreground: Hsla,
    pub error_surface: Hsla,
    pub tool_error_icon: Hsla,
    pub guest: Hsla,
    pub guest_surface: Hsla,
    pub scrollbar_thumb: Hsla,
    pub scrollbar_thumb_hover: Hsla,
    pub sidebar_icon_color: Hsla,
    pub sidebar_secondary_label: Hsla,
    pub warning: Hsla,
    pub warning_foreground: Hsla,
    pub warning_surface: Hsla,
    pub success: Hsla,
    pub success_foreground: Hsla,
    pub info: Hsla,
    pub info_foreground: Hsla,
    pub guest_foreground: Hsla,
    pub update: Hsla,
    pub update_foreground: Hsla,
    pub destructive: Hsla,
    pub destructive_foreground: Hsla,
    pub transparent: Hsla,
    pub contrast_toolbar_foreground: Hsla,
    pub contrast_toolbar_border: Hsla,
    pub contrast_toolbar_control_foreground: Hsla,
    pub contrast_input: Hsla,
    pub contrast_border: Hsla,
    pub contrast_foreground: Hsla,
    pub contrast_muted_foreground: Hsla,
    pub contrast_placeholder: Hsla,
    pub contrast_secondary_label: Hsla,
    pub contrast_icon_muted: Hsla,
    pub contrast_card_foreground: Hsla,
    pub contrast_popover_foreground: Hsla,
    pub contrast_accent_foreground: Hsla,
    pub contrast_secondary_foreground: Hsla,
    pub contrast_message_foreground: Hsla,
    pub contrast_sidebar_foreground: Hsla,
    pub contrast_sidebar_muted_foreground: Hsla,
    pub contrast_sidebar_border: Hsla,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Theme {
    pub appearance: Appearance,
    pub dark_style: DarkStyle,
    pub contrast: Contrast,
    pub diff_scheme: DiffColorScheme,
    pub colors: Colors,
    pub typography: Typography,
    pub sizes: Sizes,
    pub motion: Motion,
    pub diff: DiffColors,
    pub components: ComponentTokens,
}

impl gpui_kit::Global for Theme {}

pub fn dialog_backdrop(background: Hsla, dark: bool) -> Hsla {
    background.opacity(if dark { 0.64 } else { 0.6 })
}

impl Theme {
    /// The theme that [`apply_to_gpui_kit`] last installed.
    pub fn installed(cx: &gpui_kit::App) -> &Self {
        cx.global::<Self>()
    }

    /// The shade over the page behind a dialog: `dialog-backdrop` of the web. Its blur is
    /// `ui::behind`.
    pub fn dialog_backdrop(&self) -> Hsla {
        dialog_backdrop(self.colors.background, self.appearance == Appearance::Dark)
    }

    pub fn resolve(
        appearance: Appearance,
        dark_style: DarkStyle,
        contrast: Contrast,
        diff_scheme: DiffColorScheme,
        preferences: &FontPreferences,
    ) -> Self {
        let colors = colors_for(appearance, dark_style, contrast);
        let diff = diff_colors(appearance, diff_scheme, &colors);
        let typography = Typography::resolve(preferences);
        let components = component_tokens(appearance, &colors, &diff, &typography);
        Self {
            appearance,
            dark_style,
            contrast: Contrast::clamped(contrast.0),
            diff_scheme,
            colors,
            typography,
            sizes: Sizes::resolve(appearance),
            motion: Motion::default(),
            diff,
            components,
        }
    }

    pub fn light() -> Self {
        Self::resolve(
            Appearance::Light,
            DarkStyle::Oled,
            Contrast::default(),
            DiffColorScheme::Default,
            &FontPreferences::default(),
        )
    }

    pub fn dark() -> Self {
        Self::resolve(
            Appearance::Dark,
            DarkStyle::Oled,
            Contrast::default(),
            DiffColorScheme::Default,
            &FontPreferences::default(),
        )
    }

    /// The pages of pull requests and issues: stronger lines and text than the rest of the app, so
    /// their many small facts stay readable. A palette of its own keeps its surfaces.
    #[must_use]
    pub fn tracker(&self) -> Self {
        let mut theme = self.clone();
        let own = colors_for(self.appearance, self.dark_style, self.contrast);
        let colors = &mut theme.colors;
        if colors.background != own.background || colors.foreground != own.foreground {
            colors.border = mix_srgb(colors.border, 0.75, colors.foreground);
            colors.input = mix_srgb(colors.input, 0.7, colors.foreground);
            return theme;
        }
        let gray = self.dark_style == DarkStyle::Gray;
        // Background, panel, raised, hover, line, stronger line, text and quiet text.
        let roles = match self.appearance {
            Appearance::Light => [
                0xffffff, 0xffffff, 0xf3f5f8, 0xeef1f6, 0xd0d5dd, 0xa9b1bf, 0x18181b, 0x565e6b,
            ],
            Appearance::Dark if gray => [
                0x101216, 0x171a20, 0x20242c, 0x272c36, 0x363c48, 0x515a6b, 0xf1f3f6, 0xa9b1bf,
            ],
            Appearance::Dark => [
                0x000000, 0x0b0c0f, 0x15171c, 0x1b1e25, 0x2c313b, 0x444b59, 0xf1f3f6, 0xa9b1bf,
            ],
        };
        let [background, card, raised, accent, border, input, text, quiet] = roles.map(c);
        colors.background = background;
        colors.card = card;
        colors.surface_raised = raised;
        colors.muted = raised;
        colors.accent = accent;
        colors.border = border;
        colors.input = input;
        colors.foreground = text;
        colors.card_foreground = text;
        colors.muted_foreground = quiet;
        if self.appearance == Appearance::Dark {
            colors.success_foreground = c(0x4cc38a);
            colors.destructive_foreground = c(0xff7b72);
            colors.warning_foreground = c(0xe3b341);
            colors.info_foreground = c(0x5b8cff);
            colors.guest = c(0x79a8ff);
        } else {
            colors.info_foreground = c(0x1b4ed8);
            colors.guest = c(0x2457c5);
        }
        theme
    }

    /// The surface of the row that is open beside its list.
    pub fn chosen_row(&self) -> Hsla {
        let share = if self.appearance == Appearance::Dark {
            0.3
        } else {
            0.1
        };
        mix_srgb(self.colors.primary, share, self.colors.card)
    }

    pub fn with_role(mut self, role: &str, color: Hsla) -> Self {
        let colors = &mut self.colors;
        let frame = mix_srgb(color, 0.96, black(1.0));
        match role {
            "accent-surface" => colors.accent = color,
            "accent-surface-foreground" => colors.accent_foreground = color,
            "border" => colors.border = color,
            "canvas" => colors.background = color,
            "chrome" => colors.app_chrome_background = color,
            "code-background" => colors.code_background = color,
            "code-foreground" => colors.code_foreground = color,
            "error" => {
                colors.error = color;
                colors.destructive = color;
            }
            "error-foreground" => {
                colors.error_foreground = color;
                colors.destructive_foreground = color;
                colors.tool_error_icon = color;
            }
            "error-surface" => colors.error_surface = color,
            "focus" => colors.ring = color,
            "icon-muted" => colors.icon_muted = color,
            "input" => colors.input = color,
            "message-action" => {
                colors.message_action = color;
                colors.primary = color;
            }
            "message-action-foreground" => {
                colors.message_action_foreground = color;
                colors.primary_foreground = color;
            }
            "message-action-hover" => {
                colors.message_action_hover = color;
                colors.primary_hover = color;
            }
            "message-foreground" => colors.message_foreground = color,
            "message-surface" => colors.message_surface = color,
            "muted" => colors.muted = color,
            "muted-foreground" => colors.muted_foreground = color,
            "placeholder" => colors.placeholder = color,
            "secondary" => colors.secondary = color,
            "secondary-foreground" => colors.secondary_foreground = color,
            "secondary-label" => colors.secondary_label = color,
            "sidebar" => {
                colors.sidebar = color;
                colors.sidebar_stage_fade = color;
            }
            "sidebar-border" => colors.sidebar_border = color,
            "sidebar-control-surface" => colors.sidebar_control_surface = color,
            "sidebar-foreground" => colors.sidebar_foreground = color,
            "sidebar-muted-foreground" => colors.sidebar_muted_foreground = color,
            "sidebar-row-active" => colors.sidebar_row_active = color,
            "sidebar-row-hover" => colors.sidebar_row_hover = color,
            "sidebar-row-selected" => colors.sidebar_row_selected = color,
            "surface" => colors.card = color,
            "surface-overlay" => colors.popover = color,
            "surface-raised" => colors.surface_raised = color,
            "terminal-background" => {
                colors.terminal_background = color;
                colors.terminal_frame_background = frame;
            }
            "terminal-cursor" => colors.terminal_cursor = color,
            "terminal-foreground" => colors.terminal_foreground = color,
            "terminal-selection-background" => colors.terminal_selection_background = color,
            "text" => {
                colors.foreground = color;
                colors.card_foreground = color;
                colors.popover_foreground = color;
            }
            "toolbar" => colors.toolbar_background = color,
            "toolbar-border" => colors.toolbar_border = color,
            "toolbar-control" => colors.toolbar_control = color,
            "toolbar-control-foreground" => colors.toolbar_control_foreground = color,
            "toolbar-control-hover" => colors.toolbar_control_hover = color,
            "toolbar-foreground" => colors.toolbar_foreground = color,
            "update" => colors.update = color,
            "update-foreground" => colors.update_foreground = color,
            "warning" => colors.warning = color,
            "warning-foreground" => colors.warning_foreground = color,
            "warning-surface" => colors.warning_surface = color,
            _ => {}
        }
        recompute_derived(colors, self.contrast, self.appearance);
        self.diff = diff_colors(self.appearance, self.diff_scheme, &self.colors);
        self.components =
            component_tokens(self.appearance, &self.colors, &self.diff, &self.typography);
        self
    }

    pub fn with_palette(mut self, palette: &ThemeIdPalette) -> Self {
        for (role, color) in &palette.entries {
            self = self.with_role(role, *color);
        }
        self
    }
}

pub struct ThemeIdPalette {
    entries: BTreeMap<&'static str, Hsla>,
}

impl Default for ThemeIdPalette {
    fn default() -> Self {
        Self::new()
    }
}

impl ThemeIdPalette {
    pub fn new() -> Self {
        Self {
            entries: BTreeMap::new(),
        }
    }

    pub fn set(mut self, role: &'static str, color: Hsla) -> Self {
        if THEME_ID_ROLES.contains(&role) {
            self.entries.insert(role, color);
        }
        self
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn get(&self, role: &str) -> Option<Hsla> {
        self.entries.get(role).copied()
    }
}

fn c(hex: u32) -> Hsla {
    rgb(hex).into()
}

fn alpha(color: Hsla, a: f32) -> Hsla {
    color.opacity(a)
}

fn white(a: f32) -> Hsla {
    hsla(0.0, 0.0, 1.0, a)
}

fn black(a: f32) -> Hsla {
    hsla(0.0, 0.0, 0.0, a)
}

/// sRGB `color-mix` helper used by contrast borders, guest surfaces and palette-derived colours.
pub fn mix_srgb(a: Hsla, weight_a: f32, b: Hsla) -> Hsla {
    if weight_a >= 1.0 {
        return a;
    }
    if weight_a <= 0.0 {
        return b;
    }
    let a: Rgba = a.into();
    let b: Rgba = b.into();
    let weight_b = 1.0 - weight_a;
    let alpha = a.a * weight_a + b.a * weight_b;
    if alpha <= f32::EPSILON {
        return hsla(0.0, 0.0, 0.0, 0.0);
    }
    let mix = |x: f32, y: f32| (x * a.a * weight_a + y * b.a * weight_b) / alpha;
    Rgba {
        r: mix(a.r, b.r),
        g: mix(a.g, b.g),
        b: mix(a.b, b.b),
        a: alpha,
    }
    .into()
}

fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn linear_to_srgb(c: f32) -> f32 {
    if c <= 0.0031308 {
        12.92 * c
    } else {
        1.055 * c.max(0.0).powf(1.0 / 2.4) - 0.055
    }
}

// The published Oklab matrices, digit for digit.
#[allow(clippy::excessive_precision)]
fn rgb_to_oklab(rgb: Rgba) -> [f32; 3] {
    let r = srgb_to_linear(rgb.r);
    let g = srgb_to_linear(rgb.g);
    let b = srgb_to_linear(rgb.b);
    let l = (0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b).cbrt();
    let m = (0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b).cbrt();
    let s = (0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b).cbrt();
    [
        0.2104542553 * l + 0.7936177850 * m - 0.0040720468 * s,
        1.9779984951 * l - 2.4285922050 * m + 0.4505937099 * s,
        0.0259040371 * l + 0.7827717662 * m - 0.8086757660 * s,
    ]
}

#[allow(clippy::excessive_precision)]
fn oklab_to_rgb(lab: [f32; 3], a: f32) -> Rgba {
    let l = (lab[0] + 0.3963377774 * lab[1] + 0.2158037573 * lab[2]).powi(3);
    let m = (lab[0] - 0.1055613458 * lab[1] - 0.0638541728 * lab[2]).powi(3);
    let s = (lab[0] - 0.0894841775 * lab[1] - 1.2914855480 * lab[2]).powi(3);
    Rgba {
        r: linear_to_srgb(4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s),
        g: linear_to_srgb(-1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s),
        b: linear_to_srgb(-0.0041960863 * l - 0.7034186147 * m + 1.7076147010 * s),
        a,
    }
}

fn mix_oklab(a: Hsla, weight_a: f32, b: Hsla) -> Hsla {
    if weight_a >= 1.0 {
        return a;
    }
    if weight_a <= 0.0 {
        return b;
    }
    let a: Rgba = a.into();
    let b: Rgba = b.into();
    let weight_b = 1.0 - weight_a;
    let alpha = a.a * weight_a + b.a * weight_b;
    if alpha <= f32::EPSILON {
        return hsla(0.0, 0.0, 0.0, 0.0);
    }
    let first = rgb_to_oklab(a);
    let second = rgb_to_oklab(b);
    let mix = |i: usize| (first[i] * a.a * weight_a + second[i] * b.a * weight_b) / alpha;
    oklab_to_rgb([mix(0), mix(1), mix(2)], alpha).into()
}

fn contrast_text(foreground: Hsla, surface: Hsla, target: Hsla, contrast: Contrast) -> Hsla {
    let base = mix_oklab(foreground, contrast.base_percent(), surface);
    mix_oklab(base, 1.0 - contrast.boost_percent(), target)
}

fn contrast_line(border: Hsla, foreground: Hsla, contrast: Contrast) -> Hsla {
    let base = mix_srgb(border, contrast.base_percent(), hsla(0.0, 0.0, 0.0, 0.0));
    mix_srgb(base, 1.0 - contrast.border_boost_percent(), foreground)
}

fn colors_for(appearance: Appearance, dark_style: DarkStyle, contrast: Contrast) -> Colors {
    let dark = appearance == Appearance::Dark;
    let gray = dark && dark_style == DarkStyle::Gray;

    let background = if gray {
        c(0x0b0b0b)
    } else if dark {
        c(0x000000)
    } else {
        hsla(0.8, 0.0, 0.992, 1.0)
    };
    let foreground = if dark { c(0xf5f5f5) } else { c(0x18181b) };
    let card = if gray {
        c(0x191919)
    } else if dark {
        mix_srgb(c(0x0a0a0a), 0.97, white(1.0))
    } else {
        c(0xffffff)
    };
    let popover = if gray {
        c(0x1d1d1d)
    } else if dark {
        mix_srgb(c(0x0a0a0a), 0.97, white(1.0))
    } else {
        c(0xffffff)
    };
    let primary: Hsla = if dark { c(0x346bf1) } else { c(0x1b4ed8) };
    let muted_foreground = if dark { c(0xa1a1a1) } else { c(0x71717b) };
    let secondary = if dark { white(0.03) } else { c(0xfafafa) };
    let muted = if dark { white(0.03) } else { c(0xfafafa) };
    let accent = if dark { white(0.04) } else { c(0xf4f4f5) };
    let border = if dark { white(0.08) } else { c(0xe4e4e7) };
    let input = if dark { white(0.11) } else { c(0xd4d4d8) };
    let ring = primary;
    let message_surface = if gray {
        c(0x1f1f1f)
    } else if dark {
        mix_srgb(c(0x0a0a0a), 0.92, white(1.0))
    } else {
        mix_srgb(c(0xe4e4e7), 0.55, c(0xf4f4f5))
    };
    let sidebar = if gray {
        c(0x191919)
    } else if dark {
        c(0x000000)
    } else {
        c(0xfafafa)
    };
    let sidebar_foreground = if dark { c(0xf1f3f7) } else { foreground };
    let sidebar_border = border;
    let sidebar_muted_foreground = if dark { c(0xa3a3a3) } else { c(0x71717b) };
    let sidebar_control_surface = if gray {
        c(0x212121)
    } else if dark {
        c(0x0a0a0a)
    } else {
        c(0xf4f4f5)
    };
    let sidebar_row = |amount: f32, light: Hsla| {
        if dark {
            alpha(sidebar_foreground, amount)
        } else {
            light
        }
    };
    let sidebar_row_hover = sidebar_row(0.08, background);
    let sidebar_row_active = sidebar_row(0.11, c(0xffffff));
    let sidebar_row_selected = sidebar_row(0.07, c(0xffffff));
    let error = if dark {
        mix_srgb(c(0xfb2c36), 0.9, white(1.0))
    } else {
        c(0xfb2c36)
    };
    let error_foreground = if dark { c(0xff6467) } else { c(0xc10007) };
    let error_surface = alpha(error, if dark { 0.16 } else { 0.08 });
    let warning = c(0xfe9a00);
    let warning_foreground = if dark { c(0xffb900) } else { c(0xbb4d00) };
    let warning_surface = alpha(warning, if dark { 0.16 } else { 0.08 });
    let success = c(0x00bc7d);
    let success_foreground = if dark { c(0x00d492) } else { c(0x007a55) };
    let info = c(0x2b7fff);
    let info_foreground = if dark { c(0x50a2ff) } else { c(0x1447e6) };
    let guest_foreground = if dark { c(0xf4a8ff) } else { c(0xc800de) };
    // `--guest` stays fuchsia-500 in both modes; only its foreground flips in dark.
    let guest = c(0xe12afb);
    let guest_surface = mix_srgb(guest, 0.14, message_surface);
    let scrollbar_thumb = if dark { white(0.36) } else { c(0xd9d9d9) };
    let scrollbar_thumb_hover = if dark { white(0.45) } else { c(0xbfbfbf) };
    let update = primary;
    let update_foreground = if dark { c(0x50a2ff) } else { primary };
    let terminal_background = if dark {
        mix_srgb(c(0x0a0a0a), 0.94, c(0x000000))
    } else {
        mix_srgb(c(0xffffff), 0.98, c(0x000000))
    };
    let terminal_frame_background = if dark {
        mix_srgb(c(0x0a0a0a), 0.9, c(0x000000))
    } else {
        mix_srgb(c(0xffffff), 0.96, c(0x000000))
    };

    let mut colors = Colors {
        background,
        foreground,
        app_chrome_background: background,
        card,
        card_foreground: foreground,
        popover,
        popover_foreground: foreground,
        surface_raised: if dark { card } else { alpha(card, 0.2) },
        primary,
        primary_foreground: c(0xffffff),
        primary_hover: alpha(primary, 0.9),
        secondary,
        secondary_foreground: if dark { foreground } else { c(0x27272a) },
        muted,
        muted_foreground,
        placeholder: muted_foreground,
        secondary_label: muted_foreground,
        icon_muted: muted_foreground,
        accent,
        accent_foreground: foreground,
        border,
        input,
        ring,
        message_surface,
        message_foreground: foreground,
        message_action: primary,
        message_action_foreground: c(0xffffff),
        message_action_hover: mix_srgb(primary, 0.9, background),
        code_background: mix_srgb(card, 0.9, background),
        code_foreground: foreground,
        terminal_background,
        terminal_frame_background,
        terminal_foreground: if dark { c(0xf5f5f5) } else { c(0x18181b) },
        terminal_cursor: if dark { c(0xb4cbff) } else { c(0x26384e) },
        terminal_selection_background: if dark {
            alpha(c(0xb4cbff), 0.25)
        } else {
            alpha(c(0x253f63), 0.2)
        },
        toolbar_background: background,
        toolbar_foreground: foreground,
        toolbar_border: border,
        toolbar_control: popover,
        toolbar_control_foreground: foreground,
        toolbar_control_hover: accent,
        sidebar,
        sidebar_foreground,
        sidebar_muted_foreground,
        sidebar_control_surface,
        sidebar_row_hover,
        sidebar_row_active,
        sidebar_row_selected,
        sidebar_border,
        sidebar_stage_fade: sidebar,
        title_bar: background,
        title_bar_border: border,
        error,
        error_foreground,
        error_surface,
        tool_error_icon: if dark { c(0xfca5a5) } else { error },
        guest,
        guest_surface,
        scrollbar_thumb,
        scrollbar_thumb_hover,
        sidebar_icon_color: sidebar_muted_foreground,
        sidebar_secondary_label: if dark { c(0x8f8f8f) } else { muted_foreground },
        warning,
        warning_foreground,
        warning_surface,
        success,
        success_foreground,
        info,
        info_foreground,
        guest_foreground,
        update,
        update_foreground,
        destructive: error,
        destructive_foreground: error_foreground,
        transparent: hsla(0.0, 0.0, 0.0, 0.0),
        contrast_toolbar_foreground: foreground,
        contrast_toolbar_border: border,
        contrast_toolbar_control_foreground: foreground,
        contrast_input: input,
        contrast_border: border,
        contrast_foreground: foreground,
        contrast_muted_foreground: muted_foreground,
        contrast_placeholder: muted_foreground,
        contrast_secondary_label: muted_foreground,
        contrast_icon_muted: muted_foreground,
        contrast_card_foreground: foreground,
        contrast_popover_foreground: foreground,
        contrast_accent_foreground: foreground,
        contrast_secondary_foreground: if dark { foreground } else { c(0x27272a) },
        contrast_message_foreground: foreground,
        contrast_sidebar_foreground: sidebar_foreground,
        contrast_sidebar_muted_foreground: sidebar_muted_foreground,
        contrast_sidebar_border: border,
    };
    recompute_derived(&mut colors, contrast, appearance);
    colors
}

/// Recomputes the `--contrast-*` aliases and sidebar-derived colours from the base palette.
/// Mirrors the `color-mix` formulas at the end of the root colour block in `index.css`; it runs
/// for every contrast so palette overrides keep derived tokens in step with their sources.
fn recompute_derived(colors: &mut Colors, contrast: Contrast, appearance: Appearance) {
    let dark = appearance == Appearance::Dark;
    let target = if dark { white(1.0) } else { black(1.0) };
    colors.contrast_toolbar_foreground = contrast_text(
        colors.toolbar_foreground,
        colors.toolbar_background,
        target,
        contrast,
    );
    colors.contrast_toolbar_border =
        contrast_line(colors.toolbar_border, colors.toolbar_foreground, contrast);
    colors.contrast_toolbar_control_foreground = contrast_text(
        colors.toolbar_control_foreground,
        colors.toolbar_control,
        target,
        contrast,
    );
    colors.contrast_input = contrast_line(colors.input, colors.foreground, contrast);
    colors.contrast_border = contrast_line(colors.border, colors.foreground, contrast);
    colors.contrast_foreground =
        contrast_text(colors.foreground, colors.background, target, contrast);
    colors.contrast_muted_foreground =
        contrast_text(colors.muted_foreground, colors.background, target, contrast);
    colors.contrast_placeholder =
        contrast_text(colors.placeholder, colors.background, target, contrast);
    colors.contrast_secondary_label =
        contrast_text(colors.secondary_label, colors.background, target, contrast);
    colors.contrast_icon_muted =
        contrast_text(colors.icon_muted, colors.background, target, contrast);
    colors.contrast_card_foreground =
        contrast_text(colors.card_foreground, colors.card, target, contrast);
    colors.contrast_popover_foreground =
        contrast_text(colors.popover_foreground, colors.popover, target, contrast);
    colors.contrast_accent_foreground =
        contrast_text(colors.accent_foreground, colors.accent, target, contrast);
    colors.contrast_secondary_foreground = contrast_text(
        colors.secondary_foreground,
        colors.secondary,
        target,
        contrast,
    );
    colors.contrast_message_foreground = contrast_text(
        colors.message_foreground,
        colors.message_surface,
        target,
        contrast,
    );
    colors.contrast_sidebar_foreground =
        contrast_text(colors.sidebar_foreground, colors.sidebar, target, contrast);
    colors.contrast_sidebar_muted_foreground = contrast_text(
        colors.sidebar_muted_foreground,
        colors.sidebar,
        target,
        contrast,
    );
    colors.contrast_sidebar_border =
        contrast_line(colors.sidebar_border, colors.sidebar_foreground, contrast);
    colors.guest_surface = mix_srgb(colors.guest, 0.14, colors.message_surface);
    colors.sidebar_icon_color = mix_srgb(
        colors.contrast_sidebar_muted_foreground,
        0.85,
        colors.sidebar,
    );
    colors.sidebar_secondary_label = if dark {
        c(0x8f8f8f)
    } else {
        colors.contrast_secondary_label
    };
}

fn oklch(l: f32, chroma: f32, hue_degrees: f32, alpha: f32) -> Hsla {
    let hue = hue_degrees.to_radians();
    oklab_to_rgb([l, chroma * hue.cos(), chroma * hue.sin()], alpha).into()
}

fn component_tokens(
    appearance: Appearance,
    colors: &Colors,
    diff: &DiffColors,
    typography: &Typography,
) -> ComponentTokens {
    let dark = appearance == Appearance::Dark;
    let search_match = if dark {
        SearchMatchColors {
            foreground: oklch(0.970151, 0.0, 0.0, 1.0),
            background: oklch(0.55, 0.1, 85.0, 1.0),
            active_foreground: oklch(0.216164, 0.028283, 77.423, 1.0),
            active_background: oklch(0.774202, 0.151946, 74.331, 1.0),
        }
    } else {
        SearchMatchColors {
            foreground: oklch(0.216164, 0.028283, 77.423, 1.0),
            background: oklch(0.915, 0.11, 85.0, 1.0),
            active_foreground: oklch(0.216164, 0.028283, 77.423, 1.0),
            active_background: oklch(0.774202, 0.151946, 74.331, 1.0),
        }
    };
    ComponentTokens {
        alert_glass: AlertGlassTints {
            neutral: colors.transparent,
            error: colors.destructive,
            info: colors.info,
            success: colors.success,
            warning: colors.warning,
        },
        composer: ComposerEffects {
            shadow: black(0.05),
            shadow_dark: black(0.75),
            attached_seam: black(0.18),
            seam_below_tint: white(0.01),
            control_highlight: white(0.16),
            control_pressed: black(0.08),
        },
        diffs: DiffsTokens {
            bg: colors.code_background,
            light_bg: colors.code_background,
            dark_bg: colors.code_background,
            search_panel_bg: colors.popover,
            search_panel_fg: colors.popover_foreground,
            search_panel_modified: colors.primary,
            search_panel_inset_top: gpui_kit::px(40.0),
            font_family: typography.mono_stack.clone(),
            header_font_family: typography.sans_stack.clone(),
            header_font_fallback: typography.sans_stack.clone(),
            addition_color_override: diff.addition,
            deletion_color_override: diff.deletion,
            trees_status_added_override: diff.addition,
            trees_status_deleted_override: diff.deletion,
            trees_status_untracked_override: diff.addition,
            trees_git_added_color_override: diff.addition,
            trees_git_deleted_color_override: diff.deletion,
            trees_git_untracked_color_override: diff.addition,
        },
        search_match,
        control_icon_color: colors.contrast_toolbar_control_foreground,
        titlebar_control_icon_color: colors.contrast_toolbar_foreground,
    }
}

fn diff_colors(appearance: Appearance, scheme: DiffColorScheme, colors: &Colors) -> DiffColors {
    let dark = appearance == Appearance::Dark;
    match scheme {
        DiffColorScheme::Default => DiffColors {
            addition: colors.success,
            deletion: colors.error,
            addition_foreground: colors.success_foreground,
            deletion_foreground: colors.error_foreground,
            added_icon: colors.success_foreground,
            modified_icon: if dark {
                mix_srgb(colors.info_foreground, 0.65, colors.transparent)
            } else {
                mix_srgb(colors.info_foreground, 0.5, colors.muted_foreground)
            },
        },
        DiffColorScheme::BlueOrange => DiffColors {
            addition: if dark { c(0x50a2ff) } else { c(0x155dfc) },
            deletion: if dark { c(0xff8904) } else { c(0xf54900) },
            addition_foreground: if dark { c(0x50a2ff) } else { c(0x155dfc) },
            deletion_foreground: if dark { c(0xff8904) } else { c(0xf54900) },
            added_icon: colors.muted_foreground,
            modified_icon: if dark {
                alpha(colors.muted_foreground, 0.65)
            } else {
                colors.muted_foreground
            },
        },
    }
}

/// The border and title colours of a GitHub alert, from `GITHUB_ALERT_PRESENTATIONS` in
/// `apps/web/src/components/ChatMarkdown.tsx`.
pub fn github_alert_colors(theme: &Theme, kind: &str) -> (Hsla, Hsla) {
    let dark = theme.appearance == Appearance::Dark;
    let pair = |border: u32, light_title: u32, dark_title: u32| {
        let title = if dark { dark_title } else { light_title };
        (alpha(c(border), 0.7), c(title))
    };
    match kind {
        "note" => pair(0x2b7fff, 0x155dfc, 0x50a2ff),
        "tip" => pair(0x00bc7d, 0x009966, 0x00d492),
        "important" => pair(0xad46ff, 0x9810fa, 0xc27aff),
        "warning" => pair(0xfe9a00, 0xe17100, 0xfe9a00),
        "caution" => pair(0xfb2c36, 0xe7000b, 0xff6467),
        _ => (theme.colors.info, theme.colors.info),
    }
}

/// `PROVIDER_PRESENTATION` in `usageProviders.ts`: the colour a harness has on the usage page.
pub fn usage_color(theme: &Theme, driver: &str) -> Hsla {
    let foreground = theme.colors.contrast_foreground;
    match driver {
        "pi" => c(0x4d9f8a),
        "omp" => c(0x2ea8a0),
        "opencode" => c(0x5b9bbd),
        "codex" => foreground,
        "claudeAgent" => c(0xd97757),
        "grok" => mix_oklab(foreground, 0.72, theme.colors.background),
        "cursor" => c(0x8b8b8b),
        "antigravity" => c(0x8c7bd1),
        "muse" => c(0x0866ff),
        "acpRegistry" => c(0xfacc15),
        _ => theme.colors.foreground,
    }
}

/// Background and text of the round initials of an account, by its hue in degrees.
pub fn account_colors(hue: f32) -> (Hsla, Hsla) {
    (oklch(0.85, 0.08, hue, 1.), oklch(0.35, 0.1, hue, 1.))
}

/// Projects this theme onto GPUI Kit's global `Theme`, which the kit's own controls read.
pub fn apply_to_gpui_kit(theme: &Theme, cx: &mut gpui_kit::App) {
    use gpui_kit::component::{Theme as KitTheme, ThemeMode};

    cx.set_global(theme.clone());
    let (mode, dark_style) = (theme.appearance, theme.dark_style);
    KitTheme::change(
        if mode == Appearance::Dark {
            ThemeMode::Dark
        } else {
            ThemeMode::Light
        },
        None,
        cx,
    );
    // The kit already found an installed family for its own default, which stays when this is absent.
    let code_font = &theme.typography.code_font_family;
    let code_font_is_installed = cx
        .text_system()
        .all_font_names()
        .iter()
        .any(|name| name == code_font);
    KitTheme::update(cx, |kit| {
        let colors = &theme.colors;
        kit.background = colors.background;
        kit.foreground = colors.foreground;
        kit.popover = colors.popover;
        kit.popover_foreground = colors.popover_foreground;
        kit.primary = colors.primary;
        kit.primary_hover = colors.primary_hover;
        kit.button_primary = colors.primary;
        kit.button_primary_hover = colors.primary_hover;
        kit.primary_active = colors.primary_hover;
        kit.primary_foreground = colors.primary_foreground;
        kit.button_primary_active = colors.primary_hover;
        kit.button_primary_foreground = colors.primary_foreground;
        kit.secondary = colors.secondary;
        kit.secondary_hover = colors.accent;
        kit.secondary_active = colors.accent;
        kit.secondary_foreground = colors.secondary_foreground;
        kit.button_secondary = colors.secondary;
        kit.button_secondary_hover = colors.accent;
        kit.button_secondary_active = colors.accent;
        kit.button_secondary_foreground = colors.secondary_foreground;
        // The kit writes its `*_foreground` colours on top of the solid tone, as the web's white.
        let on_tone = white(1.0);
        kit.danger = colors.destructive;
        kit.danger_hover = alpha(colors.destructive, 0.9);
        kit.danger_active = alpha(colors.destructive, 0.9);
        kit.danger_foreground = on_tone;
        kit.button_danger = colors.destructive;
        kit.button_danger_hover = alpha(colors.destructive, 0.9);
        kit.button_danger_active = alpha(colors.destructive, 0.9);
        kit.button_danger_foreground = on_tone;
        kit.info = colors.info;
        kit.info_foreground = on_tone;
        kit.success = colors.success;
        kit.success_foreground = on_tone;
        kit.warning = colors.warning;
        kit.warning_foreground = on_tone;
        kit.ring = colors.ring;
        kit.link = colors.primary;
        kit.switch = colors.input;
        kit.switch_thumb = on_tone;
        kit.table_head_foreground = colors.muted_foreground;
        kit.scrollbar_thumb = colors.scrollbar_thumb;
        kit.scrollbar_thumb_hover = colors.scrollbar_thumb_hover;
        kit.muted = colors.muted;
        kit.muted_foreground = colors.muted_foreground;
        kit.accent = colors.accent;
        kit.accent_foreground = colors.accent_foreground;
        kit.border = colors.border;
        kit.input = colors.input;
        kit.sidebar = colors.sidebar;
        kit.sidebar_border = colors.sidebar_border;
        kit.sidebar_foreground = colors.sidebar_foreground;
        kit.sidebar_accent = colors.sidebar_row_selected;
        kit.sidebar_accent_foreground = colors.sidebar_foreground;
        kit.title_bar = colors.title_bar;
        kit.title_bar_border = colors.title_bar_border;
        kit.radius = theme.sizes.radius;
        kit.radius_lg = theme.sizes.radius_lg;
        kit.font_family = theme.typography.interface_font_family.clone().into();
        if code_font_is_installed {
            kit.mono_font_family = code_font.clone().into();
        }
        kit.font_size = theme.typography.interface_size;
        kit.mono_font_size = theme.typography.code_size;
        kit.shadow = dark_style == DarkStyle::Oled || mode == Appearance::Light;
        kit.focus_ring = true;
    });
    crate::ui::markdown::install_defaults(cx);
}
