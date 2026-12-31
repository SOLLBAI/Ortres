//! Settings → Appearance copy, taken verbatim from the web settings panels.

pub const APPEARANCE_MODE: &str = "Appearance mode";
pub const FOLLOW_SYSTEM: &str = "Follow the system appearance";
pub const USE_APPEARANCE: &str = "Use {appearance} appearance";
pub const SYSTEM: &str = "System";
pub const LIGHT: &str = "Light";
pub const DARK: &str = "Dark";
pub const OLED: &str = "OLED";
pub const INTERFACE: &str = "Interface";
pub const CONTRAST: &str = "Contrast";
pub const CONTRAST_DESCRIPTION: &str =
    "Adjust the contrast of colors and borders across the interface.";
pub const RESET_CONTRAST: &str = "Reset contrast to default";
pub const GLASS_OPACITY: &str = "Glass opacity";
pub const GLASS_OPACITY_DESCRIPTION: &str =
    "Higher values make menus, dialogs, and the composer more solid.";
pub const RESET_GLASS_OPACITY: &str = "Reset glass opacity to default";
pub const CHAT_WIDTH: &str = "Chat width";
pub const CHAT_WIDTH_DESCRIPTION: &str =
    "Set how wide messages and the composer can grow on large screens.";
pub const RESET_CHAT_WIDTH: &str = "Reset chat width to default";
pub const COMFORTABLE_DEFAULT: &str = "Comfortable (default)";
pub const WIDE: &str = "Wide";
pub const FULL: &str = "Full";
pub const HTML_PREVIEW_WIDTH: &str = "HTML preview width";
pub const HTML_PREVIEW_WIDTH_DESCRIPTION: &str =
    "Let HTML previews in a chat grow wider than its messages, which stay centered.";
pub const RESET_HTML_PREVIEW_WIDTH: &str = "Reset HTML preview width to default";
pub const MATCH_CHAT_DEFAULT: &str = "Match chat (default)";
pub const EFFORT_DISPLAY: &str = "Effort display";
pub const EFFORT_DISPLAY_DESCRIPTION: &str =
    "Show reasoning effort in the composer as its name, such as High, or as bars.";
pub const RESET_EFFORT_DISPLAY: &str = "Reset effort display to default";
pub const WORD_DEFAULT: &str = "Word (default)";
pub const BARS: &str = "Bars";
pub const RENDER_MATH: &str = "Render math";
pub const RENDER_MATH_DESCRIPTION: &str = "Typeset LaTeX math, such as $x^2$ or \\[x^2\\], in messages and Markdown previews. The composer keeps TeX source editable.";
pub const RESET_MATH_RENDERING: &str = "Reset math rendering to default";
pub const ADVANCED: &str = "Advanced";
pub const PANEL_ANIMATIONS: &str = "Panel animations";
pub const PANEL_ANIMATIONS_DESCRIPTION: &str = "Set how fast panels open and close.";
pub const RESET_PANEL_ANIMATIONS: &str = "Reset panel animations to default";
pub const PANEL_ANIMATION_DURATION: &str = "Panel animation duration";
pub const ENVIRONMENT_IDENTIFICATION: &str = "Environment identification";
pub const ENVIRONMENT_IDENTIFICATION_DESCRIPTION: &str =
    "Show Dev or Nightly artwork on the message send button.";
pub const RESET_ENVIRONMENT_IDENTIFICATION: &str = "Reset environment identification to default";
pub const NONE: &str = "None";
pub const NIGHTLY_ARTWORK: &str = "Nightly artwork";
pub const DEV_ARTWORK: &str = "Dev artwork";
pub const COMPOSER_CONTEXT: &str = "Composer context";
pub const COMPOSER_CONTEXT_DESCRIPTION: &str =
    "Keep branch and worktree controls below the composer after a thread starts.";
pub const RESET_COMPOSER_CONTEXT: &str = "Reset composer context to default";
pub const KEEP_COMPOSER_CONTEXT: &str = "Keep composer context visible in active threads";
pub const TYPOGRAPHY: &str = "Typography";
pub const USE_MONOSPACE_FONT: &str = "Use monospace font";
pub const USE_MONOSPACE_FONT_DESCRIPTION: &str = "Use the monospace font for the entire interface.";
pub const RESET_USE_MONOSPACE_FONT: &str = "Reset monospace font setting to default";
pub const INTERFACE_FONT: &str = "Interface font";
pub const INTERFACE_FONT_DESCRIPTION: &str = "Everything outside code blocks and the terminal.";
pub const RESET_INTERFACE_FONT: &str = "Reset interface font to default";
pub const INTERFACE_FONT_SIZE: &str = "Interface font size";
pub const PROMPT_FONT: &str = "Prompt font";
pub const PROMPT_FONT_DESCRIPTION: &str =
    "Only the box you write prompts in. Mono works well here.";
pub const RESET_PROMPT_FONT: &str = "Reset prompt font to default";
pub const PROMPT_FONT_SIZE: &str = "Prompt font size";
pub const CODE_FONT: &str = "Code font";
pub const CODE_FONT_DESCRIPTION: &str = "Code blocks, diffs, and file previews.";
pub const RESET_CODE_FONT: &str = "Reset code font to default";
pub const CODE_FONT_SIZE: &str = "Code font size";
pub const TERMINAL_FONT: &str = "Terminal font";
pub const TERMINAL_FONT_DESCRIPTION: &str =
    "Terminal output, independent from code blocks and diffs.";
pub const RESET_TERMINAL_FONT: &str = "Reset terminal font to default";
pub const TERMINAL_FONT_SIZE: &str = "Terminal font size";
pub const MONOSPACE_FONT: &str = "Monospace font";
pub const MONOSPACE_FONT_DESCRIPTION: &str = "Code blocks, diffs, file previews, and the terminal.";
pub const RESET_MONOSPACE_FONT: &str = "Reset monospace font to default";
pub const FONT_FAMILY: &str = "{title} family";
pub const SYSTEM_DEFAULT: &str = "System default";
pub const SYSTEM_MONOSPACE: &str = "System monospace";
pub const WORD_WRAP: &str = "Word wrap";
pub const WORD_WRAP_DESCRIPTION: &str =
    "Wrap long lines in code blocks, diffs, and file previews by default.";
pub const RESET_WORD_WRAP: &str = "Reset word wrapping to default";
pub const WRAP_BY_DEFAULT: &str = "Wrap code, diffs, and file previews by default";
pub const SEPARATE_FONTS: &str = "Separate fonts";
pub const SEPARATE_FONTS_DESCRIPTION: &str =
    "Set the prompt, code, and terminal fonts separately instead of one monospace font.";
pub const FONT_SMOOTHING: &str = "Font smoothing";
pub const FONT_SMOOTHING_DESCRIPTION: &str =
    "Use thinner grayscale text smoothing instead of the macOS default.";
pub const RESET_FONT_SMOOTHING: &str = "Reset font smoothing to default";
