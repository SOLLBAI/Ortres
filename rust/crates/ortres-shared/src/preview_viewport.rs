/// `PreviewViewportPreset` from `packages/shared/src/previewViewport.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreviewViewportPreset {
    pub id: &'static str,
    pub label: &'static str,
    pub category: &'static str,
    pub detail: &'static str,
    pub width: u32,
    pub height: u32,
}

/// `PreviewViewportPresetDefinition` (`Omit<PreviewViewportPreset, "id">`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreviewViewportPresetDefinition {
    pub label: &'static str,
    pub category: &'static str,
    pub detail: &'static str,
    pub width: u32,
    pub height: u32,
}

/// `PreviewAutomationResizeInput` (the fields read by `resolvePreviewViewport`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreviewAutomationResizeInput<'a> {
    /// `"fill"`, `"freeform"` or `"preset"`.
    pub mode: &'a str,
    pub preset: Option<&'a str>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// `"portrait"` or `"landscape"`.
    pub orientation: Option<&'a str>,
}

/// `PreviewViewportSetting` from `packages/contracts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewViewportSetting {
    Fill,
    Freeform {
        width: u32,
        height: u32,
    },
    Preset {
        width: u32,
        height: u32,
        preset_id: &'static str,
    },
}

/// `PREVIEW_VIEWPORT_PRESET_DEFINITIONS`.
pub const PREVIEW_VIEWPORT_PRESET_DEFINITIONS: [(&str, PreviewViewportPresetDefinition); 17] = [
    (
        "iphone-se",
        PreviewViewportPresetDefinition {
            label: "iPhone SE",
            category: "Phone",
            detail: "375 × 667",
            width: 375,
            height: 667,
        },
    ),
    (
        "iphone-xr",
        PreviewViewportPresetDefinition {
            label: "iPhone XR",
            category: "Phone",
            detail: "414 × 896",
            width: 414,
            height: 896,
        },
    ),
    (
        "iphone-12-pro",
        PreviewViewportPresetDefinition {
            label: "iPhone 12 Pro",
            category: "Phone",
            detail: "390 × 844",
            width: 390,
            height: 844,
        },
    ),
    (
        "iphone-14-pro-max",
        PreviewViewportPresetDefinition {
            label: "iPhone 14 Pro Max",
            category: "Phone",
            detail: "430 × 932",
            width: 430,
            height: 932,
        },
    ),
    (
        "pixel-7",
        PreviewViewportPresetDefinition {
            label: "Pixel 7",
            category: "Phone",
            detail: "412 × 915",
            width: 412,
            height: 915,
        },
    ),
    (
        "samsung-galaxy-s8-plus",
        PreviewViewportPresetDefinition {
            label: "Samsung Galaxy S8+",
            category: "Phone",
            detail: "360 × 740",
            width: 360,
            height: 740,
        },
    ),
    (
        "samsung-galaxy-s20-ultra",
        PreviewViewportPresetDefinition {
            label: "Samsung Galaxy S20 Ultra",
            category: "Phone",
            detail: "412 × 915",
            width: 412,
            height: 915,
        },
    ),
    (
        "ipad-mini",
        PreviewViewportPresetDefinition {
            label: "iPad Mini",
            category: "Tablet",
            detail: "768 × 1024",
            width: 768,
            height: 1024,
        },
    ),
    (
        "ipad-air",
        PreviewViewportPresetDefinition {
            label: "iPad Air",
            category: "Tablet",
            detail: "820 × 1180",
            width: 820,
            height: 1180,
        },
    ),
    (
        "ipad-pro",
        PreviewViewportPresetDefinition {
            label: "iPad Pro",
            category: "Tablet",
            detail: "1024 × 1366",
            width: 1024,
            height: 1366,
        },
    ),
    (
        "surface-pro-7",
        PreviewViewportPresetDefinition {
            label: "Surface Pro 7",
            category: "Tablet",
            detail: "912 × 1368",
            width: 912,
            height: 1368,
        },
    ),
    (
        "surface-duo",
        PreviewViewportPresetDefinition {
            label: "Surface Duo",
            category: "Phone",
            detail: "540 × 720",
            width: 540,
            height: 720,
        },
    ),
    (
        "galaxy-z-fold-5",
        PreviewViewportPresetDefinition {
            label: "Galaxy Z Fold 5",
            category: "Phone",
            detail: "344 × 882",
            width: 344,
            height: 882,
        },
    ),
    (
        "asus-zenbook-fold",
        PreviewViewportPresetDefinition {
            label: "Asus Zenbook Fold",
            category: "Tablet",
            detail: "853 × 1280",
            width: 853,
            height: 1280,
        },
    ),
    (
        "samsung-galaxy-a51-71",
        PreviewViewportPresetDefinition {
            label: "Samsung Galaxy A51/71",
            category: "Phone",
            detail: "412 × 914",
            width: 412,
            height: 914,
        },
    ),
    (
        "nest-hub",
        PreviewViewportPresetDefinition {
            label: "Nest Hub",
            category: "Tablet",
            detail: "1024 × 600",
            width: 1024,
            height: 600,
        },
    ),
    (
        "nest-hub-max",
        PreviewViewportPresetDefinition {
            label: "Nest Hub Max",
            category: "Tablet",
            detail: "1280 × 800",
            width: 1280,
            height: 800,
        },
    ),
];

