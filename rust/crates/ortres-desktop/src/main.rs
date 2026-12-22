#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::error::Error;

use ortres_desktop::app;
use ortres_desktop::server::ServerTarget;

fn main() -> Result<(), Box<dyn Error>> {
    let target = ServerTarget::from_args(std::env::args().skip(1))?;
    app::run(target)?;
    Ok(())
}
