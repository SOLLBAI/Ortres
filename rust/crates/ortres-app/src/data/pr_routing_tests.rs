use std::pin::Pin;
use std::sync::{Arc, Mutex};

use core::prelude::v1::test;
use ortres_client::connection::{ConnectionStatus, RpcError, RpcStream};
use serde_json::{Value, json};

use super::*;
use crate::data::EnvironmentTransport;

type Reply<T> = Pin<Box<dyn Future<Output = Result<T, RpcError>> + Send>>;

/// Answers as one host account.
struct Server {
    name: &'static str,
    account: &'static str,
    calls: Mutex<Vec<String>>,
}

impl EnvironmentTransport for Server {
    fn status(&self) -> ConnectionStatus {
        ConnectionStatus::Connected
    }
    fn call(&self, method: String, _: Value) -> Reply<Value> {
        self.calls.lock().unwrap().push(method.clone());
        let answer = match method.as_str() {
            "pullRequests.routing" | "pullRequests.routingIdentity" => Ok(json!({
                "host": "github.com", "accountId": self.account, "provider": "github",
                "projectTitle": "Ortres", "workspaceRoot": "/work",
            })),
            _ => Ok(json!({ "from": self.name })),
        };
        Box::pin(async move { answer })
    }
    fn subscribe(&self, _: String, _: Value) -> Reply<RpcStream> {
        Box::pin(async { Err(RpcError::Disconnected) })
    }
}

fn server(name: &'static str, account: &'static str) -> Arc<Server> {
    Arc::new(Server {
        name,
        account,
        calls: Mutex::new(Vec::new()),
    })
}

fn answer(other_account: &'static str, permissions: &[&str]) -> (Value, Vec<String>) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    let data = Data::new(runtime.handle(), || {});
    let origin = server("here", "me");
    let other = server("there", other_account);
    data.add_transport("here", origin, None);
    data.add_transport("there", other.clone(), None);
    data.set_routing(
        permissions
            .iter()
            .map(|id| ((*id).to_owned(), RoutingPermission::Read))
            .collect(),
    );
    let reference = json!({ "projectId": "p", "repository": "o/r", "number": 1 });
    let result = runtime
        .block_on(data.call(Some("here"), "pullRequests.activity", reference))
        .unwrap_or(Value::Null);
    let asked = other.calls.lock().unwrap().clone();
    (result, asked)
}

#[test]
fn a_trusted_environment_with_the_same_account_answers() {
    let (result, asked) = answer("me", &["here", "there"]);
    assert_eq!(result["from"], "there");
    assert_eq!(
        asked,
        ["pullRequests.routingIdentity", "pullRequests.activity"]
    );
}

#[test]
fn nothing_crosses_without_trust_on_both_sides_or_to_another_account() {
    let (result, asked) = answer("me", &["here"]);
    assert_eq!(result["from"], "here");
    assert!(asked.is_empty());
    let (result, asked) = answer("someone", &["here", "there"]);
    assert_eq!(result["from"], "here");
    assert_eq!(asked, ["pullRequests.routingIdentity"]);
}
