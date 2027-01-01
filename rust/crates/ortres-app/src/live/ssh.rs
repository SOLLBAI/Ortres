//! Computers this app reaches over SSH. `ortresd __ssh-tunnel` holds each connection: it starts the
//! server over there and forwards it to an address of this computer. It lives as long as its
//! [`Tunnel`] here, so letting go of one, or ending the app, closes the connection.

use std::io::{BufRead as _, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Stdio};
use std::time::Duration;

use gpui_kit::*;
use ortres_client::connection::{AccessToken, PairingRequest, pair_new};
use ortres_client::thread_commands::uuid_v4;
use ortres_shared::atomic_write::write_file_string_atomically;
use ortres_shared::ssh_hosts::{SshHost, SshHostSource};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

use super::{CLIENT_LABEL, Live, LiveError, SavedEnvironment};
use crate::app::local_server::Programs;
use crate::app::quiet;
use crate::screens::connect::ssh_password;

const ARGUMENT: &str = "__ssh-tunnel";
const LAUNCHER_FILE: &str = "ssh-launcher-id";
const FAILED: &str = "Failed to connect SSH host.";
/// How often a password that is asked for while the app has no window looks for one.
const WINDOW_PAUSE: Duration = Duration::from_secs(1);

/// `DesktopSshEnvironmentTarget`
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshTarget {
    pub alias: String,
    pub hostname: String,
    pub username: Option<String>,
    pub port: Option<u16>,
}

impl SshTarget {
    /// `formatDesktopSshTarget`
    pub fn display(&self) -> String {
        let host = match &self.username {
            Some(username) if !username.is_empty() => format!("{username}@{}", self.hostname),
            _ => self.hostname.clone(),
        };
        match self.port {
            Some(port) if port != 0 => format!("{host}:{port}"),
            _ => host,
        }
    }
}

impl From<&SshHost> for SshTarget {
    fn from(host: &SshHost) -> Self {
        Self {
            alias: host.alias.clone(),
            hostname: host.hostname.clone(),
            username: None,
            port: host.port,
        }
    }
}

/// `unsavedDesktopSshHosts`: the hosts that no saved environment already reaches.
pub fn unsaved_hosts(hosts: Vec<SshHost>, saved: &[SavedEnvironment]) -> Vec<SshHost> {
    let targets: Vec<&SshTarget> = saved.iter().filter_map(|it| it.ssh.as_ref()).collect();
    let is_saved = |name: &str| {
        targets
            .iter()
            .any(|it| it.alias == name || it.display() == name)
    };
    let mut hosts = hosts;
    hosts.retain(|host| {
        !is_saved(&host.alias)
            && (host.source == SshHostSource::Config || !is_saved(&SshTarget::from(host).display()))
    });
    hosts
}

/// What a copy of the app needs to reach computers over SSH.
#[derive(Clone)]
pub struct Ssh {
    /// The server program that holds the connections.
    pub program: PathBuf,
    /// The folder with `.ssh`.
    pub home: PathBuf,
    /// Names this app to the other computers, so that it stops no server of another app there.
    launcher_id: Option<String>,
}

impl Ssh {
    /// `None` for a copy that brings no server program. `folder` holds the app's own files.
    pub(super) fn of_this_copy(folder: &Path) -> Option<Self> {
        let programs = Programs::beside(&std::env::current_exe().ok()?)?;
        let home = ortres_shared::host_process::home_directory().into();
        Some(Self::new(programs.ortresd(), home, launcher_id(folder)))
    }

    pub(crate) fn new(program: PathBuf, home: PathBuf, launcher_id: Option<String>) -> Self {
        Self {
            program,
            home,
            launcher_id,
        }
    }
}

/// The name kept from an earlier start, or a new one. Without one the servers over there are left
/// running, as nothing says that they are this app's.
fn launcher_id(folder: &Path) -> Option<String> {
    let file = folder.join(LAUNCHER_FILE);
    if let Ok(kept) = std::fs::read_to_string(&file) {
        let kept = kept.trim();
        if kept.len() == 32 && kept.bytes().all(|it| it.is_ascii_hexdigit()) {
            return Some(kept.to_owned());
        }
    }
    let id = uuid_v4().ok()?.replace('-', "");
    write_file_string_atomically(&file, &id).ok()?;
    Some(id)
}

/// A password or code that ssh asks for.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Prompt {
    pub destination: String,
    pub username: Option<String>,
    pub prompt: String,
}

