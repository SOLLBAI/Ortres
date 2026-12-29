//! Port of `apps/server/src/cli/update.ts`. Differences to Node:
//! - A release that still needs Node is refused, as nothing here could start it later.
//! - The service gets a new version only on trial (`service_launcher::trial`), so its launcher puts
//!   the old one back when that does not work. Where the launcher cannot do that, the service stays
//!   as it is and the text names `service install`.
//! - The `t3` command follows after the service, so that both stay on the old version together.

use std::io::{IsTerminal as _, Write as _};
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures::FutureExt as _;
use ortres_provider::outbound_client;
use ortres_shared::cli_release::{
    CLI_RELEASE_BASE_URL_ENV, CLI_RELEASE_CHANNELS, CLI_RELEASES_PAGE_URL, CliReleaseChannel,
    cli_release_channel_of, cli_release_index_page_url, newest_cli_release_version,
};
use ortres_shared::host_process;
use reqwest::header::{ACCEPT, USER_AGENT};
use serde::Deserialize;

use super::Failure;
use super::home::{Home, Host, refuse_managed_policy, version};
use super::install::write_launcher;
use super::parse::Invocation;
use super::service::{Machine, change_text, command as command_for_home};
use super::spec::{Argument, BASE_DIR, Check, Command, Flag, Kind, argument, command, flag};
use super::terminal::Terminal;
use crate::cli::invocation::HostProcess;
use crate::cloud::boot_service::boot_service_unit_path::{BootServiceRestart, BootServiceStatus};
use crate::cloud::boot_service::takeover::told;
use crate::cloud::node_self_update::{http_client, runner};
use crate::cloud::pinned_runtime::{
    PinnedRuntimeError, PinnedRuntimeHttpClient, PinnedRuntimeInstallInput, PinnedRuntimePaths,
    PinnedRuntimePreflightBlockedError, PinnedRuntimeProgress, PinnedRuntimeProgressCallback,
    PinnedRuntimeRunner, pinned_runtime_versions_dir,
};
use crate::cloud::published_archive::{
    PINNED_RUNTIME_LAUNCHERS_FILE, ensure_pinned_runtime_installed, find_posix_launcher,
    generated_windows_shim_target, is_unpublished_release, launcher_owns_versions_dir,
    record_pinned_runtime_launcher, resolve_launcher_path, windows_shim_target,
};
use crate::cloud::self_update::{SelfUpdateHost, prune_runtimes_on_start};
use crate::cloud::service_preflight::run_staged_service_preflight;
use crate::cloud::service_protocol::{
    SERVICE_LAUNCHER_PROTOCOL, ServiceUpdateRecord, compare_exact_service_versions,
    is_exact_service_version,
};
use crate::fetch_client;
use crate::process_runner::ProcessRunInput;
use crate::server_runtime_state::read_live_server_runtime_state;
use crate::service_launcher::PREPARED_TIMEOUT_MS;
use crate::service_launcher::launcher::{Launcher, LauncherSelectionOptions, UpdateRequest};
use crate::service_launcher::restore_marker_path::{
    read_service_state, service_launcher_is_serving, service_state_path,
};
use crate::service_launcher::service_log_path::BackupSpaceProbe;
use crate::without_node;

const CHANNEL: Flag = flag(
    "channel",
    Kind::Choice(&CLI_RELEASE_CHANNELS),
    "Release channel to follow. Defaults to the channel this t3 was published on.",
);
const ALLOW_DOWNGRADE: Flag = flag(
    "allow-downgrade",
    Kind::Boolean,
    "Allow moving to an older version than the one running.",
);
const YES: Flag = Flag {
    alias: Some("y"),
    ..flag(
        "yes",
        Kind::Boolean,
        "Restart the background service without asking. Required to restart it from a script, where there is no prompt.",
    )
};
const VERSION: Argument = Argument {
    required: false,
    ..argument(
        "version",
        Check::Any,
        "Exact version to install. Defaults to the newest release on the channel.",
    )
};
pub const COMMAND: Command = command(
    "update",
    "Download a newer t3 and switch this machine to it, including the background service when one is installed.",
    &[BASE_DIR, CHANNEL, ALLOW_DOWNGRADE, YES],
    &[VERSION],
);

