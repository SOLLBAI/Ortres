#![allow(dead_code)]

//! Port of `apps/server/src/preview/PreviewBrowserHost.ts`.

use std::collections::HashMap;
use std::fmt;
use std::future::Future;

use regex::Regex;

pub const SETUP_SUBCOMMAND: &str = "browser setup";
pub const NO_SANDBOX_SIGNATURE: &str = "No usable sandbox";
pub const ROOT_SANDBOX_SIGNATURE: &str = "Running as root without --no-sandbox";
pub const USERNS_RESTRICTION: &str = "/proc/sys/kernel/apparmor_restrict_unprivileged_userns";
pub const APPARMOR_PROFILE_PATH: &str = "/etc/apparmor.d/t3-chrome-headless-shell";

pub const APPARMOR_PROFILE: &str = "# Written by `t3 browser setup`: lets Ortres's headless browser use Chrome's sandbox.
abi <abi/4.0>,
include <tunables/global>

profile t3-chrome-headless-shell /**/tools/chrome-headless-shell/*/*/chrome-headless-shell flags=(unconfined) {
  userns,

  include if exists <local/t3-chrome-headless-shell>
}
";

pub const DEBIAN_PACKAGES: [&[&str]; 17] = [
    &["libnss3"],
    &["libglib2.0-0t64", "libglib2.0-0"],
    &["libatk1.0-0t64", "libatk1.0-0"],
    &["libatk-bridge2.0-0t64", "libatk-bridge2.0-0"],
    &["libatspi2.0-0t64", "libatspi2.0-0"],
    &["libdbus-1-3"],
    &["libx11-6"],
    &["libxcb1"],
    &["libxcomposite1"],
    &["libxdamage1"],
    &["libxext6"],
    &["libxfixes3"],
    &["libxrandr2"],
    &["libxkbcommon0"],
    &["libgbm1"],
    &["libasound2t64", "libasound2"],
    &["libexpat1"],
];

pub const MISSING_LIBRARY: &str = r"^\s*(\S+) => not found$";
pub const LOADER_ERROR: &str = r"error while loading shared libraries: ([^:\s]+)";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewBrowserSandboxError {
    pub setup_command: String,
}

