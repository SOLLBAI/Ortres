//! Port of `apps/server/src/cloud/ManagedEndpointRuntime.ts` lines 502–987: install retries,
//! the watchers of one connector, and reconciliation.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::FutureExt;
use futures::future::BoxFuture;
use futures::stream::{BoxStream, StreamExt};
use ortres_shared::relay_client::{
    AvailableRelayClient, RelayClientStatus, is_pinned_managed_relay_client,
};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::sync::watch;

use super::*;

impl CloudManagedEndpointRuntime {
    fn ensure_pinned_relay_client(self: &Arc<Self>) {
        let now = self.now();
        let last_failure_at = lock(&self.state).last_install_failure_at;
        if last_failure_at.is_some_and(|at| now - at < RELAY_CLIENT_INSTALL_RETRY_INTERVAL_MS) {
            return;
        }
        self.fork_in_runtime_scope(Arc::clone(self).install_pinned_relay_client());
    }

    /// Retry installs skipped by `apply_config` without the failure gate.
    async fn retry_pinned_relay_client_install(self: Arc<Self>) {
        loop {
            tokio::time::sleep(Duration::from_millis(
                RELAY_CLIENT_INSTALL_RETRY_INTERVAL_MS.unsigned_abs(),
            ))
            .await;
            let Some(desired_config) = self.desired_config() else {
                break;
            };
            if desired_config.provider_kind != "cloudflare_tunnel" {
                break;
            }
            // An installed pin still needs activation after a failed probe or while an older connector runs.
            if self
                .active()
                .is_some_and(|active| !needs_pinned_available(&active.executable))
            {
                break;
            }
            Arc::clone(&self).install_pinned_relay_client().await;
        }
        lock(&self.state).retry_loop_running = false;
    }

    fn start_pinned_relay_client_retries(self: &Arc<Self>) {
        if std::mem::replace(&mut lock(&self.state).retry_loop_running, true) {
            return;
        }
        self.fork_in_runtime_scope(Arc::clone(self).retry_pinned_relay_client_install());
    }

    // Registration retries can last for the connector lifetime.
    async fn watch_connector_registration(self: Arc<Self>, connector: Arc<ActiveConnector>) {
        loop {
            tokio::time::sleep(CONNECTOR_REGISTRATION_TIMEOUT).await;
            if *connector.registered.borrow() {
                return;
            }
            self.log(
                LogLevel::Warn,
                "Relay client has not registered a tunnel connection; requesting recovery",
                Some(connector_attributes(
                    Some(connector.child.pid()),
                    &connector.config,
                    Value::Null,
                )),
            );
            self.recovery_requests.offer(connector.config.clone());
        }
    }

    // Only an explicit 503 counts: a failed request says nothing about the tunnel.
    async fn watch_connector_readiness(self: Arc<Self>, connector: Arc<ActiveConnector>) {
        let mut metrics_address = connector.metrics_address.subscribe();
        let Some(address) = metrics_address
            .wait_for(Option::is_some)
            .await
            .ok()
            .and_then(|address| address.clone())
        else {
            return;
        };
        let ready_url = format!("http://{address}/ready");
        let mut not_ready_checks = 0;
        let mut last_ready = None;
        loop {
            tokio::time::sleep(CONNECTOR_READINESS_INTERVAL).await;
            let request = (self.deps.http_client)(ready_url.clone());
            let Ok(Ok((status, _))) =
                tokio::time::timeout(CONNECTOR_READINESS_REQUEST_TIMEOUT, request).await
            else {
                continue;
            };
            if status == 200 || status == 503 {
                let ready = status == 200;
                if last_ready != Some(ready) {
                    self.readiness_changes.offer(());
                }
                last_ready = Some(ready);
            }
            if status == 200 {
                not_ready_checks = 0;
                lock(&self.state).not_ready_checks_before_restart =
                    CONNECTOR_NOT_READY_CHECKS_BEFORE_RESTART;
                continue;
            }
            if status != 503 {
                continue;
            }
            not_ready_checks += 1;
            let threshold = lock(&self.state).not_ready_checks_before_restart;
            if not_ready_checks < threshold {
                continue;
            }
            not_ready_checks = 0;
            lock(&self.state).not_ready_checks_before_restart =
                (threshold * 2).min(CONNECTOR_NOT_READY_CHECKS_MAX);
            self.log(
                LogLevel::Warn,
                "Relay client has no tunnel connection; restarting it",
                Some(connector_attributes(
                    Some(connector.child.pid()),
                    &connector.config,
                    json!({ "notReadyChecks": threshold }),
                )),
            );
            // A connector that cannot be killed is checked again.
            let _ = connector.child.kill().await;
        }
    }

