#![allow(dead_code)]

//! Forgejo source-control icon, ported from
//! `packages/source-control-forgejo/src/shared/icon.ts`.

use std::sync::LazyLock;

use serde_json::{Value, json};

pub static ICON: LazyLock<Value> = LazyLock::new(|| {
    json!({
        "viewBox": "-6 -6 212 212",
        "paths": [
            { "d": "M58 168 v-98 a50 50 0 0 1 50-50 h20", "stroke": "#ff6600", "strokeWidth": 25 },
            { "d": "M58 168 v-30 a50 50 0 0 1 50-50 h20", "stroke": "#d40000", "strokeWidth": 25 },
            { "d": "M124 20 a18 18 0 1 0 36 0 a18 18 0 1 0 -36 0z", "stroke": "#ff6600", "strokeWidth": 15 },
            { "d": "M124 88 a18 18 0 1 0 36 0 a18 18 0 1 0 -36 0z", "stroke": "#d40000", "strokeWidth": 15 },
            { "d": "M40 180 a18 18 0 1 0 36 0 a18 18 0 1 0 -36 0z", "stroke": "#d40000", "strokeWidth": 15 },
        ],
    })
});

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn icon_matches_the_forgejo_artwork() {
        assert_eq!(
            *ICON,
            json!({
                "viewBox": "-6 -6 212 212",
                "paths": [
                    { "d": "M58 168 v-98 a50 50 0 0 1 50-50 h20", "stroke": "#ff6600", "strokeWidth": 25 },
                    { "d": "M58 168 v-30 a50 50 0 0 1 50-50 h20", "stroke": "#d40000", "strokeWidth": 25 },
                    { "d": "M124 20 a18 18 0 1 0 36 0 a18 18 0 1 0 -36 0z", "stroke": "#ff6600", "strokeWidth": 15 },
                    { "d": "M124 88 a18 18 0 1 0 36 0 a18 18 0 1 0 -36 0z", "stroke": "#d40000", "strokeWidth": 15 },
                    { "d": "M40 180 a18 18 0 1 0 36 0 a18 18 0 1 0 -36 0z", "stroke": "#d40000", "strokeWidth": 15 },
                ],
            })
        );
        assert_eq!(ICON["viewBox"], json!("-6 -6 212 212"));
        assert_eq!(ICON["paths"].as_array().map(Vec::len), Some(5));
        assert_eq!(ICON["paths"][0]["stroke"], json!("#ff6600"));
        assert_eq!(ICON["paths"][0]["strokeWidth"], json!(25));
        assert_eq!(ICON["paths"][2]["stroke"], json!("#ff6600"));
        assert_eq!(ICON["paths"][2]["strokeWidth"], json!(15));
        assert_eq!(ICON["paths"][1]["stroke"], json!("#d40000"));
        assert_eq!(ICON["paths"][3]["strokeWidth"], json!(15));
        assert_eq!(ICON["paths"][4]["stroke"], json!("#d40000"));
    }
}
