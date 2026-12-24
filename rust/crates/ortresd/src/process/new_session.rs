//! `ortresd __new-session <command> <args...>`: what Node's `detached` spawn does on a POSIX
//! host. It leads a new session and then becomes the command, under the same pid. The parent must
//! not start it with `process_group(0)`: a group leader cannot start a session.

use std::ffi::OsString;

/// The first argument that selects this launcher.
pub const NEW_SESSION_ARGUMENT: &str = "__new-session";

/// Returns only when the command did not start, with the exit code a shell would give.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn run_new_session(mut args: impl Iterator<Item = OsString>) -> i32 {
    use std::os::unix::process::CommandExt as _;

    let Some(command) = args.next() else {
        eprintln!("{NEW_SESSION_ARGUMENT}: no command given");
        return 127;
    };
    if let Err(error) = rustix::process::setsid() {
        eprintln!("{NEW_SESSION_ARGUMENT}: cannot start a session: {error}");
        return 126;
    }
    let error = std::process::Command::new(&command).args(args).exec();
    eprintln!(
        "{NEW_SESSION_ARGUMENT}: cannot run {}: {error}",
        command.to_string_lossy()
    );
    if error.kind() == std::io::ErrorKind::NotFound {
        127
    } else {
        126
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn run_new_session(_args: impl Iterator<Item = OsString>) -> i32 {
    eprintln!("{NEW_SESSION_ARGUMENT} is not supported on this platform");
    1
}