const INDEX_TIMEOUT: Duration = Duration::from_secs(30);
const INDEX_MAX_PAGES: u64 = 10;
const LOOK: Duration = Duration::from_millis(500);
/// Past the time that the launcher gives the new version.
const TRIAL_LIMIT: Duration = Duration::from_millis(PREPARED_TIMEOUT_MS + 5 * 60_000);
const CHECK_TIMEOUT: &str = "30 seconds";
/// Of stable releases from before protocol 4.
const OLD_LAUNCHER_PROTOCOL: u32 = 3;

type IndexPage = Box<dyn Fn(u64) -> String + Send + Sync>;

/// Where the releases come from, and what looks at them.
struct Releases {
    index: IndexPage,
    base_url: Option<String>,
    token: Option<String>,
    http: PinnedRuntimeHttpClient,
    runner: PinnedRuntimeRunner,
    on_progress: Option<PinnedRuntimeProgressCallback>,
}

struct Asked<'a> {
    version: Option<&'a str>,
    channel: Option<CliReleaseChannel>,
    allow_downgrade: bool,
    yes: bool,
}

struct Update<'a> {
    asked: Asked<'a>,
    /// Of this program.
    version: String,
    process: HostProcess,
    home: &'a Home,
    machine: &'a Machine,
    releases: Releases,
    /// `t3 service install` for this home.
    install_command: String,
}

/// What happens to the service of this home.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Plan {
    /// None is here.
    Nothing,
    /// It runs the target already.
    Current,
    /// Its launcher tries the target and can go back.
    Trial,
    /// Its launcher cannot do that, or somebody said no.
    Leave,
}

enum Switched {
    Done,
    /// By the service manager, once this session is gone.
    Later,
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    #[serde(default)]
    draft: bool,
}

impl Releases {
    fn of_process(host: &Host) -> Self {
        let set = |name| {
            let value = host.variable(name).map(str::trim);
            value.filter(|value| !value.is_empty()).map(str::to_owned)
        };
        Self {
            index: Box::new(cli_release_index_page_url),
            base_url: set(CLI_RELEASE_BASE_URL_ENV),
            token: set("GH_TOKEN").or_else(|| set("GITHUB_TOKEN")),
            http: http_client(),
            runner: runner(),
            on_progress: Some(progress_lines()),
        }
    }

    async fn page(&self, page: u64) -> Result<Vec<Release>, String> {
        let mut request = outbound_client::client()
            .get((self.index)(page))
            .header(ACCEPT, "application/vnd.github+json")
            // GitHub refuses a request without one.
            .header(USER_AGENT, "node");
        if let Some(token) = &self.token {
            request = request.bearer_auth(token);
        }
        let asked = async {
            let response = fetch_client::send(request).await?.error_for_status()?;
            response.text().await
        };
        let body = tokio::time::timeout(INDEX_TIMEOUT, asked)
            .await
            .map_err(|_| "Timed out listing t3 releases.")?
            .map_err(|_| "Could not list t3 releases.")?;
        serde_json::from_str(&body)
            .map_err(|_| "The t3 release index had an unexpected shape.".to_owned())
    }

    /// `resolveNewestVersion`.
    async fn newest(&self, channel: CliReleaseChannel) -> Result<String, String> {
        for page in 1..=INDEX_MAX_PAGES {
            let releases = self.page(page).await?;
            let tags: Vec<_> = releases
                .iter()
                .map(|release| (release.tag_name.as_str(), release.draft))
                .collect();
            if let Some(version) = newest_cli_release_version(&tags, channel) {
                return Ok(version);
            }
            if releases.is_empty() {
                break;
            }
        }
        Err(format!(
            "No published {channel} release was found at {CLI_RELEASES_PAGE_URL}. Publish a CLI archive there, or pass an exact version."
        ))
    }
}

