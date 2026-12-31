//! The service's start, settings and end, over a fake Node and no machine.

use crate::node_calls::test_link::FakeLink as _;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use ortres_protocol::{CauseReason, Exit};
use pretty_assertions::assert_eq;

use super::super::DeviceService as _;
use super::super::make_tests::{no_devices, services};
use super::super::test_hosts::{
    Commands, Logged, in_time, output, ready_host, steady_host, summary,
};
use super::*;
use crate::device::expo_api::HttpClientResponse;
use crate::project::project_clone_node::test_node::{FakeNode, start};
use crate::server_ownership::is_server_ownership_held;
use crate::server_secret_resolver::SecretReference;

/// What Node sends: this many changes in, with `settings`.
pub(in super::super) fn pushed(revision: u64, settings: Value) -> Value {
    json!({
        "revision": revision,
        "baseDir": "/base",
        "process": { "executablePath": "/opt/node", "isExecutable": false },
        "environment": {},
        "settings": settings,
    })
}

#[derive(Default)]
struct Seen {
    starts: AtomicUsize,
    stops: AtomicUsize,
    /// Whether the devices were still owned when the last stop ran.
    is_owned_at_stop: AtomicBool,
    is_refusing: AtomicBool,
    process: Mutex<Option<NodeProcess>>,
    secrets: Mutex<Option<Arc<SecretResolver>>>,
}

fn over(node: &FakeNode) -> (Arc<Devices>, Arc<Seen>, tempfile::TempDir) {
    let directory = tempfile::tempdir().unwrap();
    let (devices, seen) = over_in(node, directory.path());
    (devices, seen, directory)
}

fn over_in(node: &FakeNode, directory: &Path) -> (Arc<Devices>, Arc<Seen>) {
    let (seen, state_dir) = (Arc::new(Seen::default()), directory.to_path_buf());
    let noted = Arc::clone(&seen);
    let start: StartService = Arc::new(move |start| {
        let (seen, state_dir) = (Arc::clone(&noted), state_dir.clone());
        async move {
            seen.starts.fetch_add(1, Ordering::SeqCst);
            if seen.is_refusing.swap(false, Ordering::SeqCst) {
                return Err(std::io::Error::other("The hosts could not be read").into());
            }
            *locked(&seen.process) = Some(start.node);
            *locked(&seen.secrets) = Some(Arc::clone(&start.secrets));
            let commands: Commands = Arc::new(|_, _| output(0, "", ""));
            let ready = ready_host(no_devices(), commands);
            let summary = summary("local", "local", "This machine", &[]);
            let mut local_host = steady_host("local", "This machine", summary, ready);
            let (stopping, runtime_state) = (
                Arc::clone(&seen),
                state_dir.join("device").join("server-runtime.json"),
            );
            local_host.stop = Arc::new(move || {
                let is_owned = is_server_ownership_held(&runtime_state);
                stopping.is_owned_at_stop.store(is_owned, Ordering::SeqCst);
                stopping.stops.fetch_add(1, Ordering::SeqCst);
                Box::pin(async {})
            });
            let live = make(DeviceServiceServices {
                local_host: local_host.clone(),
                get_settings: start.get_settings,
                update_settings: start.update_settings,
                settings_changes: start.settings_changes,
                secrets: start.secrets,
                ..services(&state_dir, json!({}))
            });
            Ok(Started {
                live: live.await?,
                local_host,
            })
        }
        .boxed()
    });
    let devices = Devices::new(Arc::clone(&node.node), directory.to_path_buf(), start);
    (Arc::new(devices), seen)
}

pub(in super::super) fn devices_over(node: &FakeNode) -> (Arc<Devices>, tempfile::TempDir) {
    let (devices, _, directory) = over(node);
    (devices, directory)
}

fn died() -> Exit {
    Exit::Failure(vec![CauseReason::Die(json!("failed"))])
}

