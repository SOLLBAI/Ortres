use gpui_kit::{hsla, rgb};

use super::*;

fn c(hex: u32) -> Hsla {
    rgb(hex).into()
}

#[test]
fn light_and_dark_snapshot() {
    let light = Theme::light();
    assert_eq!(light.appearance, Appearance::Light);
    assert_eq!(light.colors.background, hsla(0.8, 0.0, 0.992, 1.0));
    assert_eq!(light.colors.foreground, c(0x18181b));
    assert_eq!(light.colors.card, c(0xffffff));
    assert_eq!(light.colors.primary, c(0x1b4ed8));
    assert_eq!(light.colors.muted_foreground, c(0x71717b));
    assert_eq!(light.colors.border, c(0xe4e4e7));
    assert_eq!(light.colors.input, c(0xd4d4d8));
    assert_eq!(light.sizes.radius, gpui_kit::px(8.0));
    assert_eq!(light.typography.interface_size, gpui_kit::px(16.0));
    assert_eq!(light.typography.prompt_size, gpui_kit::px(14.0));
    assert_eq!(light.typography.code_size, gpui_kit::px(13.0));
    assert_eq!(light.typography.terminal_size, gpui_kit::px(12.0));
    assert_eq!(light.diff.added_icon, light.colors.success_foreground);

    let dark = Theme::dark();
    assert_eq!(dark.appearance, Appearance::Dark);
    assert_eq!(dark.colors.background, c(0x000000));
    assert_eq!(dark.colors.foreground, c(0xf5f5f5));
    assert_eq!(dark.colors.primary, c(0x346bf1));
    assert_eq!(dark.colors.muted_foreground, c(0xa3a3a3));
    assert_eq!(dark.colors.sidebar_foreground, c(0xf1f3f7));
    assert_eq!(dark.colors.terminal_cursor, c(0xb4cbff));
    assert_eq!(dark.sizes.glass_blur_dark, gpui_kit::px(16.0));

    let gray = Theme::resolve(
        Appearance::Dark,
        DarkStyle::Gray,
        Contrast::default(),
        DiffColorScheme::Default,
        &FontPreferences::default(),
    );
    assert_eq!(gray.colors.background, c(0x0b0b0b));
    assert_eq!(gray.colors.card, c(0x191919));
    assert_eq!(gray.colors.popover, c(0x1d1d1d));
    assert_eq!(gray.colors.sidebar, c(0x191919));
    assert_eq!(gray.colors.sidebar_border, c(0x212121));
}

#[test]
fn contrast_scales_from_fifty_to_two_hundred() {
    assert_eq!(Contrast::clamped(10), Contrast(50));
    assert_eq!(Contrast::clamped(999), Contrast(200));
    assert_eq!(Contrast::default(), Contrast(100));
    assert_eq!(Contrast(100).base_percent(), 1.0);
    assert_eq!(Contrast(100).boost_percent(), 0.0);
    assert_eq!(Contrast(150).base_percent(), 1.0);
    assert_eq!(Contrast(150).boost_percent(), 0.5);
    assert_eq!(Contrast(150).border_boost_percent(), 0.125);

    let base = Theme::light();
    let high = Theme::resolve(
        Appearance::Light,
        DarkStyle::Oled,
        Contrast(200),
        DiffColorScheme::Default,
        &FontPreferences::default(),
    );
    assert_ne!(
        high.colors.contrast_foreground,
        base.colors.contrast_foreground
    );
    assert_ne!(high.colors.contrast_border, base.colors.contrast_border);
    assert_eq!(base.colors.contrast_foreground, base.colors.foreground);

    let low = Theme::resolve(
        Appearance::Light,
        DarkStyle::Oled,
        Contrast(50),
        DiffColorScheme::Default,
        &FontPreferences::default(),
    );
    assert_ne!(
        low.colors.contrast_foreground,
        base.colors.contrast_foreground
    );
}

