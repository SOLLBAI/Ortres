//! What the terminal host needs of a pseudo terminal (`@ortres/shared/PtyAdapter`).

use std::io;
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PtySpawn {
    pub shell: String,
    pub args: Vec<String>,
    pub cwd: String,
    pub cols: u16,
    pub rows: u16,
    /// The whole environment of the child; nothing is inherited beside it.
    pub env: Vec<(String, String)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PtySignal {
    Hangup,
    Terminate,
    Kill,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PtyEvent {
    Data(String),
    Exit {
        exit_code: Option<i64>,
        signal: Option<i64>,
    },
}

pub type PtySink = Box<dyn FnMut(PtyEvent) + Send>;

pub trait PtyProcess: Send + Sync {
    fn pid(&self) -> u32;
    /// Must not block: the adapter queues what the terminal cannot take yet.
    fn write(&self, data: &[u8]) -> io::Result<()>;
    fn resize(&self, cols: u16, rows: u16) -> io::Result<()>;
    fn kill(&self, signal: PtySignal) -> io::Result<()>;
    /// Lets go of the terminal of a process that could not be signalled, which hangs it up.
    fn close(&self) {}
    /// Called once. `sink` gets everything the process wrote since it started, in order, then its
    /// exit once. It is called from the adapter's own threads or from inside `listen`, and from no
    /// other method: the host may call those while it holds its lock.
    fn listen(&self, sink: PtySink);
}

pub trait PtyAdapter: Send + Sync {
    /// Names the adapter in the message of a shell that could not start.
    fn name(&self) -> &'static str;
    /// The error is what failed, as the operating system words it: the host tries the next shell
    /// when it says the program was not found.
    fn spawn(&self, spawn: &PtySpawn) -> Result<Arc<dyn PtyProcess>, String>;
    /// Blocks until what was killed or closed has let go of its programs; false after `limit`.
    fn wait_closed(&self, _limit: std::time::Duration) -> bool {
        true
    }
}

/// Reads UTF-8 that arrives in pieces, as `TextDecoder` with `stream: true` does: a character cut
/// between two pieces is kept for the next, and bytes that are no character become `U+FFFD`.
#[derive(Debug, Default)]
pub struct Utf8Stream(Vec<u8>);

impl Utf8Stream {
    pub fn decode(&mut self, bytes: &[u8]) -> String {
        self.0.extend_from_slice(bytes);
        let mut text = String::new();
        let mut rest = self.0.as_slice();
        loop {
            match std::str::from_utf8(rest) {
                Ok(valid) => {
                    text.push_str(valid);
                    rest = &[];
                    break;
                }
                Err(error) => {
                    let (valid, tail) = rest.split_at(error.valid_up_to());
                    text.push_str(&String::from_utf8_lossy(valid));
                    let Some(invalid) = error.error_len() else {
                        rest = tail;
                        break;
                    };
                    text.push('\u{fffd}');
                    rest = tail.get(invalid..).unwrap_or_default();
                }
            }
        }
        self.0 = rest.to_vec();
        text
    }
}
