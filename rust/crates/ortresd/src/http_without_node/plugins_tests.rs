//! Ports of `m3PluginRoute.test.ts` and `httpHandler.test.ts`.

use std::fs;
use std::net::IpAddr;

use axum::http::Response;
use pretty_assertions::assert_eq;
use tempfile::TempDir;

use super::*;
use crate::assets::asset_route::send;
use crate::auth::environment_auth::IssueBearerSessionInput;
use crate::auth::environment_auth::http_routes::tests::server;
use crate::plugins::tests::{link, make_plugin, page, program};

const CONTROLLED: [(&str, &str); 6] = [
    ("GET", "/api/m3-plugins"),
    ("POST", "/api/m3-plugins/install"),
    ("POST", "/api/m3-plugins/uninstall"),
    ("POST", "/api/m3-plugins/toggle"),
    ("POST", "/api/m3-plugins/reload"),
    ("POST", "/api/m3-plugins/event"),
];

struct Site {
    home: TempDir,
    host: Arc<PluginHost>,
    sign_in: Answering,
}

impl Site {
    async fn open() -> Self {
        let home = tempfile::tempdir().unwrap();
        Self {
            host: Arc::new(PluginHost::new(home.path()).unwrap()),
            sign_in: Answering::Ortresd(Arc::new(server().await.routes)),
            home,
        }
    }

    async fn token(&self, scopes: &[&str]) -> String {
        let Answering::Ortresd(routes) = &self.sign_in else {
            panic!("nobody signs in here");
        };
        let input = IssueBearerSessionInput {
            scopes: Some(scopes.iter().map(|scope| (*scope).to_owned()).collect()),
            ..IssueBearerSessionInput::default()
        };
        let issued = routes.auth().issue_session(input).await.unwrap();
        issued.token.value().to_owned()
    }

    async fn ask(
        &self,
        token: Option<&str>,
        method: &str,
        path: &str,
        body: &Value,
    ) -> Response<Body> {
        let mut request = axum::http::Request::builder()
            .method(method)
            .uri(path)
            .header("host", "localhost:3773")
            .header("content-type", "application/json");
        if let Some(token) = token {
            request = request.header("authorization", format!("Bearer {token}"));
        }
        let (parts, ()) = request.body(()).unwrap().into_parts();
        let request = Request::read(parts, IpAddr::from([127, 0, 0, 1]));
        let request = request.map_err(|refusal| refusal.status()).unwrap();
        let body = Body::from(body.to_string());
        let host = Some(Arc::clone(&self.host));
        match answer(&self.sign_in, host, &request, body).await {
            Ok(answer) => send(answer, false, None),
            Err(refusal) => *refusal,
        }
    }

    async fn status(&self, token: Option<&str>, method: &str, path: &str) -> u16 {
        let answer = self.ask(token, method, path, &json!({})).await;
        answer.status().as_u16()
    }

    fn plugins(&self) -> std::path::PathBuf {
        self.home.path().join("plugins")
    }
}

async fn text(answer: Response<Body>) -> String {
    let body = to_bytes(answer.into_body(), usize::MAX).await.unwrap();
    String::from_utf8(body.to_vec()).unwrap()
}

async fn value(answer: Response<Body>) -> Value {
    serde_json::from_str(&text(answer).await).unwrap()
}

