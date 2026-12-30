//! Starts today's Node server behind ortresd (see apps/server/src/sidecar.ts).

use anyhow::{Context, bail};
use serde_json::Value;
use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};

const LISTEN_LINE: &str = "ORTRES_SIDECAR_LISTEN ";

/// `--tls-cert`, `--tls-key` and `--tls-ca`; without any of them the local PKI is used.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TlsFiles {
    pub cert_path: Option<String>,
    pub key_path: Option<String>,
    pub ca_path: Option<String>,
}

impl TlsFiles {
    fn parse(value: &Value) -> Option<Self> {
        let path = |name: &str| match value.get(name)? {
            Value::Null => Some(None),
            path => Some(Some(path.as_str()?.to_string())),
        };
        Some(Self {
            cert_path: path("certPath")?,
            key_path: path("keyPath")?,
            ca_path: path("caPath")?,
        })
    }
}

/// The public listener the Node server resolved from its own flags and env.
#[derive(Debug, Clone, PartialEq)]
pub struct Listen {
    /// `None` binds every interface, as Node does without a host.
    pub host: Option<String>,
    pub port: u16,
    pub private_network_only: bool,
    pub mtls: bool,
    /// Unknown from a server that does not say.
    pub tls: Option<TlsFiles>,
    pub home_dir: String,
    pub state_dir: String,
    pub secrets_dir: String,
    pub mtls_dir: String,
    pub db_path: String,
    /// Node's `BUILD_MIGRATION_HEAD`: the schema ortresd may read.
    pub migration_head: i64,
    /// The git Node runs, when it runs one without a shell.
    pub git_command: Option<String>,
    /// The locale of Node's `Intl.Collator`, which `localeCompare` sorts by.
    pub collation_locale: String,
    /// Whether an administrator's policy applies; unknown reads as applying.
    pub managed_policy: bool,
    pub marketplace: crate::marketplace::Marketplace,
    /// The folder Node's server works in; unknown from a server that does not say.
    pub cwd: Option<String>,
    /// Whether neither a service launcher nor a desktop app can update Node's server; unknown
    /// reads as one could.
    pub no_self_update: bool,
    /// What `server.getConfig` says of Node's process; without it Node answers that itself.
    pub server_facts: Option<Value>,
}

impl Listen {
    pub fn parse(line: &str) -> Option<Self> {
        let value: Value = serde_json::from_str(line.strip_prefix(LISTEN_LINE)?).ok()?;
        Some(Self {
            host: value.get("host")?.as_str().map(str::to_string),
            port: u16::try_from(value.get("port")?.as_u64()?).ok()?,
            private_network_only: value.get("privateNetworkOnly")?.as_bool()?,
            mtls: value.get("mtls")?.as_bool()?,
            tls: value.get("tls").and_then(TlsFiles::parse),
            home_dir: value.get("homeDir")?.as_str()?.to_string(),
            state_dir: value.get("stateDir")?.as_str()?.to_string(),
            secrets_dir: value.get("secretsDir")?.as_str()?.to_string(),
            mtls_dir: value.get("mtlsDir")?.as_str()?.to_string(),
            db_path: value.get("dbPath")?.as_str()?.to_string(),
            migration_head: value.get("migrationHead")?.as_i64()?,
            git_command: match value.get("gitCommand")? {
                Value::Null => None,
                command => Some(command.as_str()?.to_string()),
            },
            collation_locale: value.get("collationLocale")?.as_str()?.to_string(),
            managed_policy: value
                .get("managedPolicy")
                .is_none_or(|policy| policy.as_bool() != Some(false)),
            marketplace: crate::marketplace::Marketplace {
                library_dir: value.get("marketplaceLibraryDir")?.as_str()?.to_string(),
                catalog: match value.get("marketplaceCatalog")? {
                    Value::Null => None,
                    catalog => Some(catalog.as_array()?.clone()),
                },
            },
            cwd: value.get("cwd").and_then(Value::as_str).map(str::to_string),
            no_self_update: value.get("serverSelfUpdate") == Some(&Value::Null),
            server_facts: value.get("serverFacts").map(|facts| {
                let mut facts = facts.clone();
                facts["serverSelfUpdate"] = value["serverSelfUpdate"].clone();
                facts
            }),
        })
    }

    /// Refuses mTLS that this process cannot serve as Node was asked to.
    pub fn check_mtls(&self, serves_mtls: bool) -> Result<(), crate::attach::Error> {
        if self.mtls && !(serves_mtls && self.tls.is_some()) {
            return Err(crate::attach::Error::Mtls);
        }
        Ok(())
    }
}

