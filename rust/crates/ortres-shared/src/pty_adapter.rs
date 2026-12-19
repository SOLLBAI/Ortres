#![allow(dead_code)]

//! Port of `packages/shared/src/PtyAdapter.ts`.

use std::collections::HashMap;
use std::fmt;

use serde_json::Value;

#[derive(Debug, Clone, PartialEq)]
pub struct PtySpawnError {
    pub tag: String,
    pub adapter: String,
    pub shell: Option<String>,
    pub attempted_shells: Option<Vec<String>>,
    pub cause: Option<Value>,
}

impl PtySpawnError {
    pub fn message(&self) -> String {
        let shell = match &self.shell {
            None => String::new(),
            Some(shell) => format!(" '{shell}'"),
        };
        let attempted_shells = match &self.attempted_shells {
            None => String::new(),
            Some(shells) if shells.is_empty() => String::new(),
            Some(shells) => format!(" Tried shells: {}.", shells.join(", ")),
        };
        format!(
            "Failed to spawn PTY process{shell} with {}.{attempted_shells}",
            self.adapter
        )
    }
}

impl fmt::Display for PtySpawnError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for PtySpawnError {}

#[derive(Debug, Clone, PartialEq)]
pub struct PtyExitEvent {
    pub exit_code: i64,
    pub signal: Option<i64>,
}

/// What a PTY receives for client terminal input, whose `binary` data is one byte per code unit.
pub fn pty_input(data: &str, binary: Option<bool>) -> Vec<u8> {
    if binary == Some(true) {
        data.encode_utf16()
            .map(|unit| (unit & 0xff) as u8)
            .collect()
    } else {
        data.as_bytes().to_vec()
    }
}

pub trait PtyProcess: Send + Sync {
    fn pid(&self) -> i64;
    fn write(&self, data: &[u8]);
    fn resize(&self, cols: u16, rows: u16);
    fn kill(&self, signal: Option<&str>);
    fn on_data(&self, callback: Box<dyn Fn(Vec<u8>) + Send + Sync>) -> Box<dyn Fn() + Send + Sync>;
    fn on_exit(
        &self,
        callback: Box<dyn Fn(PtyExitEvent) + Send + Sync>,
    ) -> Box<dyn Fn() + Send + Sync>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PtySpawnInput {
    pub shell: String,
    pub args: Option<Vec<String>>,
    pub cwd: String,
    pub cols: u16,
    pub rows: u16,
    pub env: HashMap<String, String>,
}

pub trait PtyAdapter: Send + Sync {
    #[allow(clippy::result_large_err)]
    fn spawn(&self, input: &PtySpawnInput) -> Result<Box<dyn PtyProcess>, PtySpawnError>;
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn error(
        adapter: &str,
        shell: Option<&str>,
        attempted_shells: Option<&[&str]>,
    ) -> PtySpawnError {
        PtySpawnError {
            tag: "PtySpawnError".to_owned(),
            adapter: adapter.to_owned(),
            shell: shell.map(str::to_owned),
            attempted_shells: attempted_shells
                .map(|shells| shells.iter().map(|shell| (*shell).to_owned()).collect()),
            cause: None,
        }
    }

    #[test]
    fn formats_the_spawn_error_without_shell_details() {
        let error = error("node-pty", None, None);
        assert_eq!(
            error.message(),
            "Failed to spawn PTY process with node-pty."
        );
        assert_eq!(error.to_string(), error.message());
    }

    #[test]
    fn formats_the_spawn_error_with_a_shell() {
        let error = error("node-pty", Some("bash"), None);
        assert_eq!(
            error.message(),
            "Failed to spawn PTY process 'bash' with node-pty."
        );
    }

    #[test]
    fn formats_the_spawn_error_with_attempted_shells() {
        let error = error("node-pty", Some("/bin/sh"), Some(&["/bin/zsh", "bash"]));
        assert_eq!(
            error.message(),
            "Failed to spawn PTY process '/bin/sh' with node-pty. Tried shells: /bin/zsh, bash."
        );
    }

    #[test]
    fn omits_an_empty_attempted_shell_list() {
        let error = error("node-pty", None, Some(&[]));
        assert_eq!(
            error.message(),
            "Failed to spawn PTY process with node-pty."
        );
    }

    #[test]
    fn keeps_text_input_as_utf8_bytes() {
        assert_eq!(pty_input("hi\n", None), b"hi\n".to_vec());
        assert_eq!(pty_input("hi\n", Some(false)), b"hi\n".to_vec());
        assert_eq!(pty_input("héllo", None), "héllo".as_bytes().to_vec());
    }

    #[test]
    fn encodes_binary_input_as_one_latin1_byte_per_code_unit() {
        assert_eq!(pty_input("hi\n", Some(true)), b"hi\n".to_vec());
        assert_eq!(pty_input("é", Some(true)), vec![0xe9]);
        assert_eq!(pty_input("€", Some(true)), vec![0xac]);
        // Surrogate pairs are two UTF-16 code units, each truncated to its low byte.
        assert_eq!(pty_input("😀", Some(true)), vec![0x3d, 0x00]);
    }
}
