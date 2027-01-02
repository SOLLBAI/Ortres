//! Sign-in of a server without Node. `auth/owner.rs` opens it, or says that this version cannot
//! yet; what is here is what Node's server does around it: the first administrator's pairing link,
//! the record that the `t3` commands look for, and Ortres Connect once this server listens.

use std::path::Path;

use anyhow::{Context, anyhow};
use ortres_shared::host_classification::is_wildcard_host;
use ortres_shared::host_process;
use serde_json::{Value, json};

use super::options::{Mode, Options};
use super::{facts, text};
use crate::auth::environment_auth::EnvironmentAuth;
use crate::auth::owner;
use crate::cloud::public_config::HostedApps;
use crate::direct_endpoints::NetworkInterfacesMap;
use crate::environment::server_environment::make_identity;
use crate::listen::Listen;
use crate::policy::managed_policy;
use crate::server_ownership::ServerOwnership;
use crate::server_runtime_state::PersistedManagedPolicy;
use crate::server_runtime_state::{
    MakePersistedServerRuntimeStateInput, PersistedServerRuntimeState, RuntimeStateConfig,
    make_persisted_server_runtime_state,
};
use crate::startup_access::{format_headless_serve_output, resolve_headless_connection_string};

fn version(listen: &Listen) -> &str {
    let facts = listen.server_facts.as_ref();
    facts
        .and_then(|facts| facts["version"].as_str())
        .unwrap_or_default()
}

/// What Node says of its server in `internal.auth.begin`. Never log it: it can hold the secrets of
/// the desktop app, and the token of a development server.
fn server(options: &Options, listen: &Listen, port: u16) -> anyhow::Result<Value> {
    let state_dir = Path::new(&listen.state_dir);
    let identity = make_identity(state_dir, &state_dir.join("environment-id"))
        .map_err(|_| anyhow!("the id of this environment cannot be read"))?;
    let hosted = HostedApps::of_server(version(listen));
    let desktop = options.desktop_bootstrap.as_ref();
    let secret = desktop.and_then(|desktop| desktop.secret.as_ref());
    let dev = options.dev_server.as_ref();
    let dev_token = dev.and_then(|dev| dev.auth_token.as_ref());
    Ok(json!({
        "environmentId": identity.get_environment_id(),
        "mode": options.mode.name(),
        "host": options.host,
        "port": port,
        "baseDir": text(&options.base_dir)?,
        "stateDir": listen.state_dir,
        "logsDir": text(&state_dir.join("logs"))?,
        "secretsDir": listen.secrets_dir,
        "settingsPath": text(&state_dir.join("settings.json"))?,
        "hostedAppUrl": hosted.app,
        "agentApprovalAppUrl": hosted.agent_approval,
        "desktopBootstrapToken": desktop.map(|desktop| desktop.token.value()),
        "desktopBootstrapSecret": secret.map(|secret| secret.value()),
        "devUrl": dev.map(|dev| &dev.url),
        "devAuthToken": dev_token.map(|token| token.value()),
        "devAllowedOrigins": dev.map(|dev| &dev.allowed_origins),
    }))
}

fn runtime_state(options: &Options, listen: &Listen, port: u16) -> PersistedServerRuntimeState {
    let files = options.mtls.clone().unwrap_or_default();
    make_persisted_server_runtime_state(MakePersistedServerRuntimeStateInput {
        config: &RuntimeStateConfig {
            host: options.host.clone(),
            private_network_only: options.private_network_only,
            dev_url: options.dev_server.as_ref().map(|dev| dev.url.clone()),
            mtls_enabled: Some(options.mtls.is_some()),
            tls_cert_path: files.cert_path,
            tls_key_path: files.key_path,
            tls_ca_path: files.ca_path,
        },
        port,
        server_version: version(listen).to_owned(),
        service_managed: false,
        managed_policy: Some(loaded_at_start()),
    })
}

/// What `t3 policy show` compares with the installed policy.
fn loaded_at_start() -> Option<PersistedManagedPolicy> {
    let policy = managed_policy::in_force()?;
    let loaded = managed_policy::loaded_policy(policy).ok().flatten()?;
    Some(PersistedManagedPolicy {
        source: loaded.source,
        organization: loaded.organization,
        fingerprint: loaded.fingerprint,
    })
}

/// Whether anybody can sign in now, and how the first one does.
pub enum SignIn {
    Closed,
    Open { pairing_link: Option<String> },
}