#[derive(Debug, PartialEq, Eq, Deserialize)]
#[serde(
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    tag = "event"
)]
pub(super) enum Event {
    Prompt(Prompt),
    Ready {
        address: String,
        pairing_token: Option<String>,
        target: SshTarget,
    },
    Lost {
        message: String,
    },
    Failed {
        message: String,
    },
}

/// One connection. Dropping it ends the program's input, which is how it learns to close.
pub(super) struct Tunnel {
    input: ChildStdin,
    events: UnboundedReceiver<Event>,
}

impl Tunnel {
    /// `pairs` asks for a code to sign in with, for a computer that is not saved yet.
    pub(super) fn open(ssh: &Ssh, target: &SshTarget, pairs: bool) -> std::io::Result<Self> {
        let mut child = quiet(&ssh.program)
            .arg(ARGUMENT)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let pipes = child.stdin.take().zip(child.stdout.take());
        let (mut input, output) = pipes.ok_or(std::io::ErrorKind::BrokenPipe)?;
        let (sender, events) = unbounded_channel();
        std::thread::spawn(move || {
            for line in BufReader::new(output).lines().map_while(Result::ok) {
                // A later program may say more than this app knows.
                if let Ok(event) = serde_json::from_str(&line) {
                    let _ = sender.send(event);
                }
            }
            let _ = child.wait();
        });
        let start = json!({ "target": target, "launcherId": ssh.launcher_id, "pair": pairs });
        writeln!(input, "{start}")?;
        Ok(Self { input, events })
    }

    /// `None` refuses. A program that is gone also ends the events.
    fn answer(&mut self, secret: Option<String>) {
        let _ = writeln!(self.input, "{}", json!({ "secret": secret }));
    }

    /// The next news of the connection; passwords are asked for on the way.
    async fn news(&mut self, cx: &mut AsyncApp) -> Event {
        loop {
            match self.events.recv().await {
                Some(Event::Prompt(prompt)) => {
                    let secret = ask(prompt, cx).await;
                    self.answer(secret);
                }
                Some(event) => return event,
                None => {
                    return Event::Failed {
                        message: FAILED.to_owned(),
                    };
                }
            }
        }
    }
}

/// Waits for a window to ask in: an app in the tray has none.
async fn ask(prompt: Prompt, cx: &mut AsyncApp) -> Option<String> {
    loop {
        if let Some(answer) = cx.update(|cx| ssh_password::open(&prompt, cx)) {
            return answer.await.ok().flatten();
        }
        cx.background_executor().timer(WINDOW_PAUSE).await;
    }
}

/// Connects a computer, saves it and gives its environment's id. Dropping the task stops it.
#[must_use]
pub fn connect<V: 'static>(
    cx: &mut Context<V>,
    target: SshTarget,
    done: impl FnOnce(&mut V, Result<String, LiveError>, &mut Context<V>) + 'static,
) -> Task<()> {
    cx.spawn(async move |this, cx| {
        let result = add(target, cx).await;
        let _ = this.update(cx, |this, cx| done(this, result, cx));
    })
}

async fn add(target: SshTarget, cx: &mut AsyncApp) -> Result<String, LiveError> {
    let opened = cx.update(|cx| {
        let ssh = Live::get(cx).and_then(|live| live.ssh.clone());
        let ssh = ssh.ok_or_else(|| LiveError::Ssh(FAILED.to_owned()))?;
        Tunnel::open(&ssh, &target, true).map_err(LiveError::SshProgram)
    });
    let mut tunnel = opened?;
    let (address, code, target) = loop {
        match tunnel.news(cx).await {
            Event::Ready {
                address,
                pairing_token: Some(code),
                target,
            } => break (address, code, target),
            Event::Ready { .. } => return Err(LiveError::Ssh(FAILED.to_owned())),
            Event::Failed { message } => return Err(LiveError::Ssh(message)),
            Event::Lost { .. } | Event::Prompt(_) => {}
        }
    };
    let request = PairingRequest {
        address: address.clone(),
        code,
        environment_id: None,
        client_label: CLIENT_LABEL.to_owned(),
    };
    let (data, saved) = cx.update(|cx| {
        cx.update_global::<Live, _>(|live, cx| {
            let saved: Vec<String> = live.saved().iter().map(|it| it.id.clone()).collect();
            live.data_for_connecting(cx).map(|data| (data, saved))
        })
    })?;
    let paired = data.runtime().spawn(pair_new(request, saved)).await;
    let paired = paired.map_err(|_| LiveError::Interrupted)??;
    cx.update(|cx| {
        cx.update_global::<Live, _>(|live, cx| {
            if live.own_environment_id().as_ref() == Some(&paired.environment_id) {
                return Err(LiveError::OwnServer);
            }
            let id = paired.environment_id;
            let token: &AccessToken = &paired.token;
            let mut environment =
                SavedEnvironment::new(id.clone(), paired.label, address.clone(), token);
            environment.ssh = Some(target);
            live.saved.put(environment);
            live.reach(&id, address, cx)?;
            live.hold(&id, tunnel, cx);
            live.apply_routing();
            live.saved.save()?;
            Ok(id)
        })
    })
}

