#![allow(dead_code)]

//! GitCafe's source-control icon, ported from
//! `packages/source-control-gitcafe/src/shared/icon.ts`.

/// Minimal local projection of `SourceControlIcon` from
/// `@ortres/source-control-core/shared/definition` for the fields `icon.ts` uses.
/// The shared definition has not been ported or generated into `ortres-types` yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceControlIcon {
    pub view_box: &'static str,
    pub paths: &'static [SourceControlIconPath],
}

/// Minimal local projection of `SourceControlIconPath` from
/// `@ortres/source-control-core/shared/definition` for the fields `icon.ts` uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceControlIconPath {
    pub d: &'static str,
    pub fill: Option<&'static str>,
}

#[allow(non_upper_case_globals)]
pub static icon: SourceControlIcon = SourceControlIcon {
    view_box: "0 0 64 64",
    paths: &[SourceControlIconPath {
        d: "M4.8 4.8h54.4v54.4H4.8z",
        fill: Some("#a78bfa"),
    }],
};

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn gitcafe_icon_matches_the_typescript_mark() {
        assert_eq!(icon.view_box, "0 0 64 64");
        assert_eq!(icon.paths.len(), 1);
        assert_eq!(icon.paths[0].d, "M4.8 4.8h54.4v54.4H4.8z");
        assert_eq!(icon.paths[0].fill, Some("#a78bfa"));
    }
}
