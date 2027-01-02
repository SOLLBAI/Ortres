//! What the app and its keeper say to each other, a line of JSON at a time.

use std::path::PathBuf;

use ortres_client::thread_commands::uuid_v4;
use serde::{Deserialize, Serialize};

use super::exposure::Exposure;

#[derive(Clone, Serialize, Deserialize)]
pub struct Secrets {
    /// Makes the credentials this app signs in with.
    pub bootstrap: String,
    /// The one credential of a server that cannot make them itself; every server wants it named.
    pub token: String,
    /// Lets the server show that it is the one the keeper started.
    pub readiness: String,
}

impl Secrets {
    pub fn new() -> std::io::Result<Self> {
        // Two of them hold 244 random bits.
        let id = || uuid_v4().map_err(std::io::Error::other);
        let secret = || Ok::<_, std::io::Error>(format!("{}{}", id()?, id()?).replace('-', ""));
        Ok(Self {
            bootstrap: secret()?,
            token: secret()?,
            readiness: secret()?,
        })
    }
}

/// The app's only line. It keeps the pipe open for as long as it wants the server.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Start {
    /// The folder of the version whose programs to use.
    pub folder: PathBuf,
    pub home: PathBuf,
    pub secrets: Secrets,
    pub exposure: Exposure,
    /// What to go back to when the server does not start with `exposure`.
    pub fallback: Option<Exposure>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "event")]
pub enum Event {
    Progress {
        message: String,
    },
    Ready {
        address: String,
    },
    /// The server did not start with the asked exposure; the keeper goes on with the fallback.
    FellBack {
        reason: String,
    },
    /// The keeper may still go on trying; a later `Ready` tells.
    Failed {
        reason: String,
    },
}
