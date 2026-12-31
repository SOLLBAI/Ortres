use gpui_kit::{hsla, rgb};

use super::*;

fn c(hex: u32) -> gpui_kit::Hsla {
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
    assert_eq!(gray.colors.sidebar_border, gray.colors.border);
    assert_eq!(gray.colors.sidebar_control_surface, c(0x212121));
    assert_eq!(gray.colors.message_surface, c(0x1f1f1f));
    assert_eq!(gray.colors.surface_raised, c(0x191919));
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
        "ui-monospace, \"SF Mono\", \"SFMono-Regular\", Menlo, Consolas, \"Liberation Mono\", monospace"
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

#[test]
fn component_tokens_cover_guest_update_terminal_diff_and_composer_groups() {
    let light = Theme::light();
    let dark = Theme::dark();
    assert_eq!(light.colors.guest, c(0xd946ef));
    assert_eq!(dark.colors.guest, c(0xd946ef));
    assert_eq!(light.colors.guest_foreground, c(0xc026d3));
    assert_eq!(dark.colors.guest_foreground, c(0xf0abfc));
    assert_eq!(
        light.colors.guest_surface,
        mix_srgb(light.colors.guest, 0.14, light.colors.message_surface)
    );
    assert_eq!(
        dark.colors.guest_surface,
        mix_srgb(dark.colors.guest, 0.14, dark.colors.message_surface)
    );
    assert_eq!(light.colors.update, light.colors.primary);
    assert_eq!(dark.colors.update_foreground, c(0x60a5fa));
    assert_eq!(light.colors.scrollbar_thumb, c(0xd9d9d9));
    assert_eq!(light.colors.scrollbar_thumb_hover, c(0xbfbfbf));
    assert_eq!(dark.colors.scrollbar_thumb, hsla(0.0, 0.0, 1.0, 0.36));
    assert_eq!(dark.colors.scrollbar_thumb_hover, hsla(0.0, 0.0, 1.0, 0.45));
    assert_eq!(
        light.colors.terminal_background,
        mix_srgb(c(0xffffff), 0.98, c(0x000000))
    );
    assert_eq!(
        light.colors.terminal_frame_background,
        mix_srgb(c(0xffffff), 0.96, c(0x000000))
    );
    assert_eq!(
        dark.colors.terminal_background,
        mix_srgb(c(0x0a0a0a), 0.94, c(0x000000))
    );
    assert_eq!(dark.colors.terminal_foreground, dark.colors.foreground);
    assert_eq!(
        dark.colors.terminal_selection_background,
        c(0xb4cbff).opacity(0.25)
    );

    let components = &light.components;
    assert_eq!(components.composer.shadow, hsla(0.0, 0.0, 0.0, 0.05));
    assert_eq!(components.composer.shadow_dark, hsla(0.0, 0.0, 0.0, 0.75));
    assert_eq!(
        components.composer.control_highlight,
        hsla(0.0, 0.0, 1.0, 0.16)
    );
    assert_eq!(
        components.composer.control_pressed,
        hsla(0.0, 0.0, 0.0, 0.08)
    );
    assert_eq!(components.alert_glass.neutral, light.colors.transparent);
    assert_eq!(components.alert_glass.error, light.colors.destructive);
    assert_eq!(components.alert_glass.info, light.colors.info);
    assert_eq!(components.alert_glass.success, light.colors.success);
    assert_eq!(components.alert_glass.warning, light.colors.warning);
    assert_eq!(
        components.control_icon_color,
        light.colors.contrast_toolbar_control_foreground
    );
    assert_eq!(
        components.titlebar_control_icon_color,
        light.colors.contrast_toolbar_foreground
    );
    assert_eq!(components.diffs.bg, light.colors.code_background);
    assert_eq!(components.diffs.light_bg, light.colors.code_background);
    assert_eq!(components.diffs.dark_bg, light.colors.code_background);
    assert_eq!(components.diffs.search_panel_bg, light.colors.popover);
    assert_eq!(
        components.diffs.search_panel_fg,
        light.colors.popover_foreground
    );
    assert_eq!(components.diffs.search_panel_modified, light.colors.primary);
    assert_eq!(components.diffs.search_panel_inset_top, gpui_kit::px(40.0));
    assert_eq!(components.diffs.font_family, light.typography.mono_stack);
    assert_eq!(
        components.diffs.header_font_family,
        light.typography.sans_stack
    );
    assert_eq!(
        components.diffs.header_font_fallback,
        light.typography.sans_stack
    );
    assert_eq!(
        components.diffs.addition_color_override,
        light.diff.addition
    );
    assert_eq!(
        components.diffs.deletion_color_override,
        light.diff.deletion
    );
    assert_eq!(
        components.diffs.trees_status_added_override,
        light.diff.addition
    );
    assert_eq!(
        components.diffs.trees_status_deleted_override,
        light.diff.deletion
    );
    assert_eq!(
        components.diffs.trees_status_untracked_override,
        light.diff.addition
    );
    assert_eq!(
        components.diffs.trees_git_added_color_override,
        light.diff.addition
    );
    assert_eq!(
        components.diffs.trees_git_deleted_color_override,
        light.diff.deletion
    );
    assert_eq!(
        components.diffs.trees_git_untracked_color_override,
        light.diff.addition
    );
    assert_eq!(
        components.search_match.foreground,
        light.components.search_match.active_foreground
    );
    assert_ne!(
        components.search_match.background,
        dark.components.search_match.background
    );
    assert_ne!(
        components.search_match.active_background,
        components.search_match.background
    );

    let blue = Theme::resolve(
        Appearance::Dark,
        DarkStyle::Oled,
        Contrast::default(),
        DiffColorScheme::BlueOrange,
        &FontPreferences::default(),
    );
    assert_eq!(blue.components.diffs.addition_color_override, c(0x60a5fa));
    assert_eq!(blue.components.diffs.deletion_color_override, c(0xfb923c));
    assert_eq!(
        blue.components.diffs.trees_git_added_color_override,
        c(0x60a5fa)
    );
}

#[test]
fn dark_oled_gray_sidebar_and_titlebar_overrides_match_css() {
    let light = Theme::light();
    assert_eq!(light.colors.sidebar, c(0xfafafa));
    assert_eq!(light.colors.sidebar_row_hover, light.colors.background);
    assert_eq!(light.colors.sidebar_row_active, c(0xffffff));
    assert_eq!(light.colors.sidebar_row_selected, c(0xffffff));
    assert_eq!(light.colors.sidebar_control_surface, c(0xf4f4f5));
    assert_eq!(
        light.colors.sidebar_secondary_label,
        light.colors.secondary_label
    );
    assert_eq!(
        light.colors.sidebar_icon_color,
        mix_srgb(
            light.colors.contrast_sidebar_muted_foreground,
            0.85,
            light.colors.sidebar
        )
    );

    let dark = Theme::dark();
    assert_eq!(dark.colors.background, c(0x000000));
    assert_eq!(dark.colors.card, mix_srgb(c(0x0a0a0a), 0.97, c(0xffffff)));
    assert_eq!(dark.colors.sidebar, dark.colors.card);
    assert_eq!(dark.colors.sidebar_row_hover, hsla(0.0, 0.0, 1.0, 0.08));
    assert_eq!(dark.colors.sidebar_row_active, hsla(0.0, 0.0, 1.0, 0.11));
    assert_eq!(dark.colors.sidebar_row_selected, hsla(0.0, 0.0, 1.0, 0.07));
    assert_eq!(dark.colors.sidebar_control_surface, dark.colors.muted);
    assert_eq!(dark.colors.sidebar_secondary_label, c(0x8f8f8f));
    assert_eq!(dark.colors.title_bar, dark.colors.card);
    assert_eq!(dark.colors.title_bar_border, dark.colors.border);
    assert_eq!(dark.colors.sidebar_border, dark.colors.border);
    assert_eq!(dark.colors.tool_error_icon, c(0xfca5a5));

    let gray = Theme::resolve(
        Appearance::Dark,
        DarkStyle::Gray,
        Contrast::default(),
        DiffColorScheme::Default,
        &FontPreferences::default(),
    );
    assert_eq!(gray.colors.background, c(0x0b0b0b));
    assert_eq!(gray.colors.card, c(0x191919));
    assert_eq!(gray.colors.surface_raised, c(0x191919));
    assert_eq!(gray.colors.popover, c(0x1d1d1d));
    assert_eq!(gray.colors.message_surface, c(0x1f1f1f));
    assert_eq!(gray.colors.sidebar, c(0x191919));
    assert_eq!(gray.colors.sidebar_border, gray.colors.border);
    assert_eq!(gray.colors.sidebar_control_surface, c(0x212121));
    // Dark style is a dark-mode switch only: light ignores Gray.
    let light_gray = Theme::resolve(
        Appearance::Light,
        DarkStyle::Gray,
        Contrast::default(),
        DiffColorScheme::Default,
        &FontPreferences::default(),
    );
    assert_eq!(light_gray.colors, light.colors);
    assert_eq!(light_gray.components, light.components);
}

#[test]
fn contrast_formulas_match_the_css_composition_rules() {
    for (appearance, target) in [
        (Appearance::Light, c(0x000000)),
        (Appearance::Dark, c(0xffffff)),
    ] {
        let base = Theme::resolve(
            appearance,
            DarkStyle::Oled,
            Contrast::default(),
            DiffColorScheme::Default,
            &FontPreferences::default(),
        );
        assert_eq!(
            base.colors.contrast_toolbar_foreground,
            base.colors.toolbar_foreground
        );
        assert_eq!(
            base.colors.contrast_toolbar_border,
            base.colors.toolbar_border
        );
        assert_eq!(
            base.colors.contrast_toolbar_control_foreground,
            base.colors.toolbar_control_foreground
        );
        assert_eq!(base.colors.contrast_input, base.colors.input);
        assert_eq!(base.colors.contrast_border, base.colors.border);
        assert_eq!(base.colors.contrast_foreground, base.colors.foreground);
        assert_eq!(
            base.colors.contrast_muted_foreground,
            base.colors.muted_foreground
        );
        assert_eq!(base.colors.contrast_placeholder, base.colors.placeholder);
        assert_eq!(
            base.colors.contrast_secondary_label,
            base.colors.secondary_label
        );
        assert_eq!(base.colors.contrast_icon_muted, base.colors.icon_muted);
        assert_eq!(
            base.colors.contrast_card_foreground,
            base.colors.card_foreground
        );
        assert_eq!(
            base.colors.contrast_popover_foreground,
            base.colors.popover_foreground
        );
        assert_eq!(
            base.colors.contrast_accent_foreground,
            base.colors.accent_foreground
        );
        assert_eq!(
            base.colors.contrast_secondary_foreground,
            base.colors.secondary_foreground
        );
        assert_eq!(
            base.colors.contrast_message_foreground,
            base.colors.message_foreground
        );
        assert_eq!(
            base.colors.contrast_sidebar_foreground,
            base.colors.sidebar_foreground
        );
        assert_eq!(
            base.colors.contrast_sidebar_muted_foreground,
            base.colors.sidebar_muted_foreground
        );
        assert_eq!(
            base.colors.contrast_sidebar_border,
            base.colors.sidebar_border
        );

        let low = Theme::resolve(
            appearance,
            DarkStyle::Oled,
            Contrast(50),
            DiffColorScheme::Default,
            &FontPreferences::default(),
        );
        assert_ne!(low.colors.contrast_foreground, base.colors.foreground);
        assert_ne!(
            low.colors.contrast_sidebar_foreground,
            base.colors.sidebar_foreground
        );
        assert_eq!(
            low.colors.contrast_toolbar_border,
            mix_srgb(base.colors.toolbar_border, 0.5, base.colors.transparent)
        );

        let high = Theme::resolve(
            appearance,
            DarkStyle::Oled,
            Contrast(200),
            DiffColorScheme::Default,
            &FontPreferences::default(),
        );
        assert_eq!(
            high.colors.contrast_foreground, target,
            "boost 100% mixes fully toward the target"
        );
        assert_eq!(high.colors.contrast_sidebar_foreground, target);
        assert_eq!(high.colors.contrast_toolbar_foreground, target);
        assert_ne!(high.colors.contrast_border, base.colors.border);
        assert_ne!(
            high.colors.contrast_sidebar_border,
            base.colors.sidebar_border
        );
        assert_eq!(
            high.colors.contrast_border,
            mix_srgb(base.colors.border, 0.75, base.colors.foreground)
        );
    }
    // Out-of-range contrast clamps in the resolved theme too.
    let clamped = Theme::resolve(
        Appearance::Light,
        DarkStyle::Oled,
        Contrast(5),
        DiffColorScheme::Default,
        &FontPreferences::default(),
    );
    assert_eq!(clamped.contrast, Contrast(50));
    let clamped_high = Theme::resolve(
        Appearance::Light,
        DarkStyle::Oled,
        Contrast(999),
        DiffColorScheme::Default,
        &FontPreferences::default(),
    );
    assert_eq!(clamped_high.contrast, Contrast(200));
}

#[test]
fn typography_runtime_preferences_clamp_trim_and_fall_back() {
    let default = Typography::default();
    let blank = Typography::resolve(&FontPreferences {
        interface_font_size: 16.0,
        prompt_font_size: 14.0,
        code_font_size: 13.0,
        terminal_font_size: 12.0,
        interface_font_family: Some("   ".into()),
        code_font_family: Some(String::new()),
    });
    assert_eq!(blank.interface_font_family, default.interface_font_family);
    assert_eq!(blank.code_font_family, default.code_font_family);
    let trimmed = Typography::resolve(&FontPreferences {
        interface_font_family: Some("  My Sans  ".into()),
        code_font_family: Some("  My Mono  ".into()),
        ..FontPreferences::default()
    });
    assert_eq!(trimmed.interface_font_family, "My Sans");
    assert_eq!(trimmed.code_font_family, "My Mono");

    assert_eq!(default.prompt_touch_size, gpui_kit::px(16.0));
    let large = Typography::resolve(&FontPreferences {
        prompt_font_size: 20.0,
        ..FontPreferences::default()
    });
    assert_eq!(large.prompt_touch_size, gpui_kit::px(20.0));
    let small = Typography::resolve(&FontPreferences {
        prompt_font_size: 1.0,
        ..FontPreferences::default()
    });
    assert_eq!(small.prompt_size, gpui_kit::px(12.0));
    assert_eq!(
        small.prompt_touch_size,
        gpui_kit::px(16.0),
        "touch prompt never drops below 16px"
    );
    assert_eq!(default.line_height_2xs, 16.0);
    assert_eq!(default.line_height_3xs, 14.0);
    assert_eq!(gpui_kit::px(default.line_height_4xs), default.text_4xs);
    assert_eq!(gpui_kit::px(default.line_height_5xs), default.text_5xs);
    assert_eq!(default.line_height_prompt, 20.0);
    assert_eq!(default.mono_stack, DEFAULT_CODE_FONT_STACK);
    assert!(default.mono_stack.starts_with("ui-monospace"));
    assert_eq!(default.sans_stack, DEFAULT_SANS_FONT_STACK);

    let sizes = Sizes::resolve(Appearance::Light);
    assert_eq!(sizes.composer_seam_height, gpui_kit::px(15.0));
    assert_eq!(sizes.floating_content_inset, gpui_kit::px(12.0));
    assert_eq!(sizes.html_preview_max_width, gpui_kit::px(736.0));
    assert_eq!(sizes.workspace_gutter, gpui_kit::px(12.0));
    assert_eq!(sizes.workspace_gutter_sm, gpui_kit::px(20.0));
    assert_eq!(sizes.glass_blur, gpui_kit::px(12.0));
    assert_eq!(sizes.glass_opacity, 0.8);
}

#[test]
fn theme_id_palette_applies_every_role_and_derived_dependencies() {
    let base = Theme::dark();
    for role in THEME_ID_ROLES {
        let marker = c(0xff00ff);
        let palette = ThemeIdPalette::new().set(role, marker);
        assert_eq!(palette.len(), 1, "{role} must be accepted");
        assert_eq!(palette.get(role), Some(marker));
        let theme = base.clone().with_palette(&palette);
        assert_ne!(
            theme.colors, base.colors,
            "{role} must map to a colour field"
        );
    }
    assert!(ThemeIdPalette::default().is_empty());
    assert_eq!(ThemeIdPalette::default().get("canvas"), None);

    let palette = ThemeIdPalette::new()
        .set("message-action", c(0x112233))
        .set("message-action-foreground", c(0x445566))
        .set("message-action-hover", c(0x556677))
        .set("error", c(0x778899))
        .set("error-foreground", c(0x99aabb))
        .set("sidebar", c(0xaabbcc))
        .set("terminal-background", c(0x123456))
        .set("text", c(0xabcdef))
        .set("warning", c(0xfedcba))
        .set("message-surface", c(0x222222))
        .set("focus", c(0x00ff00));
    let theme = base.clone().with_palette(&palette);
    assert_eq!(
        theme.colors.primary,
        c(0x112233),
        "toolbar primary follows message-action"
    );
    assert_eq!(theme.colors.message_action, c(0x112233));
    assert_eq!(theme.colors.primary_foreground, c(0x445566));
    assert_eq!(theme.colors.message_action_foreground, c(0x445566));
    assert_eq!(theme.colors.primary_hover, c(0x556677));
    assert_eq!(theme.colors.error, c(0x778899));
    assert_eq!(theme.colors.destructive, c(0x778899));
    assert_eq!(theme.colors.error_foreground, c(0x99aabb));
    assert_eq!(theme.colors.destructive_foreground, c(0x99aabb));
    assert_eq!(theme.colors.tool_error_icon, c(0x99aabb));
    assert_eq!(theme.colors.sidebar, c(0xaabbcc));
    assert_eq!(theme.colors.sidebar_stage_fade, c(0xaabbcc));
    assert_eq!(theme.colors.terminal_background, c(0x123456));
    assert_eq!(
        theme.colors.terminal_frame_background,
        mix_srgb(c(0x123456), 0.96, c(0x000000))
    );
    assert_eq!(theme.colors.foreground, c(0xabcdef));
    assert_eq!(theme.colors.card_foreground, c(0xabcdef));
    assert_eq!(theme.colors.popover_foreground, c(0xabcdef));
    assert_eq!(theme.colors.ring, c(0x00ff00));
    assert_eq!(
        theme.colors.guest_surface,
        mix_srgb(theme.colors.guest, 0.14, theme.colors.message_surface)
    );
    assert_eq!(theme.components.alert_glass.error, c(0x778899));
    assert_eq!(theme.components.alert_glass.warning, c(0xfedcba));
    assert_eq!(theme.components.diffs.search_panel_fg, c(0xabcdef));
    assert_eq!(theme.components.diffs.search_panel_modified, c(0x112233));
    // Contrast aliases follow the overridden base roles.
    assert_ne!(
        theme.colors.contrast_foreground,
        base.colors.contrast_foreground
    );
    assert_eq!(theme.colors.sidebar_secondary_label, c(0x8f8f8f));
}

#[test]
fn theme_files_do_not_name_component_colours_outside_theme() {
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
                for needle in ["oklch(", "hsl(", "rgb(", "color-mix(", "font-family"] {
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
        "raw colour/font syntax outside theme: {found:?}"
    );
}