#[tokio::test]
async fn every_path_asks_for_its_scope() {
    let site = Site::open().await;
    let none = site.token(&["access:read"]).await;
    let reads = site.token(&[READ]).await;
    let runs = site.token(&[TERMINAL]).await;
    let others = [
        ("GET", "/api/m3-plugins/sidecar/demo-plugin/health"),
        ("POST", "/api/m3-plugins/sidecar/demo-plugin/health"),
        ("GET", "/api/m3-plugins/other"),
        ("HEAD", "/api/m3-plugins"),
        ("GET", "/api/m3-plugins/static/../other"),
    ];
    for (method, path) in CONTROLLED.into_iter().chain(others) {
        let name = format!("{method} {path}");
        assert_eq!(site.status(None, method, path).await, 401, "{name}");
        let garbage = site.status(Some("garbage"), method, path).await;
        assert_eq!(garbage, 401, "{name}");
        assert_eq!(site.status(Some(&none), method, path).await, 403, "{name}");
        let (right, wrong) = if RUNS_CODE.contains(&path) {
            (&runs, &reads)
        } else {
            (&reads, &runs)
        };
        assert_eq!(site.status(Some(wrong), method, path).await, 403, "{name}");
        let taken = site.status(Some(right), method, path).await;
        assert!(![401, 403].contains(&taken), "{name}: {taken}");
    }
    // What a path becomes decides, not how it is written.
    for path in [
        "/api/m3-plugins/static/../install",
        "/api/m3-plugins/static/%2e%2e/install",
    ] {
        assert_eq!(site.status(None, "POST", path).await, 401, "{path}");
        assert_eq!(site.status(Some(&reads), "POST", path).await, 403, "{path}");
    }
}

#[tokio::test]
async fn serves_the_sdk_and_static_files_without_a_session() {
    let site = Site::open().await;
    let sdk = site
        .ask(None, "GET", "/api/m3-plugins/sdk.js", &json!({}))
        .await;
    assert_eq!(sdk.status(), 200);
    let kind = "application/javascript; charset=utf-8";
    assert_eq!(sdk.headers()["content-type"], kind);
    assert_eq!(text(sdk).await, SDK);
    let path = "/api/m3-plugins/static/demo-plugin/";
    assert_eq!(site.status(None, "GET", path).await, 404);
    make_plugin(&site.plugins(), "demo-plugin", &page());
    for path in [
        path,
        "/api/m3-plugins/static/demo-plugin",
        "/api/m3-plugins/static/demo%2Dplugin/index.html?m3_plugin_id=demo-plugin",
    ] {
        let asset = site.ask(None, "GET", path, &json!({})).await;
        assert_eq!(asset.status(), 200, "{path}");
        let policy = &asset.headers()["content-security-policy"];
        assert_eq!(policy, CONTENT_SECURITY_POLICY);
        assert_eq!(asset.headers()["cache-control"], "no-store");
        assert_eq!(text(asset).await, "<h1>demo</h1>");
    }
    assert_eq!(site.status(None, "POST", path).await, 404);
    let broken = "/api/m3-plugins/static/%zz/index.html";
    assert_eq!(site.status(None, "GET", broken).await, 500);
}

#[tokio::test]
async fn serves_no_file_outside_the_folder_of_a_plugin() {
    let site = Site::open().await;
    let folder = make_plugin(&site.plugins(), "demo-plugin", &page());
    let outside = site.home.path().join("outside");
    fs::create_dir(&outside).unwrap();
    let secret = outside.join("secret.txt");
    fs::write(&secret, "secret").unwrap();
    let is_linked = link(&outside, &folder.join("linked"));
    let absolute = secret.to_string_lossy().replace('\\', "/");
    let encoded = absolute.replace('/', "%2F").replace(':', "%3A");
    let mut paths = vec![
        "..%2F..%2Foutside%2Fsecret.txt".to_owned(),
        "%2e%2e%2f%2e%2e%2foutside%2fsecret.txt".to_owned(),
        "..%5C..%5Coutside%5Csecret.txt".to_owned(),
        "%252e%252e/%252e%252e/outside/secret.txt".to_owned(),
        "%2Fetc%2Fpasswd".to_owned(),
        "/etc/passwd".to_owned(),
        format!("%5C%5C%3F%5C{encoded}"),
        format!("/{absolute}"),
        encoded,
        absolute,
    ];
    if is_linked {
        paths.push("linked/secret.txt".to_owned());
    }
    for path in paths {
        let path = format!("/api/m3-plugins/static/demo-plugin/{path}");
        let answer = site.ask(None, "GET", &path, &json!({})).await;
        assert_eq!(answer.status(), 404, "{path}");
        assert!(!text(answer).await.contains("secret"), "{path}");
    }
    // These name another route once they are read, and that one asks who is there.
    for path in [
        "../../outside/secret.txt",
        "%2e%2e/%2E%2E/outside/secret.txt",
    ] {
        let path = format!("/api/m3-plugins/static/demo-plugin/{path}");
        assert_eq!(site.status(None, "GET", &path).await, 401, "{path}");
    }
}

