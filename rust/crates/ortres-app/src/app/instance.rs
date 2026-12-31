//! One running app for each data folder. A second start asks the first to show its window, and ends.

use std::fs::{File, OpenOptions, TryLockError};
use std::io::{Read as _, Write as _};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ortres_client::thread_commands::uuid_v4;
use ortres_shared::atomic_write::write_file_string_atomically;
use serde::{Deserialize, Serialize};

use super::activation::Workspace;

const LOCK: &str = "app.lock";
const ADDRESS: &str = "app.json";
/// An app that quits may still be stopping its server.
const PATIENCE: Duration = Duration::from_secs(30);
const RETRY: Duration = Duration::from_millis(200);
const ANSWER_TIMEOUT: Duration = Duration::from_secs(2);
const ACCEPTED: &str = "ok\n";
/// More than the longest message: the old app took requests of 64 KiB.
const LONGEST: usize = 64 * 1024 + 128;

/// The exit code of a start that another app of the same data folder took over, or one that could
/// not tell. It says nothing about whether this version works.
pub const HANDED_OVER: u8 = 75;

#[derive(Debug, thiserror::Error)]
pub enum InstanceError {
    #[error("Could not use the data folder: {0}")]
    Io(#[from] std::io::Error),
    #[error("Ortres already runs with this data folder, but does not answer")]
    Silent,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    Open,
    /// From a start without a window: the running app is enough.
    Stay,
    Quit,
    /// Shows a folder of this machine as a project.
    Workspace(Workspace),
}

impl Request {
    fn line(&self) -> std::io::Result<String> {
        Ok(match self {
            Self::Open => "open".to_owned(),
            Self::Stay => "stay".to_owned(),
            Self::Quit => "quit".to_owned(),
            Self::Workspace(workspace) => {
                format!("workspace {}", serde_json::to_string(workspace)?)
            }
        })
    }

    fn of_line(line: &str) -> Option<Self> {
        match line {
            "open" => Some(Self::Open),
            "stay" => Some(Self::Stay),
            "quit" => Some(Self::Quit),
            _ => Workspace::parse(line.strip_prefix("workspace ")?).map(Self::Workspace),
        }
    }
}

/// How to reach the running app. The token keeps other users of the machine out: they cannot read
/// the data folder.
#[derive(Serialize, Deserialize)]
struct Address {
    port: u16,
    token: String,
    pid: u32,
}

/// Being the one app of a data folder, until it is dropped.
pub struct Instance {
    address_file: PathBuf,
    listener: Option<TcpListener>,
    token: String,
    _lock: File,
}

pub enum Claim {
    First(Instance),
    HandedOver,
}

fn open_lock(home: &Path) -> std::io::Result<File> {
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(home.join(LOCK))
}

fn try_lock(file: &File) -> std::io::Result<bool> {
    match file.try_lock() {
        Ok(()) => Ok(true),
        Err(TryLockError::WouldBlock) => Ok(false),
        Err(TryLockError::Error(error)) => Err(error),
    }
}

/// Becomes the app of `home`, or hands `request` to the running one.
pub fn claim(home: &Path, request: &Request) -> Result<Claim, InstanceError> {
    std::fs::create_dir_all(home)?;
    let lock = open_lock(home)?;
    let deadline = Instant::now() + PATIENCE;
    while !try_lock(&lock)? {
        if ask(home, request).unwrap_or(false) {
            return Ok(Claim::HandedOver);
        }
        if Instant::now() >= deadline {
            return Err(InstanceError::Silent);
        }
        std::thread::sleep(RETRY);
    }
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let token = uuid_v4().map_err(std::io::Error::other)?;
    let address = Address {
        port: listener.local_addr()?.port(),
        token: token.clone(),
        pid: std::process::id(),
    };
    let address_file = home.join(ADDRESS);
    let text = serde_json::to_string(&address).map_err(std::io::Error::from)?;
    write_file_string_atomically(&address_file, &text)?;
    Ok(Claim::First(Instance {
        address_file,
        listener: Some(listener),
        token,
        _lock: lock,
    }))
}

/// Has the running app of `home` quit, and waits until its server has stopped too.
pub fn quit(home: &Path) -> Result<(), InstanceError> {
    if !home.join(LOCK).is_file() {
        return Ok(());
    }
    let lock = open_lock(home)?;
    let deadline = Instant::now() + PATIENCE;
    let mut asked = false;
    while !try_lock(&lock)? {
        asked = asked || ask(home, &Request::Quit).unwrap_or(false);
        if Instant::now() >= deadline {
            return Err(InstanceError::Silent);
        }
        std::thread::sleep(RETRY);
    }
    Ok(())
}

/// Whether the running app took the request.
fn ask(home: &Path, request: &Request) -> std::io::Result<bool> {
    let address: Address = serde_json::from_str(&std::fs::read_to_string(home.join(ADDRESS))?)?;
    let mut stream =
        TcpStream::connect_timeout(&(Ipv4Addr::LOCALHOST, address.port).into(), ANSWER_TIMEOUT)?;
    stream.set_read_timeout(Some(ANSWER_TIMEOUT))?;
    stream.write_all(message(&address.token, request)?.as_bytes())?;
    let mut answer = String::new();
    stream
        .take(ACCEPTED.len() as u64)
        .read_to_string(&mut answer)?;
    Ok(answer == ACCEPTED)
}

fn message(token: &str, request: &Request) -> std::io::Result<String> {
    Ok(format!("{token} {}\n", request.line()?))
}

impl Instance {
    /// Hands the requests of later starts to `take`, which says whether it still can. Those that
    /// came before are waiting.
    pub fn listen(
        &mut self,
        take: impl Fn(Request) -> bool + Send + 'static,
    ) -> std::io::Result<()> {
        let Some(listener) = self.listener.take() else {
            return Ok(());
        };
        let token = self.token.clone();
        std::thread::Builder::new()
            .name("later starts".to_owned())
            .spawn(move || {
                for stream in listener.incoming() {
                    match stream {
                        Ok(stream) => {
                            // Whoever asked has gone, or was no app.
                            let _ = answer(stream, &token, &take);
                        }
                        Err(_) => std::thread::sleep(RETRY),
                    }
                }
            })
            .map(drop)
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.address_file);
    }
}

