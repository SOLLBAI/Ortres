#![allow(dead_code)]

//! Port of `apps/server/src/device/DeviceService.ts` lines 895–1269: closing and shutting down
//! devices, reading and changing one, finding one by id, and the service over `makeWithHosts`.

use std::sync::Arc;

use futures::FutureExt as _;
use futures::future::{BoxFuture, ready};
use indexmap::IndexSet;
use ortres_shared::png::extract_png;
use serde_json::{Value, json};
use tokio::sync::{MutexGuard, mpsc};

use super::errors::device_error;
use super::ready::{find_device, host_device, items, locked, same_host, session_name, unavailable};
use super::{
    AgentTarget, Answer, BoxError, ConfiguredAgentEndpoint, DeviceAgentReadiness, DeviceError,
    DeviceHostAmbiguousError, DeviceHostName, DeviceOnOtherHostError, DeviceReadiness,
    DeviceScreenshot, DeviceService, LocateError, MakeWithHosts, MakeWithHostsInput,
    make_with_hosts, text,
};
use crate::device::agent_device_target::agent_device_session;
use crate::device::device_actions;
use crate::device::device_host::{DeviceHostReady, DeviceOpenContext};
use crate::device::ssh_device_host::SshDeviceHostConfig;

impl MakeWithHosts {
    /// Powers the device off and lists it as off.
    async fn shutdown_device(
        self: &Arc<Self>,
        ready: &DeviceReadiness,
        device_id: &Value,
        platform: &Value,
    ) -> Result<(), DeviceError> {
        let target = json!({ "id": device_id, "platform": platform });
        let ended = ready.ready.devices.shutdown(target).await;
        ended.map_err(|error| device_error("shutdown", &error))?;
        let host_id = ready.host_id.as_str();
        let publish = self.publish(|state| {
            let devices = state["devices"].as_array_mut().into_iter().flatten();
            for device in devices {
                if device["hostId"] == host_id && device["id"] == *device_id {
                    device["booted"] = json!(false);
                }
            }
        });
        publish.await;
        Ok(())
    }

    /// The device is off either way, so a failed listing does not fail its shutdown.
    async fn refresh_after_shutdown(self: &Arc<Self>, ready: &DeviceReadiness) {
        if let Err(error) = self.refresh(ready).await {
            let cause = error.message();
            tracing::warn!(cause, "Device discovery unavailable after shutdown");
        }
    }

    /// `input` is a `DeviceCloseInput`.
    async fn close(self: &Arc<Self>, input: &Value) -> Result<(), DeviceError> {
        let shuts_down = input["shutdown"] == true;
        let closing = self.close_sessions(input, shuts_down).await?;
        if shuts_down {
            for session in &closing {
                let ready = self.current_readiness(text(session, "hostId")).await;
                if let Some(ready) = ready {
                    self.refresh_after_shutdown(&ready).await;
                }
            }
        }
        Ok(())
    }

