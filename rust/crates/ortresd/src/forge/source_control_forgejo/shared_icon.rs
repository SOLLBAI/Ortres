#![allow(dead_code, non_upper_case_globals)]

//! Port of `packages/source-control-forgejo/src/shared/icon.ts`.

use std::sync::LazyLock;

use serde_json::{Value, json};

/// `icon`: `SourceControlIcon` from `source-control-core/shared/definition` (not generated yet,
/// represented as its JSON shape).
pub static icon: LazyLock<Value> = LazyLock::new(|| {
    json!({
        "viewBox": "-6 -6 212 212",
        "paths": [
            {"d": "M58 168 v-98 a50 50 0 0 1 50-50 h20", "stroke": "#ff6600", "strokeWidth": 25},
            {"d": "M58 168 v-30 a50 50 0 0 1 50-50 h20", "stroke": "#d40000", "strokeWidth": 25},
            {"d": "M124 20 a18 18 0 1 0 36 0 a18 18 0 1 0 -36 0z", "stroke": "#ff6600", "strokeWidth": 15},
            {"d": "M124 88 a18 18 0 1 0 36 0 a18 18 0 1 0 -36 0z", "stroke": "#d40000", "strokeWidth": 15},
            {"d": "M40 180 a18 18 0 1 0 36 0 a18 18 0 1 0 -36 0z", "stroke": "#d40000", "strokeWidth": 15},
        ],
    })
});

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn icon_matches_the_ts_shape_and_artwork() {
        assert_eq!(icon["viewBox"], "-6 -6 212 212");
        let paths = icon["paths"].as_array().expect("paths array");
        assert_eq!(paths.len(), 5);
        assert_eq!(
            paths[0],
            json!({"d": "M58 168 v-98 a50 50 0 0 1 50-50 h20", "stroke": "#ff6600", "strokeWidth": 25})
        );
        assert_eq!(
            paths[1],
            json!({"d": "M58 168 v-30 a50 50 0 0 1 50-50 h20", "stroke": "#d40000", "strokeWidth": 25})
        );
        assert_eq!(
            paths[2],
            json!({"d": "M124 20 a18 18 0 1 0 36 0 a18 18 0 1 0 -36 0z", "stroke": "#ff6600", "strokeWidth": 15})
        );
        assert_eq!(
            paths[3],
            json!({"d": "M124 88 a18 18 0 1 0 36 0 a18 18 0 1 0 -36 0z", "stroke": "#d40000", "strokeWidth": 15})
        );
        assert_eq!(
            paths[4],
            json!({"d": "M40 180 a18 18 0 1 0 36 0 a18 18 0 1 0 -36 0z", "stroke": "#d40000", "strokeWidth": 15})
        );
    }
}
