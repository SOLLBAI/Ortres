//! Entry point of the native Ortres app (GPUI foundation, #4143).

// A console-subsystem executable drags a conhost.exe along (about 7 MB) on Windows.
#![windows_subsystem = "windows"]

fn main() {
    ortres_app::run();
}
