//! A host for the scanner whose files, commands, pages and signals are all made up.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::HashMap;
use std::io::{Error, ErrorKind};
use std::sync::{Arc, Mutex};

use futures::FutureExt as _;
use futures::future::BoxFuture;
use futures::stream::{self, BoxStream, StreamExt as _};
use serde_json::{Value, json};

use super::discovery::{
    AgentCommand, CommandStop, GroupSignal, OtherServer, OtherServerState, PortDiscovery,
    PortDiscoveryServices, PortFiles, SignalError, WebAnswer,
};
use crate::process_runner::{self, ChildProcessHandle, ChildProcessSpawner};

/// This process, whose children are agent CLIs.
pub const SERVER: i64 = 90_001;
/// Node, whose children are too.
pub const NODE: i64 = 90_002;

/// What a command prints with its exit code, or the tag of the error it does not start with.
pub type Ran = Result<(i32, String), &'static str>;
pub type OnCommand = Box<dyn Fn(&str, &[String]) -> Ran + Send + Sync>;
pub type OnPage = Box<dyn Fn(&str) -> Option<WebAnswer> + Send + Sync>;
pub type OnSignal = Box<dyn Fn(i64, GroupSignal) -> Result<(), SignalError> + Send + Sync>;

pub fn printed(text: impl Into<String>) -> Ran {
    Ok((0, text.into()))
}

pub fn page(status: u16, content_type: &str) -> Option<WebAnswer> {
    Some(WebAnswer {
        status,
        location: None,
        content_type: Some(content_type.to_owned()),
    })
}

/// `/proc` as three maps. A missing entry is `NotFound`.
#[derive(Default)]
pub struct Files {
    pub texts: HashMap<String, Result<String, ErrorKind>>,
    pub dirs: HashMap<String, Vec<String>>,
    pub links: HashMap<String, String>,
}

impl Files {
    pub fn text(&mut self, path: impl Into<String>, text: impl Into<String>) {
        self.texts.insert(path.into(), Ok(text.into()));
    }

    pub fn dir(&mut self, path: impl Into<String>, entries: &[&str]) {
        let entries = entries.iter().map(|entry| (*entry).to_owned()).collect();
        self.dirs.insert(path.into(), entries);
    }

    /// The open files of a process and what they link to.
    pub fn fds(&mut self, pid: &str, links: &[(&str, &str)]) {
        let names: Vec<&str> = links.iter().map(|(fd, _)| *fd).collect();
        self.dir(format!("/proc/{pid}/fd"), &names);
        for (fd, target) in links {
            let path = format!("/proc/{pid}/fd/{fd}");
            self.links.insert(path, (*target).to_owned());
        }
    }
}

pub struct Host {
    pub platform: &'static str,
    pub environment: HashMap<String, String>,
    pub files: Mutex<Files>,
    pub on_command: OnCommand,
    pub on_page: OnPage,
    pub on_signal: OnSignal,
    pub foreground: Mutex<bool>,
    pub own_pids: Mutex<Vec<i64>>,
    pub node: Mutex<Option<OtherServerState>>,
    pub node_takes_stops: Mutex<bool>,
    /// What happened, in order.
    pub commands: Mutex<Vec<Vec<String>>>,
    pub requests: Mutex<Vec<String>>,
    pub reads: Mutex<Vec<String>>,
    pub signals: Mutex<Vec<(i64, GroupSignal)>>,
    pub node_stops: Mutex<Vec<(CommandStop, Vec<AgentCommand>)>>,
}

impl Host {
    pub fn new(platform: &'static str) -> Self {
        Self {
            platform,
            environment: HashMap::new(),
            files: Mutex::default(),
            on_command: Box::new(|_, _| Err("NotFound")),
            on_page: Box::new(|_| None),
            on_signal: Box::new(|_, _| Err(SignalError::NoSuchProcess)),
            foreground: Mutex::new(true),
            own_pids: Mutex::new(vec![SERVER]),
            node: Mutex::new(Some(OtherServerState {
                pids: vec![NODE],
                command_variables: Vec::new(),
            })),
            node_takes_stops: Mutex::new(true),
            commands: Mutex::default(),
            requests: Mutex::default(),
            reads: Mutex::default(),
            signals: Mutex::default(),
            node_stops: Mutex::default(),
        }
    }

    pub fn ran(&self, command: &str) -> usize {
        let commands = self.commands.lock().unwrap();
        commands.iter().filter(|line| line[0] == command).count()
    }

