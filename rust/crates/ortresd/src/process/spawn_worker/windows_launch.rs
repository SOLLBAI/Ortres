//! Starts a Windows child that gets descriptors from 3 up, which `std::process` cannot pass on.
//! Everything else goes through `thread_worker::launch`; program lookup and batch files follow the
//! standard library here, so both ways start the same program with the same arguments.
#![allow(dead_code)]

use std::ffi::{OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt as _;
use std::os::windows::io::{AsHandle as _, OwnedHandle};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::ExitStatus;
use std::sync::Arc;
use std::task::{Context, Poll, ready};
use std::time::Duration;

use futures::FutureExt as _;
use ortres_shared::windows_system::windows_system32_path;
use ortres_winfd::{Launch, Process, push_argument};
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf, ReadHalf, WriteHalf};
use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
use tokio::sync::oneshot;
use tokio::time::Sleep;

use crate::spawn_worker::thread_worker::{Argument, CommandLine, ExtraPipe, Started};

/// What `child_process.spawn` was asked for.
pub(crate) struct Request<'a> {
    pub line: CommandLine,
    pub cwd: Option<&'a str>,
    pub env: Option<Vec<(OsString, OsString)>>,
    pub detached: bool,
    pub hide_window: bool,
    /// `options.stdio`: the kinds of descriptors 0 to 2.
    pub stdio: [&'a Value; 3],
    /// The descriptors from 3 up to pipe, ascending, and whether each is `"overlapped"`.
    pub extra: &'a [(usize, bool)],
}

pub(crate) struct FdChild {
    process: Arc<Process>,
    ended: oneshot::Receiver<io::Result<ExitStatus>>,
}

impl FdChild {
    /// Waits on a thread of its own, which ends with the child.
    fn new(process: Process) -> io::Result<Self> {
        let process = Arc::new(process);
        let (end, ended) = oneshot::channel();
        let waited = Arc::clone(&process);
        let waiting = std::thread::Builder::new()
            .name("ortres-child-wait".to_owned())
            .spawn(move || end.send(waited.wait()));
        if let Err(error) = waiting {
            let _ = process.kill();
            return Err(error);
        }
        Ok(Self { process, ended })
    }

    pub fn id(&self) -> u32 {
        self.process.id()
    }

    /// Cancel safe. Not to be called again once it has returned.
    pub async fn wait(&mut self) -> io::Result<ExitStatus> {
        (&mut self.ended)
            .await
            .unwrap_or_else(|_| Err(io::ErrorKind::BrokenPipe.into()))
    }

    pub fn start_kill(&self) -> io::Result<()> {
        self.process.kill()
    }
}

