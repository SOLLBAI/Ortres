//! Port of `t3 up` of `apps/server/src/cli/up.ts`: chooses how other devices reach this machine, and
//! has the background service run that way. An install takes the place of a service that runs Node,
//! as `service install` does.

use futures::FutureExt as _;
use futures::future::LocalBoxFuture;

use super::Failure;
use super::connect::{
    Connect, DisconnectHints, HEADLESS, LinkOptions, LiveUnlink, Outside, connected_as,
};
use super::home::{Home, Host, refuse_managed_policy, version};
use super::parse::{Invocation, boolean};
use super::served_home;
use super::service::{Machine, SIGNS_NOBODY_IN, change_text, command, write_service_env};
use super::spec::{self, BASE_DIR, Command, Flag, Kind, flag};
use super::status::{self, Setup, hints};
use super::terminal::Terminal;
use crate::cloud::boot_service::boot_service_unit_path::{
    BootServiceError, BootServiceOtherBaseDirError, BootServiceProblem, BootServiceRestart,
    BootServiceStatus,
};
use crate::cloud::boot_service::takeover::{NotTaken, RUNS_INSIDE, TakenOver, told};
use crate::cloud::link_state::DesiredLink;
use crate::cloud::service_protocol::compare_exact_service_versions;
use crate::service_launcher::service_log_path::read_service_environment;

const CONNECT: Flag = flag(
    "connect",
    Kind::Boolean,
    "Allow access through Ortres Connect with your T3 account. Turn off with --no-connect.",
);
const LAN: Flag = flag(
    "lan",
    Kind::Boolean,
    "Allow LAN and tailnet connections. Anyone there can reach the port; a pairing code is the only lock. Turn off with --no-lan.",
);
const YES: Flag = flag(
    "yes",
    Kind::Boolean,
    "Ask nothing. Keep the access settings; a new machine gets Ortres Connect. A restart stops running agent turns.",
);
pub const COMMAND: Command = Command {
    short: Some("Set up remote access and the Ortres background service."),
    examples: &[
        ("Choose remote access.", "t3 up"),
        (
            "Turn on Ortres Connect. Keep other settings.",
            "t3 up --connect",
        ),
        ("Allow LAN access with pairing codes.", "t3 up --lan"),
        ("Stop LAN access.", "t3 up --no-lan"),
        ("Take the defaults with no questions.", "t3 up --yes"),
        ("Read the settings from a script.", "t3 status --json"),
    ],
    ..spec::command(
        "up",
        "Set up remote access and the Ortres background service. Access flags skip the question, and routes not named keep their settings. Without a terminal, a needed restart runs without asking and stops running agent turns.",
        &[BASE_DIR, CONNECT, LAN, YES, HEADLESS],
        &[],
    )
};

/// The background service of one home. In the tests it is made up.
pub trait Service {
    fn status(&self) -> LocalBoxFuture<'_, Result<BootServiceStatus, Failure>>;
    /// Whether the service is this program, as it should be.
    fn is_current(&self, status: &BootServiceStatus) -> bool;
    /// Why it cannot be replaced from here.
    fn refusal(&self) -> Option<&'static str>;
    /// `None` when there was nothing to do.
    fn install<'a>(
        &'a self,
        home: &'a Home,
    ) -> LocalBoxFuture<'a, Result<Option<TakenOver>, NotTaken>>;
    fn restart(&self) -> LocalBoxFuture<'_, Result<BootServiceRestart, Failure>>;
}

