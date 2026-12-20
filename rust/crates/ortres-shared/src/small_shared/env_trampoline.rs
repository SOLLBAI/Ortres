#![allow(dead_code)]

//! Port of `packages/shared/src/envTrampoline.ts`.

use std::process::Command;
use std::sync::OnceLock;

use tokio::sync::OnceCell;

pub const ENV: &str = "/usr/bin/env";

static CHDIR_SUPPORT: OnceLock<OnceCell<bool>> = OnceLock::new();

/// `supportsEnvChdir`: `/usr/bin/env -C` is GNU coreutils 8.28+; BusyBox does not support it.
pub async fn supports_env_chdir() -> bool {
    *CHDIR_SUPPORT
        .get_or_init(OnceCell::new)
        .get_or_init(|| async {
            Command::new(ENV)
                .args(["-C", "/", "--", "/bin/sh", "-c", ":"])
                .status()
                .is_ok_and(|status| status.success())
        })
        .await
}

/// `envTrampoline`: runs the command through `env` after exec so a hung mount cannot stall
/// libuv's spawn. `None` when `env` would read the command as `NAME=value` or `-`.
pub fn env_trampoline<A: ToString>(
    command: &str,
    args: &[A],
    cwd: Option<&str>,
) -> Option<(String, Vec<String>)> {
    if command.is_empty() || command == "-" || command.contains('=') {
        return None;
    }
    let mut trampoline_args = Vec::with_capacity(args.len() + 4);
    if let Some(cwd) = cwd {
        trampoline_args.push("-C".to_owned());
        trampoline_args.push(cwd.to_owned());
    }
    trampoline_args.push("--".to_owned());
    trampoline_args.push(command.to_owned());
    trampoline_args.extend(args.iter().map(ToString::to_string));
    Some((ENV.to_owned(), trampoline_args))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn leaves_empty_dash_and_assignment_commands_to_the_caller() {
        assert_eq!(env_trampoline("", &[] as &[String], None), None);
        assert_eq!(env_trampoline("-", &[] as &[String], None), None);
        assert_eq!(env_trampoline("A=B", &[] as &[String], None), None);
    }

    #[test]
    fn trampolines_with_optional_chdir_and_preserves_args() {
        assert_eq!(
            env_trampoline("node", &["script.js", "--flag"], None),
            Some((
                "/usr/bin/env".to_owned(),
                vec![
                    "--".to_owned(),
                    "node".to_owned(),
                    "script.js".to_owned(),
                    "--flag".to_owned()
                ]
            ))
        );
        assert_eq!(
            env_trampoline("node", &["script.js"], Some("/repo")),
            Some((
                "/usr/bin/env".to_owned(),
                vec![
                    "-C".to_owned(),
                    "/repo".to_owned(),
                    "--".to_owned(),
                    "node".to_owned(),
                    "script.js".to_owned()
                ]
            ))
        );
    }

    #[tokio::test]
    async fn caches_the_chdir_support_probe() {
        let first = supports_env_chdir().await;
        let second = supports_env_chdir().await;
        assert_eq!(first, second);
    }
}
