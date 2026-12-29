//! Node's recorded answers of each forge's provider (`apps/server/scripts/rust-pull-request-host-golden.ts`),
//! asked of its adapter over the same replies.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex, PoisonError};

use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::*;
use crate::forge::source_control_core::server_discovery::is_vcs_process_spawn_error::HostServices;
use crate::forge::source_control_definitions::registry::built_in_source_control_definitions;
use crate::forge::source_control_gitcafe::server_driver as gitcafe;
use crate::forge::source_control_github::server_git_hub_rest::direct_http_client;
use crate::pull_request::pull_request_service::provider_api::ProviderMethod;
use crate::pull_request::pull_request_service::read_repository::preview_fields;
use crate::server_source_control_host::{SourceControlHost, SourceControlProcessInput};
use crate::source_control::source_control_services::built_in_drivers_for;
use crate::source_control::test_host::{ProbeHost, output};

/// Each has `rust/fixtures/golden/pull_request_hosts/<kind>.json`.
const RECORDED: [&str; 1] = ["gitlab"];

const FORGET: &str = "forgetChangeRequestReads";

fn recorded(kind: &str) -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/golden/pull_request_hosts")
        .join(format!("{kind}.json"));
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    serde_json::from_str(&text).unwrap()
}

/// JSON that a command was given, without the order of its keys.
fn parsed(stdin: &Value) -> Value {
    let text = stdin.as_str().unwrap_or_default();
    serde_json::from_str(text).unwrap_or_else(|_| stdin.clone())
}

fn asked(input: &SourceControlProcessInput) -> Value {
    let mut asked = json!({
        "command": input.command,
        "args": input.args,
        "cwd": input.cwd,
    });
    if let Some(stdin) = &input.stdin {
        asked["stdin"] = parsed(&json!(stdin));
    }
    if let Some(env) = &input.env {
        asked["env"] = json!(env);
    }
    if let Some(bytes) = input.max_output_bytes {
        asked["maxOutputBytes"] = json!(bytes);
    }
    if let Some(timeout) = input.timeout_ms {
        asked["timeoutMs"] = json!(timeout);
    }
    asked
}

/// The commands of one step that nobody has run yet, and those run that Node did not run.
#[derive(Default)]
struct Replay {
    left: Vec<(Value, Value)>,
    unexpected: Vec<Value>,
}

impl Replay {
    fn of(calls: &Value) -> Self {
        let left = calls.as_array().unwrap().iter().map(|call| {
            let mut asked = call.clone();
            let fields = asked.as_object_mut().unwrap();
            for reply in ["stdout", "stdoutTruncated", "failureKind"] {
                fields.remove(reply);
            }
            if let Some(stdin) = fields.get_mut("stdin") {
                *stdin = parsed(stdin);
            }
            (asked, call.clone())
        });
        Self {
            left: left.collect(),
            unexpected: Vec::new(),
        }
    }

    fn answer(&mut self, asked: Value) -> Value {
        let found = self.left.iter().position(|(call, _)| *call == asked);
        if let Some(found) = found {
            return self.left.remove(found).1;
        }
        self.unexpected.push(asked);
        json!({ "failureKind": "command-failed" })
    }
}

fn host(replay: Arc<Mutex<Replay>>) -> Arc<dyn SourceControlHost> {
    let mut host = ProbeHost::versions(|_| None);
    host.run = Arc::new(move |input| {
        let mut replay = replay.lock().unwrap_or_else(PoisonError::into_inner);
        let reply = replay.answer(asked(&input));
        let reply = match reply["failureKind"].as_str() {
            Some(kind) => Err(json!({
                "_tag": "VcsProcessExitError",
                "operation": input.operation,
                "command": input.command,
                "cwd": input.cwd,
                "exitCode": 1,
                "detail": "made up",
                "failureKind": kind,
            })),
            None => {
                let mut done = output(reply["stdout"].as_str().unwrap().to_owned());
                done.stdout_truncated = reply["stdoutTruncated"] == true;
                Ok(done)
            }
        };
        Box::pin(std::future::ready(reply))
    });
    Arc::new(host)
}

