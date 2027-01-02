//! What the app is besides its window: one copy for each data folder, and the server behind it.
//!
//! Taken over from `ortres-desktop` (#4239), which packages the programs until Z3 switches over.
//! The program is its own keeper: `main` runs [`local_server::keep`] for
//! [`local_server::KEEP_ARGUMENT`], so a version's folder needs `ortresd` beside the app and no
//! second program.

pub mod activation;
pub mod instance;
pub mod local_server;
pub mod menu;
pub mod own_server;
pub mod popout;
pub mod quit;
pub mod quit_hold;
mod start;
pub mod tray;
pub mod update;
pub mod update_offer;
pub mod window;

pub use start::{report, start};

use std::ffi::OsStr;
use std::process::{Command, Stdio};

/// A console program without its window.
pub(crate) fn quiet(program: impl AsRef<OsStr>) -> Command {
    let mut command = Command::new(program);
    command.stdin(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}