/// Needs a runtime.
pub(crate) fn start(request: &Request<'_>) -> io::Result<Started<FdChild>> {
    let child_path = request.env.as_ref().map(|env| {
        env.iter()
            .rev()
            .find(|(name, _)| name.eq_ignore_ascii_case("PATH"))
            .map(|(_, value)| value.clone())
            .unwrap_or_default()
    });
    let program = resolve_program(Path::new(&request.line.program), child_path.as_deref())?;
    let (application, command_line) = if is_batch_file(&program)? {
        let application = system32().join("cmd.exe");
        let line = batch_command_line(&program.to_string_lossy(), &request.line.args)?;
        (application, line)
    } else {
        (
            program,
            command_line(&request.line.program, &request.line.args)?,
        )
    };

    let mut descriptors: Vec<Option<OwnedHandle>> = Vec::new();
    let mut parents = Vec::new();
    for (fd, kind) in request.stdio.iter().enumerate() {
        let is_input = fd == 0;
        let (parent, child) = match kind.as_str() {
            Some("ignore") => {
                let nul = File::options()
                    .read(is_input)
                    .write(!is_input)
                    .open("NUL")?;
                (None, Some(nul.into()))
            }
            Some("inherit") => (None, own_stream(fd)),
            kind => {
                let (parent, child) = pipe(is_input, !is_input, kind == Some("overlapped"))?;
                (Some(parent), Some(child))
            }
        };
        parents.push(parent);
        descriptors.push(child);
    }
    let mut extra = Vec::new();
    for &(fd, overlapped) in request.extra {
        let (parent, child) = pipe(true, true, overlapped)?;
        descriptors.resize_with(fd, || None);
        descriptors.push(Some(child));
        extra.push(extra_pipe(fd, parent)?);
    }
    let descriptors: Vec<_> = descriptors
        .iter()
        .map(|descriptor| descriptor.as_ref().map(|handle| handle.as_handle()))
        .collect();
    let process = Launch {
        application: &application,
        command_line: &command_line,
        cwd: request.cwd.map(Path::new),
        environment: request.env.as_deref(),
        detached: request.detached,
        hide_window: request.hide_window,
        descriptors: &descriptors,
    }
    .spawn()?;

    let mut parents = parents.into_iter();
    let mut parent = || parents.next().flatten();
    let stdin = parent().map(|pipe| Box::new(pipe) as Box<dyn AsyncWrite + Send + Unpin>);
    let stdout = parent().map(|pipe| Box::new(pipe) as Box<dyn AsyncRead + Send + Unpin>);
    let stderr = parent().map(|pipe| Box::new(pipe) as Box<dyn AsyncRead + Send + Unpin>);
    Ok(Started {
        child: FdChild::new(process)?,
        stdin,
        stdout,
        stderr,
        extra,
    })
}

/// This process's standard stream, or nothing when it has none, as in a windowed app.
fn own_stream(fd: usize) -> Option<OwnedHandle> {
    match fd {
        0 => io::stdin().as_handle().try_clone_to_owned(),
        1 => io::stdout().as_handle().try_clone_to_owned(),
        _ => io::stderr().as_handle().try_clone_to_owned(),
    }
    .ok()
}

/// A connected pipe: this side's end, and the child's, which it can read and write as given.
/// As in libuv, only `"overlapped"` makes the child's end overlapped.
fn pipe(
    readable: bool,
    writable: bool,
    overlapped: bool,
) -> io::Result<(NamedPipeServer, OwnedHandle)> {
    const FILE_READ_ATTRIBUTES: u32 = 0x80;
    const FILE_WRITE_ATTRIBUTES: u32 = 0x100;
    const GENERIC_READ: u32 = 0x8000_0000;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const FILE_FLAG_OVERLAPPED: u32 = 0x4000_0000;

    let name = format!(
        r"\\.\pipe\ortres-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4()
    );
    let server = ServerOptions::new()
        .access_inbound(writable)
        .access_outbound(readable)
        .first_pipe_instance(true)
        .max_instances(1)
        .create(&name)?;
    let read = if readable {
        GENERIC_READ
    } else {
        FILE_READ_ATTRIBUTES
    };
    let write = if writable {
        GENERIC_WRITE
    } else {
        FILE_WRITE_ATTRIBUTES
    };
    let child = OpenOptions::new()
        .access_mode(read | write)
        .custom_flags(if overlapped { FILE_FLAG_OVERLAPPED } else { 0 })
        .open(&name)?;
    // The other end is open already, so this has nothing to wait for.
    server
        .connect()
        .now_or_never()
        .unwrap_or_else(|| Err(io::ErrorKind::NotConnected.into()))?;
    Ok((server, child.into()))
}

fn extra_pipe(fd: usize, pipe: NamedPipeServer) -> io::Result<ExtraPipe> {
    let flushed = File::from(pipe.as_handle().try_clone_to_owned()?);
    let (reader, writer) = tokio::io::split(pipe);
    let (end, ended) = oneshot::channel();
    Ok(ExtraPipe {
        fd,
        reader: Box::new(DuplexReader {
            pipe: reader,
            ended: Some(ended),
            idle: None,
        }),
        writer: Box::new(DuplexWriter {
            pipe: writer,
            end: Some((flushed, end)),
        }),
    })
}

