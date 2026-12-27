#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! Replays what Node answered (`fixtures/golden/assets.http`) through `asset_file_response` and
//! `send`.

use std::collections::BTreeMap;
use std::io::Read;
use std::time::{Duration, SystemTime};

use flate2::read::{GzDecoder, ZlibDecoder};
use pretty_assertions::assert_eq;
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{
    AssetResponse, ByteRange, RenderIntent, ResolvedFile, asset_byte_range, asset_file_response,
    bytes_response, download_content_disposition,
};
use crate::assets::asset_access::resolve_canonical_file::AssetFileSystem;
use crate::assets::asset_route::send;
use crate::assets::media_file::open_media_file;
use crate::mcp_apps::mcp_app_snapshot::base64_decode;

const CASES: &str = include_str!("../../../../fixtures/golden/assets.http/cases.json");
const NODE: &str = include_str!("../../../../fixtures/golden/assets.http/node.json");

/// The bytes of the case's file; `None` for a file that is not there.
fn content(case: &Value) -> Option<Vec<u8>> {
    if let Some(text) = case["content"].as_str() {
        return Some(text.as_bytes().to_vec());
    }
    let repeat = case.get("contentRepeat")?;
    let times = usize::try_from(repeat["times"].as_u64().unwrap()).unwrap();
    Some(repeat["text"].as_str().unwrap().repeat(times).into_bytes())
}

fn text_of(value: &Value) -> Option<String> {
    value.as_str().map(str::to_owned)
}

struct Answer {
    status: u16,
    headers: BTreeMap<String, String>,
    wire: Vec<u8>,
}

async fn answer(case: &Value) -> Answer {
    let directory = tempfile::tempdir().unwrap();
    let root = (AssetFileSystem::node().real_path)(directory.path().to_str().unwrap()).unwrap();
    let path = std::path::Path::new(&root)
        .join(case["fileName"].as_str().unwrap())
        .to_str()
        .unwrap()
        .to_owned();
    let bytes = content(case);
    if let Some(bytes) = &bytes {
        std::fs::write(&path, bytes).unwrap();
        // The recorder's `utimes` takes seconds as a double, which lands just under the millisecond.
        let modified = SystemTime::UNIX_EPOCH
            + Duration::from_micros(case["mtimeMs"].as_u64().unwrap() * 1000 - 1);
        let file = std::fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(modified).unwrap();
    }

    let asset = &case["asset"];
    let headers = &case["request"]["headers"];
    let head = case["request"]["method"] == "HEAD";
    let response = if asset["notFound"] == true {
        AssetResponse::text(404, "Not Found")
    } else if asset["bytes"] == true {
        bytes_response(bytes.unwrap(), text_of(&asset["mimeType"]).unwrap())
    } else {
        let file = if asset["opened"] == true {
            Some(open_media_file(&path, None).await.unwrap().unwrap())
        } else {
            None
        };
        let resolved = ResolvedFile {
            path,
            download: asset["download"] == true,
            file_name: text_of(&asset["fileName"]),
            mime_type: text_of(&asset["mimeType"]),
            file,
            render_intent: asset["renderIntent"].as_str().map(|intent| match intent {
                "mcp-app" => RenderIntent::McpApp,
                "file-preview" => RenderIntent::FilePreview,
                other => panic!("unknown render intent {other}"),
            }),
        };
        asset_file_response(
            resolved,
            head,
            headers["range"].as_str(),
            headers["if-range"].as_str(),
        )
        .await
    };
    let response = send(response, head, headers["accept-encoding"].as_str());
    let status = response.status().as_u16();
    let headers = response
        .headers()
        .iter()
        .map(|(name, value)| {
            let value = String::from_utf8_lossy(value.as_bytes()).into_owned();
            (name.as_str().to_owned(), value)
        })
        .collect();
    let wire = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap()
        .to_vec();
    Answer {
        status,
        headers,
        wire,
    }
}

fn decompressed(wire: &[u8], encoding: Option<&str>) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let read = match encoding {
        None => return Ok(wire.to_vec()),
        Some("gzip") => GzDecoder::new(wire).read_to_end(&mut out),
        Some("deflate") => ZlibDecoder::new(wire).read_to_end(&mut out),
        Some(other) => return Err(format!("unknown content-encoding {other}")),
    };
    read.map_err(|error| format!("body does not decompress: {error}"))?;
    Ok(out)
}

