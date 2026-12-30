//! What a client can ask of a server without Node (#1454): every method of its socket and every
//! HTTP route has an answer here, or stands in a list below with the reason why not.

use std::collections::{BTreeMap, BTreeSet};
use std::process::Command;

use axum::http::Method;
use ortres_protocol::Session;
use pretty_assertions::assert_eq;
use regex::Regex;

use super::tests::options;
use super::*;
use crate::auth::environment_auth::http_routes;
use crate::http_without_node::Route;
use crate::marketplace::catalog::product_template_instructions::MARKETPLACE_CATALOG;
use crate::peer::rpc::SessionClient;
use crate::proxy::AppState;
use crate::rpc_scopes::RPC_REQUIRED_SCOPES;
use crate::server_settings::SettingsClient;
use crate::socket::direct::{client_router, is_answered};

/// Methods that no handler takes. One that gets an answer must leave this list.
const UNANSWERED_METHODS: &[(&str, &str)] = &[];

const NO_SPEECH: &str = "speech runs in Node's native addon, and its cloud keys are kept with it";
/// Routes that `without_node/web_app.rs` refuses. A `*` stands for the rest of a path.
const UNANSWERED_ROUTES: &[(&str, &str)] = &[
    ("/api/voice/*", NO_SPEECH),
    ("/ws/voice", NO_SPEECH),
    (
        "/api/m3-plugins*",
        "the plugin host runs plugins written for Node",
    ),
];

/// Every `HttpRouter` route, by the file of `apps/server/src` that adds it. The routes of
/// `HttpApi` are read from the contract.
const ROUTER_ROUTES: &[(&str, &[(&str, &str)])] = &[
    // On a listener of its own, for the sign-in of the `t3` command.
    ("cloud/CliTokenManager.ts", &[("GET", "/callback")]),
    ("device/DeviceHubProxy.ts", &[("GET", "/api/device-hub/x")]),
    (
        "guest/http.ts",
        &[
            ("POST", "/api/guest/redeem"),
            ("POST", "/api/guest/messages"),
            ("GET", "/api/guest/stream"),
            ("GET", "/api/guest/session"),
            ("GET", "/api/guest/render"),
            ("GET", "/api/guest/item"),
            ("GET", "/api/guest/history"),
            ("GET", "/api/guest/command-output"),
            ("GET", "/api/guest/attachment"),
            ("GET", "/api/guest/media"),
        ],
    ),
    (
        "http.ts",
        &[
            ("GET", "/.well-known/t3/desktop-readiness"),
            ("GET", "/api/assets/x"),
            ("POST", "/api/attachments/upload/x"),
            ("GET", "/"),
        ],
    ),
    ("inference/InferenceGateway.ts", &[("POST", "/inference/x")]),
    (
        "m3PluginRoute.ts",
        &[("GET", "/api/m3-plugins"), ("GET", "/api/m3-plugins/x")],
    ),
    (
        "peer/linkThreadHttp.ts",
        &[
            ("GET", "/api/links/thread/stream"),
            ("GET", "/api/links/thread/history"),
            ("GET", "/api/links/thread/item"),
        ],
    ),
    (
        "preview/PreviewTunnel.ts",
        &[("GET", "/api/preview/tunnel")],
    ),
    (
        "preview/ServerBrowserStream.ts",
        &[
            ("GET", "/api/preview-stream/x"),
            ("POST", "/api/preview-stream/upload"),
        ],
    ),
    ("speech/stream.ts", &[("GET", "/ws/voice")]),
    ("ws.ts", &[("GET", "/ws")]),
];

/// What `proxy.rs` serves before it asks [`Route::of`], and the webhooks, which wait in Node's place.
fn is_served_elsewhere(path: &str) -> bool {
    http_routes::covers(path)
        || matches!(path, "/" | "/ws" | "/callback")
        || path.starts_with("/api/assets/")
        || path.starts_with("/api/links/thread/")
        || path.starts_with("/api/hooks/")
        || path.starts_with("/inference/")
}

