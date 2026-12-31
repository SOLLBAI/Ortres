//! Entry point of the native Ortres app (GPUI foundation, #4143).

// A console-subsystem executable drags a conhost.exe along (about 7 MB) on Windows.
#![windows_subsystem = "windows"]

fn main() -> std::process::ExitCode {
    match ortres_app::live::Options::from_args(std::env::args().skip(1)) {
        Ok(options) => {
            ortres_app::run(options);
            std::process::ExitCode::SUCCESS
        }
        Err(usage) => {
            eprintln!("{usage}");
            std::process::ExitCode::FAILURE
        }
    }
}
