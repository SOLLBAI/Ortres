#![allow(dead_code)]

//! Port of `packages/source-control-github/src/server/gitHubCliProcess.ts`.

use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;

use serde_json::Value;

use crate::server_source_control_host::{
    SourceControlHost, SourceControlProcessInput, SourceControlProcessOutput,
};

const SESSION_ADDRESS_PREFIX: &str = "DBUS_SESSION_BUS_ADDRESS=";
const SESSION_ADDRESS_VARIABLE: &str = "DBUS_SESSION_BUS_ADDRESS";

/// The host's `process.run`.
pub type GhRun = Arc<
    dyn Fn(
            SourceControlProcessInput,
        )
            -> Pin<Box<dyn Future<Output = Result<SourceControlProcessOutput, Value>> + Send>>
        + Send
        + Sync,
>;

/// The file system reads `makeGhProcess` makes.
pub trait GhFileSystem: Send + Sync {
    fn exists(&self, path: &str) -> io::Result<bool>;
    fn read_file_string(&self, path: &str) -> io::Result<String>;
}

pub struct HostFileSystem;

impl GhFileSystem for HostFileSystem {
    fn exists(&self, path: &str) -> io::Result<bool> {
        Path::new(path).try_exists()
    }

    fn read_file_string(&self, path: &str) -> io::Result<String> {
        std::fs::read_to_string(path)
    }
}

/// gh reads its keyring through godbus, which autolaunches a `dbus-launch` daemon that outlives gh
/// when no session bus is configured or discoverable. On WSL and headless hosts each lookup leaks
/// one until inotify runs out, so only then turn the bus off and let the keyring read fail.
pub struct GhProcess {
    pub process: GhRun,
    pub file_system: Arc<dyn GhFileSystem>,
    /// The host environment's `DBUS_SESSION_BUS_ADDRESS`.
    pub session_bus_address: Option<String>,
    /// Node's `process.platform`.
    pub platform: String,
    pub user_id: Option<u32>,
}

/// `makeGhProcess`.
pub fn make_gh_process(
    host: Arc<dyn SourceControlHost>,
    environment: &HashMap<String, String>,
    platform: &str,
    user_id: Option<u32>,
) -> GhProcess {
    GhProcess {
        process: Arc::new(move |input| {
            let host = Arc::clone(&host);
            Box::pin(async move { host.run(input).await })
        }),
        file_system: Arc::new(HostFileSystem),
        session_bus_address: environment.get(SESSION_ADDRESS_VARIABLE).cloned(),
        platform: platform.to_owned(),
        user_id,
    }
}

impl GhProcess {
    fn no_bus_to_discover(&self) -> bool {
        let Some(user_id) = self.user_id else {
            return false;
        };
        if self.platform == "darwin" {
            return false;
        }
        let runtime_dir = format!("/run/user/{user_id}");
        // godbus takes the bus socket if stat finds anything there, but uses `dbus-session` only
        // when it reads as `DBUS_SESSION_BUS_ADDRESS=<address>`; otherwise it still autolaunches.
        if self
            .file_system
            .exists(&format!("{runtime_dir}/bus"))
            .unwrap_or(true)
        {
            return false;
        }
        let session = self
            .file_system
            .read_file_string(&format!("{runtime_dir}/dbus-session"))
            .unwrap_or_default();
        // Trailing line breaks are not an address.
        session
            .strip_prefix(SESSION_ADDRESS_PREFIX)
            .is_none_or(|address| address.trim_end_matches(['\n', '\r']).is_empty())
    }

