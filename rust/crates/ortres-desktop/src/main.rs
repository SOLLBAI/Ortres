#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::error::Error;
use std::process::ExitCode;

use ortres_desktop::app::{self, Setup};
use ortres_desktop::instance::{self, Claim, HANDED_OVER, InstanceError, Request};
use ortres_desktop::local_server::{Home, Plan, Programs};
use ortres_desktop::options::Options;
use ortres_desktop::tray::Ending;
use ortres_desktop::update;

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
            programs,
            home: Home::of_user(options.home.as_deref())?,
            without_node: options.without_node,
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
                eprintln!("{error}");
                return Ok(ExitCode::from(HANDED_OVER));
            }
            Err(error) => return Err(error.into()),
        },
        None => None,
    };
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
        eprintln!("{error}");
        ExitCode::FAILURE
    })
}
