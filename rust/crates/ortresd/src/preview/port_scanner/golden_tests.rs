//! Every recorded case of Node's scanner, replayed over the same made-up host.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::HashMap;
use std::io::ErrorKind;
use std::sync::{Arc, Mutex};

use futures::FutureExt as _;
use ortres_protocol::Failure;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

#[path = "golden_cases.rs"]
mod golden_cases;

use super::discovery::{
    AgentCommandStopWatcher, CommandStop, GroupSignal, OtherServerState, SignalError, WebAnswer,
};
use super::rpc::for_tests as rpc_for_tests;
use super::testkit::{Host, NODE};

fn text(value: &Value) -> String {
    value.as_str().unwrap().to_owned()
}

fn texts(value: &Value) -> Vec<String> {
    value.as_array().unwrap().iter().map(text).collect()
}

fn entries(value: &Value) -> Vec<(String, Value)> {
    let fields = value.as_object().into_iter().flatten();
    fields
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

/// The answer to the call after `made` others: a list holds one for each, and repeats its last.
fn nth(answers: &Value, made: usize) -> &Value {
    match answers.as_array() {
        Some(answers) => &answers[made.min(answers.len() - 1)],
        None => answers,
    }
}

fn host(case: &Value) -> Host {
    let platform = ["linux", "darwin", "win32"]
        .into_iter()
        .find(|name| case["platform"] == *name);
    let mut host = Host::new(platform.unwrap());
    let environment = entries(&case["env"]).into_iter();
    host.environment = environment
        .map(|(name, value)| (name, text(&value)))
        .collect();
    {
        let mut files = host.files.lock().unwrap();
        for (path, content) in entries(&case["files"]) {
            let content = content.as_str().map(str::to_owned);
            files
                .texts
                .insert(path, content.ok_or(ErrorKind::PermissionDenied));
        }
        for (path, names) in entries(&case["dirs"]) {
            files.dirs.insert(path, texts(&names));
        }
        for (path, target) in entries(&case["links"]) {
            files.links.insert(path, text(&target));
        }
    }
    let commands = entries(&case["commands"]);
    let made = Mutex::new(HashMap::<String, usize>::new());
    host.on_command = Box::new(move |command, args| {
        let line = format!("{command} {}", args.join(" "));
        let found = commands.iter().find(|(key, _)| line.contains(key));
        let Some((key, answers)) = found else {
            return Err("NotFound");
        };
        let mut made = made.lock().unwrap();
        let made = made.entry(key.clone()).or_default();
        let answer = nth(answers, *made);
        *made += 1;
        match answer["fail"].as_str() {
            Some("NotFound") => Err("NotFound"),
            Some(_) => Err("Unknown"),
            None => {
                let code = answer["code"].as_i64().unwrap_or(0);
                Ok((i32::try_from(code).unwrap(), text(&answer["stdout"])))
            }
        }
    });
    let pages = case["pages"].clone();
    host.on_page = Box::new(move |url| {
        let page = pages.get(url)?;
        let header = |name: &str| page["headers"][name].as_str().map(str::to_owned);
        Some(WebAnswer {
            status: u16::try_from(page["status"].as_u64().unwrap()).unwrap(),
            location: header("location"),
            content_type: header("content-type"),
        })
    });
    let signal = case["signal"].clone();
    let sent = Mutex::new(0);
    host.on_signal = Box::new(move |_, _| {
        let mut sent = sent.lock().unwrap();
        let answer = nth(&signal, *sent);
        *sent += 1;
        match answer.as_str() {
            Some("ok") => Ok(()),
            Some("EPERM") => {
                let cause = json!({ "name": "Error", "message": "kill EPERM" });
                Err(SignalError::Failed(cause))
            }
            _ => Err(SignalError::NoSuchProcess),
        }
    });
    host
}

/// How often `ps` was asked while waiting depends on the clock, so repeats count once.
fn distinct(mut commands: Vec<String>) -> Vec<String> {
    commands.sort();
    commands.dedup();
    commands
}

fn event_name(event: CommandStop) -> &'static str {
    match event {
        CommandStop::Stopping => "stopping",
        CommandStop::Abandoned => "abandoned",
    }
}

/// `by_node`: the watcher of the agent's commands is in Node, not in this process.
async fn replay(case: &Value, by_node: bool) -> Value {
    let (discovery, host) = host(case).discover();
    for terminal in case["terminals"].as_array().into_iter().flatten() {
        let process_ids = terminal["processIds"].as_array().unwrap().iter();
        let process_ids: Vec<u64> = process_ids.map(|pid| pid.as_u64().unwrap()).collect();
        discovery.register_terminal_processes(
            terminal["threadId"].as_str().unwrap(),
            terminal["terminalId"].as_str().unwrap(),
            &process_ids,
        );
    }
    let told = Arc::new(Mutex::new(Vec::new()));
    let mut watching = None;
    if let Some(variable) = case["watch"].as_str() {
        if by_node {
            *host.node.lock().unwrap() = Some(OtherServerState {
                pids: vec![NODE],
                command_variables: vec![variable.to_owned()],
            });
        } else {
            let told = Arc::clone(&told);
            watching = Some(
                discovery.watch_agent_command_stops(AgentCommandStopWatcher {
                    variable: variable.to_owned(),
                    on_event: Arc::new(move |event, command| {
                        told.lock()
                            .unwrap()
                            .push(json!([event_name(event), command]));
                        std::future::ready(()).boxed()
                    }),
                }),
            );
        }
    }
    let mut results = Vec::new();
    for step in case["steps"].as_array().unwrap() {
        if let Some(urls) = step.get("scan") {
            let servers = discovery.scan(&texts(urls)).await;
            let servers: Vec<Value> = servers.iter().map(super::parse::Server::to_json).collect();
            results.push(json!({ "servers": servers }));
            continue;
        }
        let stopped = rpc_for_tests::stop(Arc::clone(&discovery), step["stop"].clone()).await;
        results.push(match stopped {
            Ok(answer) => {
                assert_eq!(answer, Value::Null);
                json!({ "stopped": true })
            }
            Err(Failure::Fail(error)) => json!({ "error": error }),
            Err(failure) => panic!("{failure:?}"),
        });
    }
    drop(watching);
    let commands = host.commands.lock().unwrap();
    let commands = commands.iter().map(|line| line.join(" ")).collect();
    let signals = host.signals.lock().unwrap();
    let signals: Vec<Value> = signals
        .iter()
        .map(|(group, signal)| {
            let signal = match signal {
                GroupSignal::Terminate => "SIGTERM",
                GroupSignal::Kill => "SIGKILL",
            };
            json!([group, signal])
        })
        .collect();
    let mut told = told.lock().unwrap().clone();
    for (event, commands) in host.node_stops.lock().unwrap().iter() {
        told.extend(
            commands
                .iter()
                .map(|command| json!([event_name(*event), command.command])),
        );
    }
    json!({
        "results": results,
        "commands": distinct(commands),
        "requests": host.requests(),
        "signals": signals,
        "told": told,
    })
}

#[tokio::test(start_paused = true)]
async fn answers_every_recorded_case_like_node() {
    let cases: Vec<Value> = serde_json::from_str(golden_cases::CASES).unwrap();
    assert_eq!(cases.len(), 33);
    for case in &cases {
        let mut expected = case["expected"].clone();
        expected["commands"] = json!(distinct(texts(&expected["commands"])));
        for by_node in [false, true] {
            let answered = replay(case, by_node).await;
            assert_eq!(
                answered, expected,
                "{} (watched by Node: {by_node})",
                case["name"]
            );
        }
    }
}
