//! Real pseudo terminals with the system's own shell.

use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

use super::NativePty;
#[cfg(unix)]
use super::output_of;
use crate::terminal_pty::{PtyAdapter, PtyEvent, PtyProcess, PtySignal, PtySpawn, Utf8Stream};
use crate::terminal_shell::is_retryable_spawn_error;
#[cfg(unix)]
use portable_pty::{PtySize, native_pty_system};
#[cfg(unix)]
use std::io::Read;

const PATIENCE: Duration = Duration::from_secs(20);

#[cfg(windows)]
const SHELL: &str = "cmd.exe";
#[cfg(unix)]
const SHELL: &str = "/bin/sh";

fn spawn_of(shell: &str, args: &[&str], cwd: &std::path::Path) -> PtySpawn {
    let kept = ["PATH", "SystemRoot", "ComSpec", "TEMP"];
    let env = kept.iter().filter_map(|name| {
        let value = std::env::var(name).ok()?;
        Some(((*name).to_owned(), value))
    });
    PtySpawn {
        shell: shell.to_owned(),
        args: args.iter().map(|arg| (*arg).to_owned()).collect(),
        cwd: cwd.to_string_lossy().into_owned(),
        cols: 80,
        rows: 24,
        env: env.collect(),
    }
}

struct Terminal {
    process: std::sync::Arc<dyn PtyProcess>,
    events: Receiver<PtyEvent>,
    output: String,
}

impl Terminal {
    fn start(args: &[&str]) -> Self {
        let spawn = spawn_of(SHELL, args, &std::env::temp_dir());
        let process = NativePty.spawn(&spawn).unwrap();
        let (sender, events) = channel();
        process.listen(Box::new(move |event| {
            // The test may be over.
            let _ = sender.send(event);
        }));
        Self {
            process,
            events,
            output: String::new(),
        }
    }

    fn read_until(&mut self, text: &str) {
        while !self.output.contains(text) {
            match self.events.recv_timeout(PATIENCE) {
                Ok(PtyEvent::Data(data)) => self.output.push_str(&data),
                other => panic!("no {text:?}: {other:?} after {:?}", self.output),
            }
        }
    }

    /// Reads to the end and returns the exit code and signal.
    fn exit(&mut self) -> (Option<i64>, Option<i64>) {
        loop {
            match self.events.recv_timeout(PATIENCE) {
                Ok(PtyEvent::Data(data)) => self.output.push_str(&data),
                Ok(PtyEvent::Exit { exit_code, signal }) => return (exit_code, signal),
                Err(error) => panic!("no exit: {error} after {:?}", self.output),
            }
        }
    }
}

#[cfg(windows)]
fn run(script: &str) -> Terminal {
    Terminal::start(&["/d", "/c", script])
}

#[cfg(unix)]
fn run(script: &str) -> Terminal {
    Terminal::start(&["-c", script])
}

/// Nothing answers the terminal here, as with a setup script no one watches.
#[test]
fn shows_output_with_no_viewer_and_reports_the_exit_code() {
    let mut terminal = run("echo hello&& exit 7");
    let (exit_code, signal) = terminal.exit();
    assert!(terminal.output.contains("hello"), "{:?}", terminal.output);
    assert!(!terminal.output.contains("\u{1b}[6n"));
    assert_eq!(exit_code, Some(7));
    assert_eq!(signal, if cfg!(windows) { None } else { Some(0) });
}

#[test]
fn keeps_all_output_of_a_process_that_exits_at_once() {
    #[cfg(windows)]
    let mut terminal = run("for /l %i in (1,1,2000) do @echo line%i");
    #[cfg(unix)]
    let mut terminal = run("i=1; while [ $i -le 2000 ]; do echo line$i; i=$((i+1)); done");
    terminal.exit();
    assert!(terminal.output.contains("line2000"));
}

#[test]
fn takes_input_and_ignores_what_comes_after_the_exit() {
    let mut terminal = Terminal::start(&[]);
    terminal.process.resize(100, 30).unwrap();
    terminal.process.write(b"echo ty&&echo ped\r").unwrap();
    terminal.read_until("ped");
    terminal.process.write(b"exit\r").unwrap();
    terminal.exit();
    terminal.process.resize(80, 24).unwrap();
    terminal.process.write(b"late").unwrap();
    terminal.process.kill(PtySignal::Kill).unwrap();
}

#[test]
fn a_kill_ends_the_shell() {
    let mut terminal = Terminal::start(&[]);
    terminal.process.kill(PtySignal::Kill).unwrap();
    let (_, signal) = terminal.exit();
    assert_eq!(signal, if cfg!(windows) { None } else { Some(9) });
}

