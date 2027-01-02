use pretty_assertions::assert_eq;
use serde_json::json;

use super::super::tests::{golden, plain};
use super::*;
use crate::direct_endpoints::NetworkInterfaceInfo;

fn after<'a>(text: &'a str, start: &str) -> &'a str {
    let mut lines = text.lines();
    lines.find_map(|line| line.strip_prefix(start)).unwrap()
}

#[test]
fn prints_a_pairing_link_as_node_does() {
    let golden = golden();
    let printed = golden["pair"]["paired"].as_str().unwrap();
    let origin = after(printed, "Pairing with Test machine (");
    let origin = origin.strip_suffix(").").unwrap();
    let state: PersistedServerRuntimeState = serde_json::from_value(json!({
        "version": 1,
        "pid": 1,
        "port": Url::parse(origin).unwrap().port().unwrap(),
        "origin": origin,
        "startedAt": "2026-01-01T00:00:00.000Z",
    }))
    .unwrap();
    let (base_url, notes) = direct(&state, false);
    let issued = Issued {
        label: "Test machine",
        origin,
        base_url: &base_url,
        token: after(printed, "Token: "),
        expires_at: after(printed, "Expires: "),
    };
    let notes: Vec<_> = notes.into_iter().map(str::to_owned).collect();
    let text = pairing_text(&issued, &notes).unwrap();
    assert_eq!(format!("{text}\n"), printed);
}

#[test]
fn says_that_no_server_runs_as_node_does() {
    let golden = golden();
    let expected = golden["pair"]["none"].as_str().unwrap();
    let mut commands = expected.split('`').skip(1).step_by(2);
    let (serve, connect) = (commands.next().unwrap(), commands.next().unwrap());
    let checked = ["userdata", "dev"].map(|variant| {
        let folder = PathBuf::from("$/home").join(variant);
        folder.join("server-runtime.json")
    });
    let text = no_server(&checked, false, serve, connect);
    assert_eq!(plain(&text, "$"), plain(expected, "$"));
    let hint = "In a linked worktree, pass --base-dir to pair with a server outside it.";
    assert!(no_server(&checked, true, serve, connect).contains(hint));
}

#[test]
fn refuses_another_protocol_as_node_does() {
    let mut server = json!({
        "environmentId": "environment-1",
        "label": "Test machine",
        "serverVersion": "9.8.7",
        "orchestrationProtocolVersion": 3,
    });
    let read = Descriptor::read(&server).unwrap();
    let expected = golden()["pair"]["other"].as_str().unwrap().to_owned();
    assert_eq!(other_protocol(&read, None), Failure::from(expected));

    let fields = server.as_object_mut().unwrap();
    fields.remove("orchestrationProtocolVersion");
    assert_eq!(Descriptor::read(&server).unwrap().protocol, 1);
    server["label"] = json!(" ");
    assert!(Descriptor::read(&server).is_none());
}

