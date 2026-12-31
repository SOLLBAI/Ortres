//! The data folder of this app's own server.

use std::path::{Component, Path, PathBuf};

/// Short, since worktrees live below it.
const DEFAULT: &str = ".ortres-native";
/// Where the Electron app and the command line keep the user's data.
const OTHERS: [&str; 2] = [".ortres", ".t3"];

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum HomeError {
    #[error("The data folder has to be a whole path, not {0}")]
    Relative(String),
    #[error("{0} belongs to the other Ortres app. Choose another data folder")]
    Taken(String),
    #[error("Could not find your home folder")]
    NoUserHome,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Home(PathBuf);

/// The real path of the part of `path` that exists, and the rest as it is.
fn resolved(path: &Path) -> PathBuf {
    for ancestor in path.ancestors() {
        if let Ok(real) = ancestor.canonicalize() {
            return match path.strip_prefix(ancestor) {
                Ok(rest) => real.join(rest),
                Err(_) => real,
            };
        }
    }
    path.to_owned()
}

fn is_inside(path: &Path, folder: &Path) -> bool {
    let same = |left: Component<'_>, right: Component<'_>| {
        if cfg!(any(windows, target_os = "macos")) {
            left.as_os_str().to_string_lossy().to_lowercase()
                == right.as_os_str().to_string_lossy().to_lowercase()
        } else {
            left == right
        }
    };
    let mut parts = path.components();
    folder
        .components()
        .all(|expected| parts.next().is_some_and(|part| same(part, expected)))
}

impl Home {
    /// Checks `chosen`, or takes the usual folder. Makes nothing.
    pub fn new(chosen: Option<&Path>, user_home: &Path) -> Result<Self, HomeError> {
        if !user_home.is_absolute() {
            return Err(HomeError::NoUserHome);
        }
        let folder = chosen.map_or_else(|| user_home.join(DEFAULT), Path::to_owned);
        let climbs = folder
            .components()
            .any(|part| matches!(part, Component::ParentDir));
        if !folder.is_absolute() || climbs {
            return Err(HomeError::Relative(folder.display().to_string()));
        }
        let real = resolved(&folder);
        for other in OTHERS {
            let other = user_home.join(other);
            if is_inside(&folder, &other) || is_inside(&real, &resolved(&other)) {
                return Err(HomeError::Taken(folder.display().to_string()));
            }
        }
        Ok(Self(folder))
    }

    /// As [`Self::new`], for the user of this process.
    pub fn of_user(chosen: Option<&Path>) -> Result<Self, HomeError> {
        Self::new(
            chosen,
            Path::new(&ortres_shared::host_process::home_directory()),
        )
    }

    pub fn folder(&self) -> &Path {
        &self.0
    }

    pub fn user_data(&self) -> PathBuf {
        self.0.join("userdata")
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn stays_out_of_the_folders_of_the_other_app() {
        let user = std::env::temp_dir().join("ortres-native-no-such-user");
        let home = |path: &str| Home::new(Some(&user.join(path)), &user);
        assert_eq!(
            Home::new(None, &user).unwrap().folder(),
            user.join(".ortres-native")
        );
        assert!(home("elsewhere").is_ok());
        for taken in [".ortres", ".t3", ".ortres/userdata", ".t3/a/b"] {
            assert!(matches!(home(taken), Err(HomeError::Taken(_))), "{taken}");
        }
        assert_eq!(
            home(".ORTRES").is_ok(),
            cfg!(not(any(windows, target_os = "macos")))
        );
        for odd in ["../x", "a/../.ortres"] {
            assert!(matches!(home(odd), Err(HomeError::Relative(_))), "{odd}");
        }
        assert!(Home::new(Some(Path::new("here")), &user).is_err());
    }
}