/// Spawns `node <entry> <args>` with the sidecar env; the child dies with us.
pub fn spawn(
    node: &str,
    entry: &str,
    args: &[String],
    internal_port: u16,
    secret: &str,
    ortresd_url: &str,
) -> anyhow::Result<Child> {
    Command::new(node)
        .arg(entry)
        .args(args)
        .env("ORTRES_SIDECAR_PORT", internal_port.to_string())
        .env("ORTRES_SIDECAR_SECRET", secret)
        .env(crate::internal::URL_ENV, ortresd_url)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .with_context(|| format!("could not start {node} {entry}"))
}

/// Waits for Node's listen line. Its other stdout lines are passed through.
pub async fn listen(child: &mut Child) -> anyhow::Result<Listen> {
    let stdout = child.stdout.take().context("node stdout is not piped")?;
    let mut lines = BufReader::new(stdout).lines();
    let listen = loop {
        let Some(line) = lines.next_line().await? else {
            bail!("the Node server exited before it reported its listener");
        };
        if let Some(listen) = Listen::parse(&line) {
            break listen;
        }
        println!("{line}");
    };
    tokio::spawn(async move {
        while let Ok(Some(line)) = lines.next_line().await {
            println!("{line}");
        }
    });
    Ok(listen)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_listen_line() {
        let line = r#"ORTRES_SIDECAR_LISTEN {"host":null,"port":3773,"privateNetworkOnly":true,"mtls":false,"homeDir":"/h","stateDir":"/h/u","secretsDir":"/h/u/secrets","mtlsDir":"/h/u/mtls","dbPath":"/h/u/statev2.sqlite","migrationHead":144,"gitCommand":"/usr/bin/git","collationLocale":"en-US","managedPolicy":false,"marketplaceLibraryDir":"/h/library","marketplaceCatalog":[{"id":"mcp:x"}],"cwd":"/w","serverSelfUpdate":null}"#;
        assert_eq!(
            Listen::parse(line),
            Some(Listen {
                host: None,
                port: 3773,
                private_network_only: true,
                mtls: false,
                tls: None,
                home_dir: "/h".into(),
                state_dir: "/h/u".into(),
                secrets_dir: "/h/u/secrets".into(),
                mtls_dir: "/h/u/mtls".into(),
                db_path: "/h/u/statev2.sqlite".into(),
                migration_head: 144,
                git_command: Some("/usr/bin/git".into()),
                collation_locale: "en-US".into(),
                managed_policy: false,
                marketplace: crate::marketplace::Marketplace {
                    library_dir: "/h/library".into(),
                    catalog: Some(vec![serde_json::json!({ "id": "mcp:x" })]),
                },
                cwd: Some("/w".into()),
                no_self_update: true,
                server_facts: None,
            })
        );
        let files = r#""mtls":true,"tls":{"certPath":"/c","keyPath":"/k","caPath":null}"#;
        let tls = Listen::parse(&line.replace(r#""mtls":false"#, files)).and_then(|l| l.tls);
        assert_eq!(
            tls,
            Some(TlsFiles {
                cert_path: Some("/c".into()),
                key_path: Some("/k".into()),
                ca_path: None,
            })
        );
        let older = line.replace(r#","managedPolicy":false"#, "");
        assert_eq!(Listen::parse(&older).map(|l| l.managed_policy), Some(true));
        let silent = line.replace(r#","cwd":"/w","serverSelfUpdate":null"#, "");
        let service = line.replace(
            "\"serverSelfUpdate\":null",
            "\"serverSelfUpdate\":\"boot-service\"",
        );
        for line in [silent, service] {
            assert_eq!(Listen::parse(&line).map(|l| l.no_self_update), Some(false));
        }
        assert_eq!(Listen::parse("pairingUrl: http://x"), None);
    }

    #[test]
    fn keeps_what_the_server_config_needs_of_node() {
        let line = r#"ORTRES_SIDECAR_LISTEN {"host":null,"port":1,"privateNetworkOnly":false,"mtls":false,"homeDir":"/h","stateDir":"/s","secretsDir":"/s/secrets","mtlsDir":"/s/mtls","dbPath":"/s/db","migrationHead":1,"gitCommand":null,"collationLocale":"en","marketplaceLibraryDir":"/l","marketplaceCatalog":null,"serverSelfUpdate":"boot-service","serverFacts":{"mode":"web"}}"#;
        assert_eq!(
            Listen::parse(line).and_then(|listen| listen.server_facts),
            Some(serde_json::json!({ "mode": "web", "serverSelfUpdate": "boot-service" }))
        );
    }
}
