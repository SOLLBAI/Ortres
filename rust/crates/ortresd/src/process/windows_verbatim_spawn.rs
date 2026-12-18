#![allow(dead_code)]

//! `apps/server/src/process/windowsVerbatimSpawn.ts`: spawn a detached child with verbatim
//! Windows arguments (Explorer's `/select,"path"` needs them unquoted).

use std::process::{Child, Command, Stdio};
use std::sync::Arc;

pub type WindowsVerbatimSpawner =
    Arc<dyn Fn(&str, &[String]) -> Result<(), std::io::Error> + Send + Sync>;

/// The service value (`Context.Reference` in TypeScript): a spawner passed in explicitly.
pub type WindowsVerbatimSpawn = WindowsVerbatimSpawner;

/// Succeeds once a detached child has started and no longer holds this process open; fails if it
/// cannot start. A synchronous spawn exception becomes `Err`.
pub fn await_detached_spawn(
    spawn: impl FnOnce() -> Result<Child, std::io::Error>,
) -> Result<(), std::io::Error> {
    let child = spawn()?;
    // Dropping the handle leaves the detached child running without holding this process open.
    drop(child);
    Ok(())
}

#[cfg(windows)]
fn detached_command(command: &str, args: &[String]) -> Command {
    use std::os::windows::process::CommandExt;
    // windowsVerbatimArguments: raw arguments are not quoted or escaped.
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    let mut cmd = Command::new(command);
    for arg in args {
        cmd.raw_arg(arg);
    }
    cmd.creation_flags(DETACHED_PROCESS);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd
}

#[cfg(not(windows))]
fn detached_command(command: &str, args: &[String]) -> Command {
    let mut cmd = Command::new(command);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd
}

/// `spawnDetachedVerbatim`: the default `WindowsVerbatimSpawn` service.
pub fn spawn_detached_verbatim(command: &str, args: &[String]) -> Result<(), std::io::Error> {
    await_detached_spawn(|| detached_command(command, args).spawn())
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn reports_a_synchronous_spawn_exception_as_a_failure() {
        let result = await_detached_spawn(|| {
            Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "invalid spawn options",
            ))
        });
        let error = result.err();
        assert_eq!(
            error.as_ref().map(std::io::Error::kind),
            Some(std::io::ErrorKind::InvalidInput)
        );
        assert_eq!(
            error.map(|error| error.to_string()),
            Some("invalid spawn options".to_owned())
        );
    }
}
