#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::HashMap;

use futures::future::BoxFuture;
use futures::stream::{self, BoxStream};
use futures::{FutureExt as _, StreamExt as _};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::*;
use crate::process_runner::ChildProcessHandle;

/// What the command printed.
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

/// The `tailscale` command, with the target of the root route on port 443.
#[derive(Default)]
struct FakeTailscale {
    target: Mutex<Option<String>>,
}

impl FakeTailscale {
    fn target(&self) -> Option<String> {
        self.target.lock().unwrap().clone()
    }

    fn answer(&self, args: &[String]) -> String {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        match args[..] {
            ["status", "--json"] => json!({
                "Self": { "DNSName": "Box.tailnet.ts.net.", "CapMap": { "https": null } },
            })
            .to_string(),
            ["serve", "status", "--json"] => match self.target() {
                None => "{}".to_owned(),
                Some(target) => json!({
                    "TCP": { "443": { "HTTPS": true } },
                    "Web": {
                        "box.tailnet.ts.net:443": { "Handlers": { "/": { "Proxy": target } } },
                    },
                })
                .to_string(),
            },
            ["serve", "--bg", "--https=443", target] => {
                *self.target.lock().unwrap() = Some(target.to_owned());
                String::new()
            }
            ["serve", "--https=443", "--set-path=/", "off"] => {
                *self.target.lock().unwrap() = None;
                String::new()
            }
            _ => panic!("{args:?}"),
        }
    }
}

impl ChildProcessSpawner for FakeTailscale {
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
        let printed = Printed(self.answer(&args));
        async move { Ok(Arc::new(printed) as Arc<dyn ChildProcessHandle>) }.boxed()
    }
}

fn serve() -> (Arc<FakeTailscale>, TailscaleServe) {
    let tailscale = Arc::new(FakeTailscale::default());
    let spawner = Arc::clone(&tailscale);
    (tailscale, TailscaleServe::with(spawner))
}

#[tokio::test]
async fn takes_a_free_route_and_gives_it_back() {
    let (tailscale, serve) = serve();
    serve.start(Some("0.0.0.0"), 3773, 443).await;
    assert_eq!(tailscale.target().unwrap(), "http://127.0.0.1:3773");
    serve.stop().await;
    assert_eq!(tailscale.target(), None);
}

#[tokio::test]
async fn takes_no_route_from_a_live_server_and_a_dead_one_back() {
    let (tailscale, serve) = serve();
    let other = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target = format!("http://{}", other.local_addr().unwrap());
    *tailscale.target.lock().unwrap() = Some(target.clone());

    serve.start(None, 3773, 443).await;
    assert_eq!(tailscale.target(), Some(target.clone()));
    serve.repair().await;
    assert_eq!(tailscale.target(), Some(target));

    drop(other);
    serve.repair().await;
    assert_eq!(tailscale.target().unwrap(), "http://127.0.0.1:3773");
}

#[tokio::test]
async fn leaves_a_route_on_that_another_server_took() {
    let (tailscale, serve) = serve();
    serve.start(None, 3773, 443).await;
    let other = "http://127.0.0.1:4000".to_owned();
    *tailscale.target.lock().unwrap() = Some(other.clone());
    serve.stop().await;
    assert_eq!(tailscale.target(), Some(other));
}

#[tokio::test]
async fn touches_nothing_when_it_was_never_started() {
    let (tailscale, serve) = serve();
    *tailscale.target.lock().unwrap() = Some("http://127.0.0.1:3773".to_owned());
    serve.repair().await;
    serve.stop().await;
    assert!(tailscale.target().is_some());
}
