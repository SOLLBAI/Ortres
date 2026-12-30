//! Port of `t3 status` of `apps/server/src/cli/up.ts`. It changes nothing.

use std::sync::Arc;

use serde_json::{Value, json};

use super::Failure;
use super::auth::json_text;
use super::home::{Home, Host, version};
use super::parse::{Invocation, boolean};
use super::service::{Machine, command};
use crate::auth_server_secret_store::ServerSecretStore;
use crate::cloud::boot_service::boot_service_unit_path::{
    BootServiceStatus, format_boot_service_base_dir_option,
};
use crate::cloud::config::CLOUD_LINK_REVOKED;
use crate::cloud::link_state::{DesiredLink, LinkState};
use crate::cloud::public_config::PublicConfig;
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

    pub fn is_lan_on(&self) -> bool {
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
        let setup = self.lines(hints);
        if self.other_base_dir.is_some() {
            return format!("This machine\n{setup}");
        }
        format!("This machine\n{setup}\n\nChange access: `{}`.", hints.up)
    }

    /// `formatSetup`.
    pub fn lines(&self, hints: &Hints) -> String {
        if let Some(other) = &self.other_base_dir {
            return format!(
                "  {:15}installed for another T3 home · {other}\n\nPass `{}` to manage it.",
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
        let rows = rows.into_iter();
        let rows = rows.map(|(label, value)| format!("  {label:15}{value}"));
        let mut lines: Vec<String> = rows.collect();
        if !notes.is_empty() {
            lines.push(String::new());
            lines.extend(notes);
        }
        lines.join("\n")
    }
}

/// `readSetup`. `has_connect` is for a build with Ortres Connect.
pub async fn read(
    home: &Home,
    service: &BootServiceStatus,
    has_connect: bool,
) -> Result<Setup, Failure> {
    let mut setup = Setup {
        is_supported: service.supported,
        is_installed: service.installed,
        installed_version: service.installed_version.clone(),
        other_base_dir: service.other_base_dir.clone(),
        ..Setup::default()
    };
    read_network(home, &mut setup).await?;
    if has_connect {
        read_connect(home, &mut setup)?;
    }
    Ok(setup)
}

pub fn hints(invocation: &Invocation, host: &Host) -> Hints {
    let command = |name: &str, more: &[&str]| command(invocation, host, name, more);
    Hints {
        up: command("up", &[]),
        up_no_lan: command("up", &["--no-lan"]),
        connect: command("connect", &[]),
    }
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
    let home = Home::find(host, invocation.flag("base-dir"))?;
    let service = Machine::of_process(&home).await.status().await?;
    let has_connect = PublicConfig::of_server().is_complete;
    let setup = read(&home, &service, has_connect).await?;
    if invocation.is_on("json") {
        println!("{}", json_text(&setup.json()).trim_end());
        return Ok(());
    }
    println!("{}", setup.text(&hints(invocation, host)));
    Ok(())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "status_tests.rs"]
mod tests;
