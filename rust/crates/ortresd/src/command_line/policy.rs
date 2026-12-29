//! Port of `apps/server/src/cli/policy.ts`. The server here enforces no policy: it refuses to
//! start where one is installed.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use ortres_paths::expand_home_path;
use ortres_provider::provider_core::server_random_uuid::random_uuid_v4;
use ortres_shared::host_process;
use ortres_shared::js_json;
use ortres_shared::managed_policy_file::run::PlatformPolicyDeps;
use serde_json::json;

use super::Failure;
use super::home::{Home, Host};
use super::parse::Invocation;
use super::policy_templates::{macos_profile, windows_adml, windows_admx};
use super::spec::{Argument, BASE_DIR, Check, Command, Flag, Kind, argument, command, flag, group};
use crate::managed_settings::make_managed_settings::list_manageable_settings;
use crate::policy::managed_policy::{self, LoadedPolicy, ManagedPolicy, loaded_policy};
use crate::server_runtime_state::{is_process_alive, read_persisted_server_runtime_state};
use crate::without_node;

const FILE: Argument = argument("file", Check::Any, "Policy file to validate.");
const DIRECTORY: Argument = argument(
    "directory",
    Check::Any,
    "Directory to write the templates to.",
);
const POLICY: Flag = flag(
    "policy",
    Kind::Text,
    "Policy file to put in the macOS profile. Default: a small sample.",
);
const SHOW: Command = command(
    "show",
    "Show the policy installed on this machine, and whether the running server loaded it.",
    &[BASE_DIR],
    &[],
);
const CHECK: Command = command(
    "check",
    "Validate a policy file before deploying it.",
    &[],
    &[FILE],
);
const SETTINGS: Command = command(
    "settings",
    "List the settings a policy can manage, with their defaults.",
    &[],
    &[],
);
const TEMPLATES: Command = command(
    "templates",
    "Write the Windows Group Policy template and a macOS configuration profile.",
    &[POLICY],
    &[DIRECTORY],
);
pub const COMMAND: Command = group(
    "policy",
    "Inspect the administrator's managed policy.",
    &[SHOW, CHECK, SETTINGS, TEMPLATES],
);

fn in_text(error: impl std::fmt::Display) -> Failure {
    Failure::from(error.to_string())
}

fn describe(policy: &ManagedPolicy, loaded: Option<&LoadedPolicy>) -> Result<String, Failure> {
    let (Some(document), Some(loaded)) = (&policy.document, loaded) else {
        return Ok(
            "No managed policy on this machine. Every setting belongs to the user.\n".to_owned(),
        );
    };
    let mut lines = vec![format!(
        "Managed by {} ({}, fingerprint {}).",
        loaded.organization, policy.path, loaded.fingerprint
    )];
    if let Some(url) = document["supportUrl"].as_str() {
        lines.push(format!("Support: {url}"));
    }
    lines.push(String::new());
    let settings = document["settings"].as_object();
    let settings = settings.filter(|settings| !settings.is_empty());
    let title = settings.map_or("No managed settings.", |_| "Settings:");
    lines.push(title.to_owned());
    for (path, setting) in settings.into_iter().flatten() {
        let value = js_json::stringify(&setting["value"]).map_err(in_text)?;
        let held = if setting["locked"] == true {
            "locked"
        } else {
            "default"
        };
        lines.push(format!("  {path} = {value} ({held})"));
    }
    if let Some(limits) = document.get("limits") {
        let limits = js_json::stringify_pretty(limits).map_err(in_text)?;
        lines.extend([String::new(), "Limits:".to_owned(), limits]);
    }
    Ok(format!("{}\n", lines.join("\n")))
}

