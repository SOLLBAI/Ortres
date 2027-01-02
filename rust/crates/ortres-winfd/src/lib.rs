//! File descriptors from 3 up across a Windows process start.
//!
//! The C runtime, and with it Node and Chrome, reads them from a table that travels in
//! `STARTUPINFOW::lpReserved2`. The standard library can neither fill nor read it. This is the
//! only crate in the workspace that may hold `unsafe`, so the few other Windows calls without a
//! safe way are here too; on other systems it is empty.
#![cfg(windows)]

mod dll_search;
mod file_change;
mod window_picture;

pub use dll_search::restrict_dll_search;
pub use file_change::{FileChange, file_change};
pub use window_picture::{WindowPicture, active_window_picture};

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::windows::ffi::{OsStrExt as _, OsStringExt as _};
use std::os::windows::io::{
    AsHandle as _, AsRawHandle as _, BorrowedHandle, FromRawHandle as _, OwnedHandle,
};
use std::os::windows::process::ExitStatusExt as _;
use std::path::Path;
use std::process::ExitStatus;
use std::ptr::{null, null_mut};
use std::sync::{Mutex, PoisonError};

use windows_sys::Win32::Foundation::{
    DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE, HANDLE_FLAG_INHERIT, SetHandleInformation,
    WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_TYPE_DISK, FILE_TYPE_PIPE, FILE_TYPE_UNKNOWN, GetFileType,
};
use windows_sys::Win32::System::Threading::{
    CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, CreateProcessW,
    DETACHED_PROCESS, DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT,
    GetCurrentProcess, GetExitCodeProcess, GetStartupInfoW, INFINITE,
    InitializeProcThreadAttributeList, PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROCESS_INFORMATION,
    STARTF_USESTDHANDLES, STARTUPINFOEXW, STARTUPINFOW, TerminateProcess,
    UpdateProcThreadAttribute, WaitForSingleObject,
};

/// Flags of the C runtime's descriptor table.
const FOPEN: u8 = 0x01;
const FPIPE: u8 = 0x08;
const FDEV: u8 = 0x40;

/// libuv's limit.
const MAX_DESCRIPTORS: usize = 255;

const COUNT_SIZE: usize = size_of::<i32>();
const HANDLE_SIZE: usize = size_of::<isize>();
const CLOSED: Descriptor = Descriptor {
    flags: 0,
    handle: -1,
};

/// One entry of the table. The handle is a plain number until something duplicates it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Descriptor {
    flags: u8,
    handle: isize,
}

/// The table: an `int` count, a flag byte for each descriptor, then the handles, unaligned.
fn encode(descriptors: &[Descriptor]) -> io::Result<Vec<u8>> {
    let count = i32::try_from(descriptors.len()).map_err(io::Error::other)?;
    let mut block = count.to_ne_bytes().to_vec();
    block.extend(descriptors.iter().map(|descriptor| descriptor.flags));
    for descriptor in descriptors {
        block.extend(descriptor.handle.to_ne_bytes());
    }
    Ok(block)
}

/// `None` when the block is too short for the count it claims.
fn decode(block: &[u8]) -> Option<Vec<Descriptor>> {
    if block.is_empty() {
        return Some(Vec::new());
    }
    let (count, rest) = block.split_first_chunk::<COUNT_SIZE>()?;
    let count = usize::try_from(i32::from_ne_bytes(*count)).ok()?;
    let (flags, rest) = rest.split_at_checked(count)?;
    let (handles, _) = rest.split_at_checked(count.checked_mul(HANDLE_SIZE)?)?;
    let (handles, _) = handles.as_chunks::<HANDLE_SIZE>();
    let descriptors = flags
        .iter()
        .zip(handles)
        .map(|(&flags, handle)| Descriptor {
            flags,
            handle: isize::from_ne_bytes(*handle),
        });
    Some(descriptors.collect())
}