#[tokio::test]
async fn starts_once_with_the_first_settings_and_never_after_it_closed() {
    in_time(async {
        let node = start(|_, _| died());
        let (devices, seen, _directory) = over(&node);
        assert!(devices.current().is_none());
        let invalid = json!({ "revision": 1, "settings": {} });
        let refused = devices.receive_settings(&invalid).await;
        assert_eq!(refused, Err("Invalid device settings".to_owned()));

        let waiting = Arc::clone(&devices);
        let waiting = tokio::spawn(async move { waiting.started().await.is_ok() });
        let settings = json!({ "enableDeviceSupport": true });
        let (first, second) = (pushed(1, settings.clone()), pushed(2, settings));
        let (one, two) = tokio::join!(
            devices.receive_settings(&first),
            devices.receive_settings(&second),
        );
        assert_eq!((one, two), (Ok(()), Ok(())));
        assert!(waiting.await.unwrap());
        assert_eq!(seen.starts.load(Ordering::SeqCst), 1);
        let process = NodeProcess {
            base_dir: "/base".to_owned(),
            executable_path: "/opt/node".to_owned(),
            is_executable: false,
            own_launcher: None,
        };
        assert_eq!(*locked(&seen.process), Some(process));

        devices.close().await;
        devices.close().await;
        assert_eq!(seen.stops.load(Ordering::SeqCst), 1);
        assert!(devices.current().is_none());
        assert!(devices.started().await.is_err());
        let late = devices.receive_settings(&pushed(3, json!({}))).await;
        assert_eq!(late, Err("Device support has stopped".to_owned()));
        assert_eq!(seen.starts.load(Ordering::SeqCst), 1);
    })
    .await;
}

#[tokio::test]
async fn starts_with_the_settings_sent_again_after_a_failure() {
    in_time(async {
        let node = start(|_, _| died());
        let (devices, seen, _directory) = over(&node);
        seen.is_refusing.store(true, Ordering::SeqCst);
        let settings = pushed(1, json!({}));
        let failed = devices.receive_settings(&settings).await;
        assert_eq!(failed, Err("The hosts could not be read".to_owned()));
        assert!(devices.current().is_none());
        assert_eq!(devices.receive_settings(&settings).await, Ok(()));
        assert!(devices.current().is_some());
    })
    .await;
}

/// A start goes on when the request that asked for it ends: it may be reading back paid sessions.
#[tokio::test]
async fn a_start_outlives_its_request() {
    in_time(async {
        let node = start(|_, _| died());
        let (devices, seen, _directory) = over(&node);
        let settings = pushed(1, json!({}));
        let mut request = Box::pin(devices.receive_settings(&settings));
        assert!(futures::poll!(request.as_mut()).is_pending());
        drop(request);
        assert!(devices.started().await.is_ok());
        assert_eq!(devices.receive_settings(&settings).await, Ok(()));
        assert_eq!(seen.starts.load(Ordering::SeqCst), 1);
    })
    .await;
}

#[tokio::test]
async fn saves_settings_in_node_and_keeps_the_latest() {
    in_time(async {
        let node = start(|tag, payload| {
            assert_eq!(tag, UPDATE_SETTINGS);
            if payload["enableAgentDeviceAccess"] == true {
                return died();
            }
            let settings =
                json!({ "enableDeviceSupport": true, "deviceOnboardingCompleted": true });
            Exit::Success(json!({ "revision": 5, "settings": settings }))
        });
        let (devices, _, _directory) = over(&node);
        devices
            .receive_settings(&pushed(4, json!({})))
            .await
            .unwrap();
        let service = devices.current().unwrap();
        let onboarded = json!({ "onboardingCompleted": true });
        let state = service.configure(onboarded).await.unwrap();
        assert_eq!(state["onboardingCompleted"], true);
        let asked = json!({ "deviceOnboardingCompleted": true });
        assert_eq!(node.asked(), [(UPDATE_SETTINGS.to_owned(), asked)]);

        // Sent before the answer above, and here after it.
        devices
            .receive_settings(&pushed(4, json!({})))
            .await
            .unwrap();
        let settings = (devices.get_settings())().await.unwrap();
        assert_eq!(settings["deviceOnboardingCompleted"], true);

        let refused = service
            .configure(json!({ "agentAccessEnabled": true }))
            .await;
        let refused = refused.unwrap_err().0;
        assert_eq!(refused["_tag"], "DeviceOperationError");
        assert_eq!(refused["reason"], "settings_failed");
    })
    .await;
}