/// Whether the server that runs loaded the installed policy, which waits for a restart.
fn describe_running_server(state_path: &Path, installed: Option<&LoadedPolicy>) -> String {
    let state = read_persisted_server_runtime_state(state_path);
    let Some(state) = state.filter(|state| is_process_alive(state.pid)) else {
        return "No Ortres server is running from this T3 home. The installed policy applies when one starts.".to_owned();
    };
    let server = format!(
        "The running server (pid {}, started {})",
        state.pid, state.started_at
    );
    let Some(loaded) = state.managed_policy else {
        return format!(
            "{server} does not report which policy it loaded. Restart it to apply the installed policy."
        );
    };
    let fingerprint = loaded.as_ref().map(|loaded| &loaded.fingerprint);
    let is_installed = fingerprint == installed.map(|installed| &installed.fingerprint);
    match loaded {
        None if is_installed => format!("{server} runs without a policy, as installed."),
        Some(_) if is_installed => format!("{server} loaded this policy."),
        None => {
            format!("{server} loaded no policy. Restart Ortres to apply the installed policy.")
        }
        Some(loaded) => format!(
            "{server} loaded {}'s policy from {} (fingerprint {}). Restart Ortres to apply the installed policy.",
            loaded.organization, loaded.source, loaded.fingerprint
        ),
    }
}

fn show(policy: &ManagedPolicy, home: &Home) -> Result<String, Failure> {
    let installed = loaded_policy(policy).map_err(in_text)?;
    Ok(format!(
        "{}\n{}",
        describe(policy, installed.as_ref())?,
        describe_running_server(&home.runtime_state(), installed.as_ref())
    ))
}

/// The policy in the file that `given` names. A server takes a missing file as no policy; a draft
/// that is not there checks nothing.
fn read(given: &str, host: &Host) -> Result<ManagedPolicy, Failure> {
    let file = expand_home_path(given, &host.home_directory);
    let folder = host.working_directory.clone();
    if !folder.join(&file).exists() {
        return Err(Failure::from(format!("No policy file at {given}.")));
    }
    let deps = PlatformPolicyDeps {
        read_file: Arc::new(move |path| {
            std::fs::read(folder.join(path)).map_err(|error| error.to_string())
        }),
        file_exists: Arc::new(|_| Ok(true)),
        ..without_node::policy_deps()
    };
    managed_policy::load(&deps, &file, host_process::platform()).map_err(in_text)
}

fn check(invocation: &Invocation, host: &Host) -> Result<String, Failure> {
    let policy = read(invocation.argument(0), host)?;
    let loaded = loaded_policy(&policy).map_err(in_text)?;
    describe(&policy, loaded.as_ref())
}

fn settings() -> Result<String, Failure> {
    let mut lines = Vec::new();
    for (path, value) in list_manageable_settings()? {
        let value = match value {
            Some(value) => js_json::stringify(&value).map_err(in_text)?,
            None => "(no default)".to_owned(),
        };
        lines.push(format!("{path} = {value}"));
    }
    Ok(lines.join("\n"))
}

/// Says each file once it is there.
fn templates(
    invocation: &Invocation,
    host: &Host,
    say: &mut impl FnMut(&Path),
) -> Result<(), Failure> {
    let document = match invocation.flag("policy") {
        Some(file) => read(file, host)?.document,
        None => None,
    };
    let document = document.unwrap_or_else(|| {
        json!({
            "schemaVersion": 1,
            "organization": "Example Corp",
            "limits": { "maxRuntimeMode": "auto-accept-edits", "clients": ["desktop"] },
        })
    });
    let profile = macos_profile(&document, &random_uuid_v4(), &random_uuid_v4())?;
    let output = PathBuf::from(host.resolve(invocation.argument(0)));
    let windows = output.join("windows");
    let files = [
        (windows.join("t3code.admx"), windows_admx()),
        (windows.join("en-US").join("t3code.adml"), windows_adml()),
        (output.join("macos").join("t3code.mobileconfig"), profile),
    ];
    for (file, contents) in files {
        let folder = file.parent().unwrap_or(&output);
        std::fs::create_dir_all(folder)
            .and_then(|()| std::fs::write(&file, contents))
            .map_err(|error| format!("Could not write {}: {error}", file.display()))?;
        say(&file);
    }
    Ok(())
}

pub async fn run(invocation: &Invocation, host: &Host) -> Result<(), Failure> {
    let answer = match invocation.path[..] {
        ["policy", "check"] => check(invocation, host)?,
        ["policy", "settings"] => settings()?,
        ["policy", "templates"] => {
            return templates(invocation, host, &mut |file| println!("{}", file.display()));
        }
        _ => {
            let policy = without_node::installed_policy(host_process::platform());
            let policy = policy.await.map_err(in_text)?;
            show(&policy, &Home::find(host, invocation.flag("base-dir"))?)?
        }
    };
    println!("{answer}");
    Ok(())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "policy_tests.rs"]
mod tests;
