#![allow(dead_code)]
//! Port of `apps/server/src/device/DeviceActions.ts` lines 1–315.

use std::collections::BTreeMap;

use serde_json::Value;

/// `decodeAxStatus = Schema.decodeUnknownEffect(Schema.fromJsonString(Schema.Record(Schema.String, Schema.String)))`
pub fn decode_ax_status(input: &str) -> Result<BTreeMap<String, String>, serde_json::Error> {
    serde_json::from_str::<BTreeMap<String, String>>(input)
}

/// `encodePushPayload = Schema.encodeUnknownEffect(Schema.fromJsonString(Schema.Record(Schema.String, Schema.Unknown)))`
pub fn encode_push_payload(payload: &Value) -> Result<String, serde_json::Error> {
    let _: BTreeMap<String, Value> = serde_json::from_value(payload.clone())?;
    serde_json::to_string(payload)
}

pub const IOS_ACTIONS: &[&str] = &[
    "setAppearance",
    "setTextSize",
    "setToggle",
    "setLiquidGlass",
    "setColorFilter",
    "setLocation",
    "clearLocation",
    "setPermission",
    "openUrl",
    "launchApp",
    "terminateApp",
    "sendPush",
];

pub const ANDROID_ACTIONS: &[&str] = &[
    "setAppearance",
    "setTextSize",
    "setToggle",
    "setOrientation",
    "setLocation",
    "clearLocation",
    "setPermission",
    "openUrl",
    "launchApp",
    "terminateApp",
];

pub const IOS_TOGGLES: &[&str] = &[
    "reduceMotion",
    "increaseContrast",
    "reduceTransparency",
    "showBorders",
    "voiceOver",
];

pub const ANDROID_TOGGLES: &[&str] = &["reduceMotion", "networkEnabled"];

pub fn supports_action(platform: &str, input: &Value) -> bool {
    let actions = if platform == "ios" {
        IOS_ACTIONS
    } else {
        ANDROID_ACTIONS
    };
    let action_type = input.get("type").and_then(Value::as_str).unwrap_or("");
    if !actions.contains(&action_type) {
        return false;
    }
    if action_type == "setToggle" {
        let setting = input.get("setting").and_then(Value::as_str).unwrap_or("");
        return (if platform == "ios" {
            IOS_TOGGLES
        } else {
            ANDROID_TOGGLES
        })
        .contains(&setting);
    }
    true
}

pub const IOS_TEXT_SIZES: &[(&str, &str)] = &[
    ("small", "small"),
    ("default", "large"),
    ("large", "extra-extra-large"),
    ("extra-large", "accessibility-large"),
];

pub const ANDROID_TEXT_SIZES: &[(&str, &str)] = &[
    ("small", "0.85"),
    ("default", "1.0"),
    ("large", "1.15"),
    ("extra-large", "1.3"),
];

pub fn text_size_from_ios(category: &str) -> &'static str {
    let entry = IOS_TEXT_SIZES.iter().find(|(_, value)| *value == category);
    if let Some((size, _)) = entry {
        return size;
    }
    if category.starts_with("accessibility") {
        return "extra-large";
    }
    if category == "extra-small" || category == "small" || category == "medium" {
        return "small";
    }
    if category.contains("extra") {
        "large"
    } else {
        "default"
    }
}

pub fn text_size_from_android(scale: f64) -> &'static str {
    if scale <= 0.9 {
        return "small";
    }
    if scale >= 1.25 {
        return "extra-large";
    }
    if scale >= 1.1 {
        return "large";
    }
    "default"
}

pub const IOS_TOGGLE_OPTIONS: &[(&str, &str)] = &[
    ("reduceMotion", "reduce-motion"),
    ("increaseContrast", "increase-contrast"),
    ("reduceTransparency", "reduce-transparency"),
    ("showBorders", "show-borders"),
    ("voiceOver", "voiceover"),
];

