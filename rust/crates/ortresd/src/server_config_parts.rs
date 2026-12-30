//! The parts of `ServerConfig` (apps/server/src/ws.ts `loadServerConfig`) that stay the same for
//! one server or that it discovers: the environment, the auth policy, what this host opens and is
//! reached by, and the E2EE identity. Nothing is written here.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use ortres_shared::host_process::{self, LinuxLibc};
use ring::signature::{Ed25519KeyPair, KeyPair as _};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use crate::auth::environment_auth_policy::{self, AuthPolicyConfig};
use crate::auth_server_secret_store::ServerSecretStore;
use crate::cli::invocation::HostProcess;
use crate::direct_endpoints::{self, DirectEndpoints, NetworkInterfaceInfo, NetworkInterfacesMap};
use crate::environment::remote_open_targets::{self, RemoteOpenTargets};
use crate::environment::server_environment::{
    ServerEnvironment, ServerEnvironmentConfig, ServerEnvironmentHost, ServerEnvironmentServices,
    make, make_identity,
};
use crate::process::node_child_process_spawner::NodeChildProcessSpawner;
use crate::process_runner;

/// `CONFIG_DISCOVERY_TIMEOUT`.
pub const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(5);
/// For the discovery that reports after the first config, which may take what it needs.
pub const LATE_DISCOVERY_TIMEOUT: Duration = Duration::from_secs(600);
pub const IDENTITY_SECRET_NAME: &str = "e2ee-identity-seed-v1";

/// What Node's listen line says about the server.
#[derive(Debug, Clone)]
pub struct ServerInputs {
    pub host: Option<String>,
    pub port: u16,
    pub private_network_only: bool,
    pub mtls: bool,
    pub state_dir: String,
    pub secrets_dir: String,
    pub db_path: String,
    pub cwd: String,
    /// `SidecarListen.serverFacts`, with its `serverSelfUpdate`.
    pub facts: Value,
}

pub struct ServerParts {
    pub inputs: ServerInputs,
    environment: ServerEnvironment,
    pub auth: Value,
    secrets: Arc<ServerSecretStore>,
    direct: DirectEndpoints,
    remote: RemoteOpenTargets,
    /// `os.networkInterfaces()`, as Node last told it.
    interfaces: Arc<Mutex<NetworkInterfacesMap>>,
}

fn process_environment() -> HashMap<String, String> {
    host_process::environment()
        .into_iter()
        .filter_map(|(name, value)| Some((name, value?)))
        .collect()
}

/// `None` for facts this build does not read.
fn environment_inputs(
    inputs: &ServerInputs,
) -> Option<(ServerEnvironmentConfig, ServerEnvironmentHost, bool)> {
    let facts = &inputs.facts;
    let text = |value: &Value| value.as_str().map(str::to_owned);
    let process = &facts["process"];
    let desktop_app_update = facts["desktopAppUpdate"].as_bool()?;
    let config = ServerEnvironmentConfig {
        cwd: inputs.cwd.clone(),
        mode: text(&facts["mode"])?,
        db_path: inputs.db_path.clone(),
        desktop_app_update,
        desktop_host_control_fd: desktop_app_update.then_some(0),
        // Node does not say these, and always has both.
        server_browser: facts["serverBrowser"].as_bool().unwrap_or(true),
        speech_engine: facts["speechEngine"].as_bool().unwrap_or(true),
    };
    let linux_libc = match host_process::linux_libc() {
        LinuxLibc::Musl => "musl",
        LinuxLibc::Gnu => "gnu",
    };
    let host = ServerEnvironmentHost {
        process: HostProcess {
            environment: process_environment(),
            platform: host_process::platform().to_owned(),
            executable_path: text(&process["executablePath"])?,
            arguments: process["arguments"]
                .as_array()?
                .iter()
                .map(text)
                .collect::<Option<_>>()?,
            is_executable: process["isExecutable"].as_bool()?,
            invoked_as: text(&process["invokedAs"])?,
            working_directory: text(&process["workingDirectory"])?,
            home_directory: text(&process["homeDirectory"])?,
            version: text(&facts["version"])?,
        },
        architecture: text(&facts["architecture"])?,
        linux_libc: linux_libc.to_owned(),
        hostname: host_process::hostname(),
    };
    let launcher_managed = facts["serverSelfUpdate"] == json!("boot-service");
    Some((config, host, launcher_managed))
}

fn http_probe() -> crate::forge::tailscale::dialed_host_port::HttpProbeFn {
    Arc::new(|url| {
        Box::pin(async move {
            let response = reqwest::get(url).await.map_err(|error| error.to_string())?;
            let status = response.status().as_u16();
            let body = response.bytes().await.map_err(|error| error.to_string())?;
            Ok((status, body.to_vec()))
        })
    })
}