    /// Open publishes under the same lock; an old close must not release a reopened claim.
    async fn close_sessions(
        self: &Arc<Self>,
        input: &Value,
        shuts_down: bool,
    ) -> Result<Vec<Value>, DeviceError> {
        let _permit = self.lifecycle_lock.lock().await;
        let state = self.current_state();
        let sessions = items(&state, "sessions");
        let is_closing = |session: &&Value| {
            let wanted = |key: &str| {
                let wanted = input.get(key).filter(|wanted| !wanted.is_null());
                wanted.is_none_or(|wanted| session[key] == *wanted)
            };
            session["threadId"] == input["threadId"] && wanted("hostId") && wanted("deviceId")
        };
        let closing: Vec<Value> = sessions.iter().filter(is_closing).cloned().collect();
        if shuts_down && closing.is_empty() {
            return Err(DeviceError::operation(
                "session lookup (no matching session in this thread, so no shutdown was attempted)",
                "command_failed",
                json!({ "hostId": input["hostId"], "deviceId": input["deviceId"] }),
            ));
        }
        let same_device = |left: &Value, right: &Value| {
            left["hostId"] == right["hostId"] && left["deviceId"] == right["deviceId"]
        };
        let ending: Vec<Value> = if shuts_down {
            let ends = |session: &&Value| closing.iter().any(|closed| same_device(closed, session));
            sessions.iter().filter(ends).cloned().collect()
        } else {
            closing.clone()
        };
        for session in &ending {
            let host = self.resolve_host(text(session, "hostId"))?;
            let ready = host.current().await;
            // A lost SSH tunnel does not establish that the remote daemon stopped.
            if ready.is_none() {
                let summary = host.summary().await;
                let summary = summary.map_err(|error| device_error("summary", &error))?;
                if summary["kind"] == "ssh" {
                    let reason = "Device host is reconnecting. Retry close after it reconnects.";
                    return Err(unavailable(&host, reason));
                }
            }
            let Some(ready) = ready else { continue };
            let name = session_name(session);
            let device_id = text(session, "deviceId").unwrap_or_default();
            if let Some(released) = ready.release_agent_session(&name, device_id).await {
                released.map_err(|error| device_error("close", &error))?;
            }
        }
        if shuts_down {
            self.release_launchers(&ending).await;
            for session in &closing {
                let host_id = text(session, "hostId");
                let Some(ready) = self.current_readiness(host_id).await else {
                    let reason = "Device host is not running. Reconnect before retrying close.";
                    let host_id = host_id.unwrap_or_default();
                    return Err(DeviceError::host_unavailable(host_id, None, reason, None));
                };
                let (device_id, platform) = (&session["deviceId"], &session["platform"]);
                self.shutdown_device(&ready, device_id, platform).await?;
            }
        }
        let publish = self.publish(|state| {
            let sessions = items(state, "sessions").iter();
            let kept = sessions.filter(|session| !ending.contains(session));
            let kept: Vec<Value> = kept.cloned().collect();
            state["sessions"] = json!(kept);
        });
        publish.await;
        Ok(closing)
    }

    /// `input` is a `DeviceShutdownInput`. Sessions retire before the power-off, while their
    /// agent-device sessions can still close the app; agent-device keeps a claim whose app close
    /// fails.
    async fn shutdown(self: &Arc<Self>, input: &Value) -> Result<(), DeviceError> {
        let host = self.resolve_host(text(input, "hostId"))?;
        let publish = self.publish(|state| {
            let kept = items(state, "sessions").iter().filter(|session| {
                session["hostId"] != host.id.as_str() || session["deviceId"] != input["deviceId"]
            });
            let kept: Vec<Value> = kept.cloned().collect();
            state["sessions"] = json!(kept);
        });
        publish.await;
        let ready = self.readiness(Some(&host.id)).await?;
        self.shutdown_device(&ready, &input["deviceId"], &input["platform"])
            .await?;
        self.refresh_after_shutdown(&ready).await;
        Ok(())
    }

    async fn resolve_device(
        self: &Arc<Self>,
        host_id: Option<&str>,
        device_id: &str,
    ) -> Result<(DeviceReadiness, Value), DeviceError> {
        let host = self.resolve_host(host_id)?;
        let ready = self.readiness(Some(&host.id)).await?;
        let device = match find_device(&self.current_state(), &host.id, device_id) {
            Some(device) => Some(device),
            None => find_device(&self.refresh(&ready).await?, &host.id, device_id),
        };
        let device = device.ok_or_else(|| DeviceError::not_found(&host.id, device_id))?;
        Ok((ready, device))
    }

    async fn screenshot(
        self: &Arc<Self>,
        host_id: Option<&str>,
        device_id: &str,
    ) -> Result<DeviceScreenshot, DeviceError> {
        let (ready, device) = self.resolve_device(host_id, device_id).await?;
        let bytes = ready.ready.devices.screenshot(&host_device(&device)).await;
        let bytes = bytes.map_err(|error| device_error("screenshot", &error))?;
        let Some(png) = extract_png(&bytes) else {
            let length = bytes.len();
            let cause = format!("The hub returned {length} bytes without a complete PNG.");
            return Err(DeviceError::operation(
                "screenshot",
                "hub_rejected",
                json!(cause),
            ));
        };
        let png = png.to_vec();
        Ok(DeviceScreenshot { device, png })
    }

    async fn detail(
        self: &Arc<Self>,
        host_id: Option<&str>,
        device_id: &str,
    ) -> Result<Value, DeviceError> {
        let (ready, device) = self.resolve_device(host_id, device_id).await?;
        let platform = text(&device, "platform").unwrap_or_default().to_owned();
        let id = device_id.to_owned();
        let read = with_runner(&ready.ready, move |ready| {
            Ok(device_actions::read_device_detail(ready, &platform, &id))
        });
        let read = read.await?;
        Ok(json!({
            "hostId": ready.host_id,
            "deviceId": device["id"],
            "settings": read["settings"],
            "foregroundApp": read["foregroundApp"],
            "readAt": crate::owned_tables::now_iso(),
        }))
    }

