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
#[error(
    "Usage: ortres-app [--server <address> --token-file <path>] [--page <path>]\n       \
     ortres-app [--home <folder>] [--background] [--quit] [--open <folder>]"
)]
pub struct Usage;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Options {
    /// A server that runs already. Without one the app starts its own.
    pub target: Option<ServerTarget>,
    /// The data folder of its own server.
    pub home: Option<PathBuf>,
    /// Starts without a window, as a start at login does.
    pub background: bool,
    /// Has the running app of the data folder quit, and starts none.
    pub quit: bool,
    /// A folder that the app of the data folder shows as a project.
    pub open: Option<PathBuf>,
    /// The page the window opens on, for a run that nobody clicks in.
    pub page: Option<String>,
}

impl Options {
    pub fn from_args(args: impl IntoIterator<Item = String>) -> Result<Self, Usage> {
        let (mut address, mut token_file) = (None, None);
        let (mut home, mut quit, mut without_node) = (None, false, false);
        let (mut background, mut page) = (false, None);
        let mut open = None;
        let mut args = args.into_iter();
        while let Some(name) = args.next() {
            let mut value = || args.next().ok_or(Usage);
            match name.as_str() {
                "--server" => address = Some(value()?),
                "--token-file" => token_file = Some(PathBuf::from(value()?)),
                "--home" => home = Some(PathBuf::from(value()?)),
                // Every server is ortresd alone; installed shortcuts still say so.
                "--without-node" => without_node = true,
                "--background" => background = true,
                "--quit" => quit = true,
                "--page" => page = Some(value()?),
                "--open" => open = Some(PathBuf::from(value()?)),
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
        if (target.is_some() && (home.is_some() || quit || without_node || open.is_some()))
            || (quit && open.is_some())
        {
            return Err(Usage);
        }
        Ok(Self {
            target,
            home,
            background,
            quit,
            page,
            open,
        })
    }
}