/// `createUpdateProgress`, in one line for each step, and with a count on a terminal.
fn progress_lines() -> PinnedRuntimeProgressCallback {
    let is_terminal = std::io::stderr().is_terminal();
    let shown = Mutex::new(String::new());
    Arc::new(move |progress| {
        let text = match progress {
            PinnedRuntimeProgress::Download { received, total } => {
                let total = total.filter(|total| is_terminal && *total > 0);
                total.map_or_else(
                    || "Downloading...".to_owned(),
                    |total| format!("Downloading... {}%", (received * 100 / total).min(100)),
                )
            }
            PinnedRuntimeProgress::Verify => "Verifying the download...".to_owned(),
            PinnedRuntimeProgress::Extract => "Extracting Ortres...".to_owned(),
            PinnedRuntimeProgress::Validate => "Checking the new executable...".to_owned(),
            PinnedRuntimeProgress::Cached => "Using the downloaded release...".to_owned(),
        };
        let mut shown = shown.lock().unwrap_or_else(PoisonError::into_inner);
        if *shown == text {
            return;
        }
        let is_count = shown.contains('%') && text.contains('%');
        let start = if is_count { "\r" } else { "" };
        let is_open = text.contains('%') && !text.ends_with("100%");
        let end = if is_open { "" } else { "\n" };
        let _ = write!(std::io::stderr(), "{start}  {text}{end}");
        *shown = text;
    })
}

/// Whether the runtime does what only a program without Node does. Node refuses the first word.
async fn check_runs_alone(
    runner: &PinnedRuntimeRunner,
    runtime: &PinnedRuntimePaths,
    version: &str,
) -> Result<(), PinnedRuntimeError> {
    let args = [
        without_node::ARGUMENT,
        "__ssh-helper",
        "update-remaining",
        &runtime.sentinel_path,
    ];
    let ran = runner
        .run(ProcessRunInput {
            command: runtime.entry_path.clone(),
            args: args.map(str::to_owned).to_vec(),
            cwd: None,
            spawn_cwd: None,
            timeout: Some(CHECK_TIMEOUT.to_owned()),
            env: None,
            stdin: None,
            on_stdout_chunk: None,
            on_spawn: None,
            max_output_bytes: None,
            output_mode: None,
            truncated_marker: None,
            timeout_behavior: None,
        })
        .await;
    if ran.is_ok_and(|output| output.code == Some(0)) {
        return Ok(());
    }
    Err(PinnedRuntimePreflightBlockedError {
        version: version.to_owned(),
        reason: format!(
            "t3@{version} still needs Node, so this t3 did not switch to it. Nothing was changed."
        ),
    }
    .into())
}

/// `findWindowsShim`: a program does not see the shim that started it, so this looks for the one
/// that names it.
fn find_windows_shim(process: &HostProcess, launched_as: &str, base_dir: &Path) -> Option<String> {
    let variable = |name: &str| process.environment.get(name).map(String::as_str);
    let search_path = variable("PATH").or_else(|| variable("Path"));
    let folders = variable("ORTRES_INSTALL_BIN_DIR")
        .into_iter()
        .chain(search_path.unwrap_or_default().split(';'))
        .filter(|folder| !folder.trim().is_empty())
        .map(|folder| Path::new(folder).join("t3.cmd"));
    let is_same = |target: String| target.replace('/', "\\").eq_ignore_ascii_case(launched_as);
    for shim in folders {
        let contents = std::fs::read_to_string(&shim).unwrap_or_default();
        if windows_shim_target(&contents).is_some_and(is_same) {
            return Some(shim.to_string_lossy().into_owned());
        }
    }
    let recorded = base_dir.join("runtime").join(PINNED_RUNTIME_LAUNCHERS_FILE);
    let recorded = std::fs::read_to_string(recorded).unwrap_or_default();
    let mut recorded = recorded.lines().filter(|shim| {
        let shim = Path::new(shim);
        let name = shim.file_name().unwrap_or_default();
        shim.is_absolute() && name.eq_ignore_ascii_case("t3.cmd")
    });
    let found = recorded.find(|shim| {
        let contents = std::fs::read_to_string(shim).unwrap_or_default();
        generated_windows_shim_target(&contents).is_some_and(is_same)
    });
    found.map(str::to_owned)
}