    /// `run`.
    pub async fn run(
        &self,
        mut input: SourceControlProcessInput,
    ) -> Result<SourceControlProcessOutput, Value> {
        // The spawn's own env extends the host's, so its address is the one gh will see.
        let address = match input
            .env
            .as_ref()
            .and_then(|env| env.get(SESSION_ADDRESS_VARIABLE))
        {
            Some(own) => own.as_deref(),
            None => self.session_bus_address.as_deref(),
        };
        let given = address.is_some_and(|address| !address.is_empty() && address != "autolaunch:");
        if !given && self.no_bus_to_discover() {
            input.env.get_or_insert_with(HashMap::new).insert(
                SESSION_ADDRESS_VARIABLE.to_owned(),
                Some("disabled:".to_owned()),
            );
        }
        (self.process)(input).await
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::Mutex;

    use pretty_assertions::assert_eq;

    use super::*;

    const SESSION: &str = "/run/user/1000/dbus-session";
    const BUS: &str = "/run/user/1000/bus";

    #[derive(Default, Clone, Copy)]
    struct Spawn {
        platform: Option<&'static str>,
        address: Option<&'static str>,
        spawn_address: Option<&'static str>,
        /// File contents by path; a path not listed does not exist.
        files: &'static [(&'static str, &'static str)],
        /// A path that exists but cannot be stat'ed or read.
        unreadable: Option<&'static str>,
    }

    impl GhFileSystem for Spawn {
        fn exists(&self, path: &str) -> io::Result<bool> {
            if Some(path) == self.unreadable {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            Ok(self.files.iter().any(|(known, _)| *known == path))
        }

        fn read_file_string(&self, path: &str) -> io::Result<String> {
            self.files
                .iter()
                .find(|(known, _)| *known == path)
                .map(|(_, contents)| (*contents).to_owned())
                .ok_or_else(|| io::ErrorKind::NotFound.into())
        }
    }

    async fn spawned_bus_address(spawn: Spawn) -> Option<String> {
        let envs = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&envs);
        let gh = GhProcess {
            process: Arc::new(move |input| {
                seen.lock().unwrap().push(input.env);
                Box::pin(async {
                    Ok(SourceControlProcessOutput {
                        exit_code: Value::from(0),
                        stdout: String::new(),
                        stderr: String::new(),
                        stdout_truncated: false,
                        stderr_truncated: false,
                        stdout_invalid_utf8: None,
                        stderr_invalid_utf8: None,
                    })
                })
            }),
            file_system: Arc::new(spawn),
            session_bus_address: spawn.address.map(str::to_owned),
            platform: spawn.platform.unwrap_or("linux").to_owned(),
            user_id: Some(1000),
        };
        gh.run(SourceControlProcessInput {
            operation: "test".to_owned(),
            command: "gh".to_owned(),
            args: vec!["auth".to_owned(), "status".to_owned()],
            cwd: "/".to_owned(),
            spawn_cwd: None,
            stdin: None,
            on_stdout_chunk: None,
            env: spawn.spawn_address.map(|address| {
                HashMap::from([(
                    SESSION_ADDRESS_VARIABLE.to_owned(),
                    Some(address.to_owned()),
                )])
            }),
            allow_non_zero_exit: None,
            timeout_ms: None,
            max_output_bytes: None,
            output_mode: None,
            append_truncation_marker: None,
            classify_failure: None,
            concurrency: None,
            not_found_detail: None,
        })
        .await
        .unwrap();
        let env = envs.lock().unwrap().remove(0);
        env.and_then(|mut env| env.remove(SESSION_ADDRESS_VARIABLE).flatten())
    }

    #[tokio::test]
    async fn turns_the_bus_off_when_godbus_would_have_to_autolaunch_one() {
        let disabled = Some("disabled:".to_owned());
        for spawn in [
            Spawn::default(),
            Spawn {
                address: Some("autolaunch:"),
                ..Spawn::default()
            },
            Spawn {
                spawn_address: Some("autolaunch:"),
                ..Spawn::default()
            },
            // A spawn that clears the host's address leaves godbus nothing to use either.
            Spawn {
                address: Some("unix:path=/tmp/bus"),
                spawn_address: Some(""),
                ..Spawn::default()
            },
            // godbus ignores a `dbus-session` file it cannot read or that names no address.
            Spawn {
                unreadable: Some(SESSION),
                ..Spawn::default()
            },
            Spawn {
                files: &[(SESSION, "garbage\n")],
                ..Spawn::default()
            },
            Spawn {
                files: &[(SESSION, "DBUS_SESSION_BUS_ADDRESS=\r\n")],
                ..Spawn::default()
            },
        ] {
            assert_eq!(spawned_bus_address(spawn).await, disabled);
        }
    }

    #[tokio::test]
    async fn leaves_a_bus_godbus_can_find_or_was_given() {
        for spawn in [
            Spawn {
                files: &[(BUS, "")],
                ..Spawn::default()
            },
            Spawn {
                files: &[(
                    SESSION,
                    "DBUS_SESSION_BUS_ADDRESS=unix:abstract=/tmp/dbus-x\n",
                )],
                ..Spawn::default()
            },
            Spawn {
                address: Some("unix:path=/tmp/bus"),
                ..Spawn::default()
            },
            Spawn {
                platform: Some("darwin"),
                ..Spawn::default()
            },
            // godbus counts a socket it cannot stat as present.
            Spawn {
                unreadable: Some(BUS),
                ..Spawn::default()
            },
        ] {
            assert_eq!(spawned_bus_address(spawn).await, None);
        }
        let given = Spawn {
            spawn_address: Some("unix:path=/tmp/bus"),
            ..Spawn::default()
        };
        assert_eq!(
            spawned_bus_address(given).await,
            Some("unix:path=/tmp/bus".to_owned())
        );
    }
}
