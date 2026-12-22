//! The window's server: the runtime, the connection and the store it draws from.

use std::path::PathBuf;
use std::sync::Arc;

use ortres_client::connection::{
    AccessToken, ChangeCallback, Connection, ConnectionOptions, EndpointError,
};
use ortres_client::store::ClientStore;

use crate::tray::Repaint;

/// Which server to connect to, from the command line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerTarget {
    pub address: String,
    /// The file that holds the bearer session token; a token on the command line would show in
    /// the process list.
    pub token_file: PathBuf,
}

#[derive(Debug, thiserror::Error)]
pub enum ServerError {
    #[error("Usage: ortres-desktop [--server <http://host:port> --token-file <path>]")]
    Usage,
    #[error("Could not read the token file: {0}")]
    TokenFile(#[source] std::io::Error),
    #[error("Could not start the background runtime: {0}")]
    Runtime(#[source] std::io::Error),
    #[error(transparent)]
    Endpoint(#[from] EndpointError),
}

impl ServerTarget {
    /// `None` when the arguments name no server.
    pub fn from_args(args: impl IntoIterator<Item = String>) -> Result<Option<Self>, ServerError> {
        let (mut address, mut token_file) = (None, None);
        let mut args = args.into_iter();
        while let Some(name) = args.next() {
            let value = args.next().ok_or(ServerError::Usage)?;
            match name.as_str() {
                "--server" => address = Some(value),
                "--token-file" => token_file = Some(PathBuf::from(value)),
                _ => return Err(ServerError::Usage),
            }
        }
        match (address, token_file) {
            (None, None) => Ok(None),
            (Some(address), Some(token_file)) => Ok(Some(Self {
                address,
                token_file,
            })),
            _ => Err(ServerError::Usage),
        }
    }
}

/// Fields drop in order: the store and the connection stop before their runtime.
pub struct Server {
    pub store: ClientStore,
    pub connection: Connection,
    runtime: tokio::runtime::Runtime,
}

impl Server {
    /// Starts connecting; every change wakes the window.
    pub fn open(target: &ServerTarget, repaint: impl Into<Repaint>) -> Result<Self, ServerError> {
        let token = std::fs::read_to_string(&target.token_file).map_err(ServerError::TokenFile)?;
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(ServerError::Runtime)?;
        let repaint = repaint.into();
        let on_change: ChangeCallback = Arc::new(move || repaint.request());
        let connection = Connection::open(
            runtime.handle(),
            ConnectionOptions {
                address: target.address.clone(),
                token: AccessToken::new(token),
                environment_id: None,
                on_change: Arc::clone(&on_change),
            },
        )?;
        let store = ClientStore::new(runtime.handle(), &connection, on_change);
        Ok(Self {
            store,
            connection,
            runtime,
        })
    }

    /// Where views run their requests. A frame must never wait for one.
    pub fn runtime(&self) -> &tokio::runtime::Handle {
        self.runtime.handle()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Option<ServerTarget>, ServerError> {
        ServerTarget::from_args(args.iter().map(|arg| (*arg).to_owned()))
    }

    #[test]
    fn reads_the_server_from_the_command_line() {
        assert!(matches!(parse(&[]), Ok(None)));
        let target = parse(&["--token-file", "t", "--server", "http://127.0.0.1:1"]);
        assert!(matches!(target, Ok(Some(target))
            if target.address == "http://127.0.0.1:1" && target.token_file.as_os_str() == "t"));
    }

    #[test]
    fn refuses_half_a_server_and_unknown_arguments() {
        for args in [&["--server", "x"][..], &["--server"], &["--other", "x"]] {
            assert!(matches!(parse(args), Err(ServerError::Usage)), "{args:?}");
        }
    }
}