/// A Windows pipe cannot close one direction only. libuv closes the whole pipe once the child has
/// read everything and sent nothing for this long.
const EOF_TIMEOUT: Duration = Duration::from_millis(50);

struct DuplexReader {
    pipe: ReadHalf<NamedPipeServer>,
    /// `None` once the child has read all that was written.
    ended: Option<oneshot::Receiver<()>>,
    idle: Option<Pin<Box<Sleep>>>,
}

impl AsyncRead for DuplexReader {
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if let Poll::Ready(read) = Pin::new(&mut self.pipe).poll_read(context, buffer) {
            self.idle = None;
            return Poll::Ready(read);
        }
        if let Some(ended) = &mut self.ended {
            let _ = ready!(Pin::new(ended).poll(context));
            self.ended = None;
        }
        let idle = self
            .idle
            .get_or_insert_with(|| Box::pin(tokio::time::sleep(EOF_TIMEOUT)));
        idle.as_mut().poll(context).map(Ok)
    }
}

struct DuplexWriter {
    pipe: WriteHalf<NamedPipeServer>,
    end: Option<(File, oneshot::Sender<()>)>,
}

impl AsyncWrite for DuplexWriter {
    fn poll_write(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.pipe).poll_write(context, bytes)
    }

    fn poll_flush(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.pipe).poll_flush(context)
    }

    /// Flushing blocks until the child has read everything, so not on the runtime's threads, which
    /// a child that never reads would keep from stopping. It ends with the child at the latest.
    fn poll_shutdown(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        if let Some((pipe, end)) = self.end.take() {
            std::thread::Builder::new()
                .name("ortres-pipe-flush".to_owned())
                .spawn(move || {
                    let _ = pipe.sync_all();
                    drop(pipe);
                    let _ = end.send(());
                })?;
        }
        Poll::Ready(Ok(()))
    }
}

fn system32() -> PathBuf {
    let path = windows_system32_path(&|name| std::env::var(name).ok(), "");
    PathBuf::from(path)
}

/// Where the standard library finds a program: a path as given, with `.exe` added if that exists;
/// a bare name in the child's `PATH`, beside this executable, in the system folders and in this
/// process's `PATH`. Unlike CreateProcess, never in the current folder.
fn resolve_program(program: &Path, child_path: Option<&OsStr>) -> io::Result<PathBuf> {
    let text = program.as_os_str().to_string_lossy();
    if text.is_empty() || text.ends_with(['/', '\\']) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "program path has no file name",
        ));
    }
    let with_exe = || {
        let mut name = program.as_os_str().to_owned();
        name.push(".exe");
        PathBuf::from(name)
    };
    if text.contains(['/', '\\', ':']) {
        let has_exe = program
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("exe"));
        let found = if has_exe {
            None
        } else {
            Some(with_exe()).filter(|path| path.exists())
        };
        return Ok(found.unwrap_or_else(|| program.to_owned()));
    }
    let name = if text.contains('.') {
        program.to_owned()
    } else {
        with_exe()
    };
    let own_path = std::env::var_os("PATH").unwrap_or_default();
    let system = system32();
    let own_folder = std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(Path::to_owned));
    std::env::split_paths(child_path.unwrap_or_default())
        .filter(|folder| !folder.as_os_str().is_empty())
        .chain(own_folder)
        .chain([system.clone()])
        .chain(system.parent().map(Path::to_owned))
        .chain(std::env::split_paths(&own_path).filter(|folder| !folder.as_os_str().is_empty()))
        .map(|folder| folder.join(&name))
        .find(|path| path.exists())
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "program not found"))
}

fn is_batch_file(program: &Path) -> io::Result<bool> {
    // Resolves trailing dots and spaces, which Windows ignores in a name.
    let program = std::path::absolute(program)?;
    Ok(program.extension().is_some_and(|extension| {
        extension.eq_ignore_ascii_case("bat") || extension.eq_ignore_ascii_case("cmd")
    }))
}

