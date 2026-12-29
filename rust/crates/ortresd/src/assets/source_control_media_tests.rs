#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! Repeats what Node's route answered (`rust/fixtures/golden/source_control_media`) over a host
//! that says what the recording names. Nothing is asked of a real host.

use std::collections::{BTreeMap, HashMap};
use std::io::Read as _;
use std::sync::Mutex;

use futures::stream;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::*;
use crate::assets::asset_route::send;
use crate::source_control::source_control_definitions::source_control_definitions;

const NODE: &str = include_str!("../../../../fixtures/golden/source_control_media/node.json");

fn texts(headers: &Value) -> HashMap<String, String> {
    serde_json::from_value(headers.clone()).unwrap()
}

/// In two chunks, which the answer must join.
fn host_answer(answer: &Value) -> Fetched {
    if answer == "fails" {
        return Err("down".to_owned());
    }
    if answer.is_null() {
        return Ok(None);
    }
    let body = answer["body"].as_str().unwrap().as_bytes();
    let (first, second) = body.split_at(body.len() / 2);
    let chunks = [Ok(first.to_vec()), Ok(second.to_vec())];
    Ok(Some(HttpResponse {
        status: u16::try_from(answer["status"].as_u64().unwrap()).unwrap(),
        headers: texts(&answer["headers"]),
        body: stream::iter(chunks).boxed(),
    }))
}

fn identity(found: &Value) -> Option<RepositoryIdentity> {
    let mut found = found.as_object()?.clone();
    let locator = json!({
        "source": "git-remote",
        "remoteName": "origin",
        "remoteUrl": "https://github.com/me/own",
    });
    found.insert("canonicalKey".to_owned(), json!("github.com/me/own"));
    found.insert("locator".to_owned(), locator);
    Some(serde_json::from_value(Value::Object(found)).unwrap())
}

fn unpacked(body: &[u8], encoding: Option<&str>) -> Vec<u8> {
    let mut plain = Vec::new();
    match encoding.filter(|_| !body.is_empty()) {
        Some("gzip") => flate2::read::GzDecoder::new(body).read_to_end(&mut plain),
        Some("deflate") => flate2::read::ZlibDecoder::new(body).read_to_end(&mut plain),
        _ => return body.to_vec(),
    }
    .unwrap();
    plain
}

#[tokio::test]
async fn answers_media_as_node_does() {
    let definitions = source_control_definitions().unwrap();
    let golden: Value = serde_json::from_str(NODE).unwrap();
    for step in golden["steps"].as_array().unwrap() {
        let name = step["name"].as_str().unwrap();
        let asked = Arc::new(Mutex::new(Value::Null));
        let (noted, answer) = (Arc::clone(&asked), step["answer"].clone());
        let found = identity(&step["identity"]);
        let media = SourceControlMedia {
            fetch: Box::new(move |request| {
                let mut told = json!({ "url": request.url, "headers": request.headers });
                if let Some(repository) = request.repository {
                    told["repository"] = json!(repository);
                }
                *noted.lock().unwrap() = told;
                futures::future::ready(host_answer(&answer)).boxed()
            }),
            identity: Box::new(move |_| futures::future::ready(found.clone()).boxed()),
        };
        let request = texts(step.get("request").unwrap_or(&json!({})));
        let asset = MediaAsset {
            url: step["url"].as_str().unwrap().to_owned(),
            cwd: "/project".to_owned(),
            repository: step["repository"].as_str().map(str::to_owned),
            remaining_ms: step["left"].as_i64().unwrap(),
        };
        let range = MediaRange {
            range: request.get("range").cloned(),
            if_range: request.get("if-range").cloned(),
        };
        let response = respond(Some(&media), &definitions, asset, range).await;
        let accepted = request.get("accept-encoding").map(String::as_str);
        let answer = send(response, step["method"] == "HEAD", accepted);
        assert_eq!(*asked.lock().unwrap(), step["asked"], "{name}");

        let headers: BTreeMap<_, _> = answer
            .headers()
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_str().unwrap().to_owned()))
            .collect();
        let status = answer.status().as_u16();
        let body = axum::body::to_bytes(answer.into_body(), usize::MAX).await;
        let encoding = headers.get("content-encoding").map(String::as_str);
        let body = unpacked(&body.unwrap(), encoding);
        let body = String::from_utf8(body).unwrap();
        let got = json!({ "status": status, "headers": headers, "body": body });
        assert_eq!(got, step["got"], "{name}");
    }
}

#[tokio::test]
async fn finds_nothing_without_a_source_control_host() {
    let definitions = source_control_definitions().unwrap();
    let asset = MediaAsset {
        url: "https://raw.githubusercontent.com/o/r/main/a.png".to_owned(),
        cwd: String::new(),
        repository: None,
        remaining_ms: 5000,
    };
    let range = MediaRange {
        range: None,
        if_range: None,
    };
    let answer = respond(None, &definitions, asset, range).await;
    assert_eq!(answer.status, 404);
}