fn invalid_input(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

/// A second, owned handle for the object behind `source`. The original stays open.
#[allow(unsafe_code)]
fn duplicate(source: isize, inheritable: bool) -> io::Result<OwnedHandle> {
    // Zero and the negative pseudo handles (this process, this thread) name no file.
    if source <= 0 {
        return Err(invalid_input("not a file handle"));
    }
    // SAFETY: takes no arguments and returns a constant that needs no closing.
    let process = unsafe { GetCurrentProcess() };
    let mut copy: HANDLE = null_mut();
    // SAFETY: `copy` is writable for the call. Windows checks `source` itself and fails for a
    // number that is no open handle; without DUPLICATE_CLOSE_SOURCE it closes nothing.
    let duplicated = unsafe {
        DuplicateHandle(
            process,
            source as HANDLE,
            process,
            &raw mut copy,
            0,
            inheritable.into(),
            DUPLICATE_SAME_ACCESS,
        )
    };
    if duplicated == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the call succeeded, so `copy` is a new open handle that only this value owns.
    Ok(unsafe { OwnedHandle::from_raw_handle(copy) })
}

#[allow(unsafe_code)]
fn file_type(handle: BorrowedHandle<'_>) -> u32 {
    // SAFETY: the borrow keeps the handle open during the call, which only looks at it.
    unsafe { GetFileType(handle.as_raw_handle()) }
}

/// The flags libuv gives a handle of this type.
fn crt_flags(handle: BorrowedHandle<'_>) -> u8 {
    match file_type(handle) {
        FILE_TYPE_DISK => FOPEN,
        FILE_TYPE_PIPE => FOPEN | FPIPE,
        FILE_TYPE_UNKNOWN => 0,
        _ => FOPEN | FDEV,
    }
}

/// NUL-terminated UTF-16.
fn wide(text: &OsStr) -> io::Result<Vec<u16>> {
    let mut units = checked_units(text)?;
    units.push(0);
    Ok(units)
}

fn checked_units(text: &OsStr) -> io::Result<Vec<u16>> {
    let units: Vec<u16> = text.encode_wide().collect();
    if units.contains(&0) {
        return Err(invalid_input("nul byte found in provided data"));
    }
    Ok(units)
}

/// Windows compares names without case, one UTF-16 unit at a time.
fn upper_case(unit: u16) -> u16 {
    let Some(character) = char::from_u32(unit.into()) else {
        return unit;
    };
    let mut upper = character.to_uppercase();
    match (upper.next(), upper.next()) {
        (Some(upper), None) if upper.is_ascii() == character.is_ascii() => {
            u16::try_from(u32::from(upper)).unwrap_or(unit)
        }
        _ => unit,
    }
}

/// `name=value` strings sorted by name, each ended by a NUL, and one more NUL. The last value of a
/// name wins, as with `std::process::Command`.
fn environment_block(variables: &[(OsString, OsString)]) -> io::Result<Vec<u16>> {
    let mut sorted: BTreeMap<Vec<u16>, (Vec<u16>, Vec<u16>)> = BTreeMap::new();
    for (name, value) in variables {
        let (name, value) = (checked_units(name)?, checked_units(value)?);
        let key = name.iter().copied().map(upper_case).collect();
        sorted.entry(key).or_insert((name, Vec::new())).1 = value;
    }
    let mut block = Vec::new();
    for (name, value) in sorted.into_values() {
        block.extend(name);
        block.push(u16::from(b'='));
        block.extend(value);
        block.push(0);
    }
    if block.is_empty() {
        block.push(0);
    }
    block.push(0);
    Ok(block)
}

/// Adds `argument` to a command line the way libuv's `quote_cmd_arg` does, or as it is for
/// `windowsVerbatimArguments`. Not for batch files: cmd.exe reads its line by other rules.
pub fn push_argument(line: &mut OsString, argument: &OsStr, verbatim: bool) {
    const BACKSLASH: u16 = b'\\' as u16;
    const QUOTE: u16 = b'"' as u16;
    if !line.is_empty() {
        line.push(" ");
    }
    let units: Vec<u16> = argument.encode_wide().collect();
    let needs_quotes = |unit: &u16| [u16::from(b' '), u16::from(b'\t'), QUOTE].contains(unit);
    if verbatim || (!units.is_empty() && !units.iter().any(needs_quotes)) {
        line.push(argument);
        return;
    }
    let mut quoted = vec![QUOTE];
    let mut backslashes = 0;
    for unit in units {
        if unit == BACKSLASH {
            backslashes += 1;
        } else {
            if unit == QUOTE {
                quoted.extend(std::iter::repeat_n(BACKSLASH, backslashes + 1));
            }
            backslashes = 0;
        }
        quoted.push(unit);
    }
    quoted.extend(std::iter::repeat_n(BACKSLASH, backslashes));
    quoted.push(QUOTE);
    line.push(OsString::from_wide(&quoted));
}

/// The attribute that limits what a child inherits to the listed handles.
struct HandleList {
    /// Backing store of the attribute list, aligned for pointers.
    list: Vec<usize>,
    /// The attribute list points into this buffer, so it is never changed.
    handles: Vec<HANDLE>,
}

impl HandleList {
    #[allow(unsafe_code)]
    fn new(handles: Vec<HANDLE>) -> io::Result<Self> {
        let mut size = 0;
        // SAFETY: a null list only asks for the size, which goes to `size`.
        unsafe { InitializeProcThreadAttributeList(null_mut(), 1, 0, &raw mut size) };
        if size == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut list = vec![0_usize; size.div_ceil(size_of::<usize>())];
        // SAFETY: `list` has at least the `size` bytes Windows asked for one attribute.
        let initialized = unsafe {
            InitializeProcThreadAttributeList(list.as_mut_ptr().cast(), 1, 0, &raw mut size)
        };
        if initialized == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut this = Self { list, handles };
        // SAFETY: the list is initialized with room for one attribute. It keeps the pointer to
        // `handles`, whose heap buffer lives, unchanged, exactly as long as the list.
        let updated = unsafe {
            UpdateProcThreadAttribute(
                this.list.as_mut_ptr().cast(),
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                this.handles.as_ptr().cast(),
                size_of_val(this.handles.as_slice()),
                null_mut(),
                null(),
            )
        };
        if updated == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(this)
    }
}

impl Drop for HandleList {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        // SAFETY: a `HandleList` exists only around an initialized list, and this runs once.
        unsafe { DeleteProcThreadAttributeList(self.list.as_mut_ptr().cast()) };
    }
}