/// `repointLauncher`: only a launcher into this home's versions is touched. It is recorded first,
/// so that no cleanup meets one that it does not know.
fn repoint_launcher(
    process: &HostProcess,
    base_dir: &Path,
    target: &str,
) -> Result<Option<String>, String> {
    let is_windows = process.platform == "win32";
    let environment: Vec<_> = process
        .environment
        .iter()
        .map(|(name, value)| (name.clone(), Some(value.clone())))
        .collect();
    let launched_as = resolve_launcher_path(
        &process.invoked_as,
        &process.working_directory,
        &environment,
        &process.platform,
    );
    let Some(launched_as) = launched_as else {
        return Ok(None);
    };
    let base = base_dir.to_string_lossy();
    let versions_dir = pinned_runtime_versions_dir(&base);
    let found = if is_windows {
        find_windows_shim(process, &launched_as, base_dir)
            .filter(|_| launcher_owns_versions_dir(&versions_dir, &launched_as))
    } else {
        find_posix_launcher(
            &launched_as,
            &versions_dir,
            &process.working_directory,
            &environment,
            &process.home_directory,
        )
    };
    let Some(launcher) = found else {
        return Ok(None);
    };
    record_pinned_runtime_launcher(&base, &launcher)
        .map_err(|error| format!("Could not record the t3 launcher at {launcher}: {error}"))?;
    let link = Path::new(&launcher);
    let folder = link.parent().unwrap_or(Path::new("."));
    write_launcher(link, folder, target, is_windows, true)
        .map_err(|error| format!("Could not repoint the t3 launcher at {launcher}: {error}"))?;
    Ok(Some(launcher))
}

/// The channel as the text of it names it, except the usual one.
fn on_channel(version: &str) -> String {
    match cli_release_channel_of(version) {
        "stable" => version.to_owned(),
        channel => format!("{version} ({channel})"),
    }
}