impl Service for Machine {
    fn status(&self) -> LocalBoxFuture<'_, Result<BootServiceStatus, Failure>> {
        Machine::status(self).boxed_local()
    }

    fn is_current(&self, status: &BootServiceStatus) -> bool {
        Machine::is_current(self, status)
    }

    fn refusal(&self) -> Option<&'static str> {
        if !self.signs_in {
            Some(SIGNS_NOBODY_IN)
        } else if self.service.runs_this() {
            Some(RUNS_INSIDE)
        } else {
            None
        }
    }

    fn install<'a>(
        &'a self,
        home: &'a Home,
    ) -> LocalBoxFuture<'a, Result<Option<TakenOver>, NotTaken>> {
        self.reconcile(home, false).boxed_local()
    }

    fn restart(&self) -> LocalBoxFuture<'_, Result<BootServiceRestart, Failure>> {
        async move {
            let restarted = self.service.restart().await;
            restarted.map_err(|error| Failure(told(error)))
        }
        .boxed_local()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Routes {
    connect: bool,
    lan: bool,
}

#[derive(Debug, Clone, Copy, Default)]
struct Asked {
    connect: Option<bool>,
    lan: Option<bool>,
    says_yes: bool,
    is_headless: bool,
}

impl Asked {
    fn of(invocation: &Invocation) -> Self {
        let given = |name: &str| invocation.flag(name).and_then(boolean);
        let is_connect = invocation.path == ["connect"];
        Self {
            connect: if is_connect {
                Some(true)
            } else {
                given("connect")
            },
            lan: given("lan"),
            says_yes: invocation.is_on("yes"),
            is_headless: invocation.is_on("headless"),
        }
    }
}

/// `planRoutes`: what to start from, and whether to ask about it. Any route that is named means that
/// nothing is asked, and that the other one stays.
fn plan(is_installed: bool, connect: Option<bool>, lan: bool, asked: Asked) -> (Routes, bool) {
    let asks = asked.connect.is_none() && asked.lan.is_none();
    let starts = connect == Some(true) || (asks && !is_installed && connect.is_some());
    let routes = Routes {
        connect: asked.connect.unwrap_or(starts),
        lan: asked.lan.unwrap_or(lan),
    };
    (routes, asks)
}

async fn choose(routes: Routes, has_connect: bool, terminal: &mut Terminal) -> Option<Routes> {
    let connect = ("Ortres Connect", "Creates a tunnel to control your PC.");
    let lan = ("Local network", "LAN and tailnet. Pairing code required.");
    let question = "Allow connections through:";
    if has_connect {
        let picked = vec![routes.connect, routes.lan];
        let picked = terminal.choose(question, &[connect, lan], picked).await?;
        return Some(Routes {
            connect: picked[0],
            lan: picked[1],
        });
    }
    let picked = terminal.choose(question, &[lan], vec![routes.lan]).await?;
    Some(Routes {
        connect: false,
        lan: picked[0],
    })
}

struct Up<'a> {
    invocation: &'a Invocation,
    host: &'a Host,
    home: &'a Home,
    service: &'a dyn Service,
    connect: &'a Connect<'a>,
    /// Whether this build has Ortres Connect.
    has_connect: bool,
    /// Refuses under a managed policy.
    check_policy: fn() -> LocalBoxFuture<'static, Result<(), Failure>>,
}

/// What a failed step has to put back.
struct Before {
    is_installed: bool,
    /// As it was written.
    lan: Option<String>,
    /// The link was made by this command.
    is_link_new: bool,
    was_publish_only: bool,
}