#[tokio::test]
async fn follows_the_hosts_node_sends() {
    in_time(async {
        let node = start(|_, _| died());
        let (devices, _, _directory) = over(&node);
        devices
            .receive_settings(&pushed(1, json!({})))
            .await
            .unwrap();
        let service = devices.current().unwrap();
        let mut states = service.subscribe();
        let host = json!({
            "kind": "simlock",
            "id": "pool",
            "label": "Pool",
            "gatewayUrl": "https://pool.test",
            "agentToken": "",
        });
        let settings = json!({ "simlockDeviceHosts": [host], "simlockDeviceHostsEnabled": true });
        devices
            .receive_settings(&pushed(2, settings))
            .await
            .unwrap();
        loop {
            let state = states.recv().await.unwrap();
            let hosts = state["hosts"].as_array().unwrap();
            if hosts.iter().any(|host| host["id"] == "pool") {
                break;
            }
        }
        devices.close().await;
    })
    .await;
}

/// Node decides how long a secret is kept, so every read asks it.
#[tokio::test]
async fn reads_every_secret_through_node() {
    in_time(async {
        let node = start(|tag, payload| {
            assert_eq!(tag, READ_SECRETS);
            let wanted = payload.as_array().unwrap().iter();
            let values = wanted.map(|wanted| match wanted["reference"].as_str() {
                Some("lost") => Value::Null,
                reference => json!(format!("{} of {}", reference.unwrap(), wanted["provider"])),
            });
            Exit::Success(values.collect())
        });
        let (devices, seen, _directory) = over(&node);
        let settings = json!({ "secretProviders": { "vault": { "label": "Team vault" } } });
        devices
            .receive_settings(&pushed(1, settings))
            .await
            .unwrap();
        let secrets = locked(&seen.secrets).clone().unwrap();
        let wanted = ["token", "lost"].map(|reference| SecretReference {
            provider: "vault".to_owned(),
            reference: reference.to_owned(),
        });
        for _ in 0..2 {
            let read = secrets.read(&wanted, false).await;
            assert_eq!(read, [Some("token of \"vault\"".to_owned()), None]);
        }
        assert_eq!(node.asked().len(), 2);
        assert_eq!(secrets.label("vault"), "Team vault");
    })
    .await;
}

/// The first settings can start hosts, whose credentials are secrets, before Node takes requests.
#[tokio::test(start_paused = true)]
async fn waits_for_node_to_take_requests() {
    let node = Arc::new(NodeCalls::default());
    let asking = Arc::clone(&node);
    let closing = watch::Sender::new(false);
    let open = closing.subscribe();
    let asked = tokio::spawn(async move { ask(&asking, open, READ_SECRETS, json!([])).await });
    tokio::time::sleep(RESEND * 2).await;
    let mut requests = node.subscribe();
    let request = requests.next().await.unwrap().unwrap().remove(0);
    let id = request["id"].as_u64().unwrap();
    node.answer(id, Exit::Success(json!(["late"])));
    assert_eq!(asked.await.unwrap(), Ok(json!(["late"])));

    drop(requests);
    let unanswered = ask(&node, closing.subscribe(), READ_SECRETS, json!([])).await;
    assert_eq!(unanswered, Err(NodeCallError::TimedOut));

    closing.send_replace(true);
    let started = tokio::time::Instant::now();
    let given_up = ask(&node, closing.subscribe(), READ_SECRETS, json!([])).await;
    assert_eq!(given_up, Err(NodeCallError::Disconnected));
    assert_eq!(started.elapsed(), Duration::ZERO);
}

