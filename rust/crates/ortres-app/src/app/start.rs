//! From the command line to the window: a second start hands over to the first.

use std::error::Error;
use std::process::ExitCode;

use tokio::sync::mpsc::unbounded_channel;

use super::instance::{self, Claim, HANDED_OVER, InstanceError, Request};
use super::local_server::{Home, Plan, Programs};
use crate::live::Options;

/// Runs the app until the user quits it.
pub fn start(options: Options) -> Result<ExitCode, Box<dyn Error>> {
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
            keeper: program,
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
                eprintln!("{error}");
                return Ok(ExitCode::from(HANDED_OVER));
            }
            Err(error) => return Err(error.into()),
        },
        None => None,
    };
    let (sender, requests) = unbounded_channel();
    if let Some(instance) = &mut instance
        && let Err(error) = instance.listen(move |request| sender.send(request).is_ok())
    {
        eprintln!("Another start will not find this one: {error}");
    }
    crate::run(options, plan, requests);
    drop(instance);
    Ok(ExitCode::SUCCESS)
}
