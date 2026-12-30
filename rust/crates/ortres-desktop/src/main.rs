#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::error::Error;
use std::path::PathBuf;
use std::process::ExitCode;

use ortres_desktop::app::{self, Setup};
use ortres_desktop::instance::{self, Claim, HANDED_OVER, InstanceError, Request};
use ortres_desktop::local_server::{Home, Plan, Programs};
use ortres_desktop::options::Options;
use ortres_desktop::tray::Ending;
use ortres_desktop::update;

/// Nothing shows what a windowed program prints, so an installed copy writes down why it ended.
const ERROR_FILE: &str = "app-error.txt";

fn error_file() -> Option<PathBuf> {
    let (root, _) = update::Root::of_program(&std::env::current_exe().ok()?)?;
    Some(root.folder().join(ERROR_FILE))
}

fn report(error: &dyn std::fmt::Display) {
    eprintln!("{error}");
    let Some(file) = error_file() else { return };
    let written = std::fs::write(&file, format!("{error}\n"));
    // Shortcuts give no arguments. A version on trial is taken back, which needs no message.
    let is_clicked = std::env::args_os().len() == 1;
    if written.is_ok() && is_clicked && std::env::var_os(update::STARTED_FILE_ENV).is_none() {
        update::show_text(&file);
    }
}

fn run() -> Result<ExitCode, Box<dyn Error>> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let options = Options::from_args(arguments.iter().cloned())?;
    if options.quit {
        instance::quit(Home::of_user(options.home.as_deref())?.folder())?;
        return Ok(ExitCode::SUCCESS);
    }

    let programs = match options.target {
        Some(_) => None,
        None => Programs::beside(&std::env::current_exe()?),
    };
    let plan = match programs {
        Some(programs) => Some(Plan {
            without_node: options.without_node || !programs.have_node(),
            programs,
            home: Home::of_user(options.home.as_deref())?,
        }),
        None => None,
    };
    let request = if options.background {
        Request::Stay
    } else {
        Request::Open
    };
    // An app that starts no server uses no data folder either.
    let mut instance = match &plan {
        Some(plan) => match instance::claim(plan.home.folder(), request) {
            Ok(Claim::First(instance)) => Some(instance),
            Ok(Claim::HandedOver) => return Ok(ExitCode::from(HANDED_OVER)),
            Err(error @ InstanceError::Silent) => {
                report(&error);
                return Ok(ExitCode::from(HANDED_OVER));
            }
            Err(error) => return Err(error.into()),
        },
        None => None,
    };
    if let Some(file) = error_file() {
        let _ = std::fs::remove_file(file);
    }
    let updates = update::start();
    let setup = Setup {
        target: options.target,
        plan,
        updates: updates.clone(),
        background: options.background,
    };
    // It comes back once its server has stopped.
    let ending = app::run(setup, instance.as_mut())?;
    drop(instance);
    if ending == Ending::Restart
        && let Some(updates) = updates
    {
        updates.restart(&arguments)?;
    }
    Ok(ExitCode::SUCCESS)
}

fn main() -> ExitCode {
    run().unwrap_or_else(|error| {
        report(&error);
        ExitCode::FAILURE
    })
}