/// Node's own lock ends with Node, before this process has ended its paid sessions.
#[tokio::test]
async fn says_why_it_does_not_start_while_another_process_ends_its_devices_and_tries_again() {
    in_time(async {
        let node = start(|_, _| died());
        let (first, ending, directory) = over(&node);
        let settings = pushed(1, json!({ "enableDeviceSupport": true }));
        first.receive_settings(&settings).await.unwrap();

        let (second, seen) = over_in(&node, directory.path());
        let refused = second.receive_settings(&settings).await;
        assert_eq!(refused, Err(STILL_ENDING.to_owned()));
        let refused = second.started().await.map(|_| ()).unwrap_err();
        assert_eq!(refused.0["_tag"], "DeviceHostUnavailableError");
        assert_eq!(refused.0["reason"], STILL_ENDING);
        let state = second.unavailable_state();
        assert_eq!(state["hostStatus"], "failed");
        assert_eq!(state["hostStatusDetail"], STILL_ENDING);
        assert_eq!(state["hostStatuses"]["local"]["detail"], STILL_ENDING);
        assert_eq!(seen.starts.load(Ordering::SeqCst), 0);

        first.close().await;
        assert!(ending.is_owned_at_stop.load(Ordering::SeqCst));
        assert!(second.started().await.is_ok());
        assert_eq!(seen.starts.load(Ordering::SeqCst), 1);
        assert!(second.when_started().await.is_some());
        second.close().await;
        assert_eq!(second.reason(), STOPPED);
        assert!(second.when_started().await.is_none());
    })
    .await;
}

/// Expo's API over the sessions it runs, which outlive the process that asked for them.
#[derive(Default)]
struct Expo {
    /// The id and name of each session that runs.
    running: Mutex<Vec<(String, String)>>,
    stopped: Mutex<Vec<String>>,
    requests: AtomicUsize,
    creates: AtomicUsize,
    /// The answer to a create never arrives.
    is_losing_creates: AtomicBool,
    is_refusing_stops: AtomicBool,
}

impl Expo {
    async fn respond(&self, url: &str, body: Value) -> Value {
        self.requests.fetch_add(1, Ordering::SeqCst);
        if url.starts_with("https://preview.test") {
            return json!({ "device": "UDID-1" });
        }
        let (query, id) = (body["query"].as_str().unwrap(), &body["variables"]["id"]);
        if query.contains("T3CreateEasSimulatorSession") {
            let number = self.creates.fetch_add(1, Ordering::SeqCst) + 1;
            let id = format!("session-{number}");
            let name = body["variables"]["input"]["name"].as_str().unwrap();
            locked(&self.running).push((id.clone(), name.to_owned()));
            if self.is_losing_creates.load(Ordering::SeqCst) {
                std::future::pending::<()>().await;
            }
            let created = json!({ "createDeviceRunSession": { "id": id } });
            return json!({ "data": { "deviceRunSession": created } });
        }
        if query.contains("T3StopEasSimulatorSession") {
            if self.is_refusing_stops.load(Ordering::SeqCst) {
                let error = json!({ "message": "Not now", "extensions": { "errorType": "USER" } });
                return json!({ "errors": [error], "data": null });
            }
            let id = id.as_str().unwrap();
            locked(&self.running).retain(|(running, _)| running != id);
            locked(&self.stopped).push(id.to_owned());
            let stopped = json!({ "id": id, "status": "STOPPED" });
            let stopped = json!({ "ensureDeviceRunSessionStopped": stopped });
            return json!({ "data": { "deviceRunSession": stopped } });
        }
        if query.contains("T3ActiveEasSimulatorSessions") {
            let running = locked(&self.running).clone().into_iter();
            let edges = running.map(
                |(id, name)| json!({ "node": { "id": id, "status": "IN_PROGRESS", "name": name } }),
            );
            let sessions = json!({ "edges": edges.collect::<Vec<_>>() });
            let app = json!({ "byId": { "deviceRunSessionsPaginated": sessions } });
            return json!({ "data": { "app": app } });
        }
        let session = json!({
            "id": id,
            "status": "IN_PROGRESS",
            "remoteConfig": {
                "__typename": "AgentDeviceRunSessionRemoteConfig",
                "agentDeviceRemoteSessionUrl": "https://agent.test",
                "agentDeviceRemoteSessionToken": "agent-token",
                "webPreviewToken": "preview-token",
                "previewApiUrl": "https://preview.test?token=preview-token",
            },
        });
        json!({ "data": { "deviceRunSessions": { "byId": session } } })
    }
}