pub const IOS_TCC_SERVICES: &[(&str, &str)] = &[
    ("camera", "camera"),
    ("microphone", "microphone"),
    ("photos", "photos"),
    ("contacts", "contacts"),
    ("calendar", "calendar"),
    ("reminders", "reminders"),
    ("motion", "motion"),
    ("media-library", "media-library"),
    ("faceid", "faceid"),
];

pub const ANDROID_PERMISSIONS: &[(&str, &[&str])] = &[
    ("camera", &["android.permission.CAMERA"]),
    ("microphone", &["android.permission.RECORD_AUDIO"]),
    (
        "photos",
        &[
            "android.permission.READ_MEDIA_IMAGES",
            "android.permission.READ_EXTERNAL_STORAGE",
        ],
    ),
    (
        "contacts",
        &[
            "android.permission.READ_CONTACTS",
            "android.permission.WRITE_CONTACTS",
        ],
    ),
    (
        "calendar",
        &[
            "android.permission.READ_CALENDAR",
            "android.permission.WRITE_CALENDAR",
        ],
    ),
    (
        "location",
        &[
            "android.permission.ACCESS_FINE_LOCATION",
            "android.permission.ACCESS_COARSE_LOCATION",
        ],
    ),
    ("notifications", &["android.permission.POST_NOTIFICATIONS"]),
    ("motion", &["android.permission.ACTIVITY_RECOGNITION"]),
];

pub const ANDROID_GRAVITY: &[(&str, &str)] = &[
    ("portrait", "0:9.81:0"),
    ("landscape_left", "9.81:0:0"),
    ("portrait_upside_down", "0:-9.81:0"),
    ("landscape_right", "-9.81:0:0"),
];

pub const ANDROID_ROTATION: &[(&str, &str)] = &[
    ("portrait", "0"),
    ("landscape_left", "1"),
    ("portrait_upside_down", "2"),
    ("landscape_right", "3"),
];

pub const ANDROID_LANDSCAPE_NATIVE_ROTATION: &[(&str, &str)] = &[
    ("portrait", "landscape_right"),
    ("landscape_left", "portrait"),
    ("portrait_upside_down", "landscape_left"),
    ("landscape_right", "portrait_upside_down"),
];

