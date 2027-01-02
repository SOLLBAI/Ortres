//! What the app offers its user: nothing is downloaded or installed before a click.

use std::sync::mpsc::Sender;
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};

use super::client::Outcome;
use super::{Root, UpdateError};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Nothing,
    Available(String),
    Installing(String),
    /// It runs once the app is started again.
    Installed(String),
    Failed(String),
}

type Changed = Box<dyn Fn() + Send + Sync>;

pub struct Updates {
    root: Root,
    phase: Mutex<Phase>,
    /// The version the user agreed to.
    agreed: Sender<String>,
    changed: OnceLock<Changed>,
}

impl Updates {
    pub(super) fn new(root: Root, agreed: Sender<String>) -> Self {
        Self {
            root,
            phase: Mutex::default(),
            agreed,
            changed: OnceLock::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Phase> {
        self.phase.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn phase(&self) -> Phase {
        self.lock().clone()
    }

    /// `changed` runs on another thread when there is something new to show.
    pub fn on_change(&self, changed: impl Fn() + Send + Sync + 'static) {
        let _ = self.changed.set(Box::new(changed));
    }

    fn set(&self, phase: Phase) {
        *self.lock() = phase;
        if let Some(changed) = self.changed.get() {
            changed();
        }
    }

    /// The user's click on the offer; whether the app has to start again for it.
    pub fn click(&self) -> bool {
        let version = match self.phase() {
            Phase::Installed(_) => return true,
            Phase::Nothing | Phase::Installing(_) => return false,
            Phase::Available(version) | Phase::Failed(version) => version,
        };
        self.set(Phase::Installing(version.clone()));
        if self.agreed.send(version.clone()).is_err() {
            self.set(Phase::Failed(version));
        }
        false
    }

    /// Takes in how a check ended, or the installation of `agreed`.
    pub(super) fn settle(&self, agreed: Option<String>, result: Result<Outcome, UpdateError>) {
        match (result, agreed) {
            (Ok(Outcome::Available(version)), _) => self.set(Phase::Available(version)),
            (Ok(Outcome::Installed(version)), _) => self.set(Phase::Installed(version)),
            // The user may try again.
            (Ok(Outcome::Busy) | Err(_), Some(version)) => self.set(Phase::Failed(version)),
            (Ok(Outcome::Busy) | Err(_), None) => {}
            // One that waits for the next start is the current one of the installed copy.
            (Ok(Outcome::Off | Outcome::Current), _) => {
                if !matches!(self.phase(), Phase::Installed(_)) {
                    self.set(Phase::Nothing);
                }
            }
        }
    }

    /// Starts the installed copy again, for an app that has ended all but itself.
    pub fn restart(&self, arguments: &[String]) -> std::io::Result<()> {
        crate::app::quiet(self.root.launcher())
            .args(arguments)
            .env_remove(super::STARTED_FILE_ENV)
            .spawn()
            .map(drop)
    }
}
