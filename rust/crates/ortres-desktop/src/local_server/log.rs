//! What the servers print, in a file of the data folder.

use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};

/// As the Electron app's server log.
const MAX_SIZE: u64 = 10 * 1024 * 1024;
/// The lines that explain a failure.
const TAIL: usize = 10;

pub struct Log {
    path: PathBuf,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    file: Option<File>,
    size: u64,
    secrets: Vec<String>,
    tail: VecDeque<String>,
}

impl Log {
    pub fn new(path: PathBuf, secrets: Vec<String>) -> Self {
        let state = Mutex::new(State {
            secrets,
            ..State::default()
        });
        Self { path, state }
    }

    /// Never written from here on.
    pub fn hide(&self, secret: &str) {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .secrets
            .push(secret.to_owned());
    }

    pub fn write(&self, source: &str, line: &str) {
        let line = line.trim_end();
        // A pairing address signs in whoever opens it.
        if line.is_empty() || line.contains("pairingUrl") || line.contains("#token=") {
            return;
        }
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let mut line = line.to_owned();
        for secret in &state.secrets {
            line = line.replace(secret, "[hidden]");
        }
        if state.tail.len() == TAIL {
            state.tail.pop_front();
        }
        state.tail.push_back(line.clone());
        // A full disk must not stop the server.
        let _ = self.append(&mut state, &format!("[{source}] {line}\n"));
    }

    fn append(&self, state: &mut State, text: &str) -> std::io::Result<()> {
        if state.file.is_some() && state.size + text.len() as u64 > MAX_SIZE {
            state.file = None;
            std::fs::rename(&self.path, self.path.with_extension("1.log"))?;
        }
        if state.file.is_none() {
            let file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)?;
            state.size = file.metadata()?.len();
            state.file = Some(file);
        }
        if let Some(file) = &mut state.file {
            file.write_all(text.as_bytes())?;
            state.size += text.len() as u64;
        }
        Ok(())
    }

    /// The last lines since the last call.
    pub fn take_tail(&self) -> String {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        Vec::from(std::mem::take(&mut state.tail)).join("\n")
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn keeps_secrets_out() {
        let path = std::env::temp_dir().join(format!("ortres-native-{}.log", uuid::Uuid::new_v4()));
        let log = Log::new(path.clone(), vec!["first".to_owned()]);
        log.hide("second");
        log.write("server", "a first b second c\r\n");
        log.write("server", "pairingUrl: http://127.0.0.1/pair#token=x");
        log.write("server", "\n");
        let written = std::fs::read_to_string(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(written, "[server] a [hidden] b [hidden] c\n");
        assert_eq!(log.take_tail(), "a [hidden] b [hidden] c");
        assert_eq!(log.take_tail(), "");
    }
}