impl Update<'_> {
    fn base_dir(&self) -> String {
        self.home.base_dir.to_string_lossy().into_owned()
    }

    async fn target(&self) -> Result<String, Failure> {
        let Some(version) = self.asked.version else {
            let channel = self.asked.channel;
            let channel = channel.unwrap_or_else(|| cli_release_channel_of(&self.version));
            return Ok(self.releases.newest(channel).await?);
        };
        if is_exact_service_version(version) {
            Ok(version.to_owned())
        } else {
            Err(Failure(format!("'{version}' is not an exact t3 version.")))
        }
    }

    /// `false` when somebody does not want it.
    async fn accepts_preview(
        &self,
        terminal: &mut Terminal,
        target: &str,
    ) -> Result<bool, Failure> {
        let current = cli_release_channel_of(&self.version);
        if cli_release_channel_of(target) != "preview" || current == "preview" {
            return Ok(true);
        }
        terminal.say(&format!(
            "t3@{target} is a preview build.\n  Preview builds are cut by maintainers from unreleased branches to exercise the release\n  pipeline. They can be broken, receive no fixes, and are never offered as updates; you\n  will have to switch back to {current} yourself with `t3 update --channel {current} --allow-downgrade`."
        ));
        if !terminal.is_interactive {
            return Err(Failure(
                "Refusing to install a preview build without confirmation. Run this from a terminal to confirm, or pass --channel preview from an interactive shell."
                    .to_owned(),
            ));
        }
        let question = "Install the preview build anyway?";
        let is_wanted = terminal.confirm(question, false).await;
        if !is_wanted {
            terminal.say("Left as is.");
        }
        Ok(is_wanted)
    }

    async fn asks_to_restart(&self, terminal: &mut Terminal, question: &str) -> bool {
        terminal.say(
            "  A background service is installed for this T3 home. Restarting it interrupts anything running in it: agent turns, terminals, remote clients.",
        );
        if self.asked.yes {
            return true;
        }
        if terminal.is_interactive {
            return terminal.confirm(question, true).await;
        }
        terminal.say(
            "  Not a terminal, so the service keeps running its current version. Rerun with --yes to restart it now.",
        );
        false
    }

    /// This version is the one that was asked for, so only the service can be behind.
    async fn repair_service(
        &self,
        terminal: &mut Terminal,
        status: &BootServiceStatus,
    ) -> Result<(), Failure> {
        let version = &self.version;
        let channel = cli_release_channel_of(version);
        let is_here = status.supported && status.installed && status.other_base_dir.is_none();
        if !is_here || self.machine.is_current(status) {
            let what = if is_here {
                "t3 and its background service are"
            } else {
                "t3 is"
            };
            terminal.say(&format!("{what} already on {version} ({channel})."));
            return Ok(());
        }
        let before = status.installed_version.as_deref();
        let before = before.unwrap_or("(unknown version)");
        terminal.say(&format!(
            "  Updating the background service {before} -> {version} ({channel})."
        ));
        let question = "Restart the background service now?";
        if !self.asks_to_restart(terminal, question).await {
            terminal.say(&self.later_text(version, status));
            return Ok(());
        }
        let taken = self
            .machine
            .reconcile(self.home, self.asked.allow_downgrade)
            .await
            .map_err(|error| Failure(error.reason))?;
        terminal.say(&taken.map_or_else(
            || format!("  Background service already on {version}"),
            |taken| change_text(&taken),
        ));
        Ok(())
    }

    fn later_text(&self, target: &str, status: &BootServiceStatus) -> String {
        let running = status.installed_version.as_deref();
        let running = running.unwrap_or("an unknown version");
        let is_older = is_exact_service_version(running)
            && compare_exact_service_versions(target, running) < 0;
        let option = if is_older { " --allow-downgrade" } else { "" };
        format!(
            "  Background service still running {running}. Run `{}{option}` with the new t3 when you are ready to switch it to {target}.",
            self.install_command
        )
    }

    async fn install(&self, target: &str) -> Result<PinnedRuntimePaths, Failure> {
        let is_older = compare_exact_service_versions(target, &self.version) < 0;
        let protocol = if is_older {
            OLD_LAUNCHER_PROTOCOL
        } else {
            SERVICE_LAUNCHER_PROTOCOL
        };
        let database = self.home.database().to_string_lossy().into_owned();
        let runner = self.releases.runner.clone();
        let checked = target.to_owned();
        let input = PinnedRuntimeInstallInput {
            base_dir: self.base_dir(),
            version: target.to_owned(),
            platform: self.process.platform.clone(),
            arch: host_process::architecture().to_owned(),
            release_base_url: self.releases.base_url.clone(),
            require_published_release: None,
            http_client: self.releases.http.clone(),
            runner: self.releases.runner.clone(),
            validate: Arc::new(move |runtime| {
                let (runner, target, database) =
                    (runner.clone(), checked.clone(), database.clone());
                async move {
                    check_runs_alone(&runner, &runtime, &target).await?;
                    run_staged_service_preflight(&runner, &runtime, &target, &database, protocol)
                        .await
                }
                .boxed()
            }),
            on_progress: self.releases.on_progress.clone(),
            retry_delay_ms: None,
            stall_timeout_ms: None,
        };
        let installed = ensure_pinned_runtime_installed(input).await;
        installed.map_err(|error| {
            Failure(match &error {
                error if is_unpublished_release(error) => format!(
                    "No release archive was published for t3@{target} at {CLI_RELEASES_PAGE_URL}."
                ),
                PinnedRuntimeError::Preflight(error) => error.reason.clone(),
                PinnedRuntimeError::Install(error) => error.to_string(),
            })
        })
    }

    /// The launcher of the service tries the target once it starts again, and this waits for what
    /// comes of it.
    async fn switch_service(
        &self,
        target: &str,
        status: &BootServiceStatus,
    ) -> Result<Switched, Failure> {
        let base_dir = self.base_dir();
        let state_path = service_state_path(&base_dir);
        let state = read_service_state(&state_path).await?;
        let from = state.active_version.clone();
        let options = LauncherSelectionOptions {
            backup_space_probe: BackupSpaceProbe::of_host(),
            service_unit: None,
        };
        let database = self.home.database();
        let request = UpdateRequest {
            target_version: target,
            db_path: &database.to_string_lossy(),
        };
        let mut launcher = Launcher::new(&base_dir, state, options);
        let pending = launcher.request_update(request).await?;
        let restarted = self.machine.service.restart().await.map_err(told);
        match restarted {
            Ok(BootServiceRestart::Restarted) => {}
            Ok(BootServiceRestart::Queued) => return Ok(Switched::Later),
            Ok(BootServiceRestart::Skipped) => {
                launcher.withdraw_update().await?;
                return Err(Failure(format!(
                    "The background service is gone, so t3@{target} was not tried. This t3 stays on {}.",
                    self.version
                )));
            }
            Err(error) => {
                return Err(Failure(format!(
                    "t3@{target} is downloaded, but the background service did not start again: {error} It tries t3@{target} as soon as it starts. This t3 stays on {} until then.",
                    self.version
                )));
            }
        }
        let mut waited = Duration::ZERO;
        while waited < TRIAL_LIMIT {
            // On Windows a read can meet the moment in which the file is replaced.
            let update = read_service_state(&state_path).await;
            match update.map(|state| state.update) {
                Err(_) => {}
                Ok(Some(ServiceUpdateRecord::Pending(update))) if update.id == pending.id => {}
                Ok(Some(ServiceUpdateRecord::Committed { id, .. })) if id == pending.id => {
                    return Ok(Switched::Done);
                }
                Ok(Some(
                    ServiceUpdateRecord::RolledBack { id, reason, .. }
                    | ServiceUpdateRecord::Failed { id, reason, .. },
                )) if id == pending.id => {
                    return Err(Failure(format!(
                        "t3@{target} did not work as the background service ({}), so the service went back to t3@{from} and the database from before. This t3 stays on {} too.\nLog: {}",
                        reason.unwrap_or_else(|| "no reason was given".to_owned()),
                        self.version,
                        status.log_path
                    )));
                }
                Ok(_) => {
                    return Err(Failure(format!(
                        "Something else changed the background service meanwhile, so this t3 stays on {}.",
                        self.version
                    )));
                }
            }
            self.machine.system.sleep(LOOK).await;
            waited += LOOK;
        }
        Err(Failure(format!(
            "The background service still tries t3@{target}. It goes back to t3@{from} by itself when that does not work. This t3 stays on {}.\nLog: {}",
            self.version, status.log_path
        )))
    }

    async fn run(&self, terminal: &mut Terminal) -> Result<(), Failure> {
        let target = self.target().await?;
        if !self.accepts_preview(terminal, &target).await? {
            return Ok(());
        }
        let status = self.machine.status().await?;
        if target == self.version {
            return self.repair_service(terminal, &status).await;
        }
        let is_here = status.supported && status.installed && status.other_base_dir.is_none();
        let service_version = status.installed_version.as_deref().filter(|_| is_here);
        let newest = service_version
            .filter(|version| compare_exact_service_versions(version, &self.version) > 0)
            .unwrap_or(&self.version);
        let is_older = compare_exact_service_versions(&target, newest) < 0;
        if is_older && !self.asked.allow_downgrade {
            return Err(Failure(format!(
                "t3@{target} is older than the installed {newest}. Pass --allow-downgrade to install it anyway."
            )));
        }
        // Before the switch, which gives the home another server.
        let base_dir = self.base_dir();
        let by_hand = read_live_server_runtime_state(&self.home.runtime_state())
            .filter(|state| state.service_managed != Some(true))
            .filter(|_| !(is_here && service_launcher_is_serving(&base_dir)));

        terminal.say(&format!(
            "  Updating Ortres {} → {}",
            self.version,
            on_channel(&target)
        ));
        let question = "Restart the background service once the download is verified?";
        let plan = if !is_here {
            Plan::Nothing
        } else if service_version == Some(target.as_str()) {
            Plan::Current
        } else if !is_older
            && self.machine.is_current(&status)
            && self.asks_to_restart(terminal, question).await
        {
            Plan::Trial
        } else {
            Plan::Leave
        };
        let runtime = self.install(&target).await?;
        let mut is_later = false;
        if plan == Plan::Trial {
            terminal.say(&format!(
                "  Trying {target} as the background service. With a large database this takes some minutes."
            ));
            is_later = matches!(
                self.switch_service(&target, &status).await?,
                Switched::Later
            );
        }
        let repointed = repoint_launcher(&self.process, &self.home.base_dir, &runtime.entry_path)?;
        if !is_later {
            let host = SelfUpdateHost {
                platform: self.process.platform.clone(),
                arch: host_process::architecture().to_owned(),
                executable_path: self.process.executable_path.clone(),
                home_dir: self.process.home_directory.clone(),
                environment: self.process.environment.clone(),
                current_version: self.version.clone(),
            };
            prune_runtimes_on_start(&base_dir, true, &host, &self.releases.runner).await;
        }

        terminal.say(&format!("  Installed Ortres {target}"));
        terminal.say(&match repointed {
            Some(_) => "  Run t3 to get started.".to_owned(),
            None => format!("  Run {}", runtime.entry_path),
        });
        match plan {
            Plan::Trial if is_later => terminal.say(&format!(
                "  Background service switching to {target} outside this session, since this session runs inside it and disconnects when it restarts. It goes back by itself if {target} does not work. Result: {}",
                status.log_path
            )),
            Plan::Trial => {
                terminal.say(&format!("  Background service restarted on {target}"));
            }
            Plan::Current => terminal.say(&format!("  Background service already on {target}")),
            Plan::Leave => terminal.say(&self.later_text(&target, &status)),
            Plan::Nothing => {
                if let Some(other) = &status.other_base_dir {
                    terminal.say(&format!(
                        "  The background service serves {other} and was left unchanged."
                    ));
                }
            }
        }
        if let Some(server) = by_hand {
            terminal.say(&format!(
                "  A server started by hand is still running at {} (pid {}). Stop it and start it again to pick up {target}.",
                server.origin, server.pid
            ));
        }
        Ok(())
    }
}

pub async fn run(invocation: &Invocation, host: &Host) -> Result<(), Failure> {
    refuse_managed_policy().await?;
    let home = Home::find(host, invocation.flag("base-dir"))?;
    let machine = Machine::of_process(&home).await;
    let channel = invocation.flag("channel");
    let asked = Asked {
        version: invocation.arguments.first().map(String::as_str),
        channel: CLI_RELEASE_CHANNELS
            .into_iter()
            .find(|known| Some(*known) == channel),
        allow_downgrade: invocation.is_on("allow-downgrade"),
        yes: invocation.is_on("yes"),
    };
    let update = Update {
        asked,
        version: version(),
        process: host.process(),
        home: &home,
        machine: &machine,
        releases: Releases::of_process(host),
        install_command: command_for_home(invocation, host, "service install", &[]),
    };
    update.run(&mut Terminal::of_process(host)).await
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "update_tests.rs"]
mod tests;