    /// `input` is a `DeviceActionInput`.
    async fn action(self: &Arc<Self>, input: Value) -> Result<Value, DeviceError> {
        let device_id = text(&input, "deviceId").unwrap_or_default().to_owned();
        let (ready, device) = self
            .resolve_device(text(&input, "hostId"), &device_id)
            .await?;
        let platform = text(&device, "platform").unwrap_or_default().to_owned();
        let action = with_runner(&ready.ready, move |ready| {
            device_actions::run_device_action(ready, &platform, &input)
        });
        action.await?;
        self.detail(Some(&ready.host_id), &device_id).await
    }

    /// The match an id names. Ids are unique per host, so `host_id` decides between hosts.
    fn locate(
        state: &Value,
        host_id: Option<&str>,
        device_id: &str,
        matches: &[&Value],
    ) -> Result<Option<Value>, LocateError> {
        let named = |id: &str| {
            let mut hosts = items(state, "hosts").iter();
            let host = hosts.find(|host| host["id"] == id);
            let label = host.and_then(|host| text(host, "label"));
            DeviceHostName {
                id: id.to_owned(),
                label: label.map(str::to_owned),
            }
        };
        let hosts_of = |matches: &[&Value]| -> IndexSet<String> {
            let ids = matches.iter().filter_map(|found| text(found, "hostId"));
            ids.map(str::to_owned).collect()
        };
        let on_host = matches.iter().copied();
        let on_host = on_host.filter(|found| host_id.is_none_or(|id| found["hostId"] == id));
        let on_host: Vec<&Value> = on_host.collect();
        let device_id = device_id.to_owned();
        let host_ids = hosts_of(&on_host);
        if host_ids.len() > 1 {
            let hosts = host_ids.iter().map(|id| named(id)).collect();
            let error = DeviceHostAmbiguousError { device_id, hosts };
            return Err(LocateError::Ambiguous(error));
        }
        if let Some(found) = on_host.last() {
            return Ok(Some((*found).clone()));
        }
        let elsewhere = hosts_of(matches);
        match host_id {
            Some(host_id) if !elsewhere.is_empty() => {
                Err(LocateError::OnOtherHost(DeviceOnOtherHostError {
                    device_id,
                    host: named(host_id),
                    hosts: elsewhere.iter().map(|id| named(id)).collect(),
                }))
            }
            _ => Ok(None),
        }
    }

    async fn agent_target(
        self: &Arc<Self>,
        thread_id: &str,
        host_id: &str,
        device_id: &str,
    ) -> Result<AgentTarget, DeviceError> {
        let host = self.resolve_host(Some(host_id))?;
        let Some(ready) = self.agent_readiness_if_supported(Some(host_id)).await? else {
            let reason = "Agent device access requires enabled device support, agent access, and an available simulator platform on this host.";
            return Err(unavailable(&host, reason));
        };
        let configure = |endpoint: ConfiguredAgentEndpoint, device_id: Option<String>| {
            (self.configure_agent)(host_id.to_owned(), endpoint, device_id)
        };
        let (config_path, agent_device_id, bound_session, install_directory) = {
            let _permit = self.lifecycle_lock.lock().await;
            self.require_current(&host)?;
            let devices = &ready.readiness.ready.devices;
            if let Some(endpoint) = devices.agent_endpoint(device_id).await {
                let endpoint = endpoint.map_err(|error| device_error("agent endpoint", &error))?;
                let daemon = ConfiguredAgentEndpoint {
                    base_url: endpoint.base_url,
                    token: endpoint.token,
                    state_dir: endpoint.state_dir,
                };
                let config_path = configure(daemon, Some(device_id.to_owned())).await?;
                let (id, session) = (endpoint.agent_device_id, endpoint.session);
                (config_path, id, session, endpoint.install_directory)
            } else {
                let Some(daemon) = &ready.agent_device else {
                    return Err(unavailable(&host, "This host has no agent-device daemon."));
                };
                let daemon = ConfiguredAgentEndpoint {
                    base_url: daemon.base_url.clone(),
                    token: daemon.token.clone(),
                    state_dir: None,
                };
                let config_path = configure(daemon, None).await?;
                (config_path, Some(device_id.to_owned()), None, None)
            }
        };
        let own_session = agent_device_session(thread_id, host_id, device_id);
        if bound_session.is_some() {
            locked(&self.host_session_launchers).insert(own_session.clone());
        }
        let session = bound_session.unwrap_or(own_session);
        let args = ["--config", &config_path, "--session", &session];
        Ok(AgentTarget {
            agent_device_id,
            args: args.map(str::to_owned).to_vec(),
            session,
            install_directory,
        })
    }

