//! The environments this app was paired with. Their session tokens live in a file of their own
//! beside the preferences, which only this user may read where the system knows such files.

use std::path::PathBuf;

use ortres_client::connection::{AccessToken, StandbyRoute, route_kind};
use ortres_client::supervisor::reducer::ConnectionRouteKind;
use ortres_shared::atomic_write::write_file_string_atomically;
use serde::{Deserialize, Serialize};

use super::preferences::PreferencesError;
use super::ssh::SshTarget;

pub(super) const FILE: &str = "environments.json";

/// A further address of an environment, with its own token. No `Debug` either.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct SavedRoute {
    address: String,
    token: String,
}

/// Has no `Debug`, as it holds a token.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedEnvironment {
    pub id: String,
    pub label: String,
    pub address: String,
    pub enabled: bool,
    token: String,
    /// The routes after the first, in preference order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    standby: Vec<SavedRoute>,
    /// A computer reached over SSH. Its address is the end of the tunnel here, which changes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh: Option<SshTarget>,
}

/// Which of two kinds of route is tried first, from `connection/routes.ts`.
fn rank(address: &str) -> u8 {
    match route_kind(address) {
        Some(ConnectionRouteKind::Loopback) => 0,
        Some(ConnectionRouteKind::Lan) => 1,
        Some(ConnectionRouteKind::Tailnet | ConnectionRouteKind::Vpn) => 2,
        Some(ConnectionRouteKind::Public) | None => 3,
        Some(ConnectionRouteKind::Ssh) => 4,
        Some(ConnectionRouteKind::Relay) => 5,
    }
}

impl SavedEnvironment {
    pub fn new(id: String, label: String, address: String, token: &AccessToken) -> Self {
        Self {
            id,
            label,
            address,
            enabled: true,
            token: token.expose().to_owned(),
            standby: Vec::new(),
            ssh: None,
        }
    }

    /// Every address, in the order they are tried.
    pub fn addresses(&self) -> impl Iterator<Item = &str> {
        let standby = self.standby.iter().map(|route| route.address.as_str());
        std::iter::once(self.address.as_str()).chain(standby)
    }

    pub(super) fn standby(&self) -> Vec<StandbyRoute> {
        let route = |route: &SavedRoute| StandbyRoute {
            address: route.address.clone(),
            token: AccessToken::new(&route.token),
        };
        self.standby.iter().map(route).collect()
    }

    fn routes(&self) -> Vec<SavedRoute> {
        let first = SavedRoute {
            address: self.address.clone(),
            token: self.token.clone(),
        };
        std::iter::once(first).chain(self.standby.clone()).collect()
    }

    fn set_routes(&mut self, mut routes: Vec<SavedRoute>) {
        if routes.is_empty() {
            return;
        }
        let first = routes.remove(0);
        (self.address, self.token) = (first.address, first.token);
        self.standby = routes;
    }

    /// A known address gets the new token in its place; another one goes ahead of the routes
    /// of its own kind and of slower kinds.
    pub(super) fn add_route(&mut self, address: &str, token: &AccessToken) {
        let mut routes = self.routes();
        let token = token.expose().to_owned();
        if let Some(known) = routes.iter_mut().find(|it| it.address == address) {
            known.token = token;
        } else {
            let at = routes
                .iter()
                .position(|it| rank(&it.address) >= rank(address))
                .unwrap_or(routes.len());
            routes.insert(
                at,
                SavedRoute {
                    address: address.to_owned(),
                    token,
                },
            );
        }
        self.set_routes(routes);
    }

    /// The last route stays: without one there is nothing to connect to.
    pub(super) fn remove_route(&mut self, address: &str) {
        let mut routes = self.routes();
        routes.retain(|it| it.address != address);
        self.set_routes(routes);
    }

    pub(super) fn token(&self) -> &str {
        &self.token
    }
}

#[derive(Default)]
pub(super) struct SavedEnvironments {
    /// `None` keeps the list in memory only.
    path: Option<PathBuf>,
    pub list: Vec<SavedEnvironment>,
}

impl SavedEnvironments {
    /// A file that cannot be read or parsed is left alone and nothing is saved over it.
    pub fn load(path: PathBuf) -> (Self, Option<PreferencesError>) {
        let list = match std::fs::read_to_string(&path) {
            Ok(text) => match serde_json::from_str(&text) {
                Ok(list) => list,
                Err(_) => return (Self::default(), Some(PreferencesError::Invalid)),
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(error) => return (Self::default(), Some(PreferencesError::Read(error))),
        };
        let saved = Self {
            path: Some(path),
            list,
        };
        (saved, None)
    }

    pub fn save(&self) -> Result<(), PreferencesError> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        let text = serde_json::to_string(&self.list).map_err(|_| PreferencesError::Invalid)?;
        write_file_string_atomically(path, &text).map_err(PreferencesError::Write)
    }

    /// Saves an environment in the place of the one with its id.
    pub fn put(&mut self, environment: SavedEnvironment) {
        match self.list.iter_mut().find(|it| it.id == environment.id) {
            Some(known) => *known = environment,
            None => self.list.push(environment),
        }
    }
}