fn command_line(program: &str, args: &[Argument]) -> io::Result<OsString> {
    if program.contains('"') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "program path contains a quote",
        ));
    }
    let mut line = OsString::from(format!("\"{program}\""));
    for arg in args {
        match arg {
            Argument::Quoted(arg) => push_argument(&mut line, OsStr::new(arg), false),
            Argument::Raw(arg) => push_argument(&mut line, OsStr::new(arg), true),
        }
    }
    Ok(line)
}

/// The standard library's `make_bat_command_line`: cmd.exe reads its line by its own rules, and
/// quoting made for other programs lets an argument run commands.
fn batch_command_line(script: &str, args: &[Argument]) -> io::Result<OsString> {
    let refuse = |message: &str| Err(io::Error::new(io::ErrorKind::InvalidInput, message));
    if script.contains(['"', '^', '%']) || script.ends_with('\\') {
        return refuse("batch file path holds characters cmd.exe acts on");
    }
    let mut line = format!("cmd.exe /e:ON /v:OFF /d /c \"\"{script}\"");
    for arg in args {
        line.push(' ');
        match arg {
            // cmd.exe would end the line there.
            Argument::Quoted(arg) if arg.contains(['\r', '\n']) => {
                return refuse("batch file argument holds a line break");
            }
            Argument::Quoted(arg) => push_batch_argument(&mut line, arg),
            Argument::Raw(arg) => line.push_str(arg),
        }
    }
    line.push('"');
    Ok(line.into())
}