/// `formatHeadlessServeOutput(issueHeadlessServeAccessInfo())`: it issues one pairing credential.
async fn headless_serve_output(
    options: &Options,
    auth: &EnvironmentAuth,
    port: u16,
) -> anyhow::Result<String> {
    let host = options.host.as_deref();
    let interfaces = if is_wildcard_host(host) {
        tokio::task::spawn_blocking(facts::network_interfaces).await?
    } else {
        NetworkInterfacesMap::default()
    };
    let connection_string = resolve_headless_connection_string(
        host,
        port,
        &interfaces,
        options.private_network_only,
        options.mtls.is_some(),
        host_process::platform(),
    );
    let issued = auth.issue_startup_pairing_credential().await;
    let issued = issued.map_err(|error| anyhow!("{error}"))?;
    format_headless_serve_output(&connection_string, issued.credential.value())
        .map_err(|error| anyhow!(error))
}

/// Call it once the public listener is open on `port`.
pub async fn start(
    options: &Options,
    listen: &Listen,
    held: Option<&ServerOwnership>,
    port: u16,
) -> anyhow::Result<SignIn> {
    let database = Path::new(&listen.db_path);
    let server = server(options, listen, port)?;
    let opened = owner::own_alone(database, listen.migration_head, server).await;
    let Some(routes) = opened
        .map_err(|error| anyhow!(error))
        .context("sign-in did not open")?
    else {
        return Ok(SignIn::Closed);
    };
    let state = runtime_state(options, listen, port);
    if let Some(Err(error)) = held.map(|held| held.publish(&state)) {
        tracing::warn!(%error, "Failed to persist server runtime state");
    }
    routes.connect().start(state.origin);
    if options.is_headless {
        let output = headless_serve_output(options, routes.auth(), port).await?;
        // It holds a credential, so it goes to stdout only and never to a log.
        println!("{output}");
        return Ok(SignIn::Open { pairing_link: None });
    }
    // The app signs its own windows in, with what its envelope said.
    if options.mode == Mode::Desktop {
        return Ok(SignIn::Open { pairing_link: None });
    }
    // Browsers open the dev server, which hands on what this one answers.
    let origin = match &options.dev_server {
        Some(dev) => dev.url.clone(),
        None => options.local_origin(port),
    };
    let link = routes.auth().issue_startup_pairing_url(&origin).await;
    let link = link.map_err(|error| anyhow!("{error}"))?;
    // The link is a credential, so it goes to stdout only and never to a log.
    println!("Authentication required. Open Ortres using the pairing URL.");
    println!("  pairingUrl: {link}");
    Ok(SignIn::Open {
        pairing_link: Some(link),
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::path::PathBuf;

    use pretty_assertions::assert_eq;

    use super::super::options::{DesktopBootstrap, DevServer};
    use super::*;
    use crate::auth::environment_auth::http_routes::tests::server as server_with_sign_in;
    use crate::forge::source_control_github::server_git_hub_credentials::Redacted;
    use crate::listen::TlsFiles;

    const NODE: &str = include_str!("../../../../fixtures/golden/sign_in_without_node/node.json");

    fn options(host: Option<&str>, private_network_only: bool) -> Options {
        Options {
            mode: Mode::Web,
            base_dir: PathBuf::from("/base"),
            cwd: PathBuf::from("/work"),
            host: host.map(str::to_owned),
            private_network_only,
            port: Some(3773),
            static_dir: None,
            dev_server: None,
            mtls: None,
            tailscale_serve_port: None,
            bootstraps_project: false,
            opens_browser: false,
            log_level: tracing::level_filters::LevelFilter::WARN,
            is_supervised: false,
            is_headless: false,
            desktop_bootstrap: None,
        }
    }

    fn listen(state_dir: &Path) -> Listen {
        Listen {
            host: Some("127.0.0.1".to_owned()),
            port: 3773,
            private_network_only: false,
            mtls: false,
            tls: None,
            home_dir: "/home".to_owned(),
            state_dir: state_dir.to_string_lossy().into_owned(),
            secrets_dir: state_dir.join("secrets").to_string_lossy().into_owned(),
            mtls_dir: state_dir.join("mtls").to_string_lossy().into_owned(),
            db_path: state_dir
                .join("statev2.sqlite")
                .to_string_lossy()
                .into_owned(),
            migration_head: 1,
            git_command: None,
            collation_locale: "en-US".to_owned(),
            managed_policy: false,
            marketplace: crate::marketplace::Marketplace {
                library_dir: "/base/library".into(),
                catalog: None,
            },
            cwd: Some("/work".to_owned()),
            no_self_update: true,
            server_facts: Some(json!({ "version": "1.2.3-nightly.4", "serverSelfUpdate": null })),
        }
    }

    #[test]
    fn leaves_the_record_that_node_leaves() {
        let node: Value = serde_json::from_str(NODE).unwrap();
        let cases = node["runtimeStates"].as_array().unwrap();
        assert!(!cases.is_empty());
        let home = tempfile::tempdir().unwrap();
        for case in cases {
            let options = options(
                case["host"].as_str(),
                case["privateNetworkOnly"].as_bool().unwrap(),
            );
            let state = runtime_state(&options, &listen(home.path()), 3773);
            let mut state = serde_json::to_value(state).unwrap();
            assert_eq!(state["pid"], std::process::id());
            for masked in ["pid", "startedAt", "serverVersion"] {
                state[masked] = json!("masked");
            }
            assert_eq!(state, case["state"], "{case}");
        }
    }

    #[test]
    fn records_an_https_address_with_mtls() {
        let home = tempfile::tempdir().unwrap();
        let mut options = options(None, false);
        options.mtls = Some(TlsFiles::default());
        let state = runtime_state(&options, &listen(home.path()), 3773);
        assert_eq!(state.origin, "https://127.0.0.1:3773");
    }

    #[test]
    fn prints_the_address_that_node_prints() {
        let node: Value = serde_json::from_str(NODE).unwrap();
        for case in node["runtimeStates"].as_array().unwrap() {
            let origin = options(case["host"].as_str(), false).local_origin(3773);
            assert_eq!(json!(origin), case["pairingOrigin"], "{case}");
        }
    }

    #[test]
    fn says_of_this_server_what_node_would() {
        let home = tempfile::tempdir().unwrap();
        let said = server(&options(None, false), &listen(home.path()), 3774).unwrap();
        let id = std::fs::read_to_string(home.path().join("environment-id")).unwrap();
        assert_eq!(said["environmentId"], id.trim());
        assert_eq!(said["host"], Value::Null);
        assert_eq!(said["port"], 3774);
        assert_eq!(said["mode"], "web");
        assert_eq!(said["desktopBootstrapToken"], Value::Null);
        assert_eq!(said["desktopBootstrapSecret"], Value::Null);
        for name in ["devUrl", "devAuthToken", "devAllowedOrigins"] {
            assert_eq!(said[name], Value::Null);
        }
    }

    #[test]
    fn hands_what_a_development_server_was_given_on() {
        let home = tempfile::tempdir().unwrap();
        let listen = listen(home.path());
        let mut options = options(None, false);
        options.dev_server = Some(DevServer {
            url: "http://127.0.0.1:5173/".to_owned(),
            auth_token: Some(Redacted::make("sesame".to_owned())),
            allowed_origins: vec!["https://host.example".to_owned()],
        });
        let said = server(&options, &listen, 3774).unwrap();
        assert_eq!(said["devUrl"], "http://127.0.0.1:5173/");
        assert_eq!(said["devAuthToken"], "sesame");
        assert_eq!(said["devAllowedOrigins"], json!(["https://host.example"]));
        let state = runtime_state(&options, &listen, 3774);
        assert_eq!(state.dev_url.as_deref(), Some("http://127.0.0.1:5173/"));
        assert!(!serde_json::to_string(&state).unwrap().contains("sesame"));
    }

    #[test]
    fn hands_the_secrets_of_the_desktop_app_on() {
        let home = tempfile::tempdir().unwrap();
        let mut options = options(None, false);
        options.mode = Mode::Desktop;
        options.desktop_bootstrap = Some(DesktopBootstrap {
            token: Redacted::make("token".to_owned()),
            secret: Some(Redacted::make("secret".to_owned())),
            readiness: None,
            host_fd: None,
            host_control_fd: None,
            resource_monitor: None,
        });
        let said = server(&options, &listen(home.path()), 3774).unwrap();
        assert_eq!(said["mode"], "desktop");
        assert_eq!(said["desktopBootstrapToken"], "token");
        assert_eq!(said["desktopBootstrapSecret"], "secret");
    }

    #[tokio::test]
    async fn serve_prints_one_pairing_credential_at_the_address_it_listens_on() {
        let server = server_with_sign_in().await;
        let auth = server.routes.auth();
        let options = options(Some("192.168.1.42"), false);
        let output = headless_serve_output(&options, auth, 4000).await.unwrap();
        let links = auth.list_pairing_links(Some(&[])).await.unwrap();
        assert_eq!(links.len(), 1);
        let token = output.lines().find_map(|line| line.strip_prefix("Token: "));
        let expected = format_headless_serve_output("http://192.168.1.42:4000", token.unwrap());
        assert_eq!(output, expected.unwrap());
    }

    #[tokio::test]
    async fn a_home_without_a_database_lets_nobody_in() {
        let home = tempfile::tempdir().unwrap();
        let listen = listen(home.path());
        let started = start(&options(None, false), &listen, None, 3773).await;
        let refused = format!("{:#}", started.err().unwrap());
        assert!(refused.contains("database not found"), "{refused}");
        // Nothing is made in its place, and no key either.
        assert!(!home.path().join("statev2.sqlite").exists());
        assert!(!home.path().join("secrets").exists());
    }
}
