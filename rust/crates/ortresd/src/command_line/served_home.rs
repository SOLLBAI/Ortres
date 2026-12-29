//! Which home a command that starts a server, or sets up what starts it, uses where nobody says it.
//! The server itself never assumes one, so it is told the folder.

use super::Failure;
use super::home::{Home, Host};
use super::parse::Invocation;
use crate::without_node::legacy_home::usual_home;

fn is_named(text: Option<&str>) -> bool {
    text.is_some_and(|text| !text.trim().is_empty())
}

/// `None` where the server finds it in its options, or refuses them. Moves an old home as
/// `migrateHomeBeforeCli` (apps/server/src/bin.ts) does.
pub async fn choose(invocation: &Invocation, host: &Host) -> Result<Option<Home>, Failure> {
    let given = invocation.flag("base-dir");
    if is_named(given.or_else(|| host.variable("ORTRES_HOME"))) {
        return Ok(None);
    }
    // The desktop app names the home behind its descriptor.
    let is_elsewhere = invocation.flag("bootstrap-fd").is_some()
        || is_named(host.variable("ORTRES_BOOTSTRAP_FD"))
        || invocation.flag("dev-url").is_some()
        || is_named(host.variable("VITE_DEV_SERVER_URL"));
    if is_elsewhere {
        return Ok(None);
    }
    // A blank one stands for the usual home, and keeps Node from moving another one there.
    if given.is_some() {
        return Home::find(host, given).map(Some);
    }
    let usual = usual_home(&host.home_directory, host.variable("ORTRES_LEGACY_HOME"));
    let usual = usual.await.map_err(|error| error.to_string())?;
    Ok(Some(Home::at(&usual)))
}

/// The home of `t3 service install` and `t3 up`, which a server then starts on.
pub async fn find(invocation: &Invocation, host: &Host) -> Result<Home, Failure> {
    match choose(invocation, host).await? {
        Some(home) => Ok(home),
        None => Home::find(host, invocation.flag("base-dir")),
    }
}

/// `args` are options of `ortresd --without-node`, which come first.
pub fn tell(mut args: Vec<String>, home: Option<&Home>) -> Vec<String> {
    if let Some(home) = home {
        args.retain(|arg| arg != "--base-dir=");
        let told = format!("--base-dir={}", home.base_dir.to_string_lossy());
        args.insert(1, told);
    }
    args
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "served_home_tests.rs"]
mod tests;
