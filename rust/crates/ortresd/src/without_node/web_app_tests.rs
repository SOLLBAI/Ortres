#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! Repeats what Node answered for the same files (`fixtures/golden/web_app`).

use std::collections::BTreeMap;
use std::io::Read as _;
use std::time::Duration;

use axum::http::{HeaderName, HeaderValue};
use flate2::read::{GzDecoder, ZlibDecoder};
use pretty_assertions::assert_eq;
use serde_json::Value;

use super::*;

const NODE: &str = include_str!("../../../../fixtures/golden/web_app/node.json");

fn write_tree(root: &Path, node: &Value, tree: &str) {
    let modified = UNIX_EPOCH + Duration::from_secs(node["mtimeSeconds"].as_u64().unwrap());
    for (name, content) in node["files"].as_object().unwrap() {
        let is_manifest = name == ".vite/manifest.json";
        let text = match content.as_str() {
            _ if tree == "noIndex" && name == INDEX => continue,
            _ if tree == "badManifest" && is_manifest => r#"{"index.html":{"css":[]}}"#.to_owned(),
            Some(text) => text.to_owned(),
            None => {
                let times = usize::try_from(content["times"].as_u64().unwrap()).unwrap();
                content["repeat"].as_str().unwrap().repeat(times)
            }
        };
        let path = root.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        let file = std::fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(modified).unwrap();
    }
}

async fn read(response: Response<Body>) -> (u16, BTreeMap<String, String>, String) {
    let status = response.status().as_u16();
    let headers: BTreeMap<String, String> = response
        .headers()
        .iter()
        .map(|(name, value)| (name.to_string(), value.to_str().unwrap().to_owned()))
        .collect();
    let wire = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let mut text = String::new();
    let encoding = headers.get("content-encoding").map(String::as_str);
    match encoding.filter(|_| !wire.is_empty()) {
        None => text = String::from_utf8(wire.to_vec()).unwrap(),
        Some("gzip") => {
            GzDecoder::new(&*wire).read_to_string(&mut text).unwrap();
        }
        Some("deflate") => {
            ZlibDecoder::new(&*wire).read_to_string(&mut text).unwrap();
        }
        Some(other) => panic!("unknown content-encoding {other}"),
    }
    (status, headers, text)
}

fn header_map(headers: &Value) -> HeaderMap {
    let mut map = HeaderMap::new();
    map.insert("host", HeaderValue::from_static("127.0.0.1:3773"));
    for (name, value) in headers.as_object().unwrap() {
        let name: HeaderName = name.parse().unwrap();
        map.insert(name, value.as_str().unwrap().parse().unwrap());
    }
    map
}

#[tokio::test]
async fn answers_as_node_does() {
    let node: Value = serde_json::from_str(NODE).unwrap();
    let home = tempfile::tempdir().unwrap();
    let mut apps = BTreeMap::from([("none", WebApp::open(None))]);
    for tree in ["full", "noIndex", "badManifest"] {
        let root = home.path().join(tree);
        write_tree(&root, &node, tree);
        apps.insert(tree, WebApp::open(Some(root)));
    }
    let mut differences = Vec::new();
    for case in node["cases"].as_array().unwrap() {
        // Recorded on Windows, where a file is found whatever the case of its name.
        if case["name"] == "lower-case escape" && !cfg!(windows) {
            continue;
        }
        let method: Method = case["method"].as_str().unwrap().parse().unwrap();
        let app = &apps[case["tree"].as_str().unwrap()];
        let path = case["path"].as_str().unwrap();
        let headers = header_map(&case["headers"]);
        let actual = read(app.respond(&method, path, &headers).await).await;
        let answer = &case["answer"];
        let mut headers: BTreeMap<String, String> =
            serde_json::from_value(answer["headers"].clone()).unwrap();
        // ortresd has no brotli, which Node prefers.
        if let Some(encoding) = headers.get_mut("content-encoding")
            && encoding == "br"
        {
            *encoding = "gzip".to_owned();
        }
        let expected = (
            u16::try_from(answer["status"].as_u64().unwrap()).unwrap(),
            headers,
            answer["body"].as_str().unwrap().to_owned(),
        );
        if actual != expected {
            differences.push(format!(
                "{}: {:?} instead of {:?}",
                case["name"], actual, expected
            ));
        }
    }
    assert_eq!(differences, Vec::<String>::new());
}

#[test]
fn stays_below_its_folder() {
    let parts = |path: &str| match locate(path) {
        Located::Refused => None,
        Located::File(parts) => Some(parts.join("/")),
    };
    assert_eq!(parts("/..%2fx.js"), None);
    assert_eq!(
        parts("/a/..%2f..%2fx.js").as_deref(),
        Some("a/..%2f..%2fx.js")
    );
    assert_eq!(parts("//").as_deref(), Some(INDEX));
    let drive = parts("/C:/Windows/win.ini");
    if cfg!(windows) {
        assert_eq!(drive, None);
    } else {
        assert_eq!(drive.as_deref(), Some("C:/Windows/win.ini"));
    }
}

#[test]
fn only_a_hashed_name_can_be_immutable() {
    for name in [
        "assets/a-abcd1234.js",
        "assets/x/a-ab_d-234.js.map",
        "assets/a.b-abcd1234.js",
    ] {
        assert!(has_build_hash(name), "{name}");
    }
    for name in [
        "a-abcd1234.js",
        "assets/-abcd1234.js",
        "assets/a-abcd123.js",
        "assets/a-abcd1234",
        "assets/a-abcd1234.",
        "assets/a-abcd1234.d/x.js",
        "assets/a-abcd é4.js",
    ] {
        assert!(!has_build_hash(name), "{name}");
    }
}

#[tokio::test]
async fn never_answers_a_route_of_the_server_with_the_page() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join(INDEX), "page").unwrap();
    let app = Arc::new(WebApp::open(Some(home.path().to_owned())));
    let ask = |method: Method, path: &str| {
        let request = Request::builder().method(method).uri(path);
        answer(
            State(Arc::clone(&app)),
            request.body(Body::empty()).unwrap(),
        )
    };
    for path in [
        "/api/auth/session",
        "/ws",
        "/mcp",
        "/oauth/token",
        "/.well-known/x",
        "/api",
    ] {
        assert_eq!(ask(Method::GET, path).await.status(), 503, "{path}");
    }
    assert_eq!(ask(Method::POST, "/mcp").await.status(), 503);
    assert_eq!(ask(Method::OPTIONS, "/mcp").await.status(), 503);
    assert_eq!(
        ask(Method::OPTIONS, "/api/auth/session").await.status(),
        204
    );
    for path in ["/", "/apis", "/pair?token=x"] {
        assert_eq!(read(ask(Method::GET, path).await).await.2, "page", "{path}");
    }
}
