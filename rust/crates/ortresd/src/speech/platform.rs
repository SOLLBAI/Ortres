#![allow(dead_code)]

//! Port of `apps/server/src/speech/platform.ts`.

pub const SUPPORTED_PLATFORMS: [&str; 5] = [
    "darwin-arm64",
    "darwin-x64",
    "win32-x64",
    "linux-x64",
    "linux-arm64",
];

/// `isSpeechPlatformSupported`.
pub fn is_speech_platform_supported(
    platform: &str,
    architecture: &str,
    libc: Option<&str>,
) -> bool {
    if platform == "linux" && libc != Some("gnu") {
        return false;
    }
    let key = format!("{platform}-{architecture}");
    SUPPORTED_PLATFORMS.contains(&key.as_str())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn supported_platforms_constant_matches_the_ts_set() {
        assert_eq!(
            SUPPORTED_PLATFORMS,
            [
                "darwin-arm64",
                "darwin-x64",
                "win32-x64",
                "linux-x64",
                "linux-arm64",
            ]
        );
    }

    #[test]
    fn non_linux_supported_platforms_ignore_libc() {
        for (platform, architecture) in [("darwin", "arm64"), ("darwin", "x64"), ("win32", "x64")] {
            assert!(is_speech_platform_supported(platform, architecture, None));
            assert!(is_speech_platform_supported(
                platform,
                architecture,
                Some("musl")
            ));
            assert!(is_speech_platform_supported(
                platform,
                architecture,
                Some("gnu")
            ));
        }
    }

    #[test]
    fn linux_supported_platforms_require_gnu_libc() {
        for architecture in ["x64", "arm64"] {
            assert!(is_speech_platform_supported(
                "linux",
                architecture,
                Some("gnu")
            ));
            assert!(!is_speech_platform_supported(
                "linux",
                architecture,
                Some("musl")
            ));
            assert!(!is_speech_platform_supported("linux", architecture, None));
        }
    }

    #[test]
    fn unsupported_platforms_and_architectures_return_false() {
        for (platform, architecture, libc) in [
            ("darwin", "ia32", None),
            ("win32", "arm64", None),
            ("linux", "ia32", Some("gnu")),
            ("freebsd", "x64", Some("gnu")),
            ("", "", None),
        ] {
            assert!(!is_speech_platform_supported(platform, architecture, libc));
        }
    }
}
