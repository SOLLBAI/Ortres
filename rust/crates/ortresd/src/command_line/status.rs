//! Port of `t3 status` of `apps/server/src/cli/up.ts`. It changes nothing.

use std::sync::Arc;

use ortres_shared::host_process;
use serde_json::{Value, json};

use super::Failure;
use super::auth::json_text;
use super::home::{Home, Host, version};
use super::parse::{Invocation, boolean};
use crate::auth_server_secret_store::ServerSecretStore;
use crate::cloud::boot_service::boot_service_unit_path::{
    BootServiceContext, BootServiceInput, format_boot_service_base_dir_option,
};
use crate::cloud::boot_service::with_stopped;
use crate::cloud::config::CLOUD_LINK_REVOKED;
use crate::cloud::link_state::{DesiredLink, LinkState};
use crate::cloud::pinned_runtime::{
    PinnedRuntimeHttpClient, PinnedRuntimeHttpError, PinnedRuntimeRunner,
};
use crate::cloud::public_config::PublicConfig;
use crate::process::node_child_process_spawner::NodeChildProcessSpawner;
use crate::process_runner;
use crate::service_launcher::service_log_path::read_service_environment;

#[derive(Debug, Clone, Default)]
pub struct Setup {
    pub is_supported: bool,
    pub is_installed: bool,
    pub installed_version: Option<String>,
    /// The home that the installed service has, if it is another one.
    pub other_base_dir: Option<String>,
    /// `None` in a build without Ortres Connect.
    pub connect: Option<bool>,
    pub is_connect_revoked: bool,
    pub lan: Option<bool>,
    pub host: Option<String>,
}

/// The commands that the hints name.
pub struct Hints {
    pub up: String,
    pub up_no_lan: String,
    pub connect: String,
}

impl Setup {
    /// Another home's service does not read this home's settings.
    fn serves_this_home(&self) -> bool {
        self.is_installed && self.other_base_dir.is_none()
    }

    fn is_lan_on(&self) -> bool {
        self.lan.unwrap_or_else(|| self.serves_this_home())
    }

    /// A service that says nothing about the network keeps what was usual once: open to it.
    fn has_old_default(&self) -> bool {
        self.lan.is_none() && self.serves_this_home() && self.host.is_none()
    }

    pub fn json(&self) -> Value {
        json!({
            "service": {
                "supported": self.is_supported,
                "installed": self.is_installed,
                "installedVersion": self.installed_version,
                "otherBaseDir": self.other_base_dir,
            },
            "connect": self.connect.map(|is_on| {
                json!({ "enabled": is_on, "revoked": self.is_connect_revoked })
            }),
            "lan": {
                "enabled": self.is_lan_on(),
                "inheritedDefault": self.has_old_default(),
                "hostOverride": self.host,
            },
        })
    }

    pub fn text(&self, hints: &Hints) -> String {
        if let Some(other) = &self.other_base_dir {
            return format!(
                "This machine\n  {:15}installed for another T3 home · {other}\n\nPass `{}` to manage it.",
                "Service",
                format_boot_service_base_dir_option(other)
            );
        }
        let mut rows = vec![(
            "Service",
            if !self.is_supported {
                "unavailable".to_owned()
            } else if self.is_installed {
                let installed = self.installed_version.clone().unwrap_or_else(version);
                format!("installed · t3@{installed}")
            } else {
                "not installed".to_owned()
            },
        )];
        if let Some(is_on) = self.connect {
            let connect = if is_on {
                "on · your T3 account".to_owned()
            } else if self.is_connect_revoked {
                format!("off · link revoked. Run `{}`.", hints.connect)
            } else {
                "off".to_owned()
            };
            rows.push(("Ortres Connect", connect));
        }
        let network = match &self.host {
            Some(host) => format!("overridden · ORTRES_HOST={host}"),
            None if self.has_old_default() => "on · kept from an older install".to_owned(),
            None if self.is_lan_on() => "on · pairing code only".to_owned(),
            None => "off".to_owned(),
        };
        rows.push(("Local network", network));

        let mut notes = Vec::new();
        if self.host.is_none() && self.is_lan_on() {
            notes.push(
                "Anyone on your LAN or tailnet can reach the port. A pairing code is the only lock."
                    .to_owned(),
            );
        }
        if self.has_old_default() {
            notes.push(format!(
                "Older installs keep LAN access on. Turn it off: `{}`.",
                hints.up_no_lan
            ));
        }
        let mut lines = vec!["This machine".to_owned()];
        let rows = rows.into_iter();
        lines.extend(rows.map(|(label, value)| format!("  {label:15}{value}")));
        if !notes.is_empty() {
            lines.push(String::new());
            lines.extend(notes);
        }
        lines.extend([String::new(), format!("Change access: `{}`.", hints.up)]);
        lines.join("\n")
    }
}