impl PreviewBrowserSandboxError {
    pub fn message(&self) -> String {
        format!(
            "This host blocks the sandbox T3's browser runs in (AppArmor on Ubuntu 23.10+). Run `{}` on the host once to allow it, then try again.",
            self.setup_command
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewBrowserLibrariesError {
    pub setup_command: String,
    pub libraries: Vec<String>,
}

impl PreviewBrowserLibrariesError {
    pub fn message(&self) -> String {
        format!(
            "This host is missing libraries T3's browser needs ({}). Run `{}` on the host to install them, then try again.",
            self.libraries.join(", "),
            self.setup_command
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewBrowserRootError;

impl PreviewBrowserRootError {
    pub fn message(&self) -> String {
        "Ortres server is running as root; Chrome's sandbox cannot start. Run T3 as a nonroot user. Otherwise set `ORTRES_SERVER_BROWSER_SANDBOX=0` in the Ortres server's environment and restart the server; this disables Chrome's sandbox. Manual: `ORTRES_SERVER_BROWSER_SANDBOX=0 t3 serve`. Systemd: add `Environment=ORTRES_SERVER_BROWSER_SANDBOX=0` under `[Service]`, reload systemd, then restart the service. `t3 browser setup` cannot fix root sandboxing.".to_owned()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreviewBrowserHostError {
    Sandbox(PreviewBrowserSandboxError),
    Libraries(PreviewBrowserLibrariesError),
    Root(PreviewBrowserRootError),
}

impl PreviewBrowserHostError {
    pub fn message(&self) -> String {
        match self {
            Self::Sandbox(error) => error.message(),
            Self::Libraries(error) => error.message(),
            Self::Root(error) => error.message(),
        }
    }
}

impl fmt::Display for PreviewBrowserHostError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for PreviewBrowserHostError {}

pub fn sandbox_disabled(env: &HashMap<String, String>) -> bool {
    env.get("ORTRES_SERVER_BROWSER_SANDBOX").map(String::as_str) == Some("0")
}

pub struct DiagnoseLaunchFailureInput<'a> {
    pub executable: &'a str,
    pub output: &'a str,
    pub setup_command: &'a str,
}

pub async fn diagnose_launch_failure<F, Fut>(
    input: DiagnoseLaunchFailureInput<'_>,
    platform: &str,
    user_id: Option<u32>,
    run: F,
) -> Option<PreviewBrowserHostError>
where
    F: Fn(&str, Vec<String>) -> Fut,
    Fut: Future<Output = String>,
{
    let setup_command = input.setup_command.to_owned();
    if input.output.contains(ROOT_SANDBOX_SIGNATURE) {
        return Some(PreviewBrowserHostError::Root(PreviewBrowserRootError));
    }
    if input.output.contains(NO_SANDBOX_SIGNATURE) {
        return Some(if user_id == Some(0) {
            PreviewBrowserHostError::Root(PreviewBrowserRootError)
        } else {
            PreviewBrowserHostError::Sandbox(PreviewBrowserSandboxError { setup_command })
        });
    }
    if platform != "linux" {
        return None;
    }
    let libraries = missing_libraries(input.executable, run).await;
    if libraries.is_empty() {
        None
    } else {
        Some(PreviewBrowserHostError::Libraries(
            PreviewBrowserLibrariesError {
                setup_command,
                libraries,
            },
        ))
    }
}

pub async fn missing_libraries<F, Fut>(executable: &str, run: F) -> Vec<String>
where
    F: Fn(&str, Vec<String>) -> Fut,
    Fut: Future<Output = String>,
{
    let version_output = run(executable, vec!["--version".to_owned()]).await;
    let loader_regex = Regex::new(LOADER_ERROR).ok();
    let Some(loader_error) = loader_regex
        .as_ref()
        .and_then(|regex| regex.captures(&version_output))
        .and_then(|captures| captures.get(1))
        .map(|matched| matched.as_str().to_owned())
    else {
        return Vec::new();
    };
    let ldd_output = run("ldd", vec![executable.to_owned()]).await;
    let missing_regex = Regex::new(&format!("(?m){MISSING_LIBRARY}")).ok();
    let listed: Vec<String> = missing_regex
        .as_ref()
        .map(|regex| {
            regex
                .captures_iter(&ldd_output)
                .filter_map(|captures| captures.get(1))
                .map(|matched| matched.as_str().to_owned())
                .collect()
        })
        .unwrap_or_default();
    if listed.is_empty() {
        vec![loader_error]
    } else {
        listed
    }
}

pub async fn userns_restricted(platform: &str) -> bool {
    if platform != "linux" {
        return false;
    }
    tokio::fs::read_to_string(USERNS_RESTRICTION)
        .await
        .map(|value| value.trim() == "1")
        .unwrap_or(false)
}

pub async fn sandbox_blocked(platform: &str) -> bool {
    if !userns_restricted(platform).await {
        return false;
    }
    !tokio::fs::try_exists(APPARMOR_PROFILE_PATH)
        .await
        .unwrap_or(false)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    const LDD_IN_BARE_DEBIAN: &str = "\tlinux-vdso.so.1 (0x00007ffd2d1f8000)
\tlibdl.so.2 => /lib/x86_64-linux-gnu/libdl.so.2 (0x00007f0c1b6a1000)
\tlibglib-2.0.so.0 => not found
\tlibnss3.so => not found
\tlibX11.so.6 => not found
\tlibc.so.6 => /lib/x86_64-linux-gnu/libc.so.6 (0x00007f0c1b4c0000)
";

    const LOADER_ERROR_TEXT: &str = "chrome-headless-shell: error while loading shared libraries: libglib-2.0.so.0: cannot open shared object file: No such file or directory";

    async fn diagnose(
        platform: &str,
        output: &str,
        ldd: &str,
        version: &str,
        uid: u32,
    ) -> (Option<PreviewBrowserHostError>, Vec<String>) {
        let commands = Arc::new(Mutex::new(Vec::new()));
        let ldd = ldd.to_owned();
        let version = version.to_owned();
        let result = diagnose_launch_failure(
            DiagnoseLaunchFailureInput {
                executable: "/home/me/.t3/tools/chrome-headless-shell/linux64/154/chrome-headless-shell",
                output,
                setup_command: "sudo t3 browser setup",
            },
            platform,
            Some(uid),
            |command: &str, args: Vec<String>| {
                let commands = Arc::clone(&commands);
                let command = command.to_owned();
                let args = args.clone();
                let ldd = ldd.clone();
                let version = version.clone();
                async move {
                    commands
                        .lock()
                        .expect("commands lock")
                        .push(format!("{command} {}", args.join(" ")));
                    if command == "ldd" {
                        ldd
                    } else {
                        version
                    }
                }
            },
        )
        .await;
        let recorded = commands.lock().expect("commands lock").clone();
        (result, recorded)
    }

    #[tokio::test]
    async fn explains_how_to_restart_a_root_server_without_chromes_sandbox() {
        let (error, commands) =
            diagnose("linux", NO_SANDBOX_SIGNATURE, "", LOADER_ERROR_TEXT, 0).await;
        let error = error.expect("root error");
        assert!(matches!(error, PreviewBrowserHostError::Root(_)));
        let message = error.message();
        assert!(message.contains("Ortres server is running as root"));
        assert!(message.contains("Ortres server's environment and restart the server"));
        assert!(message.contains("ORTRES_SERVER_BROWSER_SANDBOX=0 t3 serve"));
        assert!(message.contains("Environment=ORTRES_SERVER_BROWSER_SANDBOX=0"));
        assert!(message.contains("this disables Chrome's sandbox"));
        assert!(commands.is_empty(), "{commands:?}");
    }

    #[tokio::test]
    async fn keeps_host_setup_guidance_for_a_nonroot_sandbox_failure() {
        let (error, _) = diagnose("linux", NO_SANDBOX_SIGNATURE, "", LOADER_ERROR_TEXT, 1000).await;
        let error = error.expect("sandbox error");
        assert!(matches!(error, PreviewBrowserHostError::Sandbox(_)));
        assert!(
            error
                .message()
                .contains("Run `sudo t3 browser setup` on the host")
        );
    }

    #[tokio::test]
    async fn names_every_library_the_loader_cannot_find() {
        let (error, _) = diagnose(
            "linux",
            "error while loading shared libraries: libglib-2.0.so.0",
            LDD_IN_BARE_DEBIAN,
            LOADER_ERROR_TEXT,
            1000,
        )
        .await;
        let error = error.expect("libraries error");
        match &error {
            PreviewBrowserHostError::Libraries(libraries) => assert_eq!(
                libraries.libraries,
                vec!["libglib-2.0.so.0", "libnss3.so", "libX11.so.6"]
            ),
            other => panic!("unexpected error: {other:?}"),
        }
        assert!(
            error
                .message()
                .contains("Run `sudo t3 browser setup` on the host")
        );
    }

    #[tokio::test]
    async fn trusts_the_browsers_own_start_over_ldd() {
        let (error, _) = diagnose(
            "linux",
            "crashed",
            LDD_IN_BARE_DEBIAN,
            "Google Chrome for Testing 154.0.8037.92\n",
            1000,
        )
        .await;
        assert!(error.is_none(), "{error:?}");
    }

    #[test]
    fn sandbox_disabled_reads_the_exact_environment_value() {
        let mut env = HashMap::new();
        env.insert("ORTRES_SERVER_BROWSER_SANDBOX".to_owned(), "0".to_owned());
        assert!(sandbox_disabled(&env));
        env.insert("ORTRES_SERVER_BROWSER_SANDBOX".to_owned(), "1".to_owned());
        assert!(!sandbox_disabled(&env));
        assert!(!sandbox_disabled(&HashMap::new()));
    }
}
