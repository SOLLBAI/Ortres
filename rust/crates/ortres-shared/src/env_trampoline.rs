#![allow(dead_code)]
//! Port of `packages/shared/src/envTrampoline.ts`.

use std::process::Command;
use std::sync::OnceLock;

pub const ENV: &str = "/usr/bin/env";

pub static CHDIR_SUPPORT: OnceLock<bool> = OnceLock::new();

/// `supportsEnvChdir`: whether `/usr/bin/env` takes `-C` (GNU coreutils 8.28 and later;
/// BusyBox does not). The TS promise is a process-wide one-shot check; this caches its result.
pub fn supports_env_chdir() -> bool {
    *CHDIR_SUPPORT.get_or_init(|| {
        Command::new(ENV)
            .args(["-C", "/", "--", "/bin/sh", "-c", ":"])
            .status()
            .is_ok_and(|status| status.success())
    })
}

/// `envTrampoline`: libuv's spawn blocks until the child has run chdir(cwd) and the PATH
/// search, which a hung mount stalls. Through `env` both run after exec, with argv and
/// environment untouched. `None` when `env` would read the command as `NAME=value` or `-`,
/// which `--` does not stop.
pub fn env_trampoline<Arg>(
    command: &str,
    args: &[Arg],
    cwd: Option<&str>,
) -> Option<(String, Vec<String>)>
where
    Arg: Clone + Into<String>,
{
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
    trampoline_args.extend(args.iter().cloned().map(Into::into));
    Some((ENV.to_owned(), trampoline_args))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trampolines_with_optional_cwd_and_rejects_env_assignments() {
        let args = vec!["--flag".to_owned(), "value".to_owned()];
        assert_eq!(
            env_trampoline("claude", &args, Some("/repo")),
            Some((
                "/usr/bin/env".to_owned(),
                vec![
                    "-C".to_owned(),
                    "/repo".to_owned(),
                    "--".to_owned(),
                    "claude".to_owned(),
                    "--flag".to_owned(),
                    "value".to_owned(),
                ],
            ))
        );
        assert_eq!(
            env_trampoline("claude", &args, None),
            Some((
                "/usr/bin/env".to_owned(),
                vec![
                    "--".to_owned(),
                    "claude".to_owned(),
                    "--flag".to_owned(),
                    "value".to_owned(),
                ],
            ))
        );
        assert_eq!(env_trampoline("", &args, None), None);
        assert_eq!(env_trampoline("-", &args, None), None);
        assert_eq!(env_trampoline("A=B", &args, None), None);
        assert_eq!(env_trampoline("A=B", &args, Some("/repo")), None);
    }
}