/// What to start.
pub struct Launch<'a> {
    /// The program file. Never searched for, and never a batch file.
    pub application: &'a Path,
    /// The whole line, the program's name first. See [`push_argument`].
    pub command_line: &'a OsStr,
    pub cwd: Option<&'a Path>,
    /// This process's own environment when `None`.
    pub environment: Option<&'a [(OsString, OsString)]>,
    pub detached: bool,
    /// Only for a child that is not detached.
    pub hide_window: bool,
    /// By descriptor number, stdin first. The child gets duplicates of these and no other handle.
    pub descriptors: &'a [Option<BorrowedHandle<'a>>],
}

impl Launch<'_> {
    #[allow(unsafe_code)]
    pub fn spawn(&self) -> io::Result<Process> {
        // Given a batch file, CreateProcess runs cmd.exe, which reads the arguments as code.
        let application = std::path::absolute(self.application)?;
        if application.extension().is_some_and(|extension| {
            extension.eq_ignore_ascii_case("bat") || extension.eq_ignore_ascii_case("cmd")
        }) {
            return Err(invalid_input("a batch file needs cmd.exe"));
        }
        if self.descriptors.len() > MAX_DESCRIPTORS {
            return Err(invalid_input("too many descriptors"));
        }
        let application = wide(self.application.as_os_str())?;
        let mut command_line = wide(self.command_line)?;
        let cwd = self.cwd.map(|cwd| wide(cwd.as_os_str())).transpose()?;
        let environment = self.environment.map(environment_block).transpose()?;

        // Inheritable only from here to the end of the call, as another thread's CreateProcess
        // without a handle list would pass them on too.
        let mut inherited = Vec::new();
        let mut table = Vec::new();
        for descriptor in self.descriptors {
            table.push(match descriptor {
                None => CLOSED,
                Some(handle) => {
                    let copy = duplicate(handle.as_raw_handle() as isize, true)?;
                    let entry = Descriptor {
                        flags: crt_flags(copy.as_handle()),
                        handle: copy.as_raw_handle() as isize,
                    };
                    inherited.push(copy);
                    entry
                }
            });
        }
        table.resize(table.len().max(3), CLOSED);
        let mut block = encode(&table)?;

        let mut startup = STARTUPINFOEXW::default();
        startup.StartupInfo.cb =
            u32::try_from(size_of::<STARTUPINFOEXW>()).map_err(io::Error::other)?;
        startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        startup.StartupInfo.cbReserved2 = u16::try_from(block.len()).map_err(io::Error::other)?;
        startup.StartupInfo.lpReserved2 = block.as_mut_ptr();
        startup.StartupInfo.hStdInput = table[0].handle as HANDLE;
        startup.StartupInfo.hStdOutput = table[1].handle as HANDLE;
        startup.StartupInfo.hStdError = table[2].handle as HANDLE;
        // Windows refuses an empty list; without handles nothing is inherited at all.
        let mut handles = if inherited.is_empty() {
            None
        } else {
            let raw = inherited.iter().map(|handle| handle.as_raw_handle());
            Some(HandleList::new(raw.collect())?)
        };
        if let Some(handles) = &mut handles {
            startup.lpAttributeList = handles.list.as_mut_ptr().cast();
        }

        let mut flags = CREATE_UNICODE_ENVIRONMENT | EXTENDED_STARTUPINFO_PRESENT;
        if self.detached {
            flags |= DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP;
        } else if self.hide_window {
            flags |= CREATE_NO_WINDOW;
        }
        let mut created = PROCESS_INFORMATION::default();
        // SAFETY: every pointer is null where Windows allows it, or points to a buffer that
        // outlives the call: NUL-terminated strings, a writable command line, a double-NUL ended
        // UTF-16 environment as the flag says, a STARTUPINFOEXW of the size in `cb` whose block
        // is `cbReserved2` bytes and whose attribute list is initialized or null.
        let started = unsafe {
            CreateProcessW(
                application.as_ptr(),
                command_line.as_mut_ptr(),
                null(),
                null(),
                handles.is_some().into(),
                flags,
                environment
                    .as_ref()
                    .map_or(null(), |block| block.as_ptr().cast()),
                cwd.as_ref().map_or(null(), |cwd| cwd.as_ptr()),
                (&raw const startup).cast(),
                &raw mut created,
            )
        };
        if started == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the call succeeded and handed this caller a new process handle to close.
        let handle = unsafe { OwnedHandle::from_raw_handle(created.hProcess) };
        // SAFETY: the same for the thread handle, which nothing here needs.
        drop(unsafe { OwnedHandle::from_raw_handle(created.hThread) });
        Ok(Process {
            handle,
            id: created.dwProcessId,
        })
    }
}

