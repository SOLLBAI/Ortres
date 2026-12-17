//! AppImage runtime environment scrubbing, ported from
//! `packages/shared/src/appImageRuntimeEnv.ts`.

use crate::ortres_env::EnvList;

fn is_path_segment_under_app_dir(segment: &str, app_dir: &str) -> bool {
    segment == app_dir
        || (segment.starts_with(app_dir) && segment[app_dir.len()..].starts_with('/'))
}

/// `stripAppImageRuntimeEnv`: inside a Linux AppImage the runtime adds `APPIMAGE`, `APPDIR`,
/// `ARGV0`, `OWD` and mount paths to `PATH`-like variables; children must not inherit them.
pub fn strip_app_image_runtime_env(env: &EnvList) -> EnvList {
    let lookup = |name: &str| -> Option<&str> {
        env.iter()
            .find(|(key, _)| key == name)
            .and_then(|(_, value)| value.as_deref())
    };
    if lookup("APPIMAGE").is_none() && lookup("APPDIR").is_none() {
        return env.clone();
    }

    let mut scrubbed = env.clone();
    for key in ["APPIMAGE", "APPDIR", "ARGV0", "OWD"] {
        scrubbed.retain(|(name, _)| name != key);
    }

    // The input's APPDIR, not the deleted copy.
    let app_dir = lookup("APPDIR")
        .map(|dir| dir.trim_end_matches('/'))
        .unwrap_or("");
    if !app_dir.is_empty() {
        let separators: [(&str, bool); 4] = [
            ("PATH", false),
            ("LD_LIBRARY_PATH", true),
            ("XDG_DATA_DIRS", false),
            ("GSETTINGS_SCHEMA_DIR", false),
        ];
        for (key, split_semicolons) in separators {
            let Some(value) = scrubbed
                .iter()
                .find(|(name, _)| name == key)
                .and_then(|(_, value)| value.as_deref())
                .map(str::to_string)
            else {
                continue;
            };
            let segments: Vec<&str> = if split_semicolons {
                value.split([':', ';']).collect()
            } else {
                value.split(':').collect()
            };
            let kept: Vec<&str> = segments
                .iter()
                .copied()
                .filter(|segment| !is_path_segment_under_app_dir(segment, app_dir))
                .collect();
            if kept.len() == segments.len() {
                continue;
            }
            if kept.is_empty() {
                scrubbed.retain(|(name, _)| name != key);
            } else {
                // Empty entries mean the current directory; a lone one must stay ":" since "" means none.
                let next = if kept.len() == 1 && kept[0].is_empty() {
                    ":".to_string()
                } else {
                    kept.join(":")
                };
                if let Some(pair) = scrubbed.iter_mut().find(|(name, _)| name == key) {
                    pair.1 = Some(next);
                }
            }
        }
    }

    scrubbed
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::strip_app_image_runtime_env;
    use crate::ortres_env::EnvList;

    fn env(pairs: &[(&str, &str)]) -> EnvList {
        pairs
            .iter()
            .map(|(name, value)| ((*name).to_string(), Some((*value).to_string())))
            .collect()
    }

    #[test]
    fn leaves_envs_alone_without_the_appimage_runtime() {
        let input = env(&[("PATH", "/usr/bin"), ("HOME", "/h")]);
        assert_eq!(strip_app_image_runtime_env(&input), input);
    }

    #[test]
    fn removes_runtime_keys_and_scrubs_mount_paths() {
        let input = env(&[
            ("APPIMAGE", "/x.AppImage"),
            ("APPDIR", "/tmp/.mount_x"),
            ("ARGV0", "x"),
            ("OWD", "/w"),
            ("PATH", "/tmp/.mount_x/usr/bin:/usr/bin:/tmp/.mount_xyz/bin"),
            (
                "LD_LIBRARY_PATH",
                "/tmp/.mount_x/lib;/usr/lib:/tmp/.mount_x",
            ),
            ("XDG_DATA_DIRS", "/tmp/.mount_x/share"),
            ("GSETTINGS_SCHEMA_DIR", ":/tmp/.mount_x/s"),
            ("HOME", "/h"),
        ]);
        assert_eq!(
            strip_app_image_runtime_env(&input),
            env(&[
                ("PATH", "/usr/bin:/tmp/.mount_xyz/bin"),
                ("LD_LIBRARY_PATH", "/usr/lib"),
                ("GSETTINGS_SCHEMA_DIR", ":"),
                ("HOME", "/h"),
            ])
        );
    }

    #[test]
    fn trims_trailing_slashes_and_keeps_one_empty_segment() {
        let input = env(&[
            ("APPDIR", "/tmp/.mount_y///"),
            ("PATH", "/tmp/.mount_y/bin::/usr/bin"),
        ]);
        assert_eq!(
            strip_app_image_runtime_env(&input),
            env(&[("PATH", ":/usr/bin")])
        );
    }

    #[test]
    fn needs_appdir_to_scrub_paths() {
        let with_image_only = env(&[("APPIMAGE", "/x.AppImage"), ("PATH", "/tmp/.mount_x/bin")]);
        assert_eq!(
            strip_app_image_runtime_env(&with_image_only),
            env(&[("PATH", "/tmp/.mount_x/bin")])
        );
        let empty_appdir = env(&[("APPDIR", ""), ("PATH", "/a")]);
        assert_eq!(
            strip_app_image_runtime_env(&empty_appdir),
            env(&[("PATH", "/a")])
        );
        let root_appdir = env(&[("APPDIR", "/"), ("PATH", "/a:/b")]);
        assert_eq!(
            strip_app_image_runtime_env(&root_appdir),
            env(&[("PATH", "/a:/b")])
        );
    }
}