    async fn agent_launcher(
        &self,
        thread_id: &str,
        host_id: &str,
        device_id: &str,
        target_args: &[String],
    ) -> Result<Option<String>, DeviceError> {
        let Some(launchers) = &self.launchers else {
            let reason = "Agent launchers are unavailable in this device service.";
            return Err(DeviceError::host_unavailable(host_id, None, reason, None));
        };
        let session = agent_device_session(thread_id, host_id, device_id);
        let _permit = self.launcher_lock.lock().await;
        let is_open = items(&self.current_state(), "sessions").iter().any(|live| {
            live["threadId"] == thread_id
                && live["hostId"] == host_id
                && live["deviceId"] == device_id
        });
        if !is_open {
            return Ok(None);
        }
        let launcher = launchers.bind(&session, target_args).await?;
        locked(&self.bound_launchers).insert(session, launcher.clone());
        Ok(Some(launcher))
    }

    async fn update_tool(self: &Arc<Self>, tool: &str) -> Result<Value, DeviceError> {
        let _permit = self.lifecycle_lock.lock().await;
        let Some(install_tool) = &self.install_tool else {
            let message = "Tool installation is unavailable in this device service.";
            let cause = json!({ "name": "Error", "message": message });
            let operation = "update device tool";
            return Err(DeviceError::operation(operation, "request_failed", cause));
        };
        install_tool(tool.to_owned()).await?;
        Ok(self.inspect().await)
    }

    /// Publishes the hosts after they changed, without what a removed or replaced one left.
    pub(super) async fn refresh_hosts(self: &Arc<Self>) -> Result<(), DeviceError> {
        let summaries = self.summaries().await?;
        let hosts = locked(&self.hosts).clone();
        let unchanged = {
            let published = locked(&self.published_hosts);
            let unchanged = hosts.iter().filter(|(id, host)| {
                let published = published.get(*id);
                published.is_some_and(|published| same_host(host, published))
            });
            let unchanged = unchanged.map(|(id, _)| id.clone());
            unchanged.collect::<IndexSet<String>>()
        };
        let is_unchanged = |host_id: &Value| {
            let host_id = host_id.as_str();
            host_id.is_some_and(|host_id| unchanged.contains(host_id))
        };
        let publish = self.publish(|state| {
            state["hosts"] = json!(summaries);
            if let Some(statuses) = state["hostStatuses"].as_object_mut() {
                statuses.retain(|id, _| unchanged.contains(id));
            }
            for key in ["devices", "sessions"] {
                let kept = items(state, key).iter();
                let kept: Vec<Value> = kept
                    .filter(|item| is_unchanged(&item["hostId"]))
                    .cloned()
                    .collect();
                state[key] = json!(kept);
            }
        });
        publish.await;
        *locked(&self.published_hosts) = hosts;
        Ok(())
    }
}