pub fn read_interfaces(value: &Value) -> Option<NetworkInterfacesMap> {
    value
        .as_object()?
        .iter()
        .map(|(name, entries)| {
            let entries = entries
                .as_array()?
                .iter()
                .map(|entry| {
                    let text = |key: &str| entry[key].as_str().map(str::to_owned);
                    Some(NetworkInterfaceInfo {
                        address: text("address")?,
                        netmask: text("netmask")?,
                        family: text("family")?,
                        mac: text("mac")?,
                        internal: entry["internal"].as_bool()?,
                        cidr: text("cidr"),
                        scopeid: entry["scopeid"]
                            .as_u64()
                            .and_then(|scope| u32::try_from(scope).ok()),
                    })
                })
                .collect::<Option<Vec<_>>>()?;
            Some((name.clone(), entries))
        })
        .collect()
}

/// Files are read and programs are asked while the parts are made, so this runs off the
/// server's one thread.
pub async fn make_parts(inputs: ServerInputs) -> Option<ServerParts> {
    let runtime = tokio::runtime::Handle::current();
    tokio::task::spawn_blocking(move || runtime.block_on(make_here(inputs)))
        .await
        .ok()?
}

async fn make_here(inputs: ServerInputs) -> Option<ServerParts> {
    let (config, host, launcher_managed) = environment_inputs(&inputs)?;
    let state_dir = Path::new(&inputs.state_dir);
    let identity = make_identity(state_dir, &state_dir.join("environment-id")).ok()?;
    let secrets = Arc::new(ServerSecretStore::open(&inputs.secrets_dir).ok()?);
    let platform = host.process.platform.clone();
    let spawner = Arc::new(NodeChildProcessSpawner::default());
    let runner = process_runner::make(spawner.clone(), &platform, process_environment(), None);
    let environment = make(ServerEnvironmentServices {
        config: &config,
        host: &host,
        identity: &identity,
        secrets: Arc::clone(&secrets),
        launcher_managed,
        process_runner: &runner,
    })
    .await;
    let auth = environment_auth_policy::make(&AuthPolicyConfig {
        mode: &config.mode,
        host: inputs.host.as_deref(),
        port: inputs.port,
        state_dir: &inputs.state_dir,
        environment_id: identity.get_environment_id(),
        development: inputs.facts["development"].as_bool()?,
    })
    .get_descriptor()
    .clone();
    let interfaces = Arc::new(Mutex::new(NetworkInterfacesMap::default()));
    let told = Arc::clone(&interfaces);
    let direct = direct_endpoints::make(
        direct_endpoints::ServerConfig {
            host: inputs.host.clone(),
            port: inputs.port,
            private_network_only: inputs.private_network_only,
            tailscale_serve_enabled: inputs.facts["tailscaleServeEnabled"].as_bool()?,
            tailscale_serve_port: u16::try_from(inputs.facts["tailscaleServePort"].as_u64()?)
                .ok()?,
            mtls_enabled: Some(inputs.mtls),
            tls_cert_path: None,
            tls_key_path: None,
            tls_ca_path: None,
        },
        direct_endpoints::DirectEndpointsHost {
            platform,
            environment_id: identity.get_environment_id().to_owned(),
            spawner: spawner.clone(),
            http_probe: http_probe(),
            network_interfaces: Arc::new(move || {
                told.lock().unwrap_or_else(PoisonError::into_inner).clone()
            }),
        },
    )
    .await;
    Some(ServerParts {
        inputs,
        environment,
        auth,
        secrets,
        direct,
        remote: remote_open_targets::layer(spawner),
        interfaces,
    })
}

/// The identity's public half as `ServerE2eeIdentity.getDescriptor` writes it: the key and its
/// fingerprint (`encodeIdentityKey`, `identityFingerprint` of socketE2ee.ts).
pub fn identity_descriptor(seed: &[u8]) -> Option<(String, String)> {
    let pair = Ed25519KeyPair::from_seed_unchecked(seed).ok()?;
    let public = pair.public_key().as_ref();
    let digest = hex::encode_upper(&Sha256::digest(public)[..8]);
    let groups = [&digest[..4], &digest[4..8], &digest[8..12], &digest[12..]];
    let key = crate::payload_signer::base64url_encode(public);
    Some((key, groups.join("-")))
}

impl ServerParts {
    pub async fn environment(self: &Arc<Self>) -> Option<Value> {
        let parts = Arc::clone(self);
        // Whether activity is published is read from the secret files.
        tokio::task::spawn_blocking(move || parts.environment.get_descriptor())
            .await
            .ok()
    }

