#![allow(dead_code)]

//! Port of `apps/server/src/device/SshDeviceHost.ts` lines 498–663: watching a connection,
//! reconnecting it, and the `DeviceHost` itself.
//!
//! `make` has no finalizer in Rust: whoever makes the host calls its `stop`, which also ends the
//! supervisor.

use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use serde_json::{Value, json};
use tokio::sync::OwnedMutexGuard;

use super::{
    Ready, SshDeviceHost, SshDeviceHostConfig, SshDeviceHostOptions, UNHEALTHY_PROBE_LIMIT,
};
use crate::device::device_host::{
    DeviceHost, DeviceHostAgentReady, DeviceHostError, DeviceHostReady,
};
use crate::device::local_device_host::scope::{
    BoxError, PhaseCallback, agent_ready, device_tool_install_message, get_request, lock,
};
use crate::device::ssh_device_script::RemoteDeviceScriptMode;

/// Closes the connection of a `connect_once` that is dropped before it ends.
struct CloseOnInterrupt<'a> {
    host: &'a SshDeviceHost,
    armed: bool,
}

impl Drop for CloseOnInterrupt<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.host.close_connection();
        }
    }
}

/// Stops the remote agent when `change_agent(true)` is dropped before it ends. It holds the
/// host's lock until then.
struct StopAgentOnInterrupt {
    host: Arc<SshDeviceHost>,
    permit: Option<OwnedMutexGuard<()>>,
    armed: bool,
}

impl Drop for StopAgentOnInterrupt {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let (host, permit) = (Arc::clone(&self.host), self.permit.take());
        runtime.spawn(async move {
            let _ = host.bootstrap(RemoteDeviceScriptMode::StopAgent).await;
            drop(permit);
        });
    }
}

impl SshDeviceHost {
    async fn answers(&self, url: String) -> bool {
        tokio::select! {
            response = (self.options.http)(get_request(url)) => {
                response.is_ok_and(|response| response.status == 200)
            }
            () = self.options.clock.sleep(Duration::from_secs(5)) => false,
        }
    }

    /// Reconnect also repairs helpers that died while SSH itself stayed connected.
    /// A loaded host can miss a probe or two while still working, and reconnecting
    /// then drops the forward in use, so only consecutive misses count.
    async fn unhealthy(&self, next: &Ready) {
        let mut misses = 0;
        while misses < UNHEALTHY_PROBE_LIMIT {
            self.options.clock.sleep(Duration::from_secs(10)).await;
            let alive = self
                .answers(format!("{}/readyz", next.host.hub.origin))
                .await;
            let daemon_alive = match &next.agent_device {
                Some(agent) => self.answers(format!("{}/health", agent.base_url)).await,
                None => true,
            };
            misses = if alive && daemon_alive { 0 } else { misses + 1 };
        }
    }

    fn is_current(&self, connection_id: u64) -> bool {
        let state = lock(&self.state);
        !state.stopped && state.connection_id == Some(connection_id)
    }