#[tokio::test]
async fn refuses_tailscale_pairing_when_tailscale_is_stopped_without_serving() {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use futures::future::BoxFuture;
    use futures::stream::{self, BoxStream};
    use futures::{FutureExt as _, StreamExt as _};

    use crate::process_runner::ChildProcessHandle;

    struct Printed(String);
    impl ChildProcessHandle for Printed {
        fn stdout(&self) -> BoxStream<'static, Result<Vec<u8>, Value>> {
            stream::iter([Ok(self.0.as_bytes().to_vec())]).boxed()
        }
        fn stderr(&self) -> BoxStream<'static, Result<Vec<u8>, Value>> {
            stream::empty().boxed()
        }
        fn write_stdin(&self, _input: Vec<u8>) -> BoxFuture<'static, Result<(), Value>> {
            async { Ok(()) }.boxed()
        }
        fn exit_code(&self) -> BoxFuture<'static, Result<i32, Value>> {
            async { Ok(0) }.boxed()
        }
    }

    struct StoppedSpawner {
        calls: Arc<Mutex<Vec<Vec<String>>>>,
    }
    impl ChildProcessSpawner for StoppedSpawner {
        fn spawn(
            &self,
            _command: String,
            args: Vec<String>,
            _cwd: Option<String>,
            _env: Option<HashMap<String, String>>,
            _extend_env: bool,
            _shell: bool,
            _force_kill_after_ms: u64,
        ) -> BoxFuture<'static, Result<Arc<dyn ChildProcessHandle>, Value>> {
            self.calls.lock().unwrap().push(args);
            let printed = Printed(
                r#"{"BackendState":"Stopped","Self":{"DNSName":"pair-test.invalid.","CapMap":{"https":null}}}"#
                    .to_owned(),
            );
            async move { Ok(Arc::new(printed) as Arc<dyn ChildProcessHandle>) }.boxed()
        }
    }

    let calls = Arc::new(Mutex::new(Vec::new()));
    let tailscale = Tailscale {
        spawner: Arc::new(StoppedSpawner {
            calls: Arc::clone(&calls),
        }),
        http: reqwest::Client::new(),
        serve_port: 443,
    };
    let state: PersistedServerRuntimeState = serde_json::from_value(json!({
        "version": 1,
        "pid": 1,
        "port": 1234,
        "origin": "http://127.0.0.1:1234",
        "startedAt": "2026-01-01T00:00:00.000Z",
    }))
    .unwrap();
    let descriptor = Descriptor::read(&json!({
        "environmentId": "environment-1",
        "label": "Test machine",
        "serverVersion": "9.8.7",
        "orchestrationProtocolVersion": 3,
    }))
    .unwrap();
    let target = Target {
        home: Home {
            state_dir: PathBuf::from("/tmp/state"),
            base_dir: PathBuf::from("/tmp/base"),
        },
        is_dev: false,
        state,
        descriptor,
    };

    let error = tailscale.publish(&target).await.unwrap_err();
    assert_eq!(
        error,
        Failure::from(
            "Tailscale is stopped. Run `tailscale up`, then run this command again.".to_owned()
        )
    );
    let calls = calls.lock().unwrap().clone();
    assert!(
        calls
            .iter()
            .all(|args| args.first().is_some_and(|first| first == "status")),
        "{calls:?}"
    );
}

fn interfaces(entries: &[(&str, &str, &str)]) -> NetworkInterfacesMap {
    let mut interfaces = NetworkInterfacesMap::default();
    for (name, address, mac) in entries {
        let entry = NetworkInterfaceInfo {
            address: (*address).to_owned(),
            netmask: String::new(),
            family: if address.contains(':') {
                "IPv6"
            } else {
                "IPv4"
            }
            .to_owned(),
            mac: (*mac).to_owned(),
            internal: *name == "lo",
            cidr: None,
            scopeid: None,
        };
        interfaces
            .entry((*name).to_owned())
            .or_default()
            .push(entry);
    }
    interfaces
}

#[test]
fn names_the_address_that_other_devices_reach() {
    let all = interfaces(&[
        ("lo", "127.0.0.1", ""),
        ("tailscale0", "100.64.0.1", ""),
        ("docker0", "172.17.0.1", ""),
        ("eth1", "203.0.113.5", ""),
        ("eth0", "192.168.1.5", ""),
    ]);
    let host = |host, is_private_only| {
        resolve_headless_connection_host(host, &all, is_private_only, "linux")
    };
    assert_eq!(host(None, false), "127.0.0.1");
    assert_eq!(host(Some("[::1]"), false), "::1");
    assert_eq!(host(Some("10.0.0.7"), true), "10.0.0.7");
    assert_eq!(host(Some("0.0.0.0"), false), "192.168.1.5");
    assert_eq!(host(Some("0.0.0.0"), true), "192.168.1.5");

    let only_six = interfaces(&[("lo", "::1", ""), ("eth0", "2001:db8::5", "")]);
    let host = |is_private_only| {
        resolve_headless_connection_host(Some("::"), &only_six, is_private_only, "linux")
    };
    assert_eq!(host(false), "2001:db8::5");
    assert_eq!(host(true), "::1");

    let adapter = interfaces(&[("VirtualBox", "192.168.56.1", "0a:00:27:00:00:01")]);
    let host =
        |platform| resolve_headless_connection_host(Some("0.0.0.0"), &adapter, true, platform);
    assert_eq!(host("win32"), "127.0.0.1");
    assert_eq!(host("linux"), "192.168.56.1");
}