/// Only asks the service manager of this system.
async fn read_service(home: &Home, setup: &mut Setup) -> Result<(), Failure> {
    let input = BootServiceInput {
        base_dir: home.base_dir.to_string_lossy().into_owned(),
        logs_dir: home.state_dir.join("logs").to_string_lossy().into_owned(),
        cli_version: version(),
        host: None,
    };
    let environment = host_process::environment();
    let variables = environment
        .iter()
        .filter_map(|(name, value)| Some((name.clone(), value.clone()?)));
    let runner = Arc::new(process_runner::make(
        Arc::new(NodeChildProcessSpawner::default()),
        host_process::platform(),
        variables.collect(),
        None,
    ));
    let context = BootServiceContext {
        executable_path: host_process::executable_path(),
        platform: host_process::platform().to_owned(),
        architecture: host_process::architecture().to_owned(),
        user_id: host_process::user_id(),
        environment,
        http_client: PinnedRuntimeHttpClient::new(|_, _| {
            let message = "The status needs no download.".to_owned();
            Box::pin(std::future::ready(Err(PinnedRuntimeHttpError::Transport {
                message,
            })))
        }),
        runner: PinnedRuntimeRunner::new(move |input| {
            let runner = Arc::clone(&runner);
            Box::pin(async move { runner.run(input).await })
        }),
        sleep: Arc::new(|time| Box::pin(tokio::time::sleep(time))),
    };
    let service = with_stopped::layer(input, context).await;
    let status = service.status().await.map_err(|error| error.to_string())?;
    setup.is_supported = status.supported;
    setup.is_installed = status.installed;
    setup.installed_version = status.installed_version;
    setup.other_base_dir = status.other_base_dir;
    Ok(())
}

async fn read_network(home: &Home, setup: &mut Setup) -> Result<(), Failure> {
    let variables = read_service_environment(&home.base_dir.to_string_lossy(), &[]).await?;
    for (name, value) in variables {
        match name.as_str() {
            "ORTRES_LAN" => {
                let lan = boolean(&value).ok_or_else(|| {
                    Failure::from("ORTRES_LAN in service.env must be true or false.".to_owned())
                })?;
                setup.lan = Some(lan);
            }
            "ORTRES_HOST" => setup.host = Some(value),
            _ => {}
        }
    }
    Ok(())
}

fn read_connect(home: &Home, setup: &mut Setup) -> Result<(), Failure> {
    if !PublicConfig::of_server().is_complete {
        return Ok(());
    }
    setup.connect = Some(false);
    // Opening the store would make the folder.
    if !home.secrets_dir().is_dir() {
        return Ok(());
    }
    let secrets = ServerSecretStore::open(home.secrets_dir()).map_err(|error| error.to_string())?;
    let link = LinkState::new(Arc::new(secrets));
    let failure = |error: crate::auth_server_secret_store::SecretStoreError| error.to_string();
    let is_revoked = link.text(CLOUD_LINK_REVOKED).map_err(failure)?.is_some();
    // No tunnel starts for a link that only publishes, even where an old tunnel is stored.
    let has_tunnel = match link.desired().map_err(failure)? {
        Some(DesiredLink::Managed) => true,
        Some(DesiredLink::PublishOnly) => false,
        None => link.stored_tunnel().map_err(failure)?.is_some(),
    };
    setup.is_connect_revoked = is_revoked;
    setup.connect = Some(has_tunnel && !is_revoked);
    Ok(())
}

pub async fn run(invocation: &Invocation, host: &Host) -> Result<(), Failure> {
    let given = invocation.flag("base-dir");
    let home = Home::find(host, given)?;
    let mut setup = Setup::default();
    read_service(&home, &mut setup).await?;
    read_network(&home, &mut setup).await?;
    read_connect(&home, &mut setup)?;
    if invocation.is_on("json") {
        println!("{}", json_text(&setup.json()).trim_end());
        return Ok(());
    }
    let command = |name: &str, more: &[&str]| {
        let mut args = given.map_or_else(Vec::new, |folder| vec!["--base-dir", folder]);
        args.extend(more);
        host.command(name, &args)
    };
    let hints = Hints {
        up: command("up", &[]),
        up_no_lan: command("up", &["--no-lan"]),
        connect: command("connect", &[]),
    };
    println!("{}", setup.text(&hints));
    Ok(())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "status_tests.rs"]
mod tests;