impl Live {
    /// The means to reach computers over SSH; `None` for a copy without them.
    pub fn ssh(&self) -> Option<&Ssh> {
        self.ssh.as_ref()
    }

    #[cfg(test)]
    pub fn set_ssh(&mut self, ssh: Ssh) {
        self.ssh = Some(ssh);
    }

    /// Why a saved computer could not be reached over SSH. Empty while it is being tried.
    pub fn ssh_problem(&self, id: &str) -> &str {
        self.ssh_problems.get(id).map_or("", String::as_str)
    }

    /// Opens the connection to a saved computer anew.
    pub(super) fn open_ssh(&mut self, id: &str, target: &SshTarget, cx: &mut App) {
        self.let_go(id);
        let Some(ssh) = &self.ssh else {
            self.ssh_problems.insert(id.to_owned(), FAILED.to_owned());
            return;
        };
        match Tunnel::open(ssh, target, false) {
            Ok(tunnel) => self.hold(id, tunnel, cx),
            Err(error) => {
                let message = LiveError::SshProgram(error).to_string();
                self.ssh_problems.insert(id.to_owned(), message);
            }
        }
    }

    /// Closes the connection to a computer.
    pub(super) fn let_go(&mut self, id: &str) {
        self.tunnels.remove(id);
        self.ssh_problems.remove(id);
    }

    /// Keeps a connection, and follows it to the address it has now.
    fn hold(&mut self, id: &str, mut tunnel: Tunnel, cx: &mut App) {
        let key = id.to_owned();
        let following = cx.spawn(async move |cx| {
            loop {
                let (problem, is_over) = match tunnel.news(cx).await {
                    Event::Ready { address, .. } => {
                        let reached = cx.update(|cx| {
                            cx.update_global::<Live, _>(|live, cx| live.reach(&key, address, cx))
                        });
                        (reached.err().map(|error| error.to_string()), false)
                    }
                    Event::Lost { message } => (Some(message), false),
                    Event::Failed { message } => (Some(message), true),
                    Event::Prompt(_) => continue,
                };
                cx.update(|cx| {
                    cx.update_global::<Live, _>(|live, _| match problem {
                        Some(problem) => live.ssh_problems.insert(key.clone(), problem),
                        None => live.ssh_problems.remove(&key),
                    });
                });
                if is_over {
                    break;
                }
            }
        });
        self.tunnels.insert(id.to_owned(), following);
    }

    /// Connects to a saved computer at the address where it can be reached now.
    fn reach(&mut self, id: &str, address: String, cx: &mut App) -> Result<(), LiveError> {
        let Some(saved) = self.saved.list.iter_mut().find(|it| it.id == id) else {
            return Ok(());
        };
        saved.address = address;
        let (address, token) = (saved.address.clone(), saved.token().to_owned());
        let data = self.data_for_connecting(cx)?;
        let known = data
            .environments()
            .into_iter()
            .find(|it| it.id() == id && it.address().as_ref() == Some(&address));
        if known.is_some() {
            data.retry(Some(id));
        } else {
            data.connect(id, &address, &token)?;
        }
        Ok(())
    }
}

