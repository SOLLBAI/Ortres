//! Where this server listens and where its home is, as `without_node` resolved them.

use serde_json::Value;

/// `--tls-cert`, `--tls-key` and `--tls-ca`; without any of them the local PKI is used.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TlsFiles {
    pub cert_path: Option<String>,
    pub key_path: Option<String>,
    pub ca_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Listen {
    /// `None` binds every interface.
    pub host: Option<String>,
    pub port: u16,
    pub private_network_only: bool,
    pub mtls: bool,
    pub tls: Option<TlsFiles>,
    pub home_dir: String,
    pub state_dir: String,
    pub secrets_dir: String,
    pub mtls_dir: String,
    pub db_path: String,
    /// The newest migration of the database that may be read.
    pub migration_head: i64,
    /// The git to run without a shell.
    pub git_command: Option<String>,
    /// The locale that `localeCompare` sorts by.
    pub collation_locale: String,
    /// Whether an administrator's policy applies.
    pub managed_policy: bool,
    pub marketplace: crate::marketplace::Marketplace,
    /// The folder the server works in.
    pub cwd: Option<String>,
    /// Whether neither a service launcher nor a desktop app can update this server.
    pub no_self_update: bool,
    /// What `server.getConfig` says of this process.
    pub server_facts: Option<Value>,
}