    /// Boxed: it connects again, which starts the next supervisor.
    pub(super) fn supervise(
        self: Arc<Self>,
        connection_id: u64,
        exited: BoxFuture<'static, ()>,
        next: Ready,
    ) -> BoxFuture<'static, ()> {
        Box::pin(async move {
            tokio::select! {
                () = exited => {}
                () = self.unhealthy(&next) => {}
            }
            drop(next);
            if !self.is_current(connection_id) {
                return;
            }
            lock(&self.state).ready = None;
            (self.options.on_status)("starting", Some("Reconnecting to device host…")).await;
            {
                let mut state = lock(&self.state);
                if state.connection_id == Some(connection_id) {
                    state.connection = None;
                }
            }
            let mut delay = 1_000;
            while self.is_current(connection_id) {
                self.options.clock.sleep(Duration::from_millis(delay)).await;
                let failure = {
                    let _permit = self.lock.lock().await;
                    let done = {
                        let state = lock(&self.state);
                        state.stopped || state.ready.is_some()
                    };
                    if done {
                        return;
                    }
                    match self.connect().await {
                        Ok(_) => return,
                        Err(failure) => failure,
                    }
                };
                (self.options.on_status)("failed", Some(&failure.message())).await;
                {
                    let mut state = lock(&self.state);
                    state.connection = None;
                    state.connection_id = Some(connection_id);
                }
                delay = (delay * 2).min(30_000);
            }
        })
    }

    fn close_connection(&self) {
        let connection = {
            let mut state = lock(&self.state);
            state.connection_id = None;
            state.ready = None;
            state.connection.take()
        };
        drop(connection);
    }

    async fn connect(self: &Arc<Self>) -> Result<Ready, DeviceHostError> {
        let mut attempt = 0;
        loop {
            let mut interrupted = CloseOnInterrupt {
                host: self,
                armed: true,
            };
            let result = self.connect_once().await;
            interrupted.armed = false;
            let failure = match result {
                Ok(ready) => return Ok(ready),
                Err(failure) => failure,
            };
            self.close_connection();
            // SSH binds after the reservation is released, so a competing bind needs fresh ports.
            let port_taken = matches!(
                failure.step.as_str(),
                "forwarding ports" | "waiting for SSH forward"
            );
            if attempt >= 2 || !port_taken {
                return Err(failure);
            }
            attempt += 1;
        }
    }

    /// Runs `on_phase` with "starting", or with "installing" when the tool is missing.
    async fn announce(&self, on_phase: &PhaseCallback, installed: &str, name: &str, tool: &str) {
        let message = {
            let summary = &lock(&self.state).summary;
            if summary.get(installed).and_then(Value::as_bool) == Some(true) {
                None
            } else {
                let version = summary.get("tools").and_then(|tools| tools.get(tool));
                Some(device_tool_install_message(name, version))
            }
        };
        match message {
            None => on_phase("starting", None).await,
            Some(message) => on_phase("installing", Some(&message)).await,
        }
    }

    fn set_summary(&self, value: &Value) {
        if let Some(summary) = value.as_object() {
            lock(&self.state).summary.clone_from(summary);
        }
    }

    async fn ensure_ready(
        self: &Arc<Self>,
        on_phase: &PhaseCallback,
    ) -> Result<DeviceHostReady, DeviceHostError> {
        let _permit = self.lock.lock().await;
        let ready = {
            let mut state = lock(&self.state);
            state.stopped = false;
            state.ready.clone()
        };
        if let Some(ready) = ready {
            return Ok(ready.host);
        }
        let summary = self.probe().await?;
        self.set_summary(&summary);
        self.announce(on_phase, "hubInstalled", "device hub", "hub")
            .await;
        Ok(self.connect().await?.host)
    }

    async fn stop(&self) {
        let _permit = self.lock.lock().await;
        lock(&self.state).stopped = true;
        self.close_connection();
        if lock(&self.state).activated {
            let _ = self.bootstrap(RemoteDeviceScriptMode::Stop).await;
        }
        let mut state = lock(&self.state);
        state.activated = false;
        state.wants_agent = false;
    }

    async fn change_agent(
        self: &Arc<Self>,
        enabled: bool,
    ) -> Result<Option<Ready>, DeviceHostError> {
        let permit = Arc::clone(&self.lock).lock_owned().await;
        let ready = {
            let mut state = lock(&self.state);
            state.wants_agent = enabled;
            state.ready.clone()
        };
        let has_agent = ready
            .as_ref()
            .is_some_and(|ready| ready.agent_device.is_some());
        if enabled && has_agent {
            return Ok(ready);
        }
        if !enabled && !has_agent {
            return Ok(None);
        }
        self.close_connection();
        if !enabled {
            self.bootstrap(RemoteDeviceScriptMode::StopAgent).await?;
        }
        let mut interrupted = StopAgentOnInterrupt {
            host: Arc::clone(self),
            permit: Some(permit),
            armed: enabled,
        };
        let connected = self.connect().await;
        if connected.is_err() && enabled {
            let _ = self.bootstrap(RemoteDeviceScriptMode::StopAgent).await;
        }
        interrupted.armed = false;
        connected.map(Some)
    }

    async fn ensure_agent_ready(
        self: &Arc<Self>,
        on_phase: &PhaseCallback,
    ) -> Result<DeviceHostAgentReady, DeviceHostError> {
        self.ensure_ready(on_phase).await?;
        self.announce(on_phase, "agentDeviceInstalled", "agent tools", "agent")
            .await;
        let ready = self.change_agent(true).await?;
        match ready.map(|ready| (ready.host, ready.agent_device)) {
            Some((host, Some(agent_device))) => Ok(agent_ready(host, agent_device)),
            _ => Err(self.error(
                "starting agent tools",
                json!({ "message": "Daemon endpoint missing" }),
            )),
        }
    }

    async fn inspect(&self) -> Result<Value, DeviceHostError> {
        let value = self.probe().await?;
        self.set_summary(&value);
        Ok(value)
    }
}

pub fn make(config: SshDeviceHostConfig, options: SshDeviceHostOptions) -> DeviceHost {
    let host = SshDeviceHost::new(config, options);
    macro_rules! with_host {
        (|$host:ident $(, $argument:ident)*| $body:expr) => {{
            let host = Arc::clone(&host);
            Arc::new(move |$($argument),*| {
                let $host = Arc::clone(&host);
                Box::pin(async move { $body })
            })
        }};
    }
    DeviceHost {
        id: host.config.id.clone(),
        label: host.config.label.clone(),
        summary: with_host!(|host| Ok(Value::Object(lock(&host.state).summary.clone()))),
        inspect: Some(with_host!(|host| host.inspect().await)),
        platform_availability: with_host!(|host, platform| {
            let platform: String = platform;
            host.platform_availability(&platform).await
        }),
        ensure_ready: with_host!(|host, on_phase| {
            let ready = host.ensure_ready(&on_phase).await;
            ready.map_err(|error| Box::new(error) as BoxError)
        }),
        ensure_agent_ready: with_host!(|host, on_phase| {
            let ready = host.ensure_agent_ready(&on_phase).await;
            ready.map_err(|error| Box::new(error) as BoxError)
        }),
        current: with_host!(|host| {
            let ready = lock(&host.state).ready.clone();
            ready.map(|ready| ready.host)
        }),
        stop_agent: with_host!(|host| {
            let _ = host.change_agent(false).await;
        }),
        stop: with_host!(|host| host.stop().await),
    }
}