#[tokio::test]
async fn manages_plugins() {
    let site = Site::open().await;
    let token = site.token(&[READ, TERMINAL]).await;
    let post = async |name: &str, body: Value| {
        let path = format!("/api/m3-plugins/{name}");
        let answer = site.ask(Some(&token), "POST", &path, &body).await;
        (answer.status().as_u16(), value(answer).await)
    };
    let error = |message: &str| json!({ "ok": false, "error": message });
    for (name, body, refusal) in [
        ("install", json!({}), "Missing required field \"source\"."),
        ("install", json!([]), "Missing required field \"source\"."),
        (
            "uninstall",
            json!({ "pluginId": " " }),
            "Missing required field \"pluginId\".",
        ),
        (
            "toggle",
            json!({ "pluginId": "demo-plugin", "enabled": 1 }),
            "Fields \"pluginId\" and boolean \"enabled\" are required.",
        ),
        ("event", json!({}), "Missing required field \"event\"."),
    ] {
        assert_eq!(post(name, body).await, (400, error(refusal)), "{name}");
    }

    let source = make_plugin(site.home.path(), "demo-plugin", &page());
    let (status, installed) = post("install", json!({ "source": source })).await;
    assert_eq!((status, &installed["ok"]), (200, &json!(true)));
    assert_eq!(installed["plugin"]["manifest"]["id"], "demo-plugin");
    let listed = site.ask(Some(&token), "GET", PREFIX, &json!({})).await;
    assert_eq!(listed.headers()["cache-control"], "no-store");
    let listed = value(listed).await;
    assert_eq!(listed["plugins"], json!([installed["plugin"]]));

    let toggled = json!({ "pluginId": "demo-plugin", "enabled": false });
    let (status, toggled) = post("toggle", toggled).await;
    assert_eq!(
        (status, &toggled["plugin"]["status"]),
        (200, &json!("disabled"))
    );
    let missing = json!({ "pluginId": "missing", "enabled": false });
    let refusal = error("Plugin \"missing\" not found.");
    assert_eq!(post("toggle", missing).await, (404, refusal));
    let (_, reloaded) = post("reload", json!({})).await;
    assert_eq!(reloaded["ok"], true);
    assert_eq!(reloaded["plugins"].as_array().map(Vec::len), Some(1));
    let sent = json!({ "event": "thread:updated", "payload": [1] });
    let (_, sent) = post("event", sent).await;
    assert_eq!(sent["message"]["event"], "thread:updated");
    assert_eq!(sent["message"]["payload"], json!({}));
    let removed = post("uninstall", json!({ "pluginId": "demo-plugin" })).await;
    let gone = json!({ "ok": true, "removed": true, "pluginId": "demo-plugin" });
    assert_eq!(removed, (200, gone));
}

#[tokio::test]
async fn sandboxes_what_the_program_of_a_plugin_answers() {
    let site = Site::open().await;
    make_plugin(&site.plugins(), "demo", &program("serves"));
    let token = site.token(&[READ]).await;
    let ask = async |path: &str| {
        let path = format!("/api/m3-plugins/sidecar/{path}");
        let answer = site.ask(Some(&token), "GET", &path, &json!({})).await;
        let policy = &answer.headers()["content-security-policy"];
        assert_eq!(policy, CONTENT_SECURITY_POLICY);
        (answer.status().as_u16(), value(answer).await)
    };
    let (status, said) = ask("demo/a%20b/c?d=1").await;
    assert_eq!(status, 200);
    assert_eq!(
        said,
        json!({ "ok": true, "pluginId": "demo", "url": "/a%20b/c?d=1" })
    );
    let error = |message: &str| json!({ "ok": false, "error": message });
    let refusal = error("Sidecar for plugin \"missing\" is not running.");
    assert_eq!(ask("missing/").await, (503, refusal));
    let refusal = error("Sidecar proxy error: fetch failed");
    assert_eq!(ask("demo/broken").await, (502, refusal));
    site.host.programs.close().await;
}