/// Runs the blocking device commands of `DeviceActions.ts` over a ready host. A command that did
/// not run at all is the error of a failed action; a read skips it.
async fn with_runner<T: Send + 'static>(
    ready: &DeviceHostReady,
    task: impl FnOnce(&device_actions::DeviceHostReady) -> Result<T, Value> + Send + 'static,
) -> Result<T, DeviceError> {
    let helper = |key: &str| text(&ready.helpers, key).map(str::to_owned);
    let helpers = device_actions::DeviceHostHelpers {
        serve_sim_ax_settings: helper("serveSimAxSettings"),
        serve_sim_cli: helper("serveSimCli"),
    };
    let (node_path, run) = (ready.node_path.clone(), Arc::clone(&ready.run));
    let runtime = tokio::runtime::Handle::current();
    let blocking = tokio::task::spawn_blocking(move || {
        let not_run = Arc::new(std::sync::Mutex::new(None::<BoxError>));
        let failure = Arc::clone(&not_run);
        let actions = device_actions::DeviceHostReady {
            node_path,
            helpers,
            run: Box::new(move |command, args, options| {
                let stdin = options.and_then(|options| options.stdin.as_ref());
                let options = stdin.map(|stdin| json!({ "stdin": stdin }));
                let result = run(command.to_owned(), args.to_vec(), options);
                let result = runtime.block_on(result).unwrap_or_else(|error| {
                    *locked(&failure) = Some(error);
                    json!({ "code": -1 })
                });
                let output = |key: &str| text(&result, key).unwrap_or_default().to_owned();
                let code = result["code"]
                    .as_i64()
                    .and_then(|code| i32::try_from(code).ok());
                device_actions::CommandResult {
                    stdout: output("stdout"),
                    stderr: output("stderr"),
                    code: code.unwrap_or(-1),
                }
            }),
        };
        task(&actions).map_err(|error| {
            // The action's own error came from the last command, which is this one if any.
            let not_run = locked(&not_run).take().filter(|_| error["exitCode"] == -1);
            match not_run {
                Some(not_run) => device_error("run device command", &not_run),
                None => DeviceError(error),
            }
        })
    });
    match blocking.await {
        Ok(result) => result,
        Err(error) => {
            let cause = json!({ "name": "Error", "message": error.to_string() });
            Err(DeviceError::operation(
                "run device command",
                "command_failed",
                cause,
            ))
        }
    }
}

/// What `makeWithHosts` returns: the service, and what only the live service calls.
#[derive(Clone)]
pub struct DeviceServiceWithHosts(Arc<MakeWithHosts>);

impl DeviceServiceWithHosts {
    pub async fn make(input: MakeWithHostsInput) -> Result<Self, BoxError> {
        let service = Self(Arc::new(make_with_hosts(input).await?));
        // Sessions live in memory, so this removes every launcher a previous run left behind.
        service.0.prune_launchers().await;
        Ok(service)
    }

    pub async fn set_host_status(
        &self,
        host_id: &str,
        status: &str,
        detail: Option<&str>,
    ) -> Value {
        self.0.set_host_status(host_id, status, detail).await
    }

    /// Held while the hosts change.
    pub async fn lifecycle_lock(&self) -> MutexGuard<'_, ()> {
        self.0.lifecycle_lock.lock().await
    }

    pub async fn refresh_hosts(&self) -> Result<(), DeviceError> {
        self.0.refresh_hosts().await
    }
}

fn device_of(input: &Value) -> (Option<&str>, &str) {
    (
        text(input, "hostId"),
        text(input, "deviceId").unwrap_or_default(),
    )
}

