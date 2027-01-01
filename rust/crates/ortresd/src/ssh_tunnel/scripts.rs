//! What runs on the other computer: the scripts of `packages/ssh/src/tunnel.ts` for a released
//! server, which needs no Node there.

use crate::cloud::service_protocol::is_exact_service_version;
use crate::forge::ssh::command::shell_single_quote;

const RUNNER: &str = include_str!("runner.sh");
const LAUNCH: &str = include_str!("launch.sh");
const PAIRING: &str = include_str!("pairing.sh");
const STOP: &str = include_str!("stop.sh");

/// Starts the server of `version`, which it downloads from `release_base_url` if it is missing.
/// `None` for a version that cannot name a folder.
pub fn runner(version: &str, release_base_url: &str) -> Option<String> {
    // A release never has build metadata, and the script's folder names have no `+`.
    let is_exact = is_exact_service_version(version) && !version.contains('+');
    is_exact.then(|| {
        RUNNER
            .replace("@@T3_ARCHIVE_VERSION@@", &shell_single_quote(version))
            .replace(
                "@@T3_RELEASE_BASE_URL@@",
                &shell_single_quote(release_base_url),
            )
            .trim_end()
            .to_owned()
    })
}

pub fn launch(runner: &str) -> String {
    LAUNCH.replace("@@T3_RUNNER_SCRIPT@@", runner)
}

pub fn pairing(state_key: &str, runner: &str) -> String {
    PAIRING
        .replace("@@T3_STATE_KEY@@", state_key)
        .replace("@@T3_RUNNER_SCRIPT@@", runner)
}

pub fn stop(state_key: &str, launcher_id: Option<&str>) -> String {
    STOP.replace("@@T3_STATE_KEY@@", state_key)
        .replace("@@T3_LAUNCHER_ID@@", launcher_id.unwrap_or_default())
}

/// Shells known to take `-l -c` with a POSIX-style `exec` read their own login profiles first;
/// any other shell (csh, pwsh, ...) keeps the plain `sh -l` launch.
pub fn login_shell(arguments: &str) -> Vec<String> {
    let arguments = if arguments.is_empty() {
        String::new()
    } else {
        format!(" -- {arguments}")
    };
    let choice = format!(
        r#"case "${{SHELL##*/}}" in bash|zsh|ksh|fish|nu) exec "$SHELL" -l -c "exec sh -s{arguments}" ;; *) exec sh -l -s{arguments} ;; esac"#
    );
    vec![
        "sh".to_owned(),
        "-c".to_owned(),
        shell_single_quote(&choice),
    ]
}