/// A started child. Dropping it neither ends the child nor waits for it.
#[derive(Debug)]
pub struct Process {
    handle: OwnedHandle,
    id: u32,
}

impl Process {
    /// Names this child and no other until the `Process` is dropped.
    pub fn id(&self) -> u32 {
        self.id
    }

    /// Blocks until the child has ended.
    pub fn wait(&self) -> io::Result<ExitStatus> {
        self.wait_for(INFINITE)?
            .ok_or_else(|| io::Error::from(io::ErrorKind::TimedOut))
    }

    /// `None` while the child runs.
    pub fn try_wait(&self) -> io::Result<Option<ExitStatus>> {
        self.wait_for(0)
    }

    #[allow(unsafe_code)]
    fn wait_for(&self, milliseconds: u32) -> io::Result<Option<ExitStatus>> {
        // SAFETY: `self` keeps the process handle open during the wait.
        match unsafe { WaitForSingleObject(self.handle.as_raw_handle(), milliseconds) } {
            WAIT_OBJECT_0 => {}
            WAIT_TIMEOUT => return Ok(None),
            _ => return Err(io::Error::last_os_error()),
        }
        let mut code = 0;
        // SAFETY: the handle is open as above, and `code` is writable for the call.
        if unsafe { GetExitCodeProcess(self.handle.as_raw_handle(), &raw mut code) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Some(ExitStatus::from_raw(code)))
    }

    /// Ends the child with exit code 1, as libuv does. Fine when it has ended already.
    #[allow(unsafe_code)]
    pub fn kill(&self) -> io::Result<()> {
        // SAFETY: `self` keeps the handle open, so it names the child even after its end.
        if unsafe { TerminateProcess(self.handle.as_raw_handle(), 1) } != 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        match self.try_wait() {
            Ok(Some(_)) => Ok(()),
            _ => Err(error),
        }
    }
}

/// The table this process was started with.
#[allow(unsafe_code)]
fn inherited_descriptors() -> io::Result<Vec<Descriptor>> {
    let mut startup = STARTUPINFOW::default();
    // SAFETY: `startup` is a writable STARTUPINFOW, which is all the call needs.
    unsafe { GetStartupInfoW(&raw mut startup) };
    if startup.lpReserved2.is_null() {
        return Ok(Vec::new());
    }
    // SAFETY: Windows copied `cbReserved2` bytes of the parent's block into this process before it
    // ran. They stay mapped until it ends, and nothing writes them after the start.
    let block = unsafe {
        std::slice::from_raw_parts(startup.lpReserved2, usize::from(startup.cbReserved2))
    };
    decode(block).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "the inherited descriptor table is malformed",
        )
    })
}