impl DeviceService for DeviceServiceWithHosts {
    fn test_host(&self, config: SshDeviceHostConfig) -> Answer<'_, Value> {
        (self.0.test_host)(config)
    }

    fn eas_account(&self, input: Value) -> Answer<'_, Value, Value> {
        if let Some(eas_account) = &self.0.eas_account {
            return eas_account(input);
        }
        let reason = "Expo accounts are unavailable in this device service.";
        let error = json!({ "_tag": "DeviceEasAccountError", "reason": reason });
        ready(Err(error)).boxed()
    }

    fn simlock_identity(&self, input: Value) -> Answer<'_, Value, Value> {
        if let Some(simlock_identity) = &self.0.simlock_identity {
            return simlock_identity(input);
        }
        let reason = "Simlock hosts are unavailable in this device service.";
        let error = json!({ "_tag": "DeviceSimlockIdentityError", "reason": reason });
        ready(Err(error)).boxed()
    }

    fn agent_target(
        &self,
        thread_id: &str,
        host_id: &str,
        device_id: &str,
    ) -> Answer<'_, AgentTarget> {
        let ids = [thread_id, host_id, device_id].map(str::to_owned);
        let target = async move { self.0.agent_target(&ids[0], &ids[1], &ids[2]).await };
        target.boxed()
    }

    fn agent_launcher(
        &self,
        thread_id: &str,
        host_id: &str,
        device_id: &str,
        target_args: &[String],
    ) -> Answer<'_, Option<String>> {
        let ids = [thread_id, host_id, device_id].map(str::to_owned);
        let target_args = target_args.to_vec();
        let launcher = async move {
            let [thread_id, host_id, device_id] = &ids;
            self.0
                .agent_launcher(thread_id, host_id, device_id, &target_args)
                .await
        };
        launcher.boxed()
    }

    fn state(&self) -> Value {
        self.0.current_state()
    }

    fn subscribe(&self) -> mpsc::UnboundedReceiver<Value> {
        let (sender, receiver) = mpsc::unbounded_channel();
        locked(&self.0.state_pub_sub).push(sender);
        receiver
    }

    fn configure(&self, input: Value) -> Answer<'_, Value> {
        async move { self.0.configure(&input).await }.boxed()
    }

    fn list(&self) -> Answer<'_, Value> {
        self.0.list().boxed()
    }

    fn update_tool(&self, tool: &str) -> Answer<'_, Value> {
        let tool = tool.to_owned();
        async move { self.0.update_tool(&tool).await }.boxed()
    }

    fn inspect(&self) -> BoxFuture<'_, Value> {
        self.0.inspect().boxed()
    }

    fn retry_host(&self, host_id: &str) -> Answer<'_, Value> {
        let host_id = host_id.to_owned();
        async move { self.0.retry_host(&host_id).await }.boxed()
    }

    fn open(&self, input: Value, context: Option<DeviceOpenContext>) -> Answer<'_, Value> {
        async move { self.0.open(&input, context).await }.boxed()
    }

    fn close(&self, input: Value) -> Answer<'_, ()> {
        async move { self.0.close(&input).await }.boxed()
    }

    fn shutdown(&self, input: Value) -> Answer<'_, ()> {
        async move { self.0.shutdown(&input).await }.boxed()
    }

    fn detail(&self, input: Value) -> Answer<'_, Value> {
        let detail = async move {
            let (host_id, device_id) = device_of(&input);
            self.0.detail(host_id, device_id).await
        };
        detail.boxed()
    }

    fn action(&self, input: Value) -> Answer<'_, Value> {
        self.0.action(input).boxed()
    }

    fn screenshot(&self, host_id: Option<&str>, device_id: &str) -> Answer<'_, DeviceScreenshot> {
        let (host_id, device_id) = (host_id.map(str::to_owned), device_id.to_owned());
        async move { self.0.screenshot(host_id.as_deref(), &device_id).await }.boxed()
    }

    fn locate_device(
        &self,
        host_id: Option<&str>,
        device_id: &str,
    ) -> Result<Option<Value>, LocateError> {
        let state = self.0.current_state();
        let devices = items(&state, "devices").iter();
        let matches: Vec<&Value> = devices.filter(|device| device["id"] == device_id).collect();
        MakeWithHosts::locate(&state, host_id, device_id, &matches)
    }

    fn locate_session(
        &self,
        thread_id: &str,
        host_id: Option<&str>,
        device_id: &str,
    ) -> Result<Option<Value>, LocateError> {
        let state = self.0.current_state();
        let sessions = items(&state, "sessions")
            .iter()
            .filter(|session| session["threadId"] == thread_id && session["deviceId"] == device_id);
        let matches: Vec<&Value> = sessions.collect();
        MakeWithHosts::locate(&state, host_id, device_id, &matches)
    }

    fn readiness(&self, host_id: Option<&str>) -> Answer<'_, DeviceReadiness> {
        let host_id = host_id.map(str::to_owned);
        async move { self.0.readiness(host_id.as_deref()).await }.boxed()
    }

    fn readiness_if_supported(&self, host_id: Option<&str>) -> Answer<'_, Option<DeviceReadiness>> {
        let host_id = host_id.map(str::to_owned);
        async move { self.0.readiness_if_supported(host_id.as_deref()).await }.boxed()
    }

    fn agent_readiness_if_supported(
        &self,
        host_id: Option<&str>,
    ) -> Answer<'_, Option<DeviceAgentReadiness>> {
        let host_id = host_id.map(str::to_owned);
        let service = &self.0;
        async move {
            service
                .agent_readiness_if_supported(host_id.as_deref())
                .await
        }
        .boxed()
    }

    fn current_readiness(&self, host_id: Option<&str>) -> BoxFuture<'_, Option<DeviceReadiness>> {
        let host_id = host_id.map(str::to_owned);
        async move { self.0.current_readiness(host_id.as_deref()).await }.boxed()
    }

    fn sessions_for_thread(&self, thread_id: &str) -> Vec<Value> {
        let state = self.0.current_state();
        let sessions = items(&state, "sessions").iter();
        sessions
            .filter(|session| session["threadId"] == thread_id)
            .cloned()
            .collect()
    }
}