impl Up<'_> {
    fn command(&self, name: &str, more: &[&str]) -> String {
        command(self.invocation, self.host, name, more)
    }

    fn disconnect_hints(&self) -> DisconnectHints {
        DisconnectHints {
            unlink: self.command("connect unlink", &[]),
            login: self.command("connect login", &[]),
        }
    }

    fn write_lan(&self, lan: bool) -> Result<(), Failure> {
        let lan = if lan { "true" } else { "false" };
        write_service_env(self.home, &[("ORTRES_LAN", Some(lan))])
    }

    /// An installed service still runs with the old settings, so what is stored has to match them. A
    /// new link goes too, so that another try sees a change. The sign-in stays.
    async fn restore(&self, before: &Before, terminal: &mut Terminal) -> Result<(), Failure> {
        if !before.is_installed {
            return Ok(());
        }
        write_service_env(self.home, &[("ORTRES_LAN", before.lan.as_deref())])?;
        if !before.is_link_new {
            return Ok(());
        }
        if before.was_publish_only {
            let put_back = self.connect.link.set_desired(DesiredLink::PublishOnly);
            return put_back.map_err(|error| Failure(error.to_string()));
        }
        self.connect
            .disconnect(false, &self.disconnect_hints(), terminal)
            .await
            .map(drop)
    }

    /// After a step that may have started the service with the new settings. Returns `failure`, which
    /// matters more than what goes wrong here.
    async fn roll_back(
        &self,
        before: &Before,
        failure: Failure,
        terminal: &mut Terminal,
    ) -> Failure {
        if before.is_installed {
            if let Err(Failure(error)) = self.restore(before, terminal).await {
                terminal.warn(&format!("Could not put the settings back: {error}"));
            }
            let _ = self.service.restart().await;
        }
        failure
    }

    fn show_serve(&self, reason: &str, lan: bool, terminal: &mut Terminal) {
        // Named either way, so that a variable of the shell cannot say otherwise.
        let serve = self.command("serve", &[if lan { "--lan" } else { "--no-lan" }]);
        terminal.say(&format!("{reason} Keep this command running:\n  {serve}"));
        if let Some(host) = self.host.variable("ORTRES_HOST") {
            terminal.warn(&format!(
                "ORTRES_HOST={host} in this shell overrides that choice. Unset it before you run the command."
            ));
        }
    }

    /// `formatNextSteps`.
    fn next_steps(&self, routes: Routes, is_installed: bool) -> String {
        let mut lines = Vec::new();
        if routes.connect {
            lines.push(
                "On your other device, sign in to Ortres Connect with the same account.".to_owned(),
            );
        }
        if routes.lan {
            let pair = self.command("pair", &[]);
            lines.push(format!("Run `{pair}`. Use the code on your other device."));
        }
        if lines.is_empty() {
            lines.push(if is_installed {
                "Remote access is off. Ortres still runs here in the background.".to_owned()
            } else {
                let run = self.command("", &[]);
                format!("Remote access is off. Run `{run}` to use Ortres here.")
            });
        }
        lines.join("\n")
    }

    async fn setup(&self, service: &BootServiceStatus) -> Result<Setup, Failure> {
        status::read(self.home, service, self.has_connect).await
    }

    /// Returns the exit code.
    async fn run(&self, asked: Asked, terminal: &mut Terminal) -> Result<i32, Failure> {
        let service = self.service.status().await?;
        let setup = self.setup(&service).await?;
        // An install would refuse this only after the questions and the changes.
        if let Some(installed_base_dir) = service.other_base_dir.clone() {
            let error = BootServiceOtherBaseDirError {
                installed_base_dir,
                base_dir: self.home.base_dir.to_string_lossy().into_owned(),
            };
            return Err(Failure(told(BootServiceError::OtherBaseDir(error))));
        }
        if setup.connect.is_none() && asked.connect == Some(true) {
            let text = "Ortres Connect is unavailable in this build.";
            return Err(Failure(text.to_owned()));
        }
        let current = Routes {
            connect: setup.connect == Some(true),
            lan: setup.is_lan_on(),
        };
        let (mut routes, asks) = plan(service.installed, setup.connect, current.lan, asked);
        let is_interactive = !asked.says_yes && terminal.is_interactive;
        if asks && is_interactive {
            if service.installed {
                let shown = setup.lines(&hints(self.invocation, self.host));
                terminal.say(&format!("Current setup\n{shown}\n"));
            }
            let Some(picked) = choose(routes, setup.connect.is_some(), terminal).await else {
                terminal.say("Nothing changed.");
                return Ok(0);
            };
            routes = picked;
        } else if asks && !asked.says_yes && !service.installed {
            let ways = match setup.connect {
                None => "--lan",
                Some(_) => "--connect or --lan",
            };
            return Err(Failure(format!(
                "No terminal. Choose access with {ways}, or use --yes for the default. See `t3 up --help`."
            )));
        }
        if (routes.connect && !current.connect) || (routes.lan && !current.lan) {
            (self.check_policy)().await?;
        }
        // Nothing to run in the background, but what was left on is still turned off.
        if !service.installed && !routes.connect && !routes.lan {
            if current.connect || setup.is_connect_revoked {
                self.connect
                    .disconnect(false, &self.disconnect_hints(), terminal)
                    .await?;
            }
            if current.lan {
                self.write_lan(false)?;
            }
            terminal.say(&self.next_steps(routes, false));
            return Ok(0);
        }
        self.apply(&service, &setup, (current, routes), asked, terminal)
            .await
    }

    async fn apply(
        &self,
        service: &BootServiceStatus,
        setup: &Setup,
        (current, routes): (Routes, Routes),
        asked: Asked,
        terminal: &mut Terminal,
    ) -> Result<i32, Failure> {
        let is_interactive = !asked.says_yes && terminal.is_interactive;
        let newer = service
            .installed_version
            .as_deref()
            .filter(|installed| compare_exact_service_versions(installed, &version()) > 0);
        let is_current = self.service.is_current(service);
        let stopped = BootServiceProblem::ServiceStopped;
        let is_stopped = service
            .problems
            .iter()
            .flatten()
            .any(|problem| *problem == stopped);
        // A service reads both only when it starts.
        let is_changed = routes.lan != current.lan || (routes.connect && !current.connect);
        let restarts =
            service.installed && (is_current || newer.is_some()) && (is_changed || is_stopped);
        let replaces = newer.is_none() && !is_current;
        // Before anything changes, which Node leaves to the install.
        if replaces
            && service.supported
            && let Some(refusal) = self.service.refusal()
        {
            return Err(Failure(refusal.to_owned()));
        }
        let updates = service.installed && replaces && !is_stopped;
        if (restarts || updates) && is_interactive && !is_stopped {
            let question = if updates {
                "Update and restart Ortres? Running agent turns will stop."
            } else {
                "Apply changes and restart? Running agent turns will stop."
            };
            if !terminal.confirm(question, true).await {
                terminal.say("Nothing changed.");
                return Ok(0);
            }
        }

        let link = &self.connect.link;
        let was_publish_only = self.has_connect
            && link.desired().map_err(|error| error.to_string())? == Some(DesiredLink::PublishOnly);
        let is_link_new = routes.connect && !current.connect;
        if is_link_new {
            let options = LinkOptions {
                is_headless: asked.is_headless,
                is_publish_only: false,
                installs_quietly: true,
            };
            let Some(identity) = self.connect.link(options, terminal).await? else {
                return Ok(0);
            };
            let who = connected_as(identity.as_deref());
            terminal.say(&format!("✓ Signed in to Ortres Connect{who}"));
        }
        // A server that runs ends its tunnel itself. When that fails, only a restart does.
        let unlinks = !routes.connect && (current.connect || setup.is_connect_revoked);
        let is_tunnel_left = unlinks
            && matches!(
                self.connect
                    .disconnect(false, &self.disconnect_hints(), terminal)
                    .await?,
                LiveUnlink::Failed(_)
            );
        let base_dir = self.home.base_dir.to_string_lossy();
        let written = read_service_environment(&base_dir, &[]).await?;
        let mut written = written.into_iter();
        let before = Before {
            is_installed: service.installed,
            lan: written
                .find(|(name, _)| name == "ORTRES_LAN")
                .map(|(_, value)| value),
            is_link_new,
            was_publish_only,
        };
        // Also without a service manager: `status` shows the choice.
        self.write_lan(routes.lan)?;
        if let Some(host) = &setup.host {
            terminal.warn(&format!(
                "ORTRES_HOST={host} in service.env overrides the network choice. Remove it to apply it."
            ));
        }

        let mut has_started = false;
        if !service.supported {
            self.show_serve("Background service unavailable.", routes.lan, terminal);
        } else {
            if let Some(newer) = newer {
                terminal.say(&format!("Keeping installed service version t3@{newer}."));
            }
            if updates && !is_interactive {
                terminal.say("Updating Ortres. Running agent turns will stop.");
            }
            let installed = match newer {
                Some(_) => Ok(None),
                None => self.service.install(self.home).await,
            };
            match installed {
                Err(NotTaken {
                    reason,
                    was_stopped,
                }) if was_stopped => {
                    return Err(self.roll_back(&before, Failure(reason), terminal).await);
                }
                // The old service still runs, so a server in this terminal would be in its way.
                Err(NotTaken { reason, .. }) if service.installed => {
                    self.restore(&before, terminal).await?;
                    let up = self.command("up", &[]);
                    terminal.say(&format!(
                        "Service setup failed: {reason} Fix that, then run `{up}` again."
                    ));
                }
                Err(NotTaken { reason, .. }) => {
                    let reason = format!("Service setup failed: {reason}");
                    self.show_serve(&reason, routes.lan, terminal);
                }
                Ok(Some(taken)) => {
                    terminal.say(&change_text(&taken));
                    has_started = true;
                }
                Ok(None) if restarts || (is_tunnel_left && service.installed) => {
                    let question = "The running service still has Ortres Connect on. Restart it? Running agent turns will stop.";
                    if restarts || !is_interactive || terminal.confirm(question, true).await {
                        if !is_interactive && !is_stopped {
                            terminal.say("Restarting Ortres. Running agent turns will stop.");
                        }
                        has_started = self.restart(&before, terminal).await?;
                    } else {
                        let restart = self.command("service restart", &[]);
                        terminal.say(&format!("Run `{restart}` to turn Ortres Connect off."));
                    }
                }
                Ok(None) => {}
            }
        }
        let is_reachable =
            !has_started || !is_link_new || self.connect.wait_for_reachability(terminal).await;

        // What took effect: a step that failed can undo a choice.
        let service = self.service.status().await?;
        let after = self.setup(&service).await?;
        let took_effect = Routes {
            connect: after.connect == Some(true),
            lan: after.is_lan_on(),
        };
        terminal.say(&format!(
            "\nThis machine\n{}\n\n{}",
            after.lines(&hints(self.invocation, self.host)),
            self.next_steps(took_effect, service.installed)
        ));
        Ok(i32::from(!is_reachable))
    }

    /// Whether the service started again by now.
    async fn restart(&self, before: &Before, terminal: &mut Terminal) -> Result<bool, Failure> {
        match self.service.restart().await {
            Ok(BootServiceRestart::Restarted) => return Ok(true),
            Ok(BootServiceRestart::Queued) => {
                terminal.say("Restart queued. This session will disconnect.");
            }
            Ok(BootServiceRestart::Skipped) => terminal.say(
                "The installed service was not restarted. Run `t3 service status` to see why.",
            ),
            Err(failure) => return Err(self.roll_back(before, failure, terminal).await),
        }
        Ok(false)
    }
}

pub async fn run(invocation: &Invocation, host: &Host) -> Result<i32, Failure> {
    let home = if invocation.path == ["up"] {
        served_home::find(invocation, host).await?
    } else {
        Home::find(host, invocation.flag("base-dir"))?
    };
    let outside = Outside::of_process(&home, host);
    if invocation.path == ["connect"] {
        outside.refuse_without_config()?;
    }
    home.make_folders().await?;
    let service = Machine::of_process(&home).await;
    let connect = Connect::open(&home, &outside)?;
    let up = Up {
        invocation,
        host,
        home: &home,
        service: &service,
        connect: &connect,
        has_connect: outside.config.is_complete,
        check_policy: || refuse_managed_policy().boxed_local(),
    };
    let mut terminal = Terminal::of_process(host);
    up.run(Asked::of(invocation), &mut terminal).await
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "up_tests.rs"]
mod tests;