/// What differs between Node's answer and ours, after the two differences that are meant.
fn differences(case: &Value, node: &Value, mut actual: Answer) -> Vec<String> {
    let mut found = Vec::new();
    let head = case["request"]["method"] == "HEAD";
    let mut expected: BTreeMap<String, String> = node["headers"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(name, value)| (name.clone(), value.as_str().unwrap().to_owned()))
        .collect();
    let node_body = node["bodyBase64"].as_str().map(base64_decode);

    // ortresd has no `br`: it answers gzip to a client that takes it, else the bytes as they are.
    if expected.get("content-encoding").map(String::as_str) == Some("br") {
        match case["request"]["headers"]["accept-encoding"].as_str() {
            Some("gzip, deflate, br" | "*") => {
                expected.insert("content-encoding".to_owned(), "gzip".to_owned());
            }
            Some("br") if !head => {
                expected.remove("content-encoding");
                let length = node["bodyLength"].as_u64().unwrap();
                expected.insert("content-length".to_owned(), length.to_string());
                // Only compression weakened the tag of a file served by its path.
                if case["asset"]["opened"] != true
                    && let Some(etag) = expected.get_mut("etag")
                {
                    *etag = etag.trim_start_matches("W/").to_owned();
                }
            }
            other => found.push(format!("unexpected br case: {other:?}")),
        }
    }
    // A body held in memory states its compressed length, which depends on the compressor.
    if expected.contains_key("content-encoding") && expected.remove("content-length").is_some() {
        let stated = actual.headers.remove("content-length");
        if stated != Some(actual.wire.len().to_string()) {
            found.push(format!(
                "content-length {stated:?} for {} bytes",
                actual.wire.len()
            ));
        }
    }

    if u64::from(actual.status) != node["status"].as_u64().unwrap() {
        found.push(format!("status {} != {}", actual.status, node["status"]));
    }
    if actual.headers != expected {
        found.push(format!(
            "headers\n  ortresd {:?}\n  node    {expected:?}",
            actual.headers
        ));
    }
    let encoding = actual
        .headers
        .get("content-encoding")
        .filter(|_| !head)
        .map(String::as_str);
    match decompressed(&actual.wire, encoding) {
        Err(error) => found.push(error),
        Ok(body) => {
            let same = match node_body {
                Some(expected) => body == expected,
                None => {
                    node["bodyLength"].as_u64() == u64::try_from(body.len()).ok()
                        && node["bodySha256"] == hex::encode(Sha256::digest(&body))
                }
            };
            if !same {
                found.push(format!("body of {} bytes differs", body.len()));
            }
        }
    }
    found
}

#[tokio::test]
async fn answers_as_node_did() {
    let cases: Vec<Value> = serde_json::from_str(CASES).unwrap();
    let node: Vec<Value> = serde_json::from_str(NODE).unwrap();
    assert_eq!(cases.len(), node.len());
    let mut failures = Vec::new();
    for case in &cases {
        // ortresd forwards preflights to Node.
        if case["request"]["method"] == "OPTIONS" {
            continue;
        }
        let name = case["name"].as_str().unwrap();
        let node = node
            .iter()
            .find(|answer| answer["name"] == name)
            .unwrap_or_else(|| panic!("no answer recorded for {name}"));
        let found = differences(case, node, answer(case).await);
        if !found.is_empty() {
            failures.push(format!("{name}: {}", found.join("; ")));
        }
    }
    assert!(
        failures.is_empty(),
        "{} cases differ:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// The expected values are what `downloadContentDisposition` of `http.ts` returns under Node.
#[test]
fn names_a_download_as_node_does() {
    assert_eq!(download_content_disposition(None), "attachment");
    for (name, expected) in [
        ("", r#"attachment; filename="""#),
        ("report.pdf", r#"attachment; filename="report.pdf""#),
        ("a b;c=d.txt", r#"attachment; filename="a b;c=d.txt""#),
        ("q\"uo\\te.txt", r#"attachment; filename="q_uo_te.txt""#),
        (
            "line\r\nbreak.txt",
            r#"attachment; filename="line__break.txt""#,
        ),
        ("del\u{7f}\u{85}.txt", r#"attachment; filename="del__.txt""#),
        (
            "café (1)*'.txt",
            r#"attachment; filename="caf_ (1)*'.txt"; filename*=UTF-8''caf%C3%A9%20%281%29%2A%27.txt"#,
        ),
        (
            "😀.png",
            r#"attachment; filename="__.png"; filename*=UTF-8''%F0%9F%98%80.png"#,
        ),
        (
            "100% #1 & más.txt",
            r#"attachment; filename="100% #1 & m_s.txt"; filename*=UTF-8''100%25%20%231%20%26%20m%C3%A1s.txt"#,
        ),
        ("~`^{}|!.txt", r#"attachment; filename="~`^{}|!.txt""#),
        ("a'()*.txt", r#"attachment; filename="a'()*.txt""#),
    ] {
        assert_eq!(
            download_content_disposition(Some(name)),
            expected,
            "{name:?}"
        );
    }
}

#[test]
fn answers_the_whole_file_for_a_range_it_does_not_read() {
    for header in [
        "",
        "bytes",
        "bytes=",
        "bytes=-",
        "bytes=1",
        "bytes=a-b",
        "bytes=+1-2",
        "bytes= 1-2",
        "bytes =1-2",
        "bytes=1-2-3",
        "bytes=0-1,3-4",
        "items=0-1",
        "byté=1-2",
        "bytes=5-2",
        // Both past `u128`, and still in the wrong order.
        "bytes=10000000000000000000000000000000000000000-9999999999999999999999999999999999999999",
    ] {
        assert_eq!(asset_byte_range(header, 10), None, "{header:?}");
    }
}

#[test]
fn refuses_a_range_that_holds_no_byte() {
    for (header, size) in [
        ("bytes=-0", 10),
        ("bytes=10-", 10),
        ("bytes=50-60", 10),
        ("bytes=10000000000000000000000000000000000000000-", 10),
        ("bytes=0-", 0),
        ("bytes=0-1", 0),
        ("bytes=-3", 0),
    ] {
        assert_eq!(
            asset_byte_range(header, size),
            Some(ByteRange::Unsatisfiable),
            "{header:?} of {size}"
        );
    }
}