#[test]
fn typography_and_sizes_follow_web_defaults() {
    assert_eq!(
        DEFAULT_SANS_FONT_STACK,
        "-apple-system, BlinkMacSystemFont, \"Inter Variable\", \"Segoe UI\", system-ui, sans-serif"
    );
    assert_eq!(
        DEFAULT_CODE_FONT_STACK,
        "\"SF Mono\", \"SFMono-Regular\", Menlo, Consolas, \"Liberation Mono\", monospace"
    );
    let typography = Typography::resolve(&FontPreferences {
        interface_font_size: 99.0,
        prompt_font_size: 1.0,
        code_font_size: 99.0,
        terminal_font_size: 1.0,
        interface_font_family: Some("My Sans".into()),
        code_font_family: Some("My Mono".into()),
    });
    assert_eq!(typography.interface_size, gpui_kit::px(20.0));
    assert_eq!(typography.prompt_size, gpui_kit::px(12.0));
    assert_eq!(typography.code_size, gpui_kit::px(18.0));
    assert_eq!(typography.terminal_size, gpui_kit::px(8.0));
    assert_eq!(typography.interface_font_family, "My Sans");
    assert_eq!(typography.code_font_family, "My Mono");
    assert_eq!(typography.text_2xs, gpui_kit::px(11.0));
    assert_eq!(typography.text_5xs, gpui_kit::px(7.0));

    let sizes = Sizes::resolve(Appearance::Dark);
    assert_eq!(sizes.workspace_topbar_height, gpui_kit::px(52.0));
    assert_eq!(sizes.app_rail_width, gpui_kit::px(56.0));
    assert_eq!(sizes.chat_content_max_width, gpui_kit::px(736.0));
    assert_eq!(sizes.chat_content_wide_max_width, gpui_kit::px(1152.0));
    assert_eq!(sizes.thread_details_panel_width, gpui_kit::px(280.0));
    assert_eq!(sizes.radius_3xl, gpui_kit::px(20.0));
    assert_eq!(sizes.glass_saturation, 1.08);
    assert_eq!(sizes.z_sheet, 46);
    assert_eq!(Motion::default().ease_drawer, [0.32, 0.72, 0.0, 1.0]);
}

#[test]
fn theme_id_palette_carries_the_css_roles() {
    assert_eq!(THEME_ID_ROLES.len(), 51);
    assert!(THEME_ID_ROLES.contains(&"message-surface"));
    assert!(THEME_ID_ROLES.contains(&"sidebar-row-hover"));
    let palette = ThemeIdPalette::new()
        .set("canvas", c(0x101418))
        .set("text", c(0xe6edf3))
        .set("message-surface", c(0x1c2128))
        .set("not-a-role", c(0xff0000));
    let theme = Theme::dark().with_palette(&palette);
    assert_eq!(theme.colors.background, c(0x101418));
    assert_eq!(theme.colors.foreground, c(0xe6edf3));
    assert_eq!(theme.colors.message_surface, c(0x1c2128));
    assert_eq!(theme.colors.primary, Theme::dark().colors.primary);
}

#[test]
fn blue_orange_diff_uses_blue_additions_and_orange_deletions() {
    let theme = Theme::resolve(
        Appearance::Dark,
        DarkStyle::Oled,
        Contrast::default(),
        DiffColorScheme::BlueOrange,
        &FontPreferences::default(),
    );
    assert_eq!(theme.diff.addition, c(0x60a5fa));
    assert_eq!(theme.diff.deletion, c(0xfb923c));
    assert_eq!(theme.diff.modified_icon, theme.colors.muted_foreground);
}

#[test]
fn no_other_crate_file_names_a_colour_or_font() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    fn walk(folder: &std::path::Path, theme_dir: &std::path::Path, out: &mut Vec<String>) {
        let Ok(entries) = std::fs::read_dir(folder) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path == theme_dir {
                continue;
            }
            if path.is_dir() {
                walk(&path, theme_dir, out);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                let text = std::fs::read_to_string(&path).unwrap_or_default();
                for needle in [
                    "rgb(0x",
                    "hsla(",
                    "rgba(",
                    "\"#",
                    "Inter Variable",
                    "SF Mono",
                    "Segoe UI",
                ] {
                    if text.contains(needle) {
                        out.push(format!("{} names {needle}", path.display()));
                    }
                }
            }
        }
    }
    let mut found = Vec::new();
    walk(&root, &root.join("theme"), &mut found);
    assert!(
        found.is_empty(),
        "colour/font literals outside theme: {found:?}"
    );
}