pub fn is_landscape_native(wm_size: Option<&str>) -> bool {
    let Some(wm_size) = wm_size.filter(|value| !value.is_empty()) else {
        return false;
    };
    let size = {
        let bytes = wm_size.as_bytes();
        let mut matches: Vec<(f64, f64)> = Vec::new();
        let mut index = 0usize;
        while index < bytes.len() {
            if bytes[index..].starts_with(b"size: ") {
                let mut cursor = index + "size: ".len();
                let width_start = cursor;
                while cursor < bytes.len() && bytes[cursor].is_ascii_digit() {
                    cursor += 1;
                }
                if cursor > width_start && bytes.get(cursor) == Some(&b'x') {
                    let width_text = &wm_size[width_start..cursor];
                    cursor += 1;
                    let height_start = cursor;
                    while cursor < bytes.len() && bytes[cursor].is_ascii_digit() {
                        cursor += 1;
                    }
                    if cursor > height_start {
                        let height_text = &wm_size[height_start..cursor];
                        if let (Ok(width), Ok(height)) =
                            (width_text.parse::<f64>(), height_text.parse::<f64>())
                        {
                            matches.push((width, height));
                            index = cursor;
                            continue;
                        }
                    }
                }
            }
            index += 1;
        }
        matches.last().copied()
    };
    size.is_some_and(|(width, height)| width > height)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    #[test]
    fn decode_ax_status_parses_string_records_and_rejects_other_shapes() {
        let parsed = decode_ax_status(r#"{"reduce-motion":"on","show-borders":"off"}"#)
            .expect("decode record");
        assert_eq!(parsed.get("reduce-motion").map(String::as_str), Some("on"));
        assert_eq!(parsed.get("show-borders").map(String::as_str), Some("off"));
        assert!(decode_ax_status("not json").is_err());
        assert!(decode_ax_status(r#"{"voiceover":true}"#).is_err());
        assert!(decode_ax_status("[1]").is_err());
    }

    #[test]
    fn encode_push_payload_serializes_records_and_rejects_non_objects() {
        let encoded =
            encode_push_payload(&json!({"aps": {"alert": "on"}})).expect("encode payload");
        assert_eq!(encoded, r#"{"aps":{"alert":"on"}}"#);
        assert!(encode_push_payload(&json!(["aps"])).is_err());
        assert!(encode_push_payload(&json!("aps")).is_err());
    }

    #[test]
    fn supports_action_checks_platform_action_and_toggle_setting() {
        assert!(supports_action("ios", &json!({"type": "setAppearance"})));
        assert!(!supports_action("android", &json!({"type": "sendPush"})));
        assert!(!supports_action("ios", &json!({"type": "setOrientation"})));
        assert!(supports_action(
            "android",
            &json!({"type": "setOrientation"})
        ));
        assert!(supports_action(
            "ios",
            &json!({"type": "setToggle", "setting": "increaseContrast"})
        ));
        assert!(supports_action(
            "ios",
            &json!({"type": "setToggle", "setting": "voiceOver"})
        ));
        assert!(supports_action(
            "android",
            &json!({"type": "setToggle", "setting": "networkEnabled"})
        ));
        assert!(supports_action(
            "android",
            &json!({"type": "setToggle", "setting": "reduceMotion"})
        ));
        assert!(!supports_action(
            "ios",
            &json!({"type": "setToggle", "setting": "networkEnabled"})
        ));
        assert!(!supports_action(
            "android",
            &json!({"type": "setToggle", "setting": "voiceOver"})
        ));
        assert!(!supports_action("ios", &json!({"type": "unknown"})));
        assert!(!supports_action("ios", &json!({})));
    }

    #[test]
    fn text_sizes_cover_ios_and_android_branches() {
        assert_eq!(
            IOS_TEXT_SIZES,
            &[
                ("small", "small"),
                ("default", "large"),
                ("large", "extra-extra-large"),
                ("extra-large", "accessibility-large"),
            ]
        );
        assert_eq!(
            ANDROID_TEXT_SIZES,
            &[
                ("small", "0.85"),
                ("default", "1.0"),
                ("large", "1.15"),
                ("extra-large", "1.3"),
            ]
        );
        assert_eq!(text_size_from_ios("small"), "small");
        assert_eq!(text_size_from_ios("large"), "default");
        assert_eq!(text_size_from_ios("extra-extra-large"), "large");
        assert_eq!(text_size_from_ios("accessibility-large"), "extra-large");
        assert_eq!(text_size_from_ios("accessibility"), "extra-large");
        assert_eq!(text_size_from_ios("extra-small"), "small");
        assert_eq!(text_size_from_ios("medium"), "small");
        assert_eq!(text_size_from_ios("extra-large"), "large");
        assert_eq!(text_size_from_ios("default"), "default");

        assert_eq!(text_size_from_android(0.9), "small");
        assert_eq!(text_size_from_android(0.85), "small");
        assert_eq!(text_size_from_android(1.0), "default");
        assert_eq!(text_size_from_android(1.1), "large");
        assert_eq!(text_size_from_android(1.15), "large");
        assert_eq!(text_size_from_android(1.25), "extra-large");
        assert_eq!(text_size_from_android(1.3), "extra-large");
    }

    #[test]
    fn action_toggle_permission_and_orientation_tables_match_the_ts_constants() {
        assert_eq!(
            IOS_ACTIONS,
            &[
                "setAppearance",
                "setTextSize",
                "setToggle",
                "setLiquidGlass",
                "setColorFilter",
                "setLocation",
                "clearLocation",
                "setPermission",
                "openUrl",
                "launchApp",
                "terminateApp",
                "sendPush",
            ]
        );
        assert_eq!(
            ANDROID_ACTIONS,
            &[
                "setAppearance",
                "setTextSize",
                "setToggle",
                "setOrientation",
                "setLocation",
                "clearLocation",
                "setPermission",
                "openUrl",
                "launchApp",
                "terminateApp",
            ]
        );
        assert_eq!(
            IOS_TOGGLES,
            &[
                "reduceMotion",
                "increaseContrast",
                "reduceTransparency",
                "showBorders",
                "voiceOver",
            ]
        );
        assert_eq!(ANDROID_TOGGLES, &["reduceMotion", "networkEnabled"]);
        assert_eq!(
            IOS_TOGGLE_OPTIONS,
            &[
                ("reduceMotion", "reduce-motion"),
                ("increaseContrast", "increase-contrast"),
                ("reduceTransparency", "reduce-transparency"),
                ("showBorders", "show-borders"),
                ("voiceOver", "voiceover"),
            ]
        );
        assert_eq!(
            IOS_TCC_SERVICES,
            &[
                ("camera", "camera"),
                ("microphone", "microphone"),
                ("photos", "photos"),
                ("contacts", "contacts"),
                ("calendar", "calendar"),
                ("reminders", "reminders"),
                ("motion", "motion"),
                ("media-library", "media-library"),
                ("faceid", "faceid"),
            ]
        );
        assert_eq!(
            ANDROID_PERMISSIONS,
            &[
                ("camera", &["android.permission.CAMERA"][..]),
                ("microphone", &["android.permission.RECORD_AUDIO"][..]),
                (
                    "photos",
                    &[
                        "android.permission.READ_MEDIA_IMAGES",
                        "android.permission.READ_EXTERNAL_STORAGE",
                    ][..],
                ),
                (
                    "contacts",
                    &[
                        "android.permission.READ_CONTACTS",
                        "android.permission.WRITE_CONTACTS",
                    ][..],
                ),
                (
                    "calendar",
                    &[
                        "android.permission.READ_CALENDAR",
                        "android.permission.WRITE_CALENDAR",
                    ][..],
                ),
                (
                    "location",
                    &[
                        "android.permission.ACCESS_FINE_LOCATION",
                        "android.permission.ACCESS_COARSE_LOCATION",
                    ][..],
                ),
                (
                    "notifications",
                    &["android.permission.POST_NOTIFICATIONS"][..],
                ),
                ("motion", &["android.permission.ACTIVITY_RECOGNITION"][..]),
            ]
        );
        assert_eq!(
            ANDROID_GRAVITY,
            &[
                ("portrait", "0:9.81:0"),
                ("landscape_left", "9.81:0:0"),
                ("portrait_upside_down", "0:-9.81:0"),
                ("landscape_right", "-9.81:0:0"),
            ]
        );
        assert_eq!(
            ANDROID_ROTATION,
            &[
                ("portrait", "0"),
                ("landscape_left", "1"),
                ("portrait_upside_down", "2"),
                ("landscape_right", "3"),
            ]
        );
        assert_eq!(
            ANDROID_LANDSCAPE_NATIVE_ROTATION,
            &[
                ("portrait", "landscape_right"),
                ("landscape_left", "portrait"),
                ("portrait_upside_down", "landscape_left"),
                ("landscape_right", "portrait_upside_down"),
            ]
        );
    }

    #[test]
    fn landscape_native_uses_the_last_size_match() {
        assert!(!is_landscape_native(None));
        assert!(!is_landscape_native(Some("")));
        assert!(is_landscape_native(Some("Physical size: 2560x1600")));
        assert!(!is_landscape_native(Some("Physical size: 1600x2560")));
        assert!(is_landscape_native(Some(
            "Physical size: 1080x1920\nOverride size: 1920x1080"
        )));
        assert!(!is_landscape_native(Some("size: 2560")));
    }
}