/// The real service with one Expo host that may run one session.
async fn expo_devices(node: &FakeNode, state_dir: &Path, expo: &Arc<Expo>) -> Arc<Devices> {
    let (hosts_dir, expo) = (state_dir.to_path_buf(), Arc::clone(expo));
    let start: StartService = Arc::new(move |start| {
        let (state_dir, expo) = (hosts_dir.clone(), Arc::clone(&expo));
        async move {
            let services = DeviceServiceServices {
                get_settings: start.get_settings,
                update_settings: start.update_settings,
                settings_changes: start.settings_changes,
                secrets: start.secrets,
                http: Arc::new(|_| {
                    ready(Err(Arc::from(BoxError::from("The gateway is away")))).boxed()
                }),
                expo_http: Arc::new(move |request| {
                    let expo = Arc::clone(&expo);
                    Box::pin(async move {
                        let body = request.body.unwrap_or_default();
                        let answer = expo.respond(&request.url, body).await;
                        Ok(HttpClientResponse {
                            status: 200,
                            body: answer.to_string().into_bytes(),
                        })
                    })
                }),
                ..services(&state_dir, json!({}))
            };
            let local_host = services.local_host.clone();
            Ok(Started {
                live: make(services).await?,
                local_host,
            })
        }
        .boxed()
    });
    let devices = Devices::new(Arc::clone(&node.node), state_dir.to_path_buf(), start);
    let devices = Arc::new(devices);
    let host = json!({
        "id": "expo",
        "label": "Expo",
        "appId": "app",
        "accessToken": "expo-token",
        "maxConcurrentSessions": 1,
    });
    let settings = json!({ "enableDeviceSupport": true, "easDeviceHosts": [host] });
    let received = devices.receive_settings(&pushed(1, settings)).await;
    received.unwrap();
    devices
}

fn cloud_phone() -> Value {
    json!({ "threadId": "thread", "hostId": "expo", "deviceId": "eas-ios", "platform": "ios" })
}

/// Runs `life` as a process of its own: what it leaves running ends without a chance to clean up.
fn killed_after(life: impl Future<Output = ()>) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(in_time(life));
}