fn is_unanswered(path: &str) -> bool {
    let is_of = |listed: &str| match listed.strip_suffix('*') {
        Some(prefix) => path.starts_with(prefix),
        None => path == listed,
    };
    UNANSWERED_ROUTES.iter().any(|(listed, _)| is_of(listed))
}

fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

fn contract(file: &str) -> String {
    let path = repository().join("packages/contracts/src").join(file);
    std::fs::read_to_string(path).unwrap()
}

/// `(method, path)` of every endpoint of `EnvironmentHttpApi`, with `x` for a parameter.
fn contract_routes() -> Vec<(String, String)> {
    let source = contract("environmentHttp.ts");
    let webhook = Regex::new(r#"const WEBHOOK_PATH = ("[^"]+")"#).unwrap();
    let webhook = webhook.captures(&source).unwrap().extract::<1>().1[0].to_owned();
    let source = source.replace(", WEBHOOK_PATH,", &format!(", {webhook},"));
    let endpoint =
        Regex::new(r#"HttpApiEndpoint\.(get|post|put|patch|delete)\(\s*"\w+",\s*"([^"]+)""#)
            .unwrap();
    let parameter = Regex::new(":[A-Za-z]+").unwrap();
    let routes: Vec<_> = endpoint
        .captures_iter(&source)
        .map(|found| {
            let (_, [method, path]) = found.extract();
            let path = parameter.replace_all(path, "x").into_owned();
            (method.to_uppercase(), path)
        })
        .collect();
    let all = Regex::new(r"HttpApiEndpoint\.\w+\(").unwrap();
    assert_eq!(routes.len(), all.find_iter(&source).count());
    routes
}

fn router_routes() -> Vec<(String, String)> {
    let routes = ROUTER_ROUTES.iter().flat_map(|(_, routes)| routes.iter());
    routes
        .map(|(method, path)| ((*method).to_owned(), (*path).to_owned()))
        .collect()
}

fn count_routes(folder: &Path, root: &Path, counts: &mut BTreeMap<String, usize>) {
    let adds = Regex::new(r"\b(?:HttpRouter|router)\.add\(").unwrap();
    for entry in std::fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        let name = path.strip_prefix(root).unwrap().to_string_lossy();
        let name = name.replace('\\', "/");
        if path.is_dir() {
            count_routes(&path, root, counts);
        } else if name.ends_with(".ts")
            && !name.ends_with(".test.ts")
            && !name.ends_with("Testkit.ts")
        {
            let count = adds
                .find_iter(&std::fs::read_to_string(&path).unwrap())
                .count();
            if count > 0 {
                counts.insert(name, count);
            }
        }
    }
}

#[test]
fn every_route_of_node_is_in_the_list() {
    let root = repository().join("apps/server/src");
    let mut counts = BTreeMap::new();
    count_routes(&root, &root, &mut counts);
    let listed: BTreeMap<String, usize> = ROUTER_ROUTES
        .iter()
        .map(|(file, routes)| ((*file).to_owned(), routes.len()))
        .collect();
    assert_eq!(counts, listed);
}

#[test]
fn every_route_is_answered_or_has_a_reason() {
    for (method, path) in contract_routes().into_iter().chain(router_routes()) {
        let asked = Method::from_bytes(method.as_bytes()).unwrap();
        let is_answered = is_served_elsewhere(&path) || Route::of(&asked, &path).is_some();
        assert_eq!(is_answered, !is_unanswered(&path), "{method} {path}");
    }
}

#[test]
fn every_method_of_the_contract_has_a_scope_here() {
    let known: BTreeSet<&str> = RPC_REQUIRED_SCOPES.iter().map(|(tag, _)| *tag).collect();
    let tag = Regex::new(r#":\s*"([^"]+)""#).unwrap();
    let mut found = BTreeSet::new();
    let (rpc, orchestration) = (contract("rpc.ts"), contract("orchestrationV2.ts"));
    for (source, name) in [
        (&rpc, "WS_METHODS"),
        (&orchestration, "ORCHESTRATION_V2_WS_METHODS"),
    ] {
        let start = source.find(&format!("export const {name} = {{")).unwrap();
        let end = source[start..].find("} as const").unwrap();
        let tags = tag.captures_iter(&source[start..start + end]);
        found.extend(tags.map(|found| found.extract::<1>().1[0]));
    }
    assert_eq!(found, known);
}

/// The services of a server belong to its process, so this server has one of its own: the test
/// runs itself again with this set.
const CHILD: &str = "ORTRESD_TEST_CLIENT_SURFACE";
const NAME: &str = "without_node::client_surface_tests::answers_what_a_client_asks";
const LIMIT: Duration = Duration::from_secs(60);

#[test]
fn answers_what_a_client_asks() {
    if std::env::var_os(CHILD).is_some() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(Box::pin(ask_everything()));
        // Without waiting for the services, which never end.
        return runtime.shutdown_background();
    }
    // Its home is empty too, so that nothing of this machine's user is read.
    let home = tempfile::tempdir().unwrap();
    let mut child = Command::new(std::env::current_exe().unwrap());
    child.args([NAME, "--exact", "--nocapture"]).env(CHILD, "1");
    child
        .env("HOME", home.path())
        .env("USERPROFILE", home.path());
    let output = child.output().unwrap();
    let said = String::from_utf8_lossy(&output.stdout);
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{said}\n{error}");
    assert!(said.contains("1 passed"), "{NAME} is not the name: {said}");
}

fn session(state: &AppState) -> Session {
    let mut scopes: Vec<String> = RPC_REQUIRED_SCOPES
        .iter()
        .map(|(_, scope)| (*scope).to_owned())
        .collect();
    scopes.sort();
    scopes.dedup();
    let client = SessionClient {
        scopes: Arc::new(scopes),
        id: Some("session".to_owned()),
    };
    let router = client_router(state, &client, SettingsClient::from_query(""));
    Session::new(Arc::new(router), Vec::new())
}

async fn ask(state: &AppState, tag: &str, payload: Value) -> Value {
    let mut session = session(state);
    let request = json!({
        "_tag": "Request", "id": "1", "tag": tag, "payload": payload, "headers": [],
    });
    assert!(is_answered(&request, &session), "{tag} is refused");
    assert_eq!(session.handle_value(&request).len(), 0, "{tag}");
    let answer = tokio::time::timeout(LIMIT, session.next()).await;
    let exit = answer.expect(tag).encode()["exit"].take();
    assert!(!exit.to_string().contains("OrtresdDefer"), "{tag}: {exit}");
    exit
}

async fn ask_everything() {
    let home = tempfile::tempdir().unwrap();
    let web = home.path().join("web");
    std::fs::create_dir(&web).unwrap();
    std::fs::write(web.join("index.html"), "the page").unwrap();
    let options = options(home.path(), Some(web));
    let mut held = None;
    let listen = prepare_home(&options, &mut held, &mut None).await.unwrap();
    ortres_fs::collation::sort_alone(&listen.collation_locale);
    let mut prepared = crate::prepare().await.unwrap();
    let (_registered, registration) = watch::channel(None);
    let agents_of_registry = (
        Arc::new(Catalog::new(&options.base_dir).unwrap()),
        make_coordinator(),
    );
    let _settings = own_settings(
        &options,
        &prepared,
        registration,
        agents_of_registry,
        &Arc::default(),
    )
    .await
    .unwrap();
    let web = options.static_dir.clone();
    stand_in_nodes_place(&listen, web, &mut prepared)
        .await
        .unwrap();
    let state = crate::make_state(&listen, &prepared).await.unwrap();

    let session = session(&state);
    let unanswered: Vec<&str> = RPC_REQUIRED_SCOPES
        .iter()
        .map(|(tag, _)| *tag)
        .filter(|tag| !session.handles(tag))
        .collect();
    let listed: Vec<&str> = UNANSWERED_METHODS.iter().map(|(tag, _)| *tag).collect();
    assert_eq!(unanswered, listed);

    let secret = json!({ "provider": "vault", "reference": "a/b" });
    let generator = json!({ "kind": "openaiCompatible", "baseUrl": "http://127.0.0.1:1/v1",
        "apiKey": secret });
    for (tag, payload) in [
        ("device.easAccount", json!({ "accessToken": secret })),
        ("device.simlockIdentity", json!({ "agentToken": secret })),
        (
            "server.listTextGeneratorModels",
            json!({ "id": "draft", "config": generator }),
        ),
    ] {
        let asks = |payload: &Value| json!({ "_tag": "Request", "id": "1", "tag": tag, "payload": payload });
        assert!(is_answered(&asks(&payload), &session), "{tag}");
        assert!(
            !is_answered(&asks(&json!({ "a": secret })), &session),
            "{tag}"
        );
    }

    let opened = crate::open_listeners(&listen, &mut prepared, Arc::clone(&state));
    let port = opened.await.unwrap()[0].port();
    let url = |path: &str| format!("http://127.0.0.1:{port}{path}");
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    for (method, path) in contract_routes().into_iter().chain(router_routes()) {
        // Nobody can sign in yet, so these still go to Node's place.
        if is_served_elsewhere(&path) {
            continue;
        }
        let method = reqwest::Method::from_bytes(method.as_bytes()).unwrap();
        let answer = client.request(method, url(&path)).send().await.unwrap();
        let is_refused = answer.text().await.unwrap() == "This server runs without this route.";
        // Only `/api`, `/oauth` and the like are refused; `/ws/voice` is one of them.
        assert_eq!(is_refused, is_unanswered(&path), "{path}");
    }
    let descriptor = client.get(url("/.well-known/t3/environment")).send();
    let descriptor = descriptor.await.unwrap();
    assert_eq!(descriptor.status(), 200);
    assert_eq!(descriptor.headers()["access-control-allow-origin"], "*");
    let descriptor: Value = descriptor.json().await.unwrap();
    assert!(descriptor["environmentId"].is_string(), "{descriptor}");

    let work = options.cwd.to_string_lossy().into_owned();
    std::fs::write(options.cwd.join("a.txt"), "text").unwrap();
    for (tag, payload) in [
        ("server.probe", json!({})),
        ("server.getSettings", json!({})),
        (
            "server.getThreadInferenceRequest",
            json!({ "threadId": "thread" }),
        ),
        ("filesystem.getMetadata", json!({ "paths": [work] })),
        ("projects.listEntries", json!({ "cwd": work })),
        (
            "projects.readFile",
            json!({ "cwd": work, "relativePath": "a.txt" }),
        ),
        ("vcs.listRefs", json!({ "cwd": work })),
    ] {
        ask(&state, tag, payload).await;
    }
    let listed = ask(&state, "marketplace.list", json!({})).await;
    let items = listed["value"]["items"].as_array().map(Vec::len);
    assert_eq!(items, Some(MARKETPLACE_CATALOG.len()), "{listed}");
    // One that this build does not know is dropped, as in Node.
    let unknown = json!({ "patch": { "aSettingOfANewerBuild": true }, "x": 1 });
    let updated = ask(&state, "server.updateSettings", unknown).await;
    assert_eq!(updated["_tag"], "Success", "{updated}");
    let stop = ask(
        &state,
        "server.getThreadInferenceStop",
        json!({ "threadId": "thread" }),
    );
    let nothing = json!({ "_tag": "Success", "value": { "stop": null } });
    assert_eq!(stop.await, nothing);

    let file = json!({ "type": "file", "name": "a.txt", "mimeType": "text/plain", "sizeBytes": 4 });
    let link = ask(&state, "attachments.createUploadUrl", file).await;
    let link = link["value"]["relativeUrl"].as_str().unwrap();
    let upload = |body: &'static str| client.post(url(link)).body(body).send();
    assert_eq!(upload("longer").await.unwrap().status(), 400);
    assert_eq!(upload("text").await.unwrap().status(), 204);
    let forged = client.post(url("/api/attachments/upload/a.b")).send();
    assert_eq!(forged.await.unwrap().status(), 404);
}