    pub fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }

    /// The processes whose open files were listed.
    pub fn fd_walks(&self) -> Vec<String> {
        let reads = self.reads.lock().unwrap();
        let pids = reads.iter().filter_map(|path| {
            let path = path.strip_prefix("dir /proc/")?;
            Some(path.strip_suffix("/fd")?.to_owned())
        });
        pids.collect()
    }

    pub fn discover(self) -> (Arc<PortDiscovery>, Arc<Self>) {
        let host = Arc::new(self);
        let (page, foreground, own, signal) = (
            Arc::clone(&host),
            Arc::clone(&host),
            Arc::clone(&host),
            Arc::clone(&host),
        );
        let discovery = PortDiscovery::new(PortDiscoveryServices {
            platform: host.platform.to_owned(),
            environment: host.environment.clone(),
            runner: Arc::new(process_runner::make(
                Arc::new(Spawner(Arc::clone(&host))),
                // The command is run by the name it was given.
                "linux",
                HashMap::new(),
                None,
            )),
            files: Arc::clone(&host) as Arc<dyn PortFiles>,
            get_web_page: Arc::new(move |url| {
                page.requests.lock().unwrap().push(url.clone());
                std::future::ready((page.on_page)(&url)).boxed()
            }),
            should_run_opportunistic_work: Arc::new(move || {
                std::future::ready(*foreground.foreground.lock().unwrap()).boxed()
            }),
            own_pids: Arc::new(move || own.own_pids.lock().unwrap().clone()),
            other_server: Arc::new(Node(Arc::clone(&host))),
            signal_group: Arc::new(move |group, kind| {
                signal.signals.lock().unwrap().push((group, kind));
                (signal.on_signal)(group, kind)
            }),
        });
        (Arc::new(discovery), host)
    }
}

impl PortFiles for Host {
    fn read(&self, path: &str) -> std::io::Result<String> {
        self.reads.lock().unwrap().push(format!("read {path}"));
        let files = self.files.lock().unwrap();
        let text = files.texts.get(path).cloned();
        text.unwrap_or(Err(ErrorKind::NotFound))
            .map_err(Error::from)
    }

    fn read_dir(&self, path: &str) -> std::io::Result<Vec<String>> {
        self.reads.lock().unwrap().push(format!("dir {path}"));
        let files = self.files.lock().unwrap();
        let entries = files.dirs.get(path).cloned();
        entries.ok_or_else(|| Error::from(ErrorKind::NotFound))
    }

    fn read_link(&self, path: &str) -> std::io::Result<String> {
        let files = self.files.lock().unwrap();
        let target = files.links.get(path).cloned();
        target.ok_or_else(|| Error::from(ErrorKind::NotFound))
    }
}

struct Node(Arc<Host>);

impl OtherServer for Node {
    fn state(&self) -> BoxFuture<'static, Option<OtherServerState>> {
        std::future::ready(self.0.node.lock().unwrap().clone()).boxed()
    }

    fn command_stop(
        &self,
        event: CommandStop,
        commands: Vec<AgentCommand>,
    ) -> BoxFuture<'static, bool> {
        self.0.node_stops.lock().unwrap().push((event, commands));
        std::future::ready(*self.0.node_takes_stops.lock().unwrap()).boxed()
    }
}

struct Spawner(Arc<Host>);

struct Child(i32, String);

impl ChildProcessHandle for Child {
    fn stdout(&self) -> BoxStream<'static, Result<Vec<u8>, Value>> {
        stream::iter([Ok(self.1.clone().into_bytes())]).boxed()
    }

    fn stderr(&self) -> BoxStream<'static, Result<Vec<u8>, Value>> {
        stream::empty().boxed()
    }

    fn write_stdin(&self, _input: Vec<u8>) -> BoxFuture<'static, Result<(), Value>> {
        std::future::ready(Ok(())).boxed()
    }

    fn exit_code(&self) -> BoxFuture<'static, Result<i32, Value>> {
        std::future::ready(Ok(self.0)).boxed()
    }
}

impl ChildProcessSpawner for Spawner {
    fn spawn(
        &self,
        command: String,
        args: Vec<String>,
        _cwd: Option<String>,
        _env: Option<HashMap<String, String>>,
        _extend_env: bool,
        _shell: bool,
        _force_kill_after_ms: u64,
    ) -> BoxFuture<'static, Result<Arc<dyn ChildProcessHandle>, Value>> {
        let line = std::iter::once(command.clone()).chain(args.iter().cloned());
        self.0.commands.lock().unwrap().push(line.collect());
        let child = match (self.0.on_command)(&command, &args) {
            Ok((code, stdout)) => Ok(Arc::new(Child(code, stdout)) as Arc<dyn ChildProcessHandle>),
            Err(tag) => Err(json!({
                "_tag": "PlatformError",
                "reason": { "_tag": tag },
                "message": format!("{tag}: ChildProcess.spawn"),
            })),
        };
        std::future::ready(child).boxed()
    }
}
