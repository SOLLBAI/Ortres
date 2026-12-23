#![allow(dead_code)]

//! Port of `apps/server/src/provider/Drivers/AntigravityUsage.ts`. The scan itself is
//! `usage_antigravity::antigravity_sources`, which the usage service already reads.

use std::collections::HashMap;
use std::sync::Arc;

use crate::usage_antigravity::{AntigravityInstance, antigravity_rate_model, antigravity_sources};
use crate::usage_opencode::ScanSource;

/// The `ProviderUsageInstance<AntigravitySettings>` fields a scan reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderUsageInstance {
    pub instance_id: String,
    pub environment: HashMap<String, String>,
}

/// `FileSystem.realPath`, answering the path itself when it cannot be resolved.
pub type RealPathFn = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// `AntigravityUsage`.
#[derive(Clone)]
pub struct AntigravityUsage {
    home_directory: String,
    state_dir: String,
    real_path: RealPathFn,
}

impl AntigravityUsage {
    /// `make`, which `layer` provides.
    pub fn make(home_directory: String, state_dir: String, real_path: RealPathFn) -> Self {
        Self {
            home_directory,
            state_dir,
            real_path,
        }
    }

    /// `scan`. `None` hands back to Node, as `antigravity_sources` documents.
    pub fn scan(
        &self,
        instances: &[ProviderUsageInstance],
        window_start_ms: i64,
    ) -> Option<Vec<ScanSource>> {
        let lookups: Vec<_> = instances
            .iter()
            .map(|instance| |name: &str| instance.environment.get(name).cloned())
            .collect();
        let instances: Vec<AntigravityInstance<'_>> = instances
            .iter()
            .zip(&lookups)
            .map(|(instance, environment)| AntigravityInstance {
                instance_id: &instance.instance_id,
                environment,
            })
            .collect();
        antigravity_sources(
            &instances,
            &self.home_directory,
            &self.state_dir,
            window_start_ms,
            self.real_path.as_ref(),
        )
    }
}

/// `ProviderUsageReader<AntigravitySettings, AntigravityUsage>`.
pub struct AntigravityUsageReader {
    pub kind: &'static str,
    pub provider: &'static str,
    pub rate_model: fn(&str) -> String,
    pub scan: fn(&AntigravityUsage, &[ProviderUsageInstance], i64) -> Option<Vec<ScanSource>>,
}

/// `antigravityUsageReader`.
pub const ANTIGRAVITY_USAGE_READER: AntigravityUsageReader = AntigravityUsageReader {
    kind: "scan",
    provider: "antigravity",
    rate_model: antigravity_rate_model,
    scan: AntigravityUsage::scan,
};

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::path::Path;

    use pretty_assertions::assert_eq;

    use super::*;

    fn text(path: &Path) -> String {
        path.to_str().unwrap().to_owned()
    }

    fn usage(root: &Path) -> AntigravityUsage {
        AntigravityUsage::make(
            text(&root.join("home")),
            text(&root.join("state")),
            Arc::new(|path| Some(path.to_owned())),
        )
    }

    fn instance(data_dir: Option<String>) -> ProviderUsageInstance {
        ProviderUsageInstance {
            instance_id: "antigravity".to_owned(),
            environment: data_dir
                .map(|value| ("ANTIGRAVITY_DATA_DIR".to_owned(), value))
                .into_iter()
                .collect(),
        }
    }

    fn profile_directory(root: &Path) -> String {
        let directories = crate::antigravity_auth_support::resolve_antigravity_instance_directories(
            &text(&root.join("state")),
            "antigravity",
        );
        let key = Path::new(&directories.profile).file_name().unwrap();
        let providers = root.join("state").join("providers");
        text(
            &providers
                .join("antigravity")
                .join(key)
                .join("antigravity-acp"),
        )
    }

    #[test]
    fn reads_the_default_directories_and_the_instance_profile() {
        let root = tempfile::tempdir().unwrap();
        for value in [None, Some(" , ".to_owned())] {
            let sources = usage(root.path()).scan(&[instance(value)], 0).unwrap();
            let home = root.path().join("home");
            let mut expected: Vec<String> = [
                "antigravity",
                "antigravity-cli",
                "antigravity-ide",
                "antigravity-backup",
            ]
            .iter()
            .map(|name| text(&home.join(".gemini").join(name)))
            .collect();
            expected.push(text(&home.join(".config").join("antigravity")));
            expected.push(profile_directory(root.path()));
            let directories: Vec<_> = sources.iter().map(|source| source.dir.clone()).collect();
            assert_eq!(directories, expected);
            for source in sources {
                assert_eq!(
                    (source.files, source.status, source.message),
                    (None, "ok", None)
                );
            }
        }
    }

    #[test]
    fn prefers_configured_directories_and_their_conversations() {
        let root = tempfile::tempdir().unwrap();
        let nested = root.path().join("first").join("conversations");
        std::fs::create_dir_all(&nested).unwrap();
        let second = root.path().join("second");
        std::fs::create_dir_all(&second).unwrap();
        let configured = format!(
            " {} ,,{},{}",
            text(&root.path().join("first")),
            text(&second),
            text(&second)
        );
        let sources = usage(root.path())
            .scan(&[instance(Some(configured))], 0)
            .unwrap();
        let found: Vec<_> = sources
            .into_iter()
            .map(|source| (source.dir, source.files, source.status))
            .collect();
        assert_eq!(
            found,
            [
                (text(&nested), Some(Vec::new()), "ok"),
                (text(&second), Some(Vec::new()), "ok"),
                (profile_directory(root.path()), None, "ok"),
            ]
        );
    }

    #[test]
    fn reports_history_it_cannot_read_as_partial() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join("broken.db"), "not a database, only some text").unwrap();
        let sources = usage(root.path())
            .scan(&[instance(Some(text(&data)))], 0)
            .unwrap();
        assert_eq!(sources[0].dir, text(&data));
        assert_eq!(sources[0].status, "partial");
        assert_eq!(
            sources[0].message.as_deref(),
            Some("Some Antigravity history could not be read.")
        );
        assert_eq!(sources[1].status, "ok");
    }

    #[test]
    fn describes_the_reader() {
        let reader = ANTIGRAVITY_USAGE_READER;
        assert_eq!((reader.kind, reader.provider), ("scan", "antigravity"));
        assert_eq!(
            (reader.rate_model)("gemini-3-pro"),
            antigravity_rate_model("gemini-3-pro")
        );
        let root = tempfile::tempdir().unwrap();
        assert_eq!((reader.scan)(&usage(root.path()), &[], 0), Some(Vec::new()));
    }
}