/// Tries a saved computer again: over SSH anew when its connection has ended.
pub fn retry(cx: &mut App, id: &str) {
    if !cx.has_global::<Live>() {
        return;
    }
    cx.update_global::<Live, _>(|live, cx| {
        let saved = live.saved.list.iter().find(|it| it.id == id);
        match saved.and_then(|it| it.ssh.clone()) {
            Some(target) if !live.ssh_problem(id).is_empty() => live.open_ssh(id, &target, cx),
            _ => {
                if let Some(data) = &live.data {
                    data.retry(Some(id));
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    fn host(alias: &str, hostname: &str, source: SshHostSource) -> SshHost {
        SshHost {
            alias: alias.to_owned(),
            hostname: hostname.to_owned(),
            port: None,
            source,
        }
    }

    #[test]
    fn a_target_is_written_as_ssh_takes_it() {
        let mut target = SshTarget::from(&host("box", "box.example.test", SshHostSource::Config));
        assert_eq!(target.display(), "box.example.test");
        target.username = Some("dev".to_owned());
        target.port = Some(2222);
        assert_eq!(target.display(), "dev@box.example.test:2222");
    }

    #[test]
    fn a_saved_host_is_not_offered_again() {
        let token = AccessToken::new("token");
        let mut saved = SavedEnvironment::new("id".into(), "Box".into(), String::new(), &token);
        saved.ssh = Some(SshTarget::from(&host(
            "box",
            "box.example.test",
            SshHostSource::Config,
        )));
        let hosts = vec![
            host("box", "box.example.test", SshHostSource::Config),
            // Another name in the config is another entry, a known host is the same computer.
            host("box-too", "box.example.test", SshHostSource::Config),
            host(
                "box.example.test",
                "box.example.test",
                SshHostSource::KnownHosts,
            ),
            host(
                "other.example.test",
                "other.example.test",
                SshHostSource::KnownHosts,
            ),
        ];
        let left = unsaved_hosts(hosts, &[saved]);
        let names: Vec<&str> = left.iter().map(|it| it.alias.as_str()).collect();
        assert_eq!(names, ["box-too", "other.example.test"]);
    }

    #[test]
    fn the_events_of_the_program_are_read() {
        let read = |line: &str| serde_json::from_str::<Event>(line).unwrap();
        assert_eq!(
            read(r#"{"event":"prompt","destination":"box","username":null,"prompt":"Password"}"#),
            Event::Prompt(Prompt {
                destination: "box".to_owned(),
                username: None,
                prompt: "Password".to_owned(),
            })
        );
        let ready = read(
            r#"{"event":"ready","address":"http://127.0.0.1:4100","pairingToken":"code",
                "target":{"alias":"box","hostname":"box","username":null,"port":2222}}"#,
        );
        assert!(matches!(
            ready,
            Event::Ready { pairing_token: Some(code), target, .. }
                if code == "code" && target.port == Some(2222)
        ));
    }

    struct Folder(PathBuf);

    impl Folder {
        fn new() -> Self {
            let name = format!("ortres-ssh-{}", uuid_v4().unwrap());
            let folder = std::env::temp_dir().join(name);
            std::fs::create_dir(&folder).unwrap();
            Self(folder)
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn the_app_keeps_its_name() {
        let folder = Folder::new();
        let first = launcher_id(&folder.0).unwrap();
        assert_eq!(first.len(), 32);
        assert_eq!(launcher_id(&folder.0), Some(first));
    }

    /// A shell script in the place of the server program.
    #[cfg(unix)]
    #[test]
    fn a_tunnel_talks_to_its_program_and_ends_with_it() {
        use std::os::unix::fs::PermissionsExt as _;

        let folder = Folder::new();
        let program = folder.0.join("ortresd");
        let script = r#"#!/bin/sh
read -r start
echo '{"event":"prompt","destination":"box","username":"dev","prompt":"Password"}'
read -r answer
printf '%s\n%s\n' "$start" "$answer" > "$0.said"
echo '{"event":"lost","message":"gone"}'
read -r more || echo closed >> "$0.said"
"#;
        std::fs::write(&program, script).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let ssh = Ssh::new(program.clone(), folder.0.clone(), Some("me".to_owned()));
        let target = SshTarget::from(&host("box", "box.example.test", SshHostSource::Config));
        let mut tunnel = Tunnel::open(&ssh, &target, true).unwrap();
        assert!(matches!(
            tunnel.events.blocking_recv(),
            Some(Event::Prompt(_))
        ));
        tunnel.answer(Some("a \"word\"".to_owned()));
        assert!(matches!(
            tunnel.events.blocking_recv(),
            Some(Event::Lost { .. })
        ));
        let Tunnel { input, mut events } = tunnel;
        drop(input);
        assert_eq!(events.blocking_recv(), None);
        let said = std::fs::read_to_string(folder.0.join("ortresd.said")).unwrap();
        let lines: Vec<&str> = said.lines().collect();
        let start: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(start["target"]["alias"], "box");
        assert_eq!(
            (&start["pair"], &start["launcherId"]),
            (&json!(true), &json!("me"))
        );
        assert_eq!(lines[1..], [r#"{"secret":"a \"word\""}"#, "closed"]);
    }
}
