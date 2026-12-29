#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
// The fake sign-in program is a shell script.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::time::Duration;

use pretty_assertions::assert_eq;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use super::super::tests::{SharedAsks, World, session_asks, until};
use super::super::{CANCEL, LOGOUT, RESPOND, START, lock};
use super::*;
use crate::provider::drivers::antigravity_driver::driver_tests::Fixture;

const INSTANCE: &str = "antigravity";
const LINK: &str = "https://accounts.google.com/o/oauth2/auth?access_type=offline&code_challenge_method=S256&redirect_uri=https%3A%2F%2Fantigravity.google%2Foauth-callback&response_type=code&state=login-state";

/// An ortresd with a fake `agy`, which prints a link and keeps the code it reads.
struct Host {
    world: World,
    fixture: Fixture,
    program: PathBuf,
}

impl Host {
    async fn new() -> Self {
        let fixture = Fixture::new();
        let env = fixture.env();
        let lease = (env.installation)()
            .await
            .unwrap()
            .acquire(None, None)
            .await
            .unwrap();
        let program = PathBuf::from(&lease.executable.executable_path);
        std::fs::create_dir_all(program.parent().unwrap()).unwrap();
        let script = format!(
            "#!/bin/sh\ndir=$(dirname \"$0\")\necho $$ > \"$dir/pid\"\necho '{LINK}'\n\
             read -r code || exit 1\nprintf '%s' \"$code\" > \"$dir/code\"\n"
        );
        std::fs::write(&program, script).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        Self {
            world: World::new("node"),
            fixture,
            program,
        }
    }

    fn register(&self) -> (SharedAsks, JoinHandle<()>) {
        let env = self.fixture.env();
        let payload = json!({
            "registrationId": "one",
            "instanceId": INSTANCE,
            "stateDir": env.acp.adapter.paths.state_dir,
            "authMethod": "oauth-personal",
            "apiKey": "",
            "gcpProject": "",
            "gcpLocation": "",
            "binaryPath": "",
            "environment": { "PATH": "/usr/bin:/bin", "HOME": env.acp.home },
            "executablePath": "/node",
            "isExecutable": false,
        });
        let services = Services {
            installation: env.installation,
            profile: env.profile,
            session_runtime: env.acp.session_runtime,
        };
        let stream = register_with(&self.world.sign_ins, payload, services);
        self.world.serve("one", stream, Value::Null)
    }

    fn written(&self, name: &str) -> Option<String> {
        let path = self.program.parent().unwrap().join(name);
        std::fs::read_to_string(path).ok()
    }

    fn program_runs(&self) -> bool {
        let Some(pid) = self.written("pid") else {
            return false;
        };
        let mut kill = std::process::Command::new("kill");
        kill.args(["-0", pid.trim()])
            .stderr(std::process::Stdio::null());
        kill.status().unwrap().success()
    }

    /// The state that asks for the code.
    async fn waiting(&self, states: &mut watch::Receiver<Value>) -> Value {
        let exit = self
            .world
            .exit(START, &json!({ "instanceId": INSTANCE }))
            .await;
        assert_eq!(exit["value"]["phase"], "starting", "{exit}");
        phase(states, "waiting").await
    }
}

async fn phase(states: &mut watch::Receiver<Value>, wanted: &str) -> Value {
    let found = states.wait_for(|state| state["phase"] == wanted);
    let found = tokio::time::timeout(Duration::from_secs(60), found).await;
    found.expect(wanted).unwrap().clone()
}

fn released(asks: &SharedAsks) -> bool {
    lock(asks).sent.contains("Release") && !super::super::tests::holds(asks, "Begin")
}

#[tokio::test]
async fn signs_in_with_a_pasted_code_while_nodes_sessions_wait() {
    let host = Host::new().await;
    let (asks, _node) = host.register();
    let mut states = host.world.watch(INSTANCE);
    let waiting = host.waiting(&mut states).await;
    assert_eq!(waiting["authorizationUrl"], LINK);
    assert_eq!(waiting["interaction"]["type"], "credentials");
    assert_eq!(session_asks(&asks), ["Begin", "StopSessions"]);

    let exit = host
        .world
        .exit(
            RESPOND,
            &json!({
                "instanceId": INSTANCE,
                "flowId": waiting["flowId"],
                "interactionId": waiting["flowId"],
                "response": { "type": "credentials", "values": { "code": "4/pasted-code" } },
            }),
        )
        .await;
    assert_eq!(exit["_tag"], "Success", "{exit}");
    let ended = phase(&mut states, "succeeded").await;
    assert_eq!(ended["message"], "Signed in with Google.");
    until("the sessions to be let in", || released(&asks)).await;
    assert_eq!(session_asks(&asks), ["Changed", "Release Begin"]);
    assert_eq!(host.written("code").as_deref(), Some("4/pasted-code"));
    assert!(!lock(&asks).sent.contains("pasted-code"));
    assert!(!host.program_runs());
}

#[tokio::test]
async fn cancel_stops_the_sign_in_program_and_lets_sessions_in() {
    let host = Host::new().await;
    let (asks, _node) = host.register();
    let mut states = host.world.watch(INSTANCE);
    let waiting = host.waiting(&mut states).await;
    assert!(host.program_runs());

    let exit = host
        .world
        .exit(
            CANCEL,
            &json!({ "instanceId": INSTANCE, "flowId": waiting["flowId"] }),
        )
        .await;
    assert_eq!(exit["value"]["phase"], "cancelled", "{exit}");
    assert_eq!(
        session_asks(&asks),
        ["Begin", "StopSessions", "Release Begin"]
    );
    until("the program to end", || !host.program_runs()).await;
    assert_eq!(host.written("code"), None);
}

#[tokio::test]
async fn the_sign_in_program_ends_when_node_goes_away() {
    let host = Host::new().await;
    let (_asks, node) = host.register();
    let mut states = host.world.watch(INSTANCE);
    host.waiting(&mut states).await;

    node.abort();
    until("the program to end", || !host.program_runs()).await;
}

#[tokio::test]
async fn starts_nothing_when_node_refuses_to_keep_sessions_out() {
    let host = Host::new().await;
    let (asks, _node) = host.register();
    lock(&asks)
        .refused
        .insert("Begin".to_owned(), "Another change runs.".to_owned());

    let exit = host
        .world
        .exit(START, &json!({ "instanceId": INSTANCE }))
        .await;
    assert!(exit.to_string().contains("Another change runs."), "{exit}");
    assert_eq!(host.written("pid"), None);
}

#[tokio::test]
async fn a_failed_sign_out_says_so_and_lets_sessions_in() {
    let host = Host::new().await;
    let (asks, _node) = host.register();
    let mut states = host.world.watch(INSTANCE);

    // The fake agent offers no sign-out.
    let exit = host
        .world
        .exit(LOGOUT, &json!({ "instanceId": INSTANCE }))
        .await;
    assert!(
        exit.to_string().contains("does not support sign-out"),
        "{exit}"
    );
    let failed = phase(&mut states, "failed").await;
    assert_eq!(failed["message"], "Antigravity sign-out failed. Try again.");
    assert_eq!(
        session_asks(&asks),
        ["Begin", "StopSessions", "Release Begin"]
    );
}
