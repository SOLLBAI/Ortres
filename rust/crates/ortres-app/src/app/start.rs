//! From the command line to the window: a second start hands over to the first.

use std::error::Error;
use std::path::PathBuf;
use std::process::ExitCode;

use tokio::sync::mpsc::unbounded_channel;

use super::activation::Workspace;
use super::instance::{self, Claim, HANDED_OVER, InstanceError, Request};
use super::local_server::{Home, Plan, Programs};
use super::update::{self, Root};
use super::update_offer;
use crate::live::Options;

/// Nothing shows what a windowed program prints, so an installed copy writes down why it ended.
const ERROR_FILE: &str = "app-error.txt";

fn error_file() -> Option<PathBuf> {
    let (root, _) = Root::of_program(&std::env::current_exe().ok()?)?;
    Some(root.folder().join(ERROR_FILE))
}

/// Says why the app ends.
pub fn report(error: &dyn std::fmt::Display) {
    eprintln!("{error}");
    let Some(file) = error_file() else { return };
    let written = std::fs::write(&file, format!("{error}\n"));
    // Shortcuts give no arguments. A version on trial is taken back, which needs no message.
    let is_clicked = std::env::args_os().len() == 1;
    if written.is_ok() && is_clicked && std::env::var_os(update::STARTED_FILE_ENV).is_none() {
        update::show_text(&file);
    }
}

/// The arguments for a restart: the folder has been opened already.
fn without_open(arguments: &[String]) -> Vec<String> {
    let mut rest = arguments.iter();
    let mut kept = Vec::new();
    while let Some(argument) = rest.next() {
        if argument == "--open" {
            rest.next();
        } else {
            kept.push(argument.clone());
        }
    }
    kept
}

/// Runs the app until the user quits it. `arguments` are what a restart is given again.
pub fn start(options: Options, arguments: &[String]) -> Result<ExitCode, Box<dyn Error>> {
    if options.quit {
        instance::quit(Home::of_user(options.home.as_deref())?.folder())?;
        return Ok(ExitCode::SUCCESS);
    }
    // A development build has no server beside it and stays as it is.
    let program = std::env::current_exe()?;
    let programs = match options.target {
        Some(_) => None,
        None => Programs::beside(&program),
    };
    let plan = match programs {
        Some(programs) => Some(Plan {
            keeper: program.clone(),
            programs,
            home: Home::of_user(options.home.as_deref())?,
        }),
        None => None,
    };
    let folder = match &options.open {
        Some(folder) => Some(Request::Workspace(Workspace::of(folder)?)),
        None => None,
    };
    let request = folder.clone().unwrap_or(if options.background {
        Request::Stay
    } else {
        Request::Open
    });
    // An app that starts no server uses no data folder either.
    let mut instance = match &plan {
        Some(plan) => match instance::claim(plan.home.folder(), &request) {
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
    let (sender, requests) = unbounded_channel();
    // This start is the app itself, so it opens the folder it was given.
    if let Some(folder) = folder {
        let _ = sender.send(folder);
    }
    if let Some(instance) = &mut instance
        && let Err(error) = instance.listen(move |request| sender.send(request).is_ok())
    {
        eprintln!("Another start will not find this one: {error}");
    }
    if let Some(file) = error_file() {
        let _ = std::fs::remove_file(file);
    }
    let updates = update::start();
    crate::run(options, plan, updates.clone(), requests);
    drop(instance);
    // Only now can the new version be the one copy that runs.
    if update_offer::restart_asked() {
        let arguments = without_open(arguments);
        match updates {
            Some(updates) => updates.restart(&arguments)?,
            None => {
                super::quiet(program).args(&arguments).spawn()?;
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}
