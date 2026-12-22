#![allow(dead_code)]
//! Port of `apps/server/src/provider/managedRelease.ts`.

use std::cmp::Ordering;

use ortres_shared::semver::{compare_semver_versions, parse_semver};

/// Stands in for the `{ readonly version: string }` constraint on `selectManagedRelease`'s `Release`.
pub trait VersionedRelease {
    fn version(&self) -> &str;
}

/// `isNewer`: a non-semver installed version counts any other release as an update.
fn is_newer(candidate: &str, current: &str) -> bool {
    if parse_semver(candidate).is_some() && parse_semver(current).is_some() {
        compare_semver_versions(candidate, current) == Ordering::Greater
    } else {
        candidate != current
    }
}

/// `selectManagedRelease`: a fresh install (`installed` is `None`) gets `pinned`; an existing one
/// moves to the newest of `pinned` and `upstream` above it. `None` means nothing newer is known.
pub fn select_managed_release<'a, Release: VersionedRelease>(
    installed_version: Option<&str>,
    pinned: Option<&'a Release>,
    upstream: Option<&'a Release>,
) -> Option<&'a Release> {
    let Some(installed_version) = installed_version else {
        return pinned;
    };
    let mut selected: Option<&'a Release> = None;
    for candidate in [pinned, upstream].into_iter().flatten() {
        let current = selected.map_or(installed_version, |release| release.version());
        if is_newer(candidate.version(), current) {
            selected = Some(candidate);
        }
    }
    selected
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    struct Release {
        version: String,
    }

    impl VersionedRelease for Release {
        fn version(&self) -> &str {
            &self.version
        }
    }

    fn release(version: &str) -> Release {
        Release {
            version: version.to_string(),
        }
    }

    #[test]
    fn a_fresh_install_gets_the_pinned_release() {
        let pinned = release("1.2.0");
        let upstream = release("9.9.9");
        assert_eq!(
            select_managed_release(None, Some(&pinned), Some(&upstream)).map(|r| r.version()),
            Some("1.2.0")
        );
    }

    #[test]
    fn an_existing_install_moves_to_the_newest_release_above_it() {
        let pinned = release("1.2.0");
        let upstream = release("1.3.0");
        assert_eq!(
            select_managed_release(Some("1.1.0"), Some(&pinned), Some(&upstream))
                .map(|r| r.version()),
            Some("1.3.0")
        );
        assert_eq!(
            select_managed_release(Some("1.2.5"), Some(&pinned), Some(&upstream))
                .map(|r| r.version()),
            Some("1.3.0")
        );
    }

    #[test]
    fn nothing_newer_selects_nothing_so_the_runtime_is_not_downgraded() {
        let pinned = release("1.2.0");
        assert!(select_managed_release(Some("2.0.0"), Some(&pinned), None).is_none());
    }

    #[test]
    fn a_non_semver_installed_version_counts_any_other_release_as_newer() {
        let pinned = release("1.2.0");
        assert_eq!(
            select_managed_release(Some("dev-build"), Some(&pinned), None).map(|r| r.version()),
            Some("1.2.0")
        );
        assert!(select_managed_release(Some("1.2.0"), Some(&pinned), None).is_none());
    }
}
