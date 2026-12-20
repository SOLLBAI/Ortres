#![allow(dead_code)]
//! Port of packages/shared/src/themePalettes.ts lines 778-927 IRIS_THEME, BUILT_IN_THEMES, getThemeColorsForAppearance
//! Part of X859 #2123

use std::collections::HashMap;

use super::{ThemeAppearance, ThemeColors, ThemeDefinition, ThemeVariants, colors};

pub fn iris_theme() -> ThemeDefinition {
    let light = colors(&[
        ("canvas", "oklch(0.976531 0.003855 303.226)"),
        ("chrome", "oklch(0.976531 0.003855 303.226)"),
        ("toolbar", "oklch(0.976531 0.003855 303.226)"),
        ("toolbarForeground", "oklch(0.222003 0.03479 328.979)"),
        ("toolbarBorder", "oklch(0.914882 0.022965 299.986)"),
        ("toolbarControl", "oklch(0.941387 0.014687 300.474)"),
        (
            "toolbarControlForeground",
            "oklch(0.222003 0.03479 328.979)",
        ),
        ("toolbarControlHover", "oklch(0.914882 0.022965 299.986)"),
        ("surface", "oklch(0.976531 0.003855 303.226)"),
        ("surfaceRaised", "oklch(0.953326 0.004536 307.676)"),
        ("surfaceOverlay", "oklch(0.936665 0.005041 310.132)"),
        ("text", "oklch(0.222003 0.03479 328.979)"),
        ("textMuted", "oklch(0.543042 0.018894 325.652)"),
        ("border", "oklch(0.869608 0.018226 303.859)"),
        ("input", "oklch(0.834773 0.023405 303.676)"),
        ("focus", "oklch(0.525348 0.15373 294.176)"),
        ("accent", "oklch(0.525348 0.15373 294.176)"),
        ("accentForeground", "oklch(0.990339 0.008411 325.64)"),
        ("secondary", "oklch(0.941387 0.014687 300.474)"),
        ("secondaryForeground", "oklch(0.222003 0.03479 328.979)"),
        ("muted", "oklch(0.950194 0.011956 300.733)"),
        ("mutedForeground", "oklch(0.529955 0.022319 321.556)"),
        ("placeholder", "oklch(0.532177 0.019333 325.784)"),
        ("secondaryLabel", "oklch(0.543042 0.018894 325.652)"),
        ("iconMuted", "oklch(0.543042 0.018894 325.652)"),
        ("error", "oklch(0.637823 0.237287 25.436)"),
        ("errorForeground", "oklch(0.509494 0.208583 28.513)"),
        ("errorSurface", "oklch(0.941043 0.019582 4.235)"),
        ("warning", "oklch(0.772406 0.172798 65.367)"),
        ("warningForeground", "oklch(0.549154 0.156188 45.359)"),
        ("warningSurface", "oklch(0.957054 0.016197 69.932)"),
        ("update", "oklch(0.525348 0.15373 294.176)"),
        ("updateForeground", "oklch(0.389926 0.10825 294.547)"),
        ("updateSurface", "oklch(0.90602 0.025754 299.867)"),
        ("accentSurface", "oklch(0.914882 0.022965 299.986)"),
        ("accentSurfaceForeground", "oklch(0.222003 0.03479 328.979)"),
        ("messageSurface", "oklch(0.897143 0.028558 299.758)"),
        ("messageForeground", "oklch(0.222003 0.03479 328.979)"),
        ("messageAction", "oklch(0.516084 0.185229 340.776)"),
        ("messageActionForeground", "oklch(0.990339 0.008411 325.64)"),
        ("messageActionHover", "oklch(0.471003 0.16748 340.687)"),
        ("codeBackground", "oklch(0.95997 0.004338 306.542)"),
        ("codeForeground", "oklch(0.222003 0.03479 328.979)"),
        ("searchMatchBackground", "oklch(0.915 0.11 85)"),
        ("searchMatchForeground", "oklch(0.216164 0.028283 77.423)"),
        (
            "searchMatchActiveBackground",
            "oklch(0.774202 0.151946 74.331)",
        ),
        (
            "searchMatchActiveForeground",
            "oklch(0.216164 0.028283 77.423)",
        ),
        ("sidebar", "oklch(0.941387 0.014687 300.474)"),
        ("sidebarForeground", "oklch(0.222003 0.03479 328.979)"),
        ("sidebarMutedForeground", "oklch(0.518417 0.023683 320.681)"),
        ("sidebarControlSurface", "oklch(0.890512 0.0155 303.803)"),
        ("sidebarRowHover", "oklch(0.892522 0.030022 299.704)"),
        ("sidebarRowActive", "oklch(0.85971 0.040501 299.36)"),
        ("sidebarRowSelected", "oklch(0.843236 0.045818 299.198)"),
        ("sidebarBorder", "oklch(0.864805 0.015938 305.371)"),
        ("terminalBackground", "oklch(0.976531 0.003855 303.226)"),
        ("terminalForeground", "oklch(0.222003 0.03479 328.979)"),
        ("terminalCursor", "oklch(0.525348 0.15373 294.176)"),
        ("terminalSelection", "oklch(0.897143 0.028558 299.758)"),
        ("terminalScrollbar", "oklch(0.828195 0.008526 318.858)"),
        ("terminalScrollbarHover", "oklch(0.758596 0.010892 321.538)"),
    ]);
    let dark = colors(&[
        ("canvas", "oklch(0.225975 0.031062 293.741)"),
        ("chrome", "oklch(0.225975 0.031062 293.741)"),
        ("toolbar", "oklch(0.225975 0.031062 293.741)"),
        ("toolbarForeground", "oklch(0.990339 0.008411 325.64)"),
        ("toolbarBorder", "oklch(0.395417 0.085554 294.182)"),
        ("toolbarControl", "oklch(0.325405 0.063614 294.23)"),
        (
            "toolbarControlForeground",
            "oklch(0.990339 0.008411 325.64)",
        ),
        ("toolbarControlHover", "oklch(0.372436 0.07841 294.204)"),
        ("surface", "oklch(0.225975 0.031062 293.741)"),
        ("surfaceRaised", "oklch(0.335291 0.026008 296.394)"),
        ("surfaceOverlay", "oklch(0.386739 0.024023 297.509)"),
        ("text", "oklch(0.990339 0.008411 325.64)"),
        ("textMuted", "oklch(0.640465 0.016197 304.171)"),
        ("border", "oklch(0.40874 0.058536 295.893)"),
        ("input", "oklch(0.46756 0.065775 296.265)"),
        ("focus", "oklch(0.671712 0.169136 293.929)"),
        ("accent", "oklch(0.671712 0.169136 293.929)"),
        ("accentForeground", "oklch(0.222003 0.03479 328.979)"),
        ("secondary", "oklch(0.325405 0.063614 294.23)"),
        ("secondaryForeground", "oklch(0.990339 0.008411 325.64)"),
        ("muted", "oklch(0.291515 0.05276 294.209)"),
        ("mutedForeground", "oklch(0.663321 0.025932 301.862)"),
        ("placeholder", "oklch(0.706249 0.014508 306.607)"),
        ("secondaryLabel", "oklch(0.640465 0.016197 304.171)"),
        ("iconMuted", "oklch(0.640465 0.016197 304.171)"),
        ("error", "oklch(0.655108 0.221148 23.473)"),
        ("errorForeground", "oklch(0.702184 0.189226 22.228)"),
        ("errorSurface", "oklch(0.291658 0.054707 352.238)"),
        ("warning", "oklch(0.772406 0.172798 65.367)"),
        ("warningForeground", "oklch(0.829017 0.171221 81.038)"),
        ("warningSurface", "oklch(0.318952 0.033845 51.646)"),
        ("update", "oklch(0.671712 0.169136 293.929)"),
        ("updateForeground", "oklch(0.785032 0.108439 296.344)"),
        ("updateSurface", "oklch(0.381668 0.081286 294.195)"),
        ("accentSurface", "oklch(0.372436 0.07841 294.204)"),
        ("accentSurfaceForeground", "oklch(0.990339 0.008411 325.64)"),
        ("messageSurface", "oklch(0.399975 0.086965 294.177)"),
        ("messageForeground", "oklch(0.990339 0.008411 325.64)"),
        ("messageAction", "oklch(0.789904 0.130063 337.621)"),
        ("messageActionForeground", "oklch(0.222003 0.03479 328.979)"),
        ("messageActionHover", "oklch(0.813537 0.114101 337.23)"),
        ("codeBackground", "oklch(0.281873 0.028308 295.193)"),
        ("codeForeground", "oklch(0.990339 0.008411 325.64)"),
        ("searchMatchBackground", "oklch(0.55 0.1 85)"),
        ("searchMatchForeground", "oklch(0.970151 0 0)"),
        (
            "searchMatchActiveBackground",
            "oklch(0.774202 0.151946 74.331)",
        ),
        (
            "searchMatchActiveForeground",
            "oklch(0.216164 0.028283 77.423)",
        ),
        ("sidebar", "oklch(0.266743 0.044689 294.138)"),
        ("sidebarForeground", "oklch(0.990339 0.008411 325.64)"),
        ("sidebarMutedForeground", "oklch(0.668773 0.021522 302.949)"),
        ("sidebarControlSurface", "oklch(0.399977 0.035678 297.031)"),
        ("sidebarRowHover", "oklch(0.320808 0.062152 294.23)"),
        ("sidebarRowActive", "oklch(0.355677 0.073167 294.217)"),
        ("sidebarRowSelected", "oklch(0.372806 0.078525 294.203)"),
        ("sidebarBorder", "oklch(0.545895 0.027522 299.871)"),
        ("terminalBackground", "oklch(0.225975 0.031062 293.741)"),
        ("terminalForeground", "oklch(0.990339 0.008411 325.64)"),
        ("terminalCursor", "oklch(0.671712 0.169136 293.929)"),
        ("terminalSelection", "oklch(0.395417 0.085554 294.182)"),
        ("terminalScrollbar", "oklch(0.578663 0.017888 302.229)"),
        ("terminalScrollbarHover", "oklch(0.676012 0.015271 305.433)"),
    ]);
    let mut variants: ThemeVariants = HashMap::new();
    variants.insert(ThemeAppearance::Dark, dark);
    ThemeDefinition {
        id: "iris".to_string(),
        label: "Iris".to_string(),
        appearance: ThemeAppearance::Light,
        colors: light,
        variants: Some(variants),
        collection: None,
        sidebar_artwork: Some(true),
        managed: None,
        css: None,
    }
}