    fn remember_http2_fallback(&self) {
        lock(&self.state).http2 = true;
        let encoded = encode_http2_fallback(self.now());
        if self
            .deps
            .secrets
            .set(HTTP2_FALLBACK_STATE, encoded.as_bytes())
            .is_err()
        {
            self.log(
                LogLevel::Warn,
                "Could not persist the relay client HTTP/2 fallback",
                None,
            );
        }
    }

    fn switch_to_http2(self: Arc<Self>, connector: Arc<ActiveConnector>) -> BoxFuture<'static, ()> {
        async move {
            let _permit = self.lock_reconcile().await;
            let active = self.active();
            let Some(desired_config) = self.desired_config() else {
                return;
            };
            let current = active.is_some_and(|active| Arc::ptr_eq(&active, &connector));
            if lock(&self.state).http2 || !current {
                return;
            }
            self.remember_http2_fallback();
            self.log(
                LogLevel::Warn,
                "Relay client keeps losing QUIC connections; switching to HTTP/2",
                Some(connector_attributes(
                    Some(connector.child.pid()),
                    &connector.config,
                    Value::Null,
                )),
            );
            self.stop_active().await;
            let status = self.reconcile_config(Some(desired_config.clone())).await;
            // A failed spawn has no supervisor to request recovery.
            if !matches!(status, CloudManagedEndpointRuntimeStatus::Running { .. }) {
                self.recovery_requests.offer(desired_config);
            }
        }
        .boxed()
    }

    fn note_quic_stall(self: &Arc<Self>, connector: &Arc<ActiveConnector>) {
        if self.transport_chosen_by_user {
            return;
        }
        let now = self.now();
        {
            let mut state = lock(&self.state);
            let current = state
                .active
                .as_ref()
                .is_some_and(|active| Arc::ptr_eq(active, connector));
            if state.http2 || !current {
                return;
            }
            state
                .quic_stalls
                .retain(|at| now - at < QUIC_STALL_WINDOW_MS);
            state.quic_stalls.push(now);
            if state.quic_stalls.len() < QUIC_STALLS_BEFORE_HTTP2 {
                return;
            }
        }
        // Stopping the connector interrupts the output observer that called this.
        self.fork_in_runtime_scope(Arc::clone(self).switch_to_http2(Arc::clone(connector)));
    }

    async fn observe_connector_line(
        self: &Arc<Self>,
        connector: &Arc<ActiveConnector>,
        line: &str,
        rejected_registrations: &mut u32,
    ) {
        let token = &connector.config.connector_token;
        let output = if token.is_empty() {
            line.to_owned()
        } else {
            line.replace(token.as_str(), "<redacted>")
        };
        let attributes = connector_attributes(
            Some(connector.child.pid()),
            &connector.config,
            json!({ "output": output }),
        );
        match classify_relay_client_output(line) {
            "connected" => {
                *rejected_registrations = 0;
                let protocol = RELAY_CLIENT_PROTOCOL
                    .as_ref()
                    .and_then(|regex| regex.captures(line))
                    .and_then(|captures| captures.get(1))
                    .map(|protocol| protocol.as_str().to_owned());
                connector.registered.send_replace(true);
                let http2_itself = protocol.as_deref() == Some("http2");
                *lock(&connector.protocol) = protocol;
                // cloudflared started with `auto` fell back on its own; later starts skip QUIC too.
                if http2_itself && !self.transport_chosen_by_user && !lock(&self.state).http2 {
                    self.remember_http2_fallback();
                }
                self.log(
                    LogLevel::Info,
                    "Relay client tunnel connection registered",
                    Some(attributes),
                );
                self.tunnel_connections.offer(());
                self.readiness_changes.offer(());
                if is_pinned_managed_relay_client(&connector.executable)
                    && !std::mem::replace(&mut lock(&self.state).pruned, true)
                {
                    self.deps.relay_client.prune_managed_versions().await;
                }
            }
            "unregistered" => self.log(
                LogLevel::Info,
                "Relay client tunnel connection unregistered",
                Some(attributes),
            ),
            "warning" => {
                if line.contains("timeout: no recent network activity") {
                    self.note_quic_stall(connector);
                } else if is_rejected_relay_client_tunnel_output(line) {
                    *rejected_registrations += 1;
                    if *rejected_registrations >= TUNNEL_AUTHORIZATION_FAILURES_BEFORE_RECOVERY {
                        *rejected_registrations = 0;
                        self.log(
                            LogLevel::Warn,
                            "Relay client tunnel was rejected; requesting recovery",
                            Some(attributes),
                        );
                        self.recovery_requests.offer(connector.config.clone());
                        return;
                    }
                }
                self.log(
                    LogLevel::Warn,
                    "Relay client reported a transport warning",
                    Some(attributes),
                );
            }
            _ => {
                if let Some(address) = RELAY_CLIENT_METRICS_LINE
                    .as_ref()
                    .and_then(|regex| regex.captures(line))
                    .and_then(|captures| captures.get(1))
                {
                    let address = address.as_str().to_owned();
                    connector.metrics_address.send_if_modified(|current| {
                        let first = current.is_none();
                        if first {
                            *current = Some(address);
                        }
                        first
                    });
                }
                self.log(LogLevel::Debug, "Relay client output", Some(attributes));
            }
        }
    }

    async fn observe_connector_output(
        self: Arc<Self>,
        connector: Arc<ActiveConnector>,
        mut all: BoxStream<'static, Result<Vec<u8>, String>>,
    ) {
        let mut rejected_registrations = 0;
        let mut buffered: Vec<u8> = Vec::new();
        loop {
            let ended = match all.next().await {
                Some(Ok(chunk)) => {
                    buffered.extend_from_slice(&chunk);
                    false
                }
                Some(Err(cause)) => {
                    self.log(
                        LogLevel::Warn,
                        "Relay client output observer failed",
                        Some(connector_attributes(
                            Some(connector.child.pid()),
                            &connector.config,
                            json!({ "cause": cause }),
                        )),
                    );
                    return;
                }
                None => true,
            };
            let complete = if ended {
                buffered.len()
            } else {
                buffered
                    .iter()
                    .rposition(|byte| *byte == b'\n' || *byte == b'\r')
                    .map_or(0, |index| index + 1)
            };
            let rest = buffered.split_off(complete);
            for line in buffered.split(|byte| *byte == b'\n' || *byte == b'\r') {
                let line = String::from_utf8_lossy(line);
                let line = line.trim();
                if !line.is_empty() {
                    self.observe_connector_line(&connector, line, &mut rejected_registrations)
                        .await;
                }
            }
            buffered = rest;
            if ended {
                return;
            }
        }
    }

    pub(crate) fn reconcile_config<'a>(
        self: &'a Arc<Self>,
        config: Option<RelayManagedEndpointRuntimeConfig>,
    ) -> BoxFuture<'a, CloudManagedEndpointRuntimeStatus> {
        async move {
            let config = match config {
                Some(config) if config.provider_kind == "cloudflare_tunnel" => config,
                other => {
                    self.stop_active().await;
                    return match other {
                        Some(config) => CloudManagedEndpointRuntimeStatus::Unsupported {
                            provider_kind: config.provider_kind,
                        },
                        None => CloudManagedEndpointRuntimeStatus::Disabled,
                    };
                }
            };

            let next_config_key = runtime_config_key(&config);
            if let Some(active) = self.active()
                && active.config_key == next_config_key
                && active.child.is_running().await.unwrap_or(false)
            {
                return running(active.child.pid(), &active.config);
            }

            self.stop_active().await;

            let executable = self.deps.relay_client.resolve().await;
            if needs_pinned_relay_client(&executable) {
                self.ensure_pinned_relay_client();
                self.start_pinned_relay_client_retries();
            }
            let executable = match executable {
                RelayClientStatus::Available {
                    executable_path,
                    source,
                    version,
                } => AvailableRelayClient {
                    executable_path,
                    source,
                    version,
                },
                RelayClientStatus::Unsupported { platform, arch, .. } => {
                    return failed(
                        &config,
                        "unsupported-platform",
                        format!("Relay client is unsupported on {platform}-{arch}."),
                    );
                }
                RelayClientStatus::Missing { .. } => {
                    return failed(
                        &config,
                        "not-installed",
                        "The relay client is not installed.".to_owned(),
                    );
                }
            };

            let http2 = lock(&self.state).http2;
            let mut args: Vec<String> = [
                "tunnel",
                "--no-autoupdate",
                "--loglevel",
                "info",
                "--output",
                "default",
                "--metrics",
                "127.0.0.1:0",
            ]
            .map(str::to_owned)
            .to_vec();
            if http2 {
                args.extend(["--protocol".to_owned(), "http2".to_owned()]);
            }
            args.push("run".to_owned());
            let mut env = self.deps.env.clone();
            env.insert("TUNNEL_TOKEN".to_owned(), config.connector_token.clone());
            let child = self
                .deps
                .spawner
                .spawn(ConnectorCommand {
                    command: executable.executable_path.clone(),
                    args,
                    env,
                    detached: false,
                    shell: false,
                    stderr: "pipe",
                    stdout: "pipe",
                })
                .await;
            let child = match child {
                Ok(child) => child,
                Err(cause) => {
                    self.log(
                        LogLevel::Warn,
                        "Failed to start relay client",
                        Some(connector_attributes(
                            None,
                            &config,
                            json!({ "cause": cause }),
                        )),
                    );
                    return failed(&config, "spawn-failed", cause);
                }
            };
            let pid = child.pid();
            self.log(
                LogLevel::Info,
                "Relay client process started; waiting for tunnel connection",
                Some(connector_attributes(
                    Some(pid),
                    &config,
                    json!({
                        "source": executable.source.as_str(),
                        "version": executable.version,
                        "protocol": if http2 { "http2" } else { "auto" },
                    }),
                )),
            );

            let status = running(pid, &config);
            let forget_relay_client = self.deps.relay_client_ledger.track(pid).await;
            let all = child.all();
            let connector = Arc::new(ActiveConnector {
                child,
                executable,
                scope: Mutex::new(ConnectorScope {
                    forget_relay_client: Some(forget_relay_client),
                    ..ConnectorScope::default()
                }),
                config_key: next_config_key,
                config,
                started_at_millis: self.now(),
                registered: watch::Sender::new(false),
                metrics_address: watch::Sender::new(None),
                protocol: Mutex::new(None),
            });
            lock(&self.state).active = Some(Arc::clone(&connector));
            let tasks = [
                tokio::spawn(
                    Arc::clone(self).observe_connector_output(Arc::clone(&connector), all),
                )
                .abort_handle(),
                tokio::spawn(Arc::clone(self).supervise_connector(Arc::clone(&connector)))
                    .abort_handle(),
                tokio::spawn(Arc::clone(self).watch_connector_registration(Arc::clone(&connector)))
                    .abort_handle(),
                tokio::spawn(Arc::clone(self).watch_connector_readiness(Arc::clone(&connector)))
                    .abort_handle(),
            ];
            lock(&connector.scope).tasks.extend(tasks);
            status
        }
        .boxed()
    }

    pub async fn apply_config(
        self: &Arc<Self>,
        requested: Option<RelayManagedEndpointRuntimeConfig>,
    ) -> CloudManagedEndpointRuntimeStatus {
        let permit = self.lock_reconcile().await;
        let runtime = Arc::clone(self);
        // A caller that goes away must not leave a spawned client unowned or unwatched.
        let applied = tokio::spawn(async move {
            let _permit = permit;
            let config = {
                let mut state = lock(&runtime.state);
                let may_run = runtime.deps.connect_allowed && !state.is_shut_down;
                let config = requested.filter(|_| may_run);
                // Keep backoff when recovery returns the same tunnel/token, or every recovery respawns a crash loop.
                let unchanged = matches!(
                    (&state.desired_config, &config),
                    (Some(desired), Some(config))
                        if runtime_config_key(desired) == runtime_config_key(config)
                );
                if !unchanged {
                    state.restart_delay = 0;
                }
                state.desired_config = config.clone();
                config
            };
            runtime.reconcile_config(config).await
        });
        match applied.await {
            Ok(status) => status,
            Err(error) => std::panic::resume_unwind(error.into_panic()),
        }
    }

    /// Restarts the connector if it still runs as `pid` and `still_dead` holds once it has
    /// the lock. Returns whether it sent the restart.
    pub async fn restart_connector(
        &self,
        pid: u32,
        still_dead: impl Future<Output = bool> + Send,
    ) -> bool {
        let _permit = self.lock_reconcile().await;
        let Some(active) = self.active() else {
            return false;
        };
        if active.child.pid() != pid || !still_dead.await {
            return false;
        }
        (self.deps.logger)(
            LogLevel::Warn,
            "Cloudflare has no live connection from the relay client; restarting it",
            Some(&connector_attributes(
                Some(pid),
                &active.config,
                Value::Null,
            )),
        );
        // The supervisor starts the replacement with its usual crash-loop backoff.
        active.child.kill().await.is_ok()
    }

    async fn read_metrics<S: DeserializeOwned>(&self, url: String) -> Option<S> {
        let request = (self.deps.http_client)(url);
        let (_, body) = tokio::time::timeout(CONNECTOR_READINESS_REQUEST_TIMEOUT, request)
            .await
            .ok()?
            .ok()?;
        serde_json::from_slice(&body).ok()
    }

    /// `None` when no connector is running.
    pub async fn inspect_connector(&self) -> Option<ConnectorFacts> {
        let active = self.active()?;
        if !active.child.is_running().await.unwrap_or(false) {
            return None;
        }
        let pid = active.child.pid();
        let protocol = lock(&active.protocol).clone();
        let address = active.metrics_address.borrow().clone();
        let Some(address) = address else {
            return Some(ConnectorFacts {
                pid,
                ready_connections: None,
                hostname: None,
                origin: None,
                protocol,
            });
        };
        let metrics_url = format!("http://{address}");
        let (ready, config) = tokio::join!(
            self.read_metrics::<ConnectorReadyBody>(format!("{metrics_url}/ready")),
            self.read_metrics::<ConnectorConfigBody>(format!("{metrics_url}/config")),
        );
        let hostname_rule = config
            .and_then(|config| config.config.ingress)
            .and_then(|ingress| {
                ingress.into_iter().find(|rule| {
                    rule.hostname
                        .as_deref()
                        .is_some_and(|hostname| !hostname.is_empty())
                })
            });
        let (hostname, origin) = match hostname_rule {
            Some(rule) => (rule.hostname, rule.service),
            None => (None, None),
        };
        Some(ConnectorFacts {
            pid,
            ready_connections: ready.map(|ready| ready.ready_connections),
            hostname,
            origin,
            protocol,
        })
    }

    /// Emits when a connector registers a connection or its readiness changes.
    pub fn readiness_changed(&self) -> BoxStream<'static, ()> {
        self.readiness_changes.stream()
    }

    pub fn recovery_requests(&self) -> BoxStream<'static, RelayManagedEndpointRuntimeConfig> {
        self.recovery_requests.stream()
    }

    pub fn request_recovery(&self, config: RelayManagedEndpointRuntimeConfig) {
        self.recovery_requests.offer(config);
    }

    pub fn tunnel_connected(&self) -> BoxStream<'static, ()> {
        self.tunnel_connections.stream()
    }
}

fn running(
    pid: u32,
    config: &RelayManagedEndpointRuntimeConfig,
) -> CloudManagedEndpointRuntimeStatus {
    CloudManagedEndpointRuntimeStatus::Running {
        provider_kind: "cloudflare_tunnel".to_owned(),
        pid,
        tunnel_id: config.tunnel_id.clone(),
        tunnel_name: config.tunnel_name.clone(),
    }
}

fn failed(
    config: &RelayManagedEndpointRuntimeConfig,
    failure: &'static str,
    reason: String,
) -> CloudManagedEndpointRuntimeStatus {
    CloudManagedEndpointRuntimeStatus::Failed {
        provider_kind: "cloudflare_tunnel".to_owned(),
        failure,
        reason,
        tunnel_id: config.tunnel_id.clone(),
        tunnel_name: config.tunnel_name.clone(),
    }
}
