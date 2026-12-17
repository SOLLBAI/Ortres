use crate::js_text::js_trim;

pub const PRODUCT_NAME: &str = "Ortres";

/// `formatProductDisplayName(stageLabel, baseName)`; pass `PRODUCT_NAME` for the default.
pub fn format_product_display_name(stage_label: &str, base_name: &str) -> String {
    let trimmed = js_trim(stage_label);
    let stage = trimmed.to_lowercase();
    match stage.as_str() {
        "" | "stable" | "latest" => base_name.to_owned(),
        "nightly" | "preview" | "beta" => format!("{base_name} (Beta)"),
        _ => format!("{base_name} ({trimmed})"),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn formats_the_product_display_name() {
        assert_eq!(format_product_display_name("", PRODUCT_NAME), "Ortres");
        assert_eq!(
            format_product_display_name("stable", PRODUCT_NAME),
            "Ortres"
        );
        assert_eq!(
            format_product_display_name(" Latest ", PRODUCT_NAME),
            "Ortres"
        );
        assert_eq!(
            format_product_display_name("nightly", PRODUCT_NAME),
            "Ortres (Beta)"
        );
        assert_eq!(
            format_product_display_name("PREVIEW", PRODUCT_NAME),
            "Ortres (Beta)"
        );
        assert_eq!(
            format_product_display_name("beta", "T3 Code"),
            "T3 Code (Beta)"
        );
        assert_eq!(
            format_product_display_name(" dev ", PRODUCT_NAME),
            "Ortres (dev)"
        );
        assert_eq!(format_product_display_name("Alpha", "X"), "X (Alpha)");
    }
}
