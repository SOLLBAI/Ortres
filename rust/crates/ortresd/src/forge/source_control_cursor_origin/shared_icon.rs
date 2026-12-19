#![allow(dead_code)]

//! Cursor source-control icon, ported from
//! `packages/source-control-cursor-origin/src/shared/icon.ts`.

/// `SourceControlIcon` from `packages/source-control-core/src/shared/definition.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceControlIcon {
    pub view_box: &'static str,
    pub paths: &'static [SourceControlIconPath],
}

/// `SourceControlIconPath` from `packages/source-control-core/src/shared/definition.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceControlIconPath {
    pub d: &'static str,
    pub fill: Option<&'static str>,
}

/// `icon`.
#[allow(non_upper_case_globals)]
pub const icon: SourceControlIcon = SourceControlIcon {
    view_box: "0 0 466.73 532.09",
    paths: &[SourceControlIconPath {
        d: "M457.43,125.94L244.42,2.96c-6.84-3.95-15.28-3.95-22.12,0L9.3,125.94c-5.75,3.32-9.3,9.46-9.3,16.11v247.99c0,6.65,3.55,12.79,9.3,16.11l213.01,122.98c6.84,3.95,15.28,3.95,22.12,0l213.01-122.98c5.75-3.32,9.3-9.46,9.3-16.11v-247.99c0-6.65-3.55-12.79-9.3-16.11h-.01ZM444.05,151.99l-205.63,356.16c-1.39,2.4-5.06,1.42-5.06-1.36v-233.21c0-4.66-2.49-8.97-6.53-11.31L24.87,145.67c-2.4-1.39-1.42-5.06,1.36-5.06h411.26c5.84,0,9.49,6.33,6.57,11.39h-.01Z",
        fill: Some("currentColor"),
    }],
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_icon_is_drawn_in_the_text_colour() {
        assert_eq!(icon.view_box, "0 0 466.73 532.09");
        assert_eq!(icon.paths.len(), 1);
        assert_eq!(icon.paths[0].fill, Some("currentColor"));
        assert!(icon.paths[0].d.starts_with("M457.43,125.94L244.42,2.96"));
        assert!(icon.paths[0].d.ends_with("h-.01Z"));
    }
}
