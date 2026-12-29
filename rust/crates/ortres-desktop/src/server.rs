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
    #[error("Could not read the token file: {0}")]
    TokenFile(#[source] std::io::Error),
    #[error("Could not start the background runtime: {0}")]
    Runtime(#[source] std::io::Error),
    #[error(transparent)]
    Endpoint(#[from] EndpointError),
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
        Self::open_with_token(&target.address, token, repaint)
    }

    /// As [`Self::open`], with the token itself.
    pub fn open_with_token(
        address: &str,
        token: String,
        repaint: impl Into<Repaint>,
    ) -> Result<Self, ServerError> {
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
                address: address.to_owned(),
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