    /// `None` when the seed is missing or unreadable. It is only read.
    pub async fn identity_seed(self: &Arc<Self>) -> Option<Vec<u8>> {
        let parts = Arc::clone(self);
        tokio::task::spawn_blocking(move || parts.secrets.get(IDENTITY_SECRET_NAME).ok()?)
            .await
            .ok()?
    }

    pub async fn identity(self: &Arc<Self>) -> Option<(String, String)> {
        identity_descriptor(&self.identity_seed().await?)
    }

    pub fn set_interfaces(&self, interfaces: NetworkInterfacesMap) {
        *self
            .interfaces
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = interfaces;
    }

    pub fn state_file(&self, name: &str) -> PathBuf {
        Path::new(&self.inputs.state_dir).join(name)
    }

    /// `resolveAvailableEditors` and, with a file manager among them, the reveal kind: the
    /// `editorConfig` of `resolveOpenDiscoveryForConfig`. `None` when the editors cannot be read.
    pub async fn editor_config(limit: Duration) -> Option<Value> {
        let launcher = crate::shell_open_in_editor::launcher();
        let runtime = tokio::runtime::Handle::current();
        // Looking for editors waits for the disk.
        let found = tokio::task::spawn_blocking(move || {
            runtime.block_on(async {
                let editors = tokio::time::timeout(limit, launcher.resolve_available_editors())
                    .await
                    .unwrap_or_else(|_| Ok(Vec::new()))
                    .ok()?;
                let mut reveal = None;
                if editors.iter().any(|editor| editor == "file-manager") {
                    reveal =
                        tokio::time::timeout(limit, launcher.resolve_file_manager_reveal_kind())
                            .await
                            .unwrap_or(Ok(None))
                            .ok()?;
                }
                let mut config = json!({ "availableEditors": editors });
                if let Some(kind) = reveal {
                    config["shellRevealInFileManager"] = Value::Bool(true);
                    config["shellRevealInFileManagerKind"] = json!(kind);
                }
                Some(config)
            })
        });
        found.await.ok()?
    }

    pub async fn remote_open_targets(&self, limit: Duration) -> Value {
        let targets = tokio::time::timeout(limit, self.remote.resolve_targets())
            .await
            .unwrap_or_default();
        json!(targets)
    }

    /// `directEndpoints.resolve`, or `resolveAvailable` for a caller that will not wait.
    pub async fn direct_endpoints(&self, defer: bool, limit: Duration) -> Value {
        let resolve = async {
            if defer {
                self.direct.resolve_available().await
            } else {
                self.direct.resolve().await
            }
        };
        let endpoints = tokio::time::timeout(limit, resolve)
            .await
            .unwrap_or_default();
        json!(endpoints)
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn derives_the_identity_that_socket_e2ee_derives() {
        let seed: Vec<u8> = (0..32).collect();
        assert_eq!(
            identity_descriptor(&seed),
            Some((
                "A6EHv_POEL4dcN0Y50vAmWfk1jCbpQ1fHdyGZBJVMbg".to_owned(),
                "5647-5AA7-5463-474C".to_owned()
            ))
        );
        assert_eq!(identity_descriptor(&seed[..31]), None);
    }

    #[test]
    fn advertises_the_interfaces_node_told_in_its_order() {
        let told = json!({
            "lo0": [{"address": "127.0.0.1", "netmask": "255.0.0.0", "family": "IPv4",
                     "mac": "00:00:00:00:00:00", "internal": true, "cidr": "127.0.0.1/8"}],
            "en0": [{"address": "192.168.1.7", "netmask": "255.255.255.0", "family": "IPv4",
                     "mac": "02:00:00:00:00:00", "internal": false, "cidr": "192.168.1.7/24"}],
            "utun4": [{"address": "100.64.0.2", "netmask": "255.255.255.255", "family": "IPv4",
                       "mac": "00:00:00:00:00:00", "internal": false, "cidr": null}],
        });
        let interfaces = read_interfaces(&told).unwrap();
        let endpoints = direct_endpoints::resolve_bound_endpoints(
            &direct_endpoints::ResolveBoundEndpointsInput {
                platform: "darwin",
                host: Some("0.0.0.0"),
                port: 3773,
                interfaces: &interfaces,
                on_cloud_vm: None,
                isolated_bridges: None,
                mtls_enabled: None,
            },
        );
        assert_eq!(
            json!(endpoints),
            json!([
                {"kind": "lan", "httpBaseUrl": "http://192.168.1.7:3773/"},
                {"kind": "lan", "httpBaseUrl": "http://100.64.0.2:3773/"},
            ])
        );
        assert_eq!(read_interfaces(&json!({ "en0": [{}] })), None);
    }
}
