//! `openCodeUsageReader` of `usage.ts`; the walk itself is `opencode_usage_walk`.
// Nothing calls the driver until the provider registry is built over the Rust drivers.
#![allow(dead_code)]

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use crate::opencode_usage_db::OpenCodeRowCache;
use crate::opencode_usage_walk::{OpenCodeUsageFile, read_opencode_usage};

#[derive(Debug, PartialEq)]
pub struct OpenCodeUsageSource {
    pub dir: String,
    pub files: Option<Vec<OpenCodeUsageFile>>,
    pub status: &'static str,
    pub message: Option<&'static str>,
}

#[derive(Debug, Default)]
pub struct OpenCodeUsageReader {
    /// Held through a scan: concurrent ones would each read every uncached row.
    cache: Mutex<OpenCodeRowCache>,
}

impl OpenCodeUsageReader {
    pub fn kind(&self) -> &'static str {
        "scan"
    }

    pub fn provider(&self) -> &'static str {
        "opencode"
    }

    pub fn scan(
        &self,
        environments: &[HashMap<String, String>],
        window_start_ms: f64,
        retention_cutoff_ms: f64,
        home: &str,
    ) -> Vec<OpenCodeUsageSource> {
        let mut seen = HashSet::new();
        let roots: Vec<PathBuf> = environments
            .iter()
            .flat_map(|environment| data_dirs(environment, home))
            .filter(|root| seen.insert(root.clone()))
            .collect();
        let mut cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        roots
            .into_iter()
            .map(|root| {
                let result =
                    read_opencode_usage(&root, window_start_ms, retention_cutoff_ms, &mut cache);
                OpenCodeUsageSource {
                    dir: root.to_string_lossy().into_owned(),
                    files: (!result.missing || result.error).then_some(result.files),
                    status: if result.error { "partial" } else { "ok" },
                    message: result
                        .error
                        .then_some("Some OpenCode history could not be read."),
                }
            })
            .collect()
    }
}

/// `resolveOpenCodeDataDirs`.
fn data_dirs(environment: &HashMap<String, String>, home: &str) -> Vec<PathBuf> {
    let listed: Vec<&str> = environment
        .get("OPENCODE_DATA_DIR")
        .map(|value| {
            value
                .split(',')
                .map(str::trim)
                .filter(|part| !part.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let roots: Vec<PathBuf> = if listed.is_empty() {
        let data_home = environment.get("XDG_DATA_HOME").map(|value| value.trim());
        let base = match data_home {
            Some(data_home) if Path::new(data_home).is_absolute() => PathBuf::from(data_home),
            _ => Path::new(home).join(".local").join("share"),
        };
        vec![base.join("opencode")]
    } else {
        listed
            .into_iter()
            .map(|root| PathBuf::from(ortres_paths::expand_home_path(root, home)))
            .collect()
    };
    roots
        .into_iter()
        .map(|root| {
            let resolved = std::path::absolute(&root).unwrap_or(root);
            match std::fs::canonicalize(&resolved) {
                Ok(real) => without_verbatim_prefix(real),
                Err(_) => resolved,
            }
        })
        .collect()
}

/// Windows canonicalizes to `\\?\C:\...`, which Node's `realPath` does not.
fn without_verbatim_prefix(path: PathBuf) -> PathBuf {
    match path.to_str().and_then(|text| text.strip_prefix(r"\\?\")) {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
        _ => path,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    // usage.test.ts:721
    #[test]
    fn scans_canonical_instance_roots_once_including_xdg_and_home_defaults() {
        let temp = tempfile::tempdir().expect("temp");
        let home = without_verbatim_prefix(temp.path().canonicalize().expect("home"));
        let default_root = home.join(".local").join("share").join("opencode");
        let instance_root = home.join("instance");
        let data_home = home.join("xdg");
        let xdg_root = data_home.join("opencode");
        for root in [&default_root, &instance_root, &xdg_root] {
            std::fs::create_dir_all(root).expect("root");
        }
        // Creating a link needs a privilege on Windows.
        #[cfg(unix)]
        let alias = {
            let alias = home.join("default-alias");
            std::os::unix::fs::symlink(&default_root, &alias).expect("alias");
            alias
        };
        #[cfg(not(unix))]
        let alias = default_root.clone();
        let text = |path: &Path| path.to_str().expect("utf-8").to_owned();
        let listed = format!(
            " {}, {}, {}, , ",
            text(&instance_root),
            text(&alias),
            text(&default_root)
        );
        let environments = [
            HashMap::new(),
            HashMap::from([("OPENCODE_DATA_DIR".to_owned(), listed)]),
            HashMap::from([("XDG_DATA_HOME".to_owned(), text(&data_home))]),
        ];
        let sources = OpenCodeUsageReader::default().scan(&environments, 0.0, 0.0, &text(&home));
        let mut dirs: Vec<_> = sources.into_iter().map(|source| source.dir).collect();
        dirs.sort();
        let mut expected = [&default_root, &instance_root, &xdg_root].map(|root| text(root));
        expected.sort();
        assert_eq!(dirs, expected);
    }
}
