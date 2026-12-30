//! The probes of `rust-provider-answers-golden.ts`, over programs of a temporary folder. Nothing
//! else is on their PATH, so no provider of this machine can start.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use ortres_provider::server_status::is_command_missing_error;
use pretty_assertions::assert_eq;
use serde_json::json;

use super::*;
use crate::test_program::write_program;

const GOLDEN: &str = include_str!("../../../../fixtures/golden/provider_answers/node.json");

fn environment(folder: &Path) -> HashMap<String, String> {
    let mut environment = HashMap::from([
        ("PATH".to_owned(), folder.to_str().unwrap().to_owned()),
        ("MADE_UP".to_owned(), "given".to_owned()),
    ]);
    if cfg!(windows) {
        environment.insert("PATHEXT".to_owned(), ".CMD".to_owned());
        let system = std::env::var("SystemRoot").unwrap();
        environment.insert("SystemRoot".to_owned(), system);
    }
    environment
}

fn write_probe(folder: &Path, case: &Value) {
    if cfg!(windows) {
        if let Some(lines) = case["cmd"].as_str() {
            let program = format!("@echo off\r\n{lines}\r\n");
            write_program(folder.join("probe.cmd"), program);
        }
    } else if let Some(lines) = case["sh"].as_str() {
        write_program(folder.join("probe"), format!("#!/bin/sh\n{lines}\n"));
    }
    if let Some(length) = case["big"].as_u64() {
        let text = "a".repeat(usize::try_from(length).unwrap());
        std::fs::write(folder.join("big.txt"), text).unwrap();
    }
}

fn lines(text: &str) -> String {
    text.replace("\r\n", "\n")
}

/// On Windows `cmd.exe` names the argument with the quotes it was given.
fn expected(case: &Value) -> Value {
    let mut expected = case["result"].clone();
    if let Some(stdout) = expected["stdout"].as_str().filter(|_| !cfg!(windows)) {
        expected["stdout"] = json!(stdout.replace('"', ""));
    }
    expected
}

#[tokio::test]
async fn probes_as_node_does() {
    let golden: Value = serde_json::from_str(GOLDEN).unwrap();
    for case in golden["probes"].as_array().unwrap() {
        let folder = tempfile::tempdir().unwrap();
        write_probe(folder.path(), case);
        let args: Vec<&str> = case["args"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|arg| arg.as_str().unwrap())
            .collect();
        let timeout_ms = case["timeoutMs"].as_u64().unwrap_or(60_000);
        let ended = live()
            .run(
                "probe",
                &args,
                &environment(folder.path()),
                folder.path().to_str(),
                timeout_ms,
            )
            .await;
        let shown = match ended {
            None => json!({ "timedOut": true }),
            Some(Err(error)) if is_command_missing_error(&error) => json!({ "missing": true }),
            Some(Err(error)) => json!({ "failed": error }),
            Some(Ok(ended)) if case["big"].is_u64() => json!({
                "stdoutLength": ended.stdout.len(),
                "stderr": lines(&ended.stderr),
                "code": ended.code,
            }),
            Some(Ok(ended)) => json!({
                "stdout": lines(&ended.stdout),
                "stderr": lines(&ended.stderr),
                "code": ended.code,
            }),
        };
        assert_eq!(shown, expected(case), "{}", case["name"]);
        if shown["timedOut"] == true {
            // Past the time the program itself takes: nothing tells when a program has not gone on.
            tokio::time::sleep(Duration::from_secs(4)).await;
        }
        let finished = folder.path().join("late.txt").exists();
        assert_eq!(json!(finished), case["finished"], "{}", case["name"]);
    }
}
