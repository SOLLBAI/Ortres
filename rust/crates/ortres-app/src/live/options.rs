//! The command line.

use std::path::PathBuf;

/// A server that runs already.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerTarget {
    pub address: String,
    /// The file that holds the bearer session token; a token on the command line would show in
    /// the process list.
    pub token_file: PathBuf,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("Usage: ortres-app [--server <http://host:port> --token-file <path>]")]
pub struct Usage;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Options {
    pub target: Option<ServerTarget>,
}

impl Options {
    pub fn from_args(args: impl IntoIterator<Item = String>) -> Result<Self, Usage> {
        let (mut address, mut token_file) = (None, None);
        let mut args = args.into_iter();
        while let Some(name) = args.next() {
            let value = args.next().ok_or(Usage)?;
            match name.as_str() {
                "--server" => address = Some(value),
                "--token-file" => token_file = Some(PathBuf::from(value)),
                _ => return Err(Usage),
            }
        }
        let target = match (address, token_file) {
            (None, None) => None,
            (Some(address), Some(token_file)) => Some(ServerTarget {
                address,
                token_file,
            }),
            _ => return Err(Usage),
        };
        Ok(Self { target })
    }
}
