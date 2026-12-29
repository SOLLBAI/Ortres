//! The command line.

use std::path::PathBuf;

use crate::server::ServerTarget;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error(
    "Usage: ortres-desktop [--server <http://host:port> --token-file <path>]\n       \
     ortres-desktop [--home <folder>] [--without-node] [--background] [--quit]"
)]
pub struct Usage;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Options {
    /// A server that runs already. Without one the app starts its own.
    pub target: Option<ServerTarget>,
    pub home: Option<PathBuf>,
    /// The app's own server is ortresd alone, not the Node server behind it.
    pub without_node: bool,
    /// Starts without a window, as after closing it.
    pub background: bool,
    /// Has the running app of the data folder quit, and starts none.
    pub quit: bool,
}

impl Options {
    pub fn from_args(args: impl IntoIterator<Item = String>) -> Result<Self, Usage> {
        let mut options = Self::default();
        let (mut address, mut token_file) = (None, None);
        let mut args = args.into_iter();
        while let Some(name) = args.next() {
            let mut value = || args.next().ok_or(Usage);
            match name.as_str() {
                "--server" => address = Some(value()?),
                "--token-file" => token_file = Some(PathBuf::from(value()?)),
                "--home" => options.home = Some(PathBuf::from(value()?)),
                "--without-node" => options.without_node = true,
                "--background" => options.background = true,
                "--quit" => options.quit = true,
                _ => return Err(Usage),
            }
        }
        options.target = match (address, token_file) {
            (None, None) => None,
            (Some(address), Some(token_file)) => Some(ServerTarget {
                address,
                token_file,
            }),
            _ => return Err(Usage),
        };
        let own_server = options.home.is_some() || options.without_node || options.quit;
        if options.target.is_some() && own_server {
            return Err(Usage);
        }
        Ok(options)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Options, Usage> {
        Options::from_args(args.iter().map(|arg| (*arg).to_owned()))
    }

    #[test]
    fn reads_the_server_from_the_command_line() {
        assert_eq!(parse(&[]), Ok(Options::default()));
        let options = parse(&["--token-file", "t", "--server", "http://127.0.0.1:1"]).unwrap();
        let target = options.target.unwrap();
        assert_eq!(target.address, "http://127.0.0.1:1");
        assert_eq!(target.token_file.as_os_str(), "t");
    }

    #[test]
    fn reads_what_its_own_server_is() {
        let options = parse(&["--home", "h", "--without-node", "--background"]).unwrap();
        assert_eq!(options.home, Some(PathBuf::from("h")));
        assert!(options.without_node && options.background && !options.quit);
        assert!(parse(&["--quit"]).unwrap().quit);
    }

    #[test]
    fn refuses_half_a_server_and_unknown_arguments() {
        for args in [
            &["--server", "x"][..],
            &["--server"],
            &["--other", "x"],
            &["--home"],
            &["--server", "x", "--token-file", "t", "--home", "h"],
        ] {
            assert_eq!(parse(args), Err(Usage), "{args:?}");
        }
    }
}