fn stops_what_a_killed_process_left(is_cut_off: bool) {
    let directory = tempfile::tempdir().unwrap();
    let (state_dir, expo) = (directory.path(), Arc::new(Expo::default()));
    let ledger = || {
        let ledger = std::fs::read(state_dir.join("device/eas/expo.json")).unwrap();
        let entries: Vec<Value> = serde_json::from_slice(&ledger).unwrap();
        entries
    };
    expo.is_losing_creates.store(is_cut_off, Ordering::SeqCst);
    killed_after(async {
        let node = start(|_, _| died());
        let devices = expo_devices(&node, state_dir, &expo).await;
        let service = devices.current().unwrap();
        let opening = tokio::spawn(async move { service.open(cloud_phone(), None).await });
        if is_cut_off {
            while expo.creates.load(Ordering::SeqCst) == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        } else {
            assert_eq!(opening.await.unwrap().unwrap()["deviceId"], "session-1");
        }
    });
    assert_eq!(ledger().len(), 1);
    assert_eq!(locked(&expo.running).len(), 1);

    expo.is_losing_creates.store(false, Ordering::SeqCst);
    expo.is_refusing_stops.store(true, Ordering::SeqCst);
    killed_after(async {
        let node = start(|_, _| died());
        let before = expo.requests.load(Ordering::SeqCst);
        let devices = expo_devices(&node, state_dir, &expo).await;
        let service = devices.current().unwrap();
        // Nothing asks Expo until somebody uses the host.
        assert_eq!(expo.requests.load(Ordering::SeqCst), before);

        let refused = service.open(cloud_phone(), None).await.unwrap_err();
        let refused = refused.0["reason"].as_str().unwrap().to_owned();
        assert!(
            refused.starts_with("Expo is limited to 1 running session."),
            "{refused}"
        );
        assert!(refused.contains("still being cleaned up"), "{refused}");
        assert_eq!(expo.creates.load(Ordering::SeqCst), 1);
        assert_eq!(ledger().len(), 1);

        expo.is_refusing_stops.store(false, Ordering::SeqCst);
        while locked(&expo.stopped).is_empty() {
            service.list().await.unwrap();
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(*locked(&expo.stopped), ["session-1"]);
        assert_eq!(expo.creates.load(Ordering::SeqCst), 1);
        assert_eq!(ledger(), Vec::<Value>::new());

        let opened = service.open(cloud_phone(), None).await.unwrap();
        assert_eq!(opened["deviceId"], "session-2");
        assert_eq!(locked(&expo.running).len(), 1);
        devices.close().await;
        assert_eq!(*locked(&expo.stopped), ["session-1", "session-2"]);
        assert_eq!(ledger(), Vec::<Value>::new());
    });
}

#[test]
fn stops_the_session_of_a_killed_process_before_it_starts_another() {
    stops_what_a_killed_process_left(false);
}

#[test]
fn stops_the_session_whose_create_a_kill_cut_off() {
    stops_what_a_killed_process_left(true);
}

/// The settings carry tokens, and Node's environment can.
#[tokio::test]
async fn keeps_the_secrets_of_the_settings_out_of_logs_errors_and_the_state() {
    let logged = Logged::default();
    let _subscriber = tracing::subscriber::set_default(logged.clone());
    in_time(async {
        const SECRET: &str = "never-shown";
        let node = start(|_, _| died());
        let directory = tempfile::tempdir().unwrap();
        let expo = Arc::new(Expo::default());
        let devices = expo_devices(&node, directory.path(), &expo).await;
        let simlock = json!({
            "id": "pool",
            "label": "Pool",
            "gatewayUrl": "not a url",
            "agentToken": SECRET,
        });
        let hosts = json!([{ "id": "expo", "label": "Expo", "accessToken": SECRET }]);
        let unreadable = json!([{ "id": "ssh", "label": 1, "accessToken": SECRET }]);
        let settings = json!({
            "enableDeviceSupport": true,
            "easDeviceHosts": hosts,
            "simlockDeviceHosts": [simlock],
            "simlockDeviceHostsEnabled": true,
            "deviceHosts": unreadable,
        });
        let mut shown = Vec::new();
        for broken in ["revision", "baseDir", "process", "environment", "settings"] {
            let mut payload = pushed(2, settings.clone());
            payload["environment"] = json!({ "TOKEN": SECRET });
            payload[broken] = json!(SECRET);
            if broken != "baseDir" {
                shown.push(devices.receive_settings(&payload).await.unwrap_err());
            }
        }
        let mut payload = pushed(3, settings);
        payload["environment"] = json!({ "TOKEN": SECRET });
        devices.receive_settings(&payload).await.unwrap();
        let service = devices.current().unwrap();
        while !service.state()["hosts"].to_string().contains("pool") {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        for host in ["expo", "pool"] {
            let mut input = cloud_phone();
            input["hostId"] = json!(host);
            let refused = service.open(input, None).await.unwrap_err();
            shown.push(refused.0.to_string());
        }
        let refused = service
            .configure(json!({ "agentAccessEnabled": true }))
            .await;
        shown.push(refused.unwrap_err().0.to_string());
        shown.push(service.state().to_string());
        shown.push(service.inspect().await.to_string());
        devices.close().await;
        shown.push(locked(&logged.0).clone());
        for shown in shown {
            assert!(!shown.contains(SECRET), "{shown}");
        }
    })
    .await;
    // The unreadable host above is logged, so the log was indeed read.
    assert!(locked(&logged.0).contains("ignored an unreadable SSH device host"));
}
