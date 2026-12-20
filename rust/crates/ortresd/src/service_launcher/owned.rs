#![allow(dead_code)]
//! Launcher options and the `main` entry point boundary, ported from
//! `apps/server/src/serviceLauncher.ts` lines 1537–1670 (X483).
//!
//! `Launcher` and `main` depend on child-process IPC (`send`/`message` over the
//! Node `child_process` channel) and signal/timer plumbing that has not been
//! designed in Rust yet; this file holds the declarations that do not.

/// `LauncherOptions`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LauncherOptions {
    pub base_dir: Option<String>,
    pub log_file: Option<String>,
    pub service_unit: Option<String>,
}

/// `baseDir` validation from `main`: `ORTRES_HOME` is required.
pub fn required_base_dir(
    options: &LauncherOptions,
    environment: &dyn Fn(&str) -> Option<String>,
) -> Result<String, String> {
    let base_dir = options
        .base_dir
        .clone()
        .or_else(|| environment("ORTRES_HOME"));
    match base_dir {
        Some(base_dir) if !base_dir.trim().is_empty() => Ok(base_dir),
        _ => Err("ORTRES_HOME is required by the Ortres service launcher.".to_owned()),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn base_dir_prefers_option_then_environment() {
        let options = LauncherOptions {
            base_dir: Some("/from-option".to_owned()),
            ..LauncherOptions::default()
        };
        assert_eq!(
            required_base_dir(&options, &|_| Some("/from-env".to_owned())).unwrap(),
            "/from-option"
        );
        assert_eq!(
            required_base_dir(&LauncherOptions::default(), &|name| {
                (name == "ORTRES_HOME").then(|| "/from-env".to_owned())
            })
            .unwrap(),
            "/from-env"
        );
        assert_eq!(
            required_base_dir(&LauncherOptions::default(), &|_| Some("  ".to_owned())).unwrap_err(),
            "ORTRES_HOME is required by the Ortres service launcher."
        );
    }
}