fn answer(
    mut stream: TcpStream,
    token: &str,
    take: &impl Fn(Request) -> bool,
) -> std::io::Result<()> {
    stream.set_read_timeout(Some(ANSWER_TIMEOUT))?;
    let deadline = Instant::now() + ANSWER_TIMEOUT;
    let mut asked = Vec::new();
    let mut part = [0; 1024];
    while !asked.contains(&b'\n') && asked.len() < LONGEST && Instant::now() < deadline {
        let count = stream.read(&mut part)?;
        if count == 0 {
            break;
        }
        asked.extend_from_slice(part.get(..count).unwrap_or_default());
    }
    let request = std::str::from_utf8(&asked)
        .ok()
        .and_then(|asked| asked.split_once('\n'))
        .and_then(|(line, _)| line.strip_prefix(token)?.strip_prefix(' '))
        .and_then(Request::of_line);
    if request.is_some_and(take) {
        stream.write_all(ACCEPTED.as_bytes())?;
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::mpsc::channel;

    use super::*;

    struct Folder(PathBuf);

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn folder() -> Folder {
        Folder(std::env::temp_dir().join(format!("ortres-native-{}", uuid_v4().unwrap())))
    }

    fn first(home: &Path) -> Instance {
        match claim(home, &Request::Open).unwrap() {
            Claim::First(instance) => instance,
            Claim::HandedOver => panic!("another app has it"),
        }
    }

    #[test]
    fn a_second_start_opens_the_window_of_the_first() {
        let home = folder();
        let mut instance = first(&home.0);
        let (sender, requests) = channel();
        instance
            .listen(move |request| sender.send(request).is_ok())
            .unwrap();
        for request in [Request::Open, Request::Stay] {
            let second = claim(&home.0, &request).unwrap();
            assert!(matches!(second, Claim::HandedOver));
            assert_eq!(requests.recv().unwrap(), request);
        }
        drop(instance);
        assert!(!home.0.join(ADDRESS).exists());
        first(&home.0);
    }

    #[test]
    fn quitting_waits_for_the_first_app_to_end() {
        let home = folder();
        quit(&home.0).unwrap();
        assert!(!home.0.exists());
        let mut instance = first(&home.0);
        let (sender, requests) = channel();
        instance
            .listen(move |request| sender.send(request).is_ok())
            .unwrap();
        let app = std::thread::spawn(move || {
            let request = requests.recv().unwrap();
            drop(instance);
            request
        });
        quit(&home.0).unwrap();
        assert_eq!(app.join().unwrap(), Request::Quit);
    }

    #[test]
    fn a_start_during_the_quit_becomes_the_next_app() {
        let home = folder();
        let mut instance = first(&home.0);
        instance.listen(|_| false).unwrap();
        let ending = std::thread::spawn(move || {
            std::thread::sleep(RETRY * 3);
            drop(instance);
        });
        first(&home.0);
        ending.join().unwrap();
    }

    #[test]
    fn a_stranger_is_not_heard() {
        let home = folder();
        let mut instance = first(&home.0);
        let (sender, requests) = channel();
        instance
            .listen(move |request| sender.send(request).is_ok())
            .unwrap();
        let text = std::fs::read_to_string(home.0.join(ADDRESS)).unwrap();
        let address: Address = serde_json::from_str(&text).unwrap();
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, address.port)).unwrap();
        stream
            .write_all(message("guess", &Request::Quit).unwrap().as_bytes())
            .unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        assert_eq!(answer, "");
        assert!(requests.try_recv().is_err());
    }

    #[test]
    fn a_folder_to_open_arrives_whole_and_anything_else_does_not() {
        let home = folder();
        let mut instance = first(&home.0);
        let (sender, requests) = channel();
        instance
            .listen(move |request| sender.send(request).is_ok())
            .unwrap();
        let long = home.0.join("shop".repeat(100));
        let request = Request::Workspace(Workspace::of(&long).unwrap());
        assert!(ask(&home.0, &request).unwrap());
        assert_eq!(requests.recv().unwrap(), request);
        let text = std::fs::read_to_string(home.0.join(ADDRESS)).unwrap();
        let address: Address = serde_json::from_str(&text).unwrap();
        let too_long = "a".repeat(LONGEST);
        for line in ["run calc", "workspace {}", "open now", &too_long] {
            let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, address.port)).unwrap();
            // The app may close before all of it is written.
            let _ = stream.write_all(format!("{} {line}\n", address.token).as_bytes());
            let mut answer = String::new();
            let _ = stream.read_to_string(&mut answer);
            assert_eq!(answer, "");
        }
        assert!(requests.try_recv().is_err());
    }
}