/// `PREVIEW_VIEWPORT_PRESETS` in `PREVIEW_VIEWPORT_PRESET_IDS` order.
pub const PREVIEW_VIEWPORT_PRESETS: [PreviewViewportPreset; 17] = [
    PreviewViewportPreset {
        id: "iphone-se",
        label: "iPhone SE",
        category: "Phone",
        detail: "375 × 667",
        width: 375,
        height: 667,
    },
    PreviewViewportPreset {
        id: "iphone-xr",
        label: "iPhone XR",
        category: "Phone",
        detail: "414 × 896",
        width: 414,
        height: 896,
    },
    PreviewViewportPreset {
        id: "iphone-12-pro",
        label: "iPhone 12 Pro",
        category: "Phone",
        detail: "390 × 844",
        width: 390,
        height: 844,
    },
    PreviewViewportPreset {
        id: "iphone-14-pro-max",
        label: "iPhone 14 Pro Max",
        category: "Phone",
        detail: "430 × 932",
        width: 430,
        height: 932,
    },
    PreviewViewportPreset {
        id: "pixel-7",
        label: "Pixel 7",
        category: "Phone",
        detail: "412 × 915",
        width: 412,
        height: 915,
    },
    PreviewViewportPreset {
        id: "samsung-galaxy-s8-plus",
        label: "Samsung Galaxy S8+",
        category: "Phone",
        detail: "360 × 740",
        width: 360,
        height: 740,
    },
    PreviewViewportPreset {
        id: "samsung-galaxy-s20-ultra",
        label: "Samsung Galaxy S20 Ultra",
        category: "Phone",
        detail: "412 × 915",
        width: 412,
        height: 915,
    },
    PreviewViewportPreset {
        id: "ipad-mini",
        label: "iPad Mini",
        category: "Tablet",
        detail: "768 × 1024",
        width: 768,
        height: 1024,
    },
    PreviewViewportPreset {
        id: "ipad-air",
        label: "iPad Air",
        category: "Tablet",
        detail: "820 × 1180",
        width: 820,
        height: 1180,
    },
    PreviewViewportPreset {
        id: "ipad-pro",
        label: "iPad Pro",
        category: "Tablet",
        detail: "1024 × 1366",
        width: 1024,
        height: 1366,
    },
    PreviewViewportPreset {
        id: "surface-pro-7",
        label: "Surface Pro 7",
        category: "Tablet",
        detail: "912 × 1368",
        width: 912,
        height: 1368,
    },
    PreviewViewportPreset {
        id: "surface-duo",
        label: "Surface Duo",
        category: "Phone",
        detail: "540 × 720",
        width: 540,
        height: 720,
    },
    PreviewViewportPreset {
        id: "galaxy-z-fold-5",
        label: "Galaxy Z Fold 5",
        category: "Phone",
        detail: "344 × 882",
        width: 344,
        height: 882,
    },
    PreviewViewportPreset {
        id: "asus-zenbook-fold",
        label: "Asus Zenbook Fold",
        category: "Tablet",
        detail: "853 × 1280",
        width: 853,
        height: 1280,
    },
    PreviewViewportPreset {
        id: "samsung-galaxy-a51-71",
        label: "Samsung Galaxy A51/71",
        category: "Phone",
        detail: "412 × 914",
        width: 412,
        height: 914,
    },
    PreviewViewportPreset {
        id: "nest-hub",
        label: "Nest Hub",
        category: "Tablet",
        detail: "1024 × 600",
        width: 1024,
        height: 600,
    },
    PreviewViewportPreset {
        id: "nest-hub-max",
        label: "Nest Hub Max",
        category: "Tablet",
        detail: "1280 × 800",
        width: 1280,
        height: 800,
    },
];

