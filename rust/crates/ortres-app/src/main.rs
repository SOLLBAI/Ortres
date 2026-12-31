//! Entry point of the native Ortres app (GPUI foundation, #4143).

// A console-subsystem executable drags a conhost.exe along (about 7 MB) on Windows.
#![windows_subsystem = "windows"]

use std::process::ExitCode;

use ortres_app::app::local_server::{self, KEEP_ARGUMENT};

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    if matches!(&arguments[..], [only] if only == KEEP_ARGUMENT) {
        return local_server::keep();
    }
    let started = ortres_app::live::Options::from_args(arguments)
        .map_err(Into::into)
        .and_then(ortres_app::app::start);
    started.unwrap_or_else(|error: Box<dyn std::error::Error>| {
        eprintln!("{error}");
        ExitCode::FAILURE
    })
}