/// Opens the pipe the parent put at descriptor `fd`, from 3 up, once per process.
///
/// The result is a duplicate. The inherited handle belongs to the C runtime and stays open until
/// this process ends, but no longer passes to children, as Node arranges at its own start.
///
/// The pipe may be overlapped or not. Either way it carries one operation at a time, so read or
/// write it from one thread.
#[allow(unsafe_code)]
pub fn take_inherited_pipe(fd: usize) -> io::Result<OwnedHandle> {
    static TAKEN: Mutex<Vec<usize>> = Mutex::new(Vec::new());

    if fd < 3 {
        return Err(invalid_input(format!(
            "descriptor {fd} is a standard stream"
        )));
    }
    let entry = inherited_descriptors()?
        .get(fd)
        .copied()
        .filter(|entry| entry.flags & FOPEN != 0 && entry.handle > 0)
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("descriptor {fd} was not passed to this process"),
            )
        })?;
    let mut taken = TAKEN.lock().unwrap_or_else(PoisonError::into_inner);
    if taken.contains(&fd) {
        return Err(io::Error::new(
            io::ErrorKind::ResourceBusy,
            format!("descriptor {fd} is already open"),
        ));
    }
    let pipe = duplicate(entry.handle, false)?;
    if file_type(pipe.as_handle()) != FILE_TYPE_PIPE {
        return Err(invalid_input(format!("descriptor {fd} is not a pipe")));
    }
    // SAFETY: clears one flag of a handle that was just duplicated, so it is open; no memory and
    // no ownership is involved, and Windows fails the call for a number that is no handle.
    if unsafe { SetHandleInformation(entry.handle as HANDLE, HANDLE_FLAG_INHERIT, 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    taken.push(fd);
    Ok(pipe)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::fs::File;
    use std::io::{Read as _, Write as _};
    use std::path::PathBuf;
    use std::process::{Command, Stdio};
    use std::sync::MutexGuard;
    use std::sync::mpsc;
    use std::time::Duration;

    use windows_sys::Win32::Foundation::GetHandleInformation;

    use super::*;

    const FIXTURE_ENV: &str = "ORTRES_WINFD_FIXTURE";
    const LARGE: usize = 3 * 1024 * 1024;

    /// `Command` passes on every handle that is inheritable at that moment, so a test that uses it
    /// must not run beside one that starts a child here.
    fn alone() -> MutexGuard<'static, ()> {
        static STARTS: Mutex<()> = Mutex::new(());
        STARTS.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn node() -> PathBuf {
        std::env::split_paths(&std::env::var_os("PATH").unwrap())
            .map(|folder| folder.join("node.exe"))
            .find(|path| path.is_file())
            .expect("node is on PATH")
    }

    fn line(arguments: &[&str]) -> OsString {
        let mut line = OsString::new();
        for argument in std::iter::once(&"node").chain(arguments) {
            push_argument(&mut line, OsStr::new(argument), false);
        }
        line
    }

    fn launch(line: &OsStr, descriptors: &[Option<BorrowedHandle<'_>>]) -> io::Result<Process> {
        Launch {
            application: &node(),
            command_line: line,
            cwd: None,
            environment: None,
            detached: false,
            hide_window: true,
            descriptors,
        }
        .spawn()
    }

    fn nul() -> File {
        File::options().read(true).write(true).open("NUL").unwrap()
    }

    /// Runs `script` with one pipe, which it writes to descriptor 3.
    fn output_of(
        script: &str,
        arguments: &[&str],
        cwd: Option<&Path>,
        environment: Option<&[(OsString, OsString)]>,
    ) -> (String, Option<i32>) {
        let (mut ours, theirs) = io::pipe().unwrap();
        let nul = nul();
        let nul = Some(nul.as_handle());
        let mut all = vec!["-e", script, "--"];
        all.extend(arguments);
        let child = Launch {
            application: &node(),
            command_line: &line(&all),
            cwd,
            environment,
            detached: false,
            hide_window: true,
            descriptors: &[nul, nul, nul, Some(theirs.as_handle())],
        }
        .spawn()
        .unwrap();
        drop(theirs);
        let mut output = String::new();
        ours.read_to_string(&mut output).unwrap();
        (output, child.wait().unwrap().code())
    }

    // The examples in the comment above libuv's quote_cmd_arg.
    #[test]
    fn quotes_arguments_as_libuv_does() {
        for (argument, expected) in [
            (r#"hello"world"#, r#""hello\"world""#),
            (r#"hello""world"#, r#""hello\"\"world""#),
            (r"hello\world", r"hello\world"),
            (r"hello\\world", r"hello\\world"),
            (r#"hello\"world"#, r#""hello\\\"world""#),
            (r#"hello\\"world"#, r#""hello\\\\\"world""#),
            (r"hello world\", r#""hello world\\""#),
            ("", r#""""#),
            ("tab\there", "\"tab\there\""),
        ] {
            let mut line = OsString::new();
            push_argument(&mut line, OsStr::new(argument), false);
            assert_eq!(line, OsStr::new(expected));
        }
        let mut line = OsString::from("a");
        push_argument(&mut line, OsStr::new(r#"b "c"#), true);
        assert_eq!(line, OsStr::new(r#"a b "c"#));
    }

    #[test]
    fn sorts_the_environment_without_case_and_ends_it_twice() {
        let block = |variables: &[(&str, &str)]| {
            let variables: Vec<_> = variables
                .iter()
                .map(|(name, value)| (OsString::from(name), OsString::from(value)))
                .collect();
            environment_block(&variables).map(|block| String::from_utf16(&block).unwrap())
        };
        assert_eq!(
            block(&[
                ("b", "2"),
                ("Path", "x"),
                ("A", "1"),
                ("PATH", "y"),
                ("_", "ế")
            ])
            .unwrap(),
            "A=1\0b=2\0Path=y\0_=ế\0\0"
        );
        assert_eq!(block(&[]).unwrap(), "\0\0");
        assert!(block(&[("a", "b\0c")]).is_err());
        assert!(block(&[("a\0", "b")]).is_err());
    }

    #[test]
    fn reads_only_what_the_table_really_holds() {
        let pipe = Descriptor {
            flags: FOPEN | FPIPE,
            handle: 0x1234,
        };
        let table = [CLOSED, CLOSED, CLOSED, pipe];
        let block = encode(&table).unwrap();
        assert_eq!(block.len(), COUNT_SIZE + 4 * (1 + HANDLE_SIZE));
        assert_eq!(decode(&block).unwrap(), table);

        assert_eq!(decode(&[]), Some(Vec::new()));
        assert_eq!(decode(&[0; 9]), Some(Vec::new()));
        for cut in 1..block.len() {
            assert_eq!(decode(&block[..cut]), None);
        }
        for count in [5, i32::MAX, -1] {
            let mut lying = block.clone();
            lying[..COUNT_SIZE].copy_from_slice(&count.to_ne_bytes());
            assert_eq!(decode(&lying), None);
        }
    }

    #[test]
    fn carries_large_data_both_ways() {
        let _alone = alone();
        let (theirs_in, mut ours_in) = io::pipe().unwrap();
        let (mut ours_out, theirs_out) = io::pipe().unwrap();
        let nul = nul();
        let nul = Some(nul.as_handle());
        let script = "const fs = require('node:fs');
            const buffer = Buffer.alloc(65536);
            for (;;) {
              let read;
              try { read = fs.readSync(3, buffer); } catch (e) { if (e.code === 'EOF') break; throw e; }
              if (read === 0) break;
              let sent = 0;
              while (sent < read) sent += fs.writeSync(4, buffer, sent, read - sent);
            }";
        let child = launch(
            &line(&["-e", script]),
            &[
                nul,
                nul,
                nul,
                Some(theirs_in.as_handle()),
                Some(theirs_out.as_handle()),
            ],
        )
        .unwrap();
        drop((theirs_in, theirs_out));
        let sent: Vec<u8> = (0..LARGE).map(|index| (index % 251) as u8).collect();
        let input = sent.clone();
        let writer = std::thread::spawn(move || ours_in.write_all(&input));
        let mut received = Vec::new();
        ours_out.read_to_end(&mut received).unwrap();
        writer.join().unwrap().unwrap();
        assert!(received == sent);
        assert_eq!(child.wait().unwrap().code(), Some(0));
    }

    #[test]
    fn passes_arguments_environment_and_folder_unchanged() {
        let _alone = alone();
        let arguments = [
            "two words",
            r#"a "quoted" one"#,
            r"ends in a slash\",
            r#"slash and quote\""#,
            "",
            "%PATH% & * ^ $HOME",
            "Tiếng Việt ☃ 🦀",
        ];
        let folder = tempfile::tempdir().unwrap();
        let folder = folder.path().join("thư mục ☃ & co");
        std::fs::create_dir(&folder).unwrap();
        let mut environment: Vec<_> = std::env::vars_os().collect();
        environment.push(("ORTRES_TÊN".into(), "giá trị 🦀 = \"x\"".into()));
        let (output, code) = output_of(
            "require('node:fs').writeSync(3, [...process.argv.slice(1), process.cwd(), \
             process.env['ORTRES_TÊN'], process.env['ortres_tên']].join('\\n'))",
            &arguments,
            Some(&folder),
            Some(&environment),
        );
        let mut expected: Vec<&str> = arguments.to_vec();
        let folder = folder.to_string_lossy();
        expected.extend([&*folder, "giá trị 🦀 = \"x\"", "giá trị 🦀 = \"x\""]);
        assert_eq!(output.split('\n').collect::<Vec<_>>(), expected);
        assert_eq!(code, Some(0));
    }

    #[test]
    fn a_gap_and_a_number_past_the_end_are_closed_in_the_child() {
        let _alone = alone();
        let (mut ours, theirs) = io::pipe().unwrap();
        let script = "const fs = require('node:fs');
            const code = (fd) => { try { fs.writeSync(fd, 'x'); return 'open'; } catch (e) { return e.code; } };
            fs.writeSync(4, [3, 5].map(code).join());";
        let child = launch(
            &line(&["-e", script]),
            &[None, None, None, None, Some(theirs.as_handle())],
        )
        .unwrap();
        drop(theirs);
        let mut output = String::new();
        ours.read_to_string(&mut output).unwrap();
        assert_eq!(output, "EBADF,EBADF");
        assert!(child.wait().unwrap().success());
    }

    #[test]
    fn reports_the_exit_code_and_kills() {
        let _alone = alone();
        let ended = launch(&line(&["-e", "process.exit(23)"]), &[]).unwrap();
        assert_eq!(ended.wait().unwrap().code(), Some(23));
        assert_eq!(ended.try_wait().unwrap().unwrap().code(), Some(23));
        ended.kill().unwrap();

        // Ends by itself when a failed assertion drops the pipe.
        let (theirs, ours) = io::pipe().unwrap();
        let (mut ready, theirs_ready) = io::pipe().unwrap();
        let script =
            "const fs = require('node:fs'); fs.writeSync(4, 'r'); fs.readSync(3, Buffer.alloc(1));";
        let running = launch(
            &line(&["-e", script]),
            &[
                None,
                None,
                None,
                Some(theirs.as_handle()),
                Some(theirs_ready.as_handle()),
            ],
        )
        .unwrap();
        ready.read_exact(&mut [0]).unwrap();
        assert!(running.try_wait().unwrap().is_none());
        running.kill().unwrap();
        assert_eq!(running.wait().unwrap().code(), Some(1));
        drop(ours);
    }

    #[test]
    fn an_unrelated_inheritable_handle_stays_here() {
        let _alone = alone();
        let (theirs, mut ours) = io::pipe().unwrap();
        let (mut ready, theirs_ready) = io::pipe().unwrap();
        let (mut unrelated, writer) = io::pipe().unwrap();
        let inheritable = duplicate(writer.as_raw_handle() as isize, true).unwrap();
        assert!(is_inheritable(inheritable.as_raw_handle() as isize));
        drop(writer);
        let script =
            "const fs = require('node:fs'); fs.writeSync(4, 'r'); fs.readSync(3, Buffer.alloc(1));";
        let child = launch(
            &line(&["-e", script]),
            &[
                None,
                None,
                None,
                Some(theirs.as_handle()),
                Some(theirs_ready.as_handle()),
            ],
        )
        .unwrap();
        ready.read_exact(&mut [0]).unwrap();
        drop(inheritable);
        // Reads the end only if the running child holds no copy of the writing side.
        let (done, ended) = mpsc::channel();
        let reader = std::thread::spawn(move || done.send(unrelated.read(&mut [0])));
        let seen = ended.recv_timeout(Duration::from_secs(30));
        let still_running = child.try_wait().unwrap().is_none();
        ours.write_all(b"x").unwrap();
        child.wait().unwrap();
        reader.join().unwrap().unwrap();
        assert_eq!(seen.unwrap().unwrap(), 0);
        assert!(still_running);
    }

    #[test]
    fn refuses_nul_characters_batch_files_and_missing_programs() {
        let _alone = alone();
        let kind = |application: &str, command_line: &str, cwd: Option<&Path>| {
            Launch {
                application: Path::new(application),
                command_line: OsStr::new(command_line),
                cwd,
                environment: None,
                detached: false,
                hide_window: true,
                descriptors: &[],
            }
            .spawn()
            .unwrap_err()
            .kind()
        };
        let folder = tempfile::tempdir().unwrap();
        let path = |name: &str| folder.path().join(name).to_string_lossy().into_owned();
        std::fs::write(path("run.cmd"), "@exit 0").unwrap();
        for name in ["run.cmd", "RUN.CMD", "run.bat", "run.cmd. ."] {
            assert_eq!(kind(&path(name), "x", None), io::ErrorKind::InvalidInput);
        }
        let node = node().to_string_lossy().into_owned();
        let invalid = io::ErrorKind::InvalidInput;
        assert_eq!(kind(&node, "node\0 -e 1", None), invalid);
        assert_eq!(kind(&format!("{node}\0"), "node", None), invalid);
        assert_eq!(kind(&node, "node", Some(Path::new("a\0b"))), invalid);
        assert_eq!(kind(&path("no.exe"), "x", None), io::ErrorKind::NotFound);
    }

    #[allow(unsafe_code)]
    fn is_inheritable(handle: isize) -> bool {
        let mut flags = 0;
        // SAFETY: `flags` is writable for the call, which fails for a number that is no handle.
        let known = unsafe { GetHandleInformation(handle as HANDLE, &raw mut flags) };
        assert_ne!(known, 0);
        flags & HANDLE_FLAG_INHERIT != 0
    }

    /// Runs only in the child of the test below: copies descriptor 3 to 4.
    #[test]
    fn inherited_fixture() {
        if std::env::var_os(FIXTURE_ENV).is_none() {
            return;
        }
        let kind = |fd| take_inherited_pipe(fd).unwrap_err().kind();
        assert_eq!(kind(0), io::ErrorKind::InvalidInput);
        assert_eq!(kind(5), io::ErrorKind::NotFound);
        assert_eq!(kind(6), io::ErrorKind::InvalidInput);
        assert_eq!(kind(99), io::ErrorKind::NotFound);
        let mut input = File::from(take_inherited_pipe(3).unwrap());
        let mut output = File::from(take_inherited_pipe(4).unwrap());
        assert_eq!(kind(3), io::ErrorKind::ResourceBusy);
        for entry in &inherited_descriptors().unwrap()[3..5] {
            assert!(!is_inheritable(entry.handle));
        }
        assert!(!is_inheritable(input.as_raw_handle() as isize));
        io::copy(&mut input, &mut output).unwrap();
        std::process::exit(17);
    }

    #[test]
    fn opens_the_pipes_a_node_parent_passes() {
        let _alone = alone();
        let script = "const { spawn } = require('node:child_process');
            const fs = require('node:fs');
            const [exe, kind, size, file] = process.argv.slice(1);
            const stdio = ['ignore', 'inherit', 'inherit', kind, kind, 'ignore', fs.openSync(file, 'r')];
            const child = spawn(exe, ['--exact', 'tests::inherited_fixture', '--nocapture'], { stdio });
            const sent = Buffer.alloc(Number(size), 'node to rust ');
            const received = [];
            child.stdio[4].on('data', (chunk) => received.push(chunk));
            child.stdio[3].end(sent);
            child.on('close', (code) => {
              process.exitCode = code === 17 && Buffer.concat(received).equals(sent) ? 0 : 1;
            });";
        let file = tempfile::NamedTempFile::new().unwrap();
        for kind in ["pipe", "overlapped"] {
            let output = Command::new(node())
                .args(["-e", script, "--"])
                .arg(std::env::current_exe().unwrap())
                .args([kind, &LARGE.to_string()])
                .arg(file.path())
                .env(FIXTURE_ENV, "1")
                .stdin(Stdio::null())
                .output()
                .unwrap();
            assert!(output.status.success(), "{kind}: {output:?}");
        }
    }

    #[test]
    fn a_process_without_the_descriptor_says_so() {
        let error = take_inherited_pipe(200).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert_eq!(
            error.to_string(),
            "descriptor 200 was not passed to this process"
        );
    }
}