/// `resolvePreviewViewport`.
pub fn resolve_preview_viewport(
    input: &PreviewAutomationResizeInput<'_>,
) -> Result<PreviewViewportSetting, String> {
    if input.mode == "fill" {
        return Ok(PreviewViewportSetting::Fill);
    }
    if input.mode == "preset"
        && let Some(preset_id) = input.preset
    {
        let Some(preset) = PREVIEW_VIEWPORT_PRESETS
            .iter()
            .find(|candidate| candidate.id == preset_id)
        else {
            return Err(format!("Unknown preview viewport preset: {preset_id}"));
        };
        let landscape = input.orientation == Some("landscape");
        let portrait = input.orientation == Some("portrait");
        let native_portrait = preset.height >= preset.width;
        let should_swap = (landscape && native_portrait) || (portrait && !native_portrait);
        return Ok(PreviewViewportSetting::Preset {
            width: if should_swap {
                preset.height
            } else {
                preset.width
            },
            height: if should_swap {
                preset.width
            } else {
                preset.height
            },
            preset_id: preset.id,
        });
    }
    let (Some(width), Some(height)) = (input.width, input.height) else {
        return Err("Custom preview viewport requires width and height".to_owned());
    };
    Ok(PreviewViewportSetting::Freeform { width, height })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn input(mode: &str) -> PreviewAutomationResizeInput<'_> {
        PreviewAutomationResizeInput {
            mode,
            preset: None,
            width: None,
            height: None,
            orientation: None,
        }
    }

    #[test]
    fn presets_follow_the_contract_id_order_and_definitions() {
        let ids: Vec<&str> = PREVIEW_VIEWPORT_PRESETS
            .iter()
            .map(|preset| preset.id)
            .collect();
        assert_eq!(
            ids,
            vec![
                "iphone-se",
                "iphone-xr",
                "iphone-12-pro",
                "iphone-14-pro-max",
                "pixel-7",
                "samsung-galaxy-s8-plus",
                "samsung-galaxy-s20-ultra",
                "ipad-mini",
                "ipad-air",
                "ipad-pro",
                "surface-pro-7",
                "surface-duo",
                "galaxy-z-fold-5",
                "asus-zenbook-fold",
                "samsung-galaxy-a51-71",
                "nest-hub",
                "nest-hub-max",
            ]
        );
        for preset in &PREVIEW_VIEWPORT_PRESETS {
            let (_, definition) = PREVIEW_VIEWPORT_PRESET_DEFINITIONS
                .iter()
                .find(|(id, _)| *id == preset.id)
                .expect("definition");
            assert_eq!(preset.label, definition.label);
            assert_eq!(preset.category, definition.category);
            assert_eq!(preset.detail, definition.detail);
            assert_eq!(preset.width, definition.width);
            assert_eq!(preset.height, definition.height);
            assert_eq!(
                preset.detail,
                format!("{} × {}", preset.width, preset.height)
            );
        }
    }

    #[test]
    fn fill_mode_returns_fill() {
        let mut options = input("fill");
        options.preset = Some("iphone-se");
        options.width = Some(1);
        options.height = Some(2);
        options.orientation = Some("landscape");
        assert_eq!(
            resolve_preview_viewport(&options),
            Ok(PreviewViewportSetting::Fill)
        );
    }

    #[test]
    fn preset_mode_swaps_only_when_orientation_differs_from_native() {
        let resolve = |preset: &str, orientation: Option<&str>| {
            resolve_preview_viewport(&PreviewAutomationResizeInput {
                mode: "preset",
                preset: Some(preset),
                width: None,
                height: None,
                orientation,
            })
        };
        assert_eq!(
            resolve("iphone-se", None),
            Ok(PreviewViewportSetting::Preset {
                width: 375,
                height: 667,
                preset_id: "iphone-se"
            })
        );
        assert_eq!(
            resolve("iphone-se", Some("portrait")),
            Ok(PreviewViewportSetting::Preset {
                width: 375,
                height: 667,
                preset_id: "iphone-se"
            })
        );
        assert_eq!(
            resolve("iphone-se", Some("landscape")),
            Ok(PreviewViewportSetting::Preset {
                width: 667,
                height: 375,
                preset_id: "iphone-se"
            })
        );
        assert_eq!(
            resolve("nest-hub", Some("portrait")),
            Ok(PreviewViewportSetting::Preset {
                width: 600,
                height: 1024,
                preset_id: "nest-hub"
            })
        );
        assert_eq!(
            resolve("nest-hub", Some("landscape")),
            Ok(PreviewViewportSetting::Preset {
                width: 1024,
                height: 600,
                preset_id: "nest-hub"
            })
        );
    }

    #[test]
    fn unknown_preset_errors() {
        let options = PreviewAutomationResizeInput {
            mode: "preset",
            preset: Some("nope"),
            width: None,
            height: None,
            orientation: None,
        };
        assert_eq!(
            resolve_preview_viewport(&options),
            Err("Unknown preview viewport preset: nope".to_owned())
        );
    }

    #[test]
    fn preset_mode_without_preset_falls_through_to_custom_dimensions() {
        let options = input("preset");
        assert_eq!(
            resolve_preview_viewport(&options),
            Err("Custom preview viewport requires width and height".to_owned())
        );
        let partial = PreviewAutomationResizeInput {
            mode: "freeform",
            preset: None,
            width: Some(800),
            height: None,
            orientation: None,
        };
        assert_eq!(
            resolve_preview_viewport(&partial),
            Err("Custom preview viewport requires width and height".to_owned())
        );
    }

    #[test]
    fn freeform_mode_returns_custom_dimensions() {
        let options = PreviewAutomationResizeInput {
            mode: "freeform",
            preset: None,
            width: Some(800),
            height: Some(600),
            orientation: None,
        };
        assert_eq!(
            resolve_preview_viewport(&options),
            Ok(PreviewViewportSetting::Freeform {
                width: 800,
                height: 600
            })
        );
    }
}
