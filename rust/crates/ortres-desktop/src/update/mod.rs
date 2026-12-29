//! Updates of an installed copy. Every version has a folder of its own, and the launcher starts the
//! one `state.json` names, so an update replaces one small file and never touches a running program.
//! A new version that does not draw its window is taken back at that same start. Nothing is
//! downloaded before the user asks for it.

mod client;
mod feed;
mod launch;
mod offer;
mod package;
mod root;
mod signature;
mod state;
mod system;
#[cfg(test)]
mod tests;

pub use launch::{STARTED_FILE_ENV, Started, confirm_start, install, launch};
pub use offer::{Phase, Updates};
pub use root::Root;
pub(crate) use system::quiet;
pub use system::{show_text, start};

#[derive(Debug, thiserror::Error)]
pub enum UpdateError {
    #[error("Could not {0}: {1}")]
    Io(&'static str, #[source] std::io::Error),
    #[error("This folder does not hold an installed copy")]
    NotInstalled,
    #[error("The installed copy's state file is not valid")]
    State,
    #[error("The package is damaged: {0}")]
    Package(String),
    #[error("The update feed is not valid: {0}")]
    Feed(&'static str),
    #[error("Could not download the update: {0}")]
    Download(String),
    #[error("The update's signature was refused: {0}")]
    Signature(String),
    #[error("The update's installer failed")]
    Installer,
    #[error("The app did not start")]
    NotStarted,
}

trait During<T> {
    fn during(self, action: &'static str) -> Result<T, UpdateError>;
}

impl<T> During<T> for std::io::Result<T> {
    fn during(self, action: &'static str) -> Result<T, UpdateError> {
        self.map_err(|error| UpdateError::Io(action, error))
    }
}