#[cfg(windows)]
#[test]
fn a_kill_ends_what_the_shell_started() {
    use sysinfo::{Pid, ProcessesToUpdate, System};

    // The child says it is ready, so it is there when it is looked for.
    let mut terminal = run("cmd.exe /d /c echo ready^& pause");
    terminal.read_until("ready");
    let mut system = System::new();
    system.refresh_processes(ProcessesToUpdate::All, true);
    let shell = Some(Pid::from_u32(terminal.process.pid()));
    let child = (system.processes().values()).find(|process| process.parent() == shell);
    let child = child.unwrap().pid();
    terminal.process.kill(PtySignal::Terminate).unwrap();
    terminal.exit();
    // What a shutdown waits for: the console is closed, which ends the programs attached to it.
    assert!(NativePty.wait_closed(PATIENCE));
    if let Some(process) = system.process(child) {
        process.wait();
    }
    system.refresh_processes(ProcessesToUpdate::All, true);
    assert!(system.process(child).is_none());
}

#[test]
fn a_missing_shell_lets_the_next_one_be_tried() {
    let folder = tempfile::tempdir().unwrap();
    let missing = folder
        .path()
        .join("no-such-shell")
        .to_string_lossy()
        .into_owned();
    let spawn = spawn_of(&missing, &[], folder.path());
    let error = NativePty.spawn(&spawn).map(drop).unwrap_err();
    assert!(is_retryable_spawn_error(&error), "{error}");
}

/// A program in the folder the terminal starts in is not taken for one of the same name.
#[cfg(windows)]
#[test]
fn a_bare_name_is_never_taken_from_the_project_folder() {
    let folder = tempfile::tempdir().unwrap();
    std::fs::write(folder.path().join("planted-shell.exe"), b"MZ").unwrap();
    let mut spawn = spawn_of("planted-shell.exe", &[], folder.path());
    spawn
        .env
        .retain(|(name, _)| !name.eq_ignore_ascii_case("PATH"));
    spawn.env.push(("PATH".to_owned(), ".".to_owned()));
    let error = NativePty.spawn(&spawn).map(drop).unwrap_err();
    assert_eq!(error, "File not found: planted-shell.exe");
}

#[cfg(unix)]
#[test]
fn reports_the_signal_that_ended_the_process() {
    let mut terminal = run("kill -TERM $$");
    assert_eq!(terminal.exit(), (Some(0), Some(15)));
}

#[test]
fn keeps_a_character_cut_between_two_reads() {
    let mut decoder = Utf8Stream::default();
    let bytes = "é名😀".as_bytes();
    let text: String = bytes.iter().map(|byte| decoder.decode(&[*byte])).collect();
    assert_eq!(text, "é名😀");
    assert_eq!(decoder.decode(b"a\xffb"), "a\u{fffd}b");
}

#[cfg(unix)]
#[test]
fn output_ends_after_the_process_while_the_terminal_stays_open() {
    let pair = native_pty_system().openpty(PtySize::default()).unwrap();
    let (mut reader, ended) = output_of(pair.master.as_ref()).unwrap();
    drop(ended);
    // The open far end stands for a job the process left behind.
    assert_eq!(reader.read(&mut [0; 16]).unwrap(), 0);
    drop(pair.slave);
}

/// A program asking to go on must not be answered by the user closing the terminal.
#[cfg(unix)]
#[test]
fn closing_the_terminal_types_nothing() {
    let folder = tempfile::tempdir().unwrap();
    // Raw, so that every byte is recorded as it is. `cat` reads until the hangup, which Linux
    // reports to it as an error.
    let script = "stty raw -echo; trap '' HUP; echo ready; cat > typed; exit 0";
    let spawn = spawn_of(SHELL, &["-c", script], folder.path());
    let process = NativePty.spawn(&spawn).unwrap();
    let (sender, events) = channel();
    process.listen(Box::new(move |event| {
        // The test may be over.
        let _ = sender.send(event);
    }));
    let mut terminal = Terminal {
        process,
        events,
        output: String::new(),
    };
    terminal.read_until("ready");
    terminal.process.write(b"typed").unwrap();
    terminal.process.close();
    assert_eq!(terminal.exit(), (Some(0), Some(0)));
    assert_eq!(
        std::fs::read(folder.path().join("typed")).unwrap(),
        b"typed"
    );
}

#[test]
fn waiting_for_closes_ends_with_the_last_one() {
    let closing = super::Closing {
        open: std::sync::Mutex::new(0),
        none: std::sync::Condvar::new(),
    };
    let one = closing.start();
    assert!(!closing.wait(Duration::ZERO));
    std::thread::scope(|scope| {
        scope.spawn(move || drop(one));
        assert!(closing.wait(PATIENCE));
    });
}