fn push_batch_argument(line: &mut String, arg: &str) {
    const UNQUOTED: &str = r"#$*+-./:?@\_";
    let needs_quotes = |character: char| {
        (character.is_ascii()
            && !character.is_ascii_alphanumeric()
            && !UNQUOTED.contains(character))
            || ('\u{80}'..='\u{9f}').contains(&character)
    };
    let quote = arg.is_empty() || arg.ends_with('\\') || arg.contains(needs_quotes);
    if quote {
        line.push('"');
    }
    let mut backslashes = 0;
    for character in arg.chars() {
        if character == '\\' {
            backslashes += 1;
        } else {
            if character == '"' {
                line.extend(std::iter::repeat_n('\\', backslashes));
                line.push('"');
            } else if character == '%' {
                // Keeps cmd.exe from expanding %NAME%: `%cd:~,%` expands to nothing.
                line.push_str("%%cd:~,");
            }
            backslashes = 0;
        }
        line.push(character);
    }
    if quote {
        line.extend(std::iter::repeat_n('\\', backslashes));
        line.push('"');
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use serde_json::{Map, json};
    use tokio::io::AsyncReadExt as _;

    use super::*;
    use crate::spawn_worker::thread_worker::{Running, launch, start as start_command};

    /// Output of `command` started by the standard library, and by this module because of an
    /// unused descriptor 3.
    async fn both_ways(command: &str, args: &[&str], options: &Value) -> [String; 2] {
        let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
        let mut options: Map<String, Value> = options.as_object().unwrap().clone();
        let mut outputs = Vec::new();
        for stdio in [
            json!(["ignore", "pipe", "ignore"]),
            json!(["ignore", "pipe", "ignore", "pipe"]),
        ] {
            let is_native = stdio.as_array().unwrap().len() == 3;
            options.insert("stdio".to_owned(), stdio);
            let started = start_command(command, &args, &options);
            let mut started = started.unwrap_or_else(|error| panic!("{}", error.message));
            assert_eq!(matches!(started.child, Running::Native(_)), is_native);
            let mut output = Vec::new();
            let mut stdout = started.stdout.take().unwrap();
            stdout.read_to_end(&mut output).await.unwrap();
            started.child.wait().await.unwrap();
            outputs.push(String::from_utf8_lossy(&output).into_owned());
        }
        outputs.try_into().unwrap()
    }

    fn with_descriptor() -> Map<String, Value> {
        let options = json!({ "stdio": ["ignore", "ignore", "ignore", "pipe"] });
        options.as_object().unwrap().clone()
    }

    #[tokio::test]
    async fn a_batch_file_gets_the_line_the_standard_library_writes() {
        let folder = tempfile::tempdir().unwrap();
        let script = folder.path().join("show args.cmd");
        std::fs::write(&script, "@echo [%*]\r\n").unwrap();
        let script = script.to_string_lossy();
        for args in [
            &["plain", "two words", "", r"ends\", r"ends in\", "a=b;c,d"][..],
            &["&calc", "a&b", "|x", "a^b", "<in", ">out", "(x)", "!PATH!"],
            &["%PATH%", "%CMDCMDLINE:~-1%&echo pwned", "\"&echo pwned"],
            &[r#"say "hi""#, r#"back\"slash"#, r#"\\"&echo pwned&""#],
            &["tiếng việt", "\u{85}"],
        ] {
            let [native, with_fds] = both_ways(&script, args, &json!({})).await;
            assert!(native.starts_with('['), "{args:?} {native}");
            assert_eq!(with_fds, native);
            // Windows ignores the ending, so this is a batch file too, but cmd.exe finds none.
            let dotted = format!("{script}. .");
            let [native, with_fds] = both_ways(&dotted, args, &json!({})).await;
            assert_eq!([native, with_fds], ["", ""]);
        }
        for hostile in ["line\r&echo pwned", "line\n&echo pwned", "nul\0"] {
            let args = [hostile.to_owned()];
            let native = launch(&script, &args, &Map::new(), |_, _| Ok(()));
            let with_fds = start_command(&script, &args, &with_descriptor());
            assert_eq!(
                with_fds.err().unwrap().rest["code"],
                native.err().unwrap().rest["code"]
            );
        }
        for script in ["a%PATH%.cmd", "a^.cmd", "a\".cmd", "a.cmd\\"] {
            assert!(batch_command_line(script, &[]).is_err());
        }
        // Nothing an argument holds may run.
        let hostile = "\"&echo pwned&\"";
        let [_, output] = both_ways(&script, &[hostile], &json!({})).await;
        assert!(!output.lines().any(|line| line.trim() == "pwned"));
    }

    #[tokio::test]
    async fn starts_the_same_program_with_the_same_arguments() {
        let show = "process.stdout.write(JSON.stringify([process.execPath, process.argv.slice(1), process.env.ORTRES_X, process.cwd()]))";
        let folder = tempfile::tempdir().unwrap();
        let folder = folder.path().to_string_lossy();
        let path = std::env::var("PATH").unwrap();
        let root = std::env::var("SystemRoot").unwrap();
        let env = json!({ "Path": path, "ORTRES_X": "é \"x\"", "SystemRoot": root });
        for (args, options) in [
            (
                &["-e", show, "--", "a b", r#"c"d"#, r"e\", "", r#"f\\"g h\"#][..],
                json!({ "cwd": folder, "env": env, "windowsHide": true }),
            ),
            (
                &["-e", "\"process.stdout.write('raw')\""],
                json!({ "windowsVerbatimArguments": true }),
            ),
            (&["-p", "1+1", "&", "echo", "two"], json!({ "shell": true })),
        ] {
            let [native, with_fds] = both_ways("node", args, &options).await;
            assert!(!native.is_empty());
            assert_eq!(with_fds, native);
        }
    }

    #[tokio::test]
    async fn fails_like_the_standard_library() {
        for (command, args) in [
            ("t3-missing-command-25245", ["x"]),
            (r"C:\t3-missing\command.exe", ["x"]),
            ("node", ["nul\0"]),
            ("", ["x"]),
        ] {
            let args = args.map(str::to_owned);
            let native = launch(command, &args, &Map::new(), |_, _| Ok(()));
            let with_fds = start_command(command, &args, &with_descriptor());
            let (native, with_fds) = (native.err().unwrap(), with_fds.err().unwrap());
            assert_eq!(with_fds.message, native.message);
            assert_eq!(with_fds.rest["code"], native.rest["code"]);
        }
    }
}