async fn adapter(kind: &str, host: Arc<dyn SourceControlHost>) -> Arc<dyn PullRequestProviderApi> {
    let definitions = built_in_source_control_definitions().unwrap();
    let drivers = built_in_drivers_for(&definitions, true, &host)
        .await
        .unwrap();
    let cafe = gitcafe::make(
        Arc::clone(&host),
        direct_http_client(),
        Arc::new(HostServices::process()),
        HashMap::new(),
        std::env::temp_dir().to_string_lossy().into_owned(),
    );
    let adapters = adapters(&drivers, &Arc::new(cafe.pull_requests), &host).unwrap();
    let found = adapters.into_iter().find(|(found, _)| found == kind);
    found.expect("an adapter").1
}

/// What the service reads of an answer. Node's preview is the whole detail.
fn read(method: &str, answer: &Value) -> Value {
    if method != "getChangeRequestPreview" {
        return answer.clone();
    }
    let mut preview = preview_fields(answer);
    let fields = preview.as_object_mut().unwrap();
    fields.remove("projectId");
    fields.remove("repository");
    preview
}

async fn ask(adapter: &Arc<dyn PullRequestProviderApi>, method: &str, input: &Value) -> Value {
    if method == FORGET {
        let forgotten = adapter.forget_change_request_reads(Some(input.clone()));
        forgotten.await;
        return json!({ "answer": null });
    }
    let methods = ProviderMethod::ALL.iter();
    let named = methods.copied().find(|named| named.name() == method);
    match adapter.call(named.expect("a method"), input.clone()).await {
        Ok(answer) => json!({ "answer": read(method, &answer) }),
        Err(error) => json!({ "error": {
            "provider": error.provider,
            "operation": error.operation,
            "reason": error.reason,
            "detail": error.detail,
        }}),
    }
}

#[tokio::test]
async fn answers_as_nodes_provider_over_the_same_host() {
    let mut differences = Vec::new();
    for kind in RECORDED {
        for case in recorded(kind)["cases"].as_array().unwrap() {
            let replay = Arc::<Mutex<Replay>>::default();
            let adapter = adapter(kind, host(Arc::clone(&replay))).await;
            for step in case["steps"].as_array().unwrap() {
                let method = step["method"].as_str().unwrap();
                *replay.lock().unwrap() = Replay::of(&step["calls"]);
                let answer = ask(&adapter, method, &step["input"]).await;
                let expected = match step.get("answer") {
                    Some(answer) => json!({ "answer": read(method, answer) }),
                    None => json!({ "error": step["error"] }),
                };
                let place = format!("{kind}, {}, {method}", case["name"]);
                if answer != expected {
                    differences.push(format!("{place}:\n  Node {expected}\n  here {answer}"));
                }
                // A host that fails ends the reads beside it, sooner or later.
                let failed = expected.get("error").is_some()
                    && (step["calls"].as_array().unwrap().iter())
                        .any(|call| call.get("failureKind").is_some());
                let replay = std::mem::take(&mut *replay.lock().unwrap());
                if !failed && !(replay.left.is_empty() && replay.unexpected.is_empty()) {
                    let left: Vec<_> = replay.left.into_iter().map(|(asked, _)| asked).collect();
                    differences.push(format!(
                        "{place}:\n  only Node ran {}\n  only ran here {}",
                        json!(left),
                        json!(replay.unexpected)
                    ));
                }
            }
        }
    }
    assert!(differences.is_empty(), "{}", differences.join("\n"));
}

#[tokio::test]
async fn offers_what_nodes_provider_offers() {
    for kind in RECORDED {
        let provider = &recorded(kind)["provider"];
        let adapter = adapter(kind, host(Arc::default())).await;
        assert_eq!(adapter.kind(), kind);
        assert_eq!(adapter.capabilities(), &provider["capabilities"], "{kind}");
        assert_eq!(
            json!(adapter.unavailable_requirement()),
            provider["unavailableRequirement"],
            "{kind}"
        );
        let methods = provider["methods"].as_array().unwrap();
        let has = |name: &str| methods.iter().any(|method| method == name);
        for method in ProviderMethod::ALL {
            let name = method.name();
            assert_eq!(adapter.supports(*method), has(name), "{kind}.{name}");
        }
        assert_eq!(
            adapter.rewrites_merge_messages(),
            has("mergeMessageRewrite")
        );
        assert_eq!(adapter.keys_repositories(), has("repositoryKey"));
        assert_eq!(
            adapter.verifies_credentials(),
            has("withVerifiedCredential")
        );
    }
}