pub fn get_theme_colors_for_appearance(
    theme: &ThemeDefinition,
    appearance: ThemeAppearance,
) -> Option<&ThemeColors> {
    if theme.appearance == appearance {
        return Some(&theme.colors);
    }
    theme.variants.as_ref().and_then(|v| v.get(&appearance))
}

pub fn built_in_themes() -> Vec<ThemeDefinition> {
    vec![
        super::T3_CHAT_THEME.clone(),
        super::grove_theme::grove_theme(),
        super::grove_theme::ocean_theme(),
        super::grove_theme::ember_theme(),
        iris_theme(),
    ]
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn iris_theme_has_correct_id_and_colors() {
        let iris = iris_theme();
        assert_eq!(iris.id, "iris");
        assert_eq!(iris.label, "Iris");
        assert_eq!(
            iris.colors.get("canvas").map(|s| s.as_str()),
            Some("oklch(0.976531 0.003855 303.226)")
        );
        assert!(iris.variants.is_some());
    }

    #[test]
    fn get_theme_colors_for_appearance_returns_correct() {
        let iris = iris_theme();
        let light = get_theme_colors_for_appearance(&iris, ThemeAppearance::Light).unwrap();
        assert_eq!(
            light.get("canvas").map(|s| s.as_str()),
            Some("oklch(0.976531 0.003855 303.226)")
        );
        let dark = get_theme_colors_for_appearance(&iris, ThemeAppearance::Dark).unwrap();
        assert_eq!(
            dark.get("canvas").map(|s| s.as_str()),
            Some("oklch(0.225975 0.031062 293.741)")
        );
    }

    #[test]
    fn built_in_themes_contains_five() {
        let themes = built_in_themes();
        assert_eq!(themes.len(), 5);
        let ids: Vec<&str> = themes.iter().map(|t| t.id.as_str()).collect();
        assert!(ids.contains(&"t3-chat"));
        assert!(ids.contains(&"iris"));
    }
}
