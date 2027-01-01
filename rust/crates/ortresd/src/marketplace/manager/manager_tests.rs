#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, VecDeque};
use std::sync::Mutex as SyncMutex;

use pretty_assertions::assert_eq;
use regex::Regex;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::OnceCell;

use super::connection_test::{
    HttpReply, StdioSpawnCommand, converse, mcp_request_headers, run_stdio_handshake,
    stdio_spawn_command,
};
use super::*;
use crate::agent_profiles::agent_profile_service;
use crate::shared_file_turn::tests::FakeNode;

const TOKEN: &str = "GITHUB_PERSONAL_ACCESS_TOKEN";

fn golden(file: &str) -> String {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/golden/marketplace");
    std::fs::read_to_string(folder.join(file)).unwrap()
}

fn catalog() -> Vec<Value> {
    serde_json::from_str(&golden("catalog.json")).unwrap()
}

/// Answers `fetch` with the replies given to it, and keeps the requests.
#[derive(Default)]
struct Server {
    replies: SyncMutex<VecDeque<HttpReply>>,
    requests: SyncMutex<Vec<Value>>,
}

impl Server {
    fn reply(&self, status: u16, content_type: &str, body: &str) {
        self.replies.lock().unwrap().push_back(HttpReply {
            status,
            content_type: content_type.to_owned(),
            body: Some(body.to_owned()),
        });
    }

    fn requests(&self) -> Vec<Value> {
        std::mem::take(&mut *self.requests.lock().unwrap())
    }
}

struct Setup {
    base: PathBuf,
    marketplace: Arc<MarketplaceManager>,
    secrets: ServerSecretStore,
    server: Arc<Server>,
    _home: tempfile::TempDir,
}

impl Setup {
    fn with_catalog(catalog: Vec<Value>) -> Self {
        Self::beside(None, catalog)
    }

    fn beside(node: Option<Arc<NodeCalls>>, catalog: Vec<Value>) -> Self {
        let home = tempfile::tempdir().unwrap();
        let base = home.path().to_path_buf();
        let library_dir = base.join("library").to_string_lossy().into_owned();
        let secrets_directory = base.join("userdata").join("secrets");
        let profiles = base.join("userdata").join("agent-profiles");
        let service = Arc::new(OnceCell::new());
        let server = Arc::new(Server::default());
        let answering = Arc::clone(&server);
        let marketplace = layer(MarketplaceServices {
            marketplace: Arc::new(Marketplace {
                library_dir,
                catalog: Some(catalog.into()),
            }),
            home_directory: base.to_string_lossy().into_owned(),
            secrets_directory: secrets_directory.clone(),
            agent_profiles: Arc::new(move || {
                let (service, profiles) = (Arc::clone(&service), profiles.clone());
                Box::pin(async move {
                    let directory = profiles.to_string_lossy().into_owned();
                    let service = service
                        .get_or_try_init(|| agent_profile_service::layer(directory, None))
                        .await?;
                    Ok(Arc::clone(&service.0))
                })
            }),
            fetch_stats: Arc::new(|| Box::pin(async { None })),
            fetch: Arc::new(move |request| {
                let headers: BTreeMap<_, _> = request.headers.into_iter().collect();
                answering.requests.lock().unwrap().push(json!({
                    "method": request.method,
                    "url": request.url,
                    "headers": headers,
                    "body": request.body,
                }));
                let reply = answering.replies.lock().unwrap().pop_front();
                Box::pin(async move { reply })
            }),
            node,
        });
        Self {
            base,
            marketplace,
            secrets: ServerSecretStore::open(&secrets_directory).unwrap(),
            server,
            _home: home,
        }
    }

    fn new() -> Self {
        Self::with_catalog(catalog())
    }

    fn library(&self, path: &str) -> PathBuf {
        self.base.join("library").join(path)
    }

    fn read(&self, path: &str) -> String {
        std::fs::read_to_string(self.library(path)).unwrap()
    }

    fn write(&self, path: &str, contents: &str) {
        let path = self.library(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }

    fn servers(&self) -> Value {
        let config: Value = serde_json::from_str(&self.read("mcp.json")).unwrap();
        config["mcpServers"].clone()
    }

    async fn install(&self, item_id: &str, credentials: &[(&str, &str)]) -> Outcome<Value> {
        let assignment = scoped("global", &[], &[]);
        (self.marketplace)
            .install(item_id, assignment, &given(credentials))
            .await
    }

    async fn configure(&self, item_id: &str, credentials: &[(&str, &str)]) -> Outcome<Value> {
        (self.marketplace)
            .configure(item_id, &given(credentials))
            .await
    }

    async fn installation(&self, item_id: &str) -> Value {
        installation(&self.marketplace.list().await.unwrap(), item_id)
    }

    fn secret(&self, key: &str) -> Option<Value> {
        let secret = self.secrets.get(key).unwrap()?;
        Some(serde_json::from_slice(&secret).unwrap())
    }

    fn set_secret(&self, key: &str, value: &Value) {
        (self.secrets.set(key, value.to_string().as_bytes())).unwrap();
    }
}

fn given(credentials: &[(&str, &str)]) -> Credentials {
    (credentials.iter())
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect()
}

fn scoped(scope: &str, projects: &[&str], agents: &[&str]) -> Assignment {
    let owned = |ids: &[&str]| ids.iter().map(|id| (*id).to_owned()).collect();
    Assignment {
        scope: scope.to_owned(),
        project_ids: owned(projects),
        agent_ids: owned(agents),
    }
}

fn installation(snapshot: &Value, item_id: &str) -> Value {
    let items = snapshot["items"].as_array().unwrap();
    let item = items.iter().find(|item| item["id"] == item_id);
    item.unwrap()["installation"].clone()
}

fn detail<T: std::fmt::Debug>(outcome: Outcome<T>) -> String {
    match outcome.unwrap_err() {
        MarketplaceFailure::Error { detail } => detail,
        MarketplaceFailure::HandBack(reason) => panic!("handed back: {reason:?}"),
    }
}

fn assert_missing(outcome: Outcome<Value>) {
    let detail = detail(outcome);
    assert!(detail.contains("Missing required credential"), "{detail:?}");
}

/// The recording's `<base>` and `<time>`.
fn masked(text: &str, base: &Path) -> String {
    let base = serde_json::to_string(&base.to_string_lossy()).unwrap();
    let text = text.replace(base.trim_matches('"'), "<base>");
    let text = text.replace("<base>\\\\", "<base>/");
    let time = Regex::new(r"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}Z").unwrap();
    time.replace_all(&text, "<time>").into_owned()
}

fn read_files(base: &Path, folder: &Path, found: &mut BTreeMap<String, String>) {
    for entry in std::fs::read_dir(folder).into_iter().flatten() {
        let entry = entry.unwrap();
        let path = entry.path();
        let relative = path.strip_prefix(base).unwrap();
        let name = relative.to_string_lossy().replace('\\', "/");
        let kind = entry.file_type().unwrap();
        if kind.is_symlink() {
            found.insert(name, "<link>".to_owned());
        } else if kind.is_dir() {
            read_files(base, &path, found);
        } else if name.ends_with(".json") {
            let contents = std::fs::read_to_string(path).unwrap();
            found.insert(name, masked(&contents, base));
        } else {
            found.insert(name, "<file>".to_owned());
        }
    }
}

fn files(setup: &Setup) -> BTreeMap<String, String> {
    let mut found = BTreeMap::new();
    for folder in ["library", ".agents"] {
        read_files(&setup.base, &setup.base.join(folder), &mut found);
    }
    let secrets = setup.base.join("userdata").join("secrets");
    for entry in std::fs::read_dir(secrets).into_iter().flatten() {
        let entry = entry.unwrap();
        let name = entry.file_name().into_string().unwrap();
        if name.starts_with("marketplace-") {
            let contents = std::fs::read_to_string(entry.path()).unwrap();
            found.insert(format!("secrets/{name}"), contents);
        }
    }
    found
}

/// A recorded snapshot holds the installed items, without what the catalog says of them.
fn recorded(mut answer: Value, catalog: &[Value]) -> Value {
    let Some(items) = answer.get_mut("items") else {
        return answer;
    };
    let mut installed = Vec::new();
    for (item, known) in items.as_array().unwrap().iter().zip(catalog) {
        let mut bare = item.clone();
        bare["installation"] = Value::Null;
        assert_eq!(&bare, known);
        if !item["installation"].is_null() {
            installed.push(json!({ "id": item["id"], "installation": item["installation"] }));
        }
    }
    assert_eq!(items.as_array().unwrap().len(), catalog.len());
    *items = installed.into();
    answer
}

#[tokio::test]
async fn answers_and_writes_like_node_in_the_recorded_sequence() {
    let setup = Setup::new();
    let catalog = catalog();
    let cases: Vec<Value> = serde_json::from_str(&golden("cases.json")).unwrap();
    let node = golden("node.ndjson");
    let node: Vec<Value> = (node.lines())
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!((cases.len(), node.len()), (104, 104));
    let mut before = BTreeMap::new();
    for (case, node) in cases.iter().zip(node) {
        let name = case["name"].as_str().unwrap();
        for (file, contents) in case["files"].as_object().into_iter().flatten() {
            let path = setup.base.join(file);
            if path.is_dir() {
                std::fs::remove_dir_all(&path).unwrap();
            } else if path.exists() {
                std::fs::remove_file(&path).unwrap();
            }
            if let Some(contents) = contents.as_str() {
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, contents).unwrap();
            }
        }
        for reply in case["http"].as_array().into_iter().flatten() {
            let status = u16::try_from(reply["status"].as_u64().unwrap()).unwrap();
            let content_type = reply["contentType"].as_str().unwrap_or("application/json");
            let body = reply["body"].as_str().unwrap();
            setup.server.reply(status, content_type, body);
        }
        let (method, payload) = (case["method"].as_str().unwrap(), &case["payload"]);
        assert!(rpc::is_valid_input(method, payload), "{name}");
        let answer = if method == rpc::MARKETPLACE_SUBSCRIBE {
            let first = setup.marketplace.stream_changes().next().await.unwrap();
            let first = recorded(first.unwrap(), &catalog);
            json!({ "ok": { "chunks": [first] } })
        } else {
            match rpc::answer(method, &setup.marketplace, payload).await {
                Ok(answer) => json!({ "ok": recorded(answer, &catalog) }),
                Err(Failure::Fail(error)) => json!({ "err": error }),
                Err(failure) => panic!("{name}: {failure:?}"),
            }
        };
        let answer: Value =
            serde_json::from_str(&masked(&answer.to_string(), &setup.base)).unwrap();
        assert_eq!(answer, node["exit"], "{name}");
        let requests = node.get("requests").cloned().unwrap_or_else(|| json!([]));
        assert_eq!(Value::from(setup.server.requests()), requests, "{name}");

        let now = files(&setup);
        let mut changed = BTreeMap::new();
        for (file, contents) in &now {
            if before.get(file) != Some(contents) {
                changed.insert(file.clone(), Some(contents.clone()));
            }
        }
        for file in before
            .keys()
            .filter(|file: &&String| !now.contains_key(*file))
        {
            changed.insert(file.clone(), None);
        }
        before = now;
        let expected: BTreeMap<String, Option<String>> =
            serde_json::from_value(node["files"].clone()).unwrap();
        assert_eq!(changed, expected, "{name}");
    }
}

// MarketplaceManager.test.ts 71
#[test]
fn runs_npx_through_cmd_exe_on_windows_and_directly_elsewhere() {
    let args = |args: &[&str]| args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>();
    let server = args(&["-y", "@modelcontextprotocol/server-memory", "a b"]);
    let windows = stdio_spawn_command(true, "npx", &server).unwrap();
    assert!(windows.file.ends_with("cmd.exe"));
    let line = r#""npx.cmd -y @modelcontextprotocol/server-memory "a b"""#;
    assert_eq!(windows.args, args(&["/d", "/s", "/c", line]));
    assert!(windows.verbatim);
    assert!(stdio_spawn_command(true, "npx", &args(&["x&calc"])).is_err());
    assert_eq!(
        stdio_spawn_command(false, "npx", &args(&["-y", "pkg"])),
        Ok(StdioSpawnCommand {
            file: "npx".to_owned(),
            args: args(&["-y", "pkg"]),
            verbatim: false,
        })
    );
}

// MarketplaceManager.test.ts 107, which empties PATH; here the item's command does not exist.
#[tokio::test]
async fn marks_the_server_as_failing_when_its_test_cannot_start_it() {
    let mut catalog = catalog();
    let memory = catalog.iter_mut().find(|item| item["id"] == "mcp:memory");
    memory.unwrap()["mcp"]["command"] = json!("ortres-no-such-command");
    let setup = Setup::with_catalog(catalog);
    setup.install("mcp:memory", &[]).await.unwrap();

    let result = setup.marketplace.test("mcp:memory").await.unwrap();

    assert_eq!(result["health"], "error");
    assert_eq!(
        result["message"],
        "The MCP server command could not be started."
    );
    assert_eq!(setup.installation("mcp:memory").await["health"], "error");
}

#[tokio::test]
async fn says_with_which_code_a_server_ended() {
    let (command, args) = if cfg!(windows) {
        ("cmd.exe", ["/c", "exit 3"])
    } else {
        ("/bin/sh", ["-c", "exit 3"])
    };
    let args = args.map(str::to_owned);
    assert_eq!(
        run_stdio_handshake(command, &args, Vec::new()).await,
        Err("The MCP server exited before responding (code 3).".to_owned())
    );
}

/// Talks to a server that answers each request line it reads with the next of `answers`.
async fn handshake(answers: &[&str]) -> (Result<Vec<Value>, String>, Vec<Value>) {
    let (stdin, server_in) = tokio::io::duplex(4096);
    let (mut server_out, stdout) = tokio::io::duplex(4096);
    let server = async {
        let mut lines = BufReader::new(server_in).lines();
        let mut heard = Vec::new();
        let mut answers = answers.iter();
        while let Ok(Some(line)) = lines.next_line().await {
            let message: Value = serde_json::from_str(&line).unwrap();
            if message.get("id").is_some()
                && let Some(answer) = answers.next()
            {
                let _ = server_out.write_all(answer.as_bytes()).await;
            }
            heard.push(message);
        }
        heard
    };
    tokio::join!(converse(stdin, stdout, std::future::pending()), server)
}

#[tokio::test]
async fn lists_the_tools_of_a_stdio_server() {
    let (tools, heard) = handshake(&[
        "starting\n\n{\"jsonrpc\":\"2.0\",\"method\":\"log\"}\n{\"id\":1,\"result\":{}}\r\n",
        "{\"id\":2,\"result\":{\"tools\":[{\"name\":\" a \",\"description\":\"A\"},{\"name\":\"\"},{\"name\":\"b\"},null]}}\n",
    ])
    .await;
    assert_eq!(
        tools.unwrap(),
        [
            json!({ "name": "a", "description": "A" }),
            json!({ "name": "b", "description": null }),
        ]
    );
    assert_eq!(
        heard,
        [
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2024-11-05",
                    "capabilities": {},
                    "clientInfo": { "name": "ortres-marketplace", "version": "1.0.0" },
                },
            }),
            json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
            json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} }),
        ]
    );
}

#[tokio::test]
async fn reports_what_a_stdio_server_refuses() {
    let (tools, _) = handshake(&["{\"id\":1,\"error\":{}}\n"]).await;
    let refused = "The MCP server rejected the initialize handshake.";
    assert_eq!(tools, Err(refused.to_owned()));
    let (tools, _) = handshake(&["{\"id\":1}\n", "{\"id\":2,\"error\":null}\n"]).await;
    let refused = "The MCP server did not expose a tool list.";
    assert_eq!(tools, Err(refused.to_owned()));
}

// MarketplaceManager.test.ts 127
#[tokio::test]
async fn installs_the_first_mcp_server_into_an_empty_library() {
    let setup = Setup::new();
    setup.install("mcp:memory", &[]).await.unwrap();
    let servers = setup.servers();
    assert_eq!(servers.as_object().unwrap().len(), 1);
    assert_eq!(servers["memory"]["disabled"], false);
}

// MarketplaceManager.test.ts 146
#[tokio::test]
async fn keeps_every_server_when_mcp_installs_run_concurrently() {
    let setup = Setup::new();
    let items = ["mcp:memory", "mcp:sequential-thinking", "mcp:everything"];
    let installs = items.map(|item| setup.install(item, &[]));
    for installed in futures::future::join_all(installs).await {
        installed.unwrap();
    }
    let servers = setup.servers();
    let mut names: Vec<_> = servers.as_object().unwrap().keys().collect();
    names.sort();
    assert_eq!(names, ["everything", "memory", "sequential-thinking"]);
    for item in items {
        assert!(setup.installation(item).await.is_object(), "{item}");
    }
}

// MarketplaceManager.test.ts 176: Node words this error, so the request is handed back.
#[tokio::test]
async fn refuses_to_overwrite_a_state_file_it_cannot_parse() {
    let setup = Setup::new();
    let corrupt = "{ not valid json";
    setup.write("marketplace-state.json", corrupt);
    assert_eq!(
        setup.install("mcp:memory", &[]).await,
        Err(MarketplaceFailure::HandBack(HandBack::Io))
    );
    assert_eq!(setup.read("marketplace-state.json"), corrupt);
    assert!(!setup.library("mcp.json").exists());
}

// MarketplaceManager.test.ts 195: Node words this error, so the request is handed back.
#[tokio::test]
async fn refuses_to_overwrite_an_mcp_json_it_cannot_parse() {
    let setup = Setup::new();
    let corrupt = r#"{"mcpServers": {"mine": {"command": "my-server"}},}"#;
    setup.write("mcp.json", corrupt);
    assert_eq!(
        setup.install("mcp:memory", &[]).await,
        Err(MarketplaceFailure::HandBack(HandBack::Io))
    );
    assert_eq!(setup.read("mcp.json"), corrupt);
}

#[tokio::test]
async fn leaves_files_javascript_would_rewrite_differently_to_node() {
    let setup = Setup::new();
    for config in [
        r#"{"mcpServers":{"mine":{"args":[1.0]}}}"#,
        r#"{"mcpServers":{"b":{},"7":{}}}"#,
        r#"{"mcpServers":{},"9007199254740993":1}"#,
    ] {
        setup.write("mcp.json", config);
        assert_eq!(
            setup.install("mcp:memory", &[]).await,
            Err(MarketplaceFailure::HandBack(HandBack::Unsupported)),
            "{config}"
        );
        assert_eq!(setup.read("mcp.json"), config);
    }
}

// MarketplaceManager.test.ts 214
#[tokio::test]
async fn uninstalls_an_mcp_server_when_no_mcp_json_exists() {
    let setup = Setup::new();
    setup.marketplace.uninstall("mcp:memory").await.unwrap();
}

// MarketplaceManager.test.ts 226
#[tokio::test]
async fn pushes_a_snapshot_when_the_state_file_changes_on_disk() {
    let setup = Setup::new();
    let mut changes = setup.marketplace.stream_changes();
    let first = changes.next().await.unwrap().unwrap();
    assert_eq!(installation(&first, "mcp:memory"), Value::Null);
    let now = "2026-01-01T00:00:00.000Z";
    let state = json!({
        "version": 1,
        "installations": {
            "mcp:memory": {
                "itemId": "mcp:memory",
                "version": null,
                "installedAt": now,
                "updatedAt": now,
                "enabled": true,
                "scope": "global",
                "projectIds": [],
                "agentIds": [],
                "health": "ready",
                "healthMessage": null,
                "accountLabel": null,
                "configuredCredentialKeys": [],
                "tools": [],
                "lastCheckedAt": null,
            },
        },
    });
    setup.write("marketplace-state.json", &state.to_string());
    let installed = async {
        loop {
            let snapshot = changes.next().await.unwrap().unwrap();
            if installation(&snapshot, "mcp:memory").is_object() {
                return;
            }
        }
    };
    (tokio::time::timeout(Duration::from_secs(5), installed).await).unwrap();
}

// MarketplaceManager.test.ts 292
#[tokio::test]
async fn refuses_to_replace_a_skill_the_user_added_under_the_same_name() {
    let setup = Setup::new();
    let skill = "skills/code-review/SKILL.md";
    setup.write(skill, "my own review steps");
    let refused = detail(setup.install("skill:code-review", &[]).await);
    assert!(refused.contains("did not install"), "{refused:?}");
    assert_eq!(setup.read(skill), "my own review steps");
    (setup.marketplace.uninstall("skill:code-review").await).unwrap();
    assert_eq!(setup.read(skill), "my own review steps");
}

// MarketplaceManager.test.ts 315
#[tokio::test]
async fn uninstall_keeps_a_same_named_skill_the_user_wrote_after_the_install_was_removed() {
    let setup = Setup::new();
    let skill = "skills/code-review/SKILL.md";
    setup.install("skill:code-review", &[]).await.unwrap();
    assert!(setup.library(skill).exists());
    std::fs::remove_dir_all(setup.library("skills/code-review")).unwrap();
    setup.write(skill, "my own review steps");
    let snapshot = (setup.marketplace.uninstall("skill:code-review").await).unwrap();
    assert_eq!(setup.read(skill), "my own review steps");
    assert_eq!(installation(&snapshot, "skill:code-review"), Value::Null);
}

// MarketplaceManager.test.ts 347
#[tokio::test]
async fn refuses_to_replace_an_mcp_server_the_user_added_under_the_same_name() {
    let setup = Setup::new();
    let config = "{\"mcpServers\":{\"memory\":{\"command\":\"my-memory\"}}}\n";
    setup.write("mcp.json", config);
    let refused = detail(setup.install("mcp:memory", &[]).await);
    assert!(refused.contains("did not install"), "{refused:?}");
    setup.marketplace.uninstall("mcp:memory").await.unwrap();
    assert_eq!(setup.read("mcp.json"), config);
}

// MarketplaceManager.test.ts 368
#[tokio::test]
async fn reinstalls_and_uninstalls_what_it_installed_itself() {
    let setup = Setup::new();
    setup.install("skill:code-review", &[]).await.unwrap();
    setup.install("skill:code-review", &[]).await.unwrap();
    let linked = setup.base.join(".agents/skills/code-review");
    assert!(setup.library("skills/code-review/SKILL.md").exists());
    assert!(linked.exists());
    (setup.marketplace.uninstall("skill:code-review").await).unwrap();
    assert!(!setup.library("skills/code-review").exists());
    assert!(!linked.exists());
}

// MarketplaceManager.test.ts 410
#[tokio::test]
async fn keeps_the_integration_and_mcp_tokens_in_separate_secret_keys() {
    let setup = Setup::new();
    let integration = json!({ "token": "integration-token" });
    (setup.install("mcp:github", &[(TOKEN, "mcp-token")]).await).unwrap();
    setup.set_secret("marketplace-integration-github", &integration);
    (setup.install("mcp:github", &[(TOKEN, "mcp-token-2")]).await).unwrap();
    assert_eq!(
        setup.secret("marketplace-mcp-github"),
        Some(json!({ TOKEN: "mcp-token-2" }))
    );
    assert_eq!(
        setup.secret("marketplace-integration-github"),
        Some(integration)
    );
    assert_eq!(setup.secret("marketplace-github"), None);
}

// MarketplaceManager.test.ts 445, which installs without the token the catalog now requires.
#[tokio::test]
async fn keeps_the_credential_stored_under_the_legacy_slug_only_key_readable() {
    let setup = Setup::new();
    (setup.install("mcp:github", &[(TOKEN, "mcp-token")]).await).unwrap();
    setup.secrets.remove("marketplace-mcp-github").unwrap();
    setup.set_secret("marketplace-github", &json!({ TOKEN: "legacy-token" }));
    setup.configure("mcp:github", &[]).await.unwrap();
    assert_eq!(
        setup.servers()["github"]["headers"]["Authorization"],
        "Bearer legacy-token"
    );
    assert_eq!(setup.installation("mcp:github").await["health"], "ready");
}

// MarketplaceManager.test.ts 477, which installs without the token the catalog now requires.
#[tokio::test]
async fn uninstall_removes_the_credential_for_every_category() {
    let setup = Setup::new();
    (setup.install("mcp:github", &[(TOKEN, "mcp-token")]).await).unwrap();
    let account = r#"{"login":"octo"}"#;
    setup.server.reply(200, "application/json", account);
    (setup
        .install("integration:github", &[("token", "integration-token")])
        .await)
        .unwrap();

    setup.marketplace.uninstall("mcp:github").await.unwrap();
    assert_eq!(setup.secret("marketplace-mcp-github"), None);
    assert_eq!(setup.secret("marketplace-github"), None);
    assert!(setup.secret("marketplace-integration-github").is_some());

    setup.set_secret("marketplace-github", &json!({ "token": "legacy-token" }));
    (setup.marketplace.uninstall("integration:github").await).unwrap();
    assert_eq!(setup.secret("marketplace-integration-github"), None);
    assert_eq!(setup.secret("marketplace-github"), None);
}

// MarketplaceManager.test.ts 512, which expects "needs-setup"; the install is refused.
#[tokio::test]
async fn reinstalling_without_a_token_finds_no_token_left() {
    let setup = Setup::new();
    (setup.install("mcp:github", &[(TOKEN, "mcp-token")]).await).unwrap();
    setup.marketplace.uninstall("mcp:github").await.unwrap();
    assert_missing(setup.install("mcp:github", &[]).await);
    assert_eq!(setup.servers(), json!({}));
}

// MarketplaceManager.test.ts 543
#[tokio::test]
async fn update_and_configure_keep_a_disabled_skill_disabled() {
    let setup = Setup::new();
    let item = "skill:code-review";
    let disabled = setup.library(".marketplace-disabled/code-review/SKILL.md");
    let active = setup.library("skills/code-review");
    setup.install(item, &[]).await.unwrap();
    setup.marketplace.set_enabled(item, false).await.unwrap();
    setup.marketplace.update(item).await.unwrap();
    assert!(!active.exists());
    assert!(disabled.exists());
    setup.configure(item, &[]).await.unwrap();
    assert!(!active.exists());
    assert!(disabled.exists());
    let installation = setup.installation(item).await;
    assert_eq!(installation["enabled"], false);
    assert_eq!(installation["health"], "disabled");
}

// MarketplaceManager.test.ts 577, which installs without the token the catalog now requires.
#[tokio::test]
async fn update_does_not_report_ready_without_the_required_credential() {
    let setup = Setup::new();
    (setup.install("mcp:github", &[(TOKEN, "mcp-token")]).await).unwrap();
    setup.configure("mcp:github", &[(TOKEN, "")]).await.unwrap();
    let health = setup.installation("mcp:github").await["health"].clone();
    assert_eq!(health, "needs-setup");
    setup.marketplace.update("mcp:github").await.unwrap();
    let health = setup.installation("mcp:github").await["health"].clone();
    assert_eq!(health, "needs-setup");
}

// MarketplaceManager.test.ts 600, whose list() answers null and not undefined.
#[tokio::test]
async fn refuses_to_install_an_integration_without_its_required_token() {
    let setup = Setup::new();
    assert_missing(setup.install("integration:github", &[]).await);
    assert_eq!(setup.installation("integration:github").await, Value::Null);
}

// MarketplaceManager.test.ts 622
#[tokio::test]
async fn refuses_to_install_an_mcp_server_without_its_required_env() {
    let setup = Setup::new();
    assert_missing(setup.install("mcp:github", &[]).await);
}

// MarketplaceManager.test.ts 635
#[tokio::test]
async fn allows_installing_an_mcp_server_with_no_required_env() {
    let setup = Setup::new();
    setup.install("mcp:memory", &[]).await.unwrap();
    assert_eq!(setup.installation("mcp:memory").await["health"], "ready");
}

// MarketplaceManager.test.ts 648, which expects no secret; Node keeps an empty one.
#[tokio::test]
async fn removes_a_credential_when_configure_submits_an_empty_value() {
    let setup = Setup::new();
    (setup.install("mcp:github", &[(TOKEN, "initial")]).await).unwrap();
    assert!(setup.secret("marketplace-mcp-github").is_some());
    setup.configure("mcp:github", &[(TOKEN, "")]).await.unwrap();
    assert_eq!(setup.secret("marketplace-mcp-github"), Some(json!({})));
    let health = setup.installation("mcp:github").await["health"].clone();
    assert_eq!(health, "needs-setup");
}

// MarketplaceManager.test.ts 677
#[tokio::test]
async fn keeps_a_credential_when_configure_submits_no_entry_for_it() {
    let setup = Setup::new();
    (setup.install("mcp:github", &[(TOKEN, "initial")]).await).unwrap();
    setup.configure("mcp:github", &[]).await.unwrap();
    assert_eq!(
        setup.secret("marketplace-mcp-github"),
        Some(json!({ TOKEN: "initial" }))
    );
}

// MarketplaceManager.test.ts 703, which expects no secret; Node keeps an empty one.
#[tokio::test]
async fn lets_an_integration_drop_its_token_and_go_back_to_needs_setup() {
    let setup = Setup::new();
    let item = "integration:github";
    let account = r#"{"login":"octo"}"#;
    setup.server.reply(200, "application/json", account);
    setup.install(item, &[("token", "ghp_test")]).await.unwrap();
    assert_eq!(setup.installation(item).await["health"], "connected");
    setup.configure(item, &[("token", "")]).await.unwrap();
    assert_eq!(
        setup.secret("marketplace-integration-github"),
        Some(json!({}))
    );
    assert_eq!(setup.installation(item).await["health"], "needs-setup");
}

async fn assign(setup: &Setup, item_id: &str, assignment: Assignment) -> Outcome<Value> {
    setup.marketplace.assign(item_id, assignment).await
}

// MarketplaceManager.test.ts 735 and 753
#[tokio::test]
async fn refuses_a_narrower_scope_with_nothing_selected() {
    let setup = Setup::new();
    setup.install("mcp:memory", &[]).await.unwrap();
    let refused = assign(&setup, "mcp:memory", scoped("project", &[], &[])).await;
    assert!(detail(refused).contains("Select at least one project"));
    let refused = assign(&setup, "mcp:memory", scoped("agent", &[], &[])).await;
    assert!(detail(refused).contains("Select at least one agent"));
}

// MarketplaceManager.test.ts 771
#[tokio::test]
async fn accepts_a_project_scope_with_at_least_one_project() {
    let setup = Setup::new();
    setup.install("mcp:memory", &[]).await.unwrap();
    let assigned = assign(&setup, "mcp:memory", scoped("project", &["proj-1"], &[])).await;
    assigned.unwrap();
    let installation = setup.installation("mcp:memory").await;
    assert_eq!(installation["enabled"], true);
    assert_eq!(installation["scope"], "project");
    assert_eq!(installation["projectIds"], json!(["proj-1"]));
}

// MarketplaceManager.test.ts 790
#[tokio::test]
async fn ignores_a_narrower_scope_for_a_category_that_cannot_honour_it() {
    let setup = Setup::new();
    let item = "skill:code-review";
    let project = scoped("project", &["proj-1"], &[]);
    let no_secrets = Vec::new();
    let install = setup.marketplace.install(item, project, &no_secrets);
    let installed = installation(&install.await.unwrap(), item);
    assert_eq!(installed["scope"], "global");
    assert_eq!(installed["projectIds"], json!([]));
    let assigned = assign(&setup, item, scoped("agent", &[], &["agent-1"])).await;
    let assigned = installation(&assigned.unwrap(), item);
    assert_eq!(assigned["scope"], "global");
    assert_eq!(assigned["agentIds"], json!([]));
}

// MarketplaceManager.remote.test.ts 62
#[test]
fn fills_header_credentials_and_drops_a_header_that_lacks_one() {
    let headers = json!({ "Authorization": "Bearer ${TOKEN}", "X-Static": "on ${} $" });
    let credentials = Map::from_iter([("TOKEN".to_owned(), json!("abc"))]);
    assert_eq!(
        Value::from(mcp_request_headers(Some(&headers), &credentials)),
        json!({ "Authorization": "Bearer abc", "X-Static": "on ${} $" })
    );
    assert_eq!(
        Value::from(mcp_request_headers(Some(&headers), &Map::new())),
        json!({ "X-Static": "on ${} $" })
    );
}

// MarketplaceManager.remote.test.ts 71
#[tokio::test]
async fn connects_github_mcp_to_the_hosted_server_with_the_token_as_a_header() {
    let setup = Setup::new();
    (setup.install("mcp:github", &[(TOKEN, "ghp_test")]).await).unwrap();
    assert_eq!(
        setup.servers()["github"],
        json!({
            "type": "http",
            "url": "https://api.githubcopilot.com/mcp/",
            "headers": { "Authorization": "Bearer ghp_test" },
            "disabled": false,
        })
    );
}

// MarketplaceManager.remote.test.ts 97
#[tokio::test]
async fn shows_an_update_for_an_install_made_before_the_catalog_pinned_versions() {
    let setup = Setup::new();
    setup.install("mcp:memory", &[]).await.unwrap();
    let mut state: Value = serde_json::from_str(&setup.read("marketplace-state.json")).unwrap();
    state["installations"]["mcp:memory"]["version"] = Value::Null;
    setup.write("marketplace-state.json", &state.to_string());
    let before = setup.installation("mcp:memory").await;
    assert_eq!(before["updateAvailable"], true);
    let after = setup.marketplace.update("mcp:memory").await.unwrap();
    let after = installation(&after, "mcp:memory");
    assert_eq!(after["updateAvailable"], false);
    assert_eq!(after["version"], "2.2.3");
}

// MarketplaceManager.remote.test.ts 128
#[tokio::test]
async fn tests_an_http_mcp_item_seeds_its_tools_and_lets_them_be_turned_off() {
    let setup = Setup::new();
    let item = "mcp:github";
    setup.install(item, &[(TOKEN, "ghp_test")]).await.unwrap();
    let message = r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2024-11-05"}}"#;
    let events = format!("event: message\ndata: {message}\n\n");
    setup.server.reply(200, "text/event-stream", &events);
    let result = setup.marketplace.test(item).await.unwrap();
    assert_eq!(result["health"], "connected");
    assert!(result["message"].as_str().unwrap().contains("catalog"));
    let catalog = catalog();
    let github = catalog.iter().find(|entry| entry["id"] == item).unwrap();
    let names = |tools: &Value| -> Vec<Value> {
        let tools = tools.as_array().unwrap().iter();
        tools.map(|tool| tool["name"].clone()).collect()
    };
    assert!(!names(&result["tools"]).is_empty());
    assert_eq!(names(&result["tools"]), names(&github["mcp"]["tools"]));
    let mut tools = result["tools"].as_array().unwrap().iter();
    assert!(tools.all(|tool| tool["enabled"] == true));
    let calls = setup.server.requests();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["url"], "https://api.githubcopilot.com/mcp/");
    let body: Value = serde_json::from_str(calls[0]["body"].as_str().unwrap()).unwrap();
    assert_eq!(body["method"], "initialize");
    assert_eq!(calls[0]["headers"]["Authorization"], "Bearer ghp_test");

    let turned_off = (setup.marketplace).set_tool(item, "create_issue", false);
    let tools = installation(&turned_off.await.unwrap(), item)["tools"].clone();
    let mut tools = tools.as_array().unwrap().iter();
    let tool = tools.find(|tool| tool["name"] == "create_issue").unwrap();
    assert_eq!(tool["enabled"], false);
}

#[tokio::test]
async fn hands_back_without_a_catalog() {
    let mut setup = Setup::new();
    let marketplace = Marketplace {
        library_dir: setup.base.join("library").to_string_lossy().into_owned(),
        catalog: None,
    };
    setup.marketplace = layer(MarketplaceServices {
        marketplace: Arc::new(marketplace),
        home_directory: setup.base.to_string_lossy().into_owned(),
        secrets_directory: setup.base.join("secrets"),
        agent_profiles: Arc::new(|| panic!("no profile is needed")),
        fetch: Arc::new(|_| Box::pin(async { None })),
        fetch_stats: Arc::new(|| Box::pin(async { None })),
        node: None,
    });
    let handed_back = Err(MarketplaceFailure::HandBack(HandBack::Unsupported));
    assert_eq!(setup.install("mcp:memory", &[]).await, handed_back);
    let first = setup.marketplace.stream_changes().next().await;
    assert_eq!(first, Some(handed_back));
}

#[test]
fn leaves_inputs_the_contract_rejects_or_rewrites_to_node() {
    let install = json!({
        "itemId": "mcp:memory",
        "scope": "global",
        "projectIds": [],
        "agentIds": [],
        "configuration": [],
        "credentials": [{ "key": "token", "value": "" }],
    });
    assert!(rpc::is_valid_input(rpc::MARKETPLACE_INSTALL, &install));
    for (field, value) in [
        ("itemId", json!(" mcp:memory")),
        ("itemId", json!("")),
        ("itemId", json!("__proto__")),
        ("scope", json!("team")),
        ("projectIds", json!([1])),
        ("agentIds", Value::Null),
        ("configuration", json!([{ "key": "a" }])),
        ("credentials", json!([{ "key": "", "value": "x" }])),
        ("credentials", json!([{ "key": "1", "value": "x" }])),
    ] {
        let mut payload = install.clone();
        payload[field] = value;
        let valid = rpc::is_valid_input(rpc::MARKETPLACE_INSTALL, &payload);
        assert!(!valid, "{payload}");
    }
    let item = json!({ "itemId": "mcp:memory" });
    for (tag, valid) in [
        (rpc::MARKETPLACE_CONFIGURE, false),
        (rpc::MARKETPLACE_ASSIGN, false),
        (rpc::MARKETPLACE_SET_ENABLED, false),
        (rpc::MARKETPLACE_SET_TOOL, false),
        (rpc::MARKETPLACE_TEST, true),
        (rpc::MARKETPLACE_UPDATE, true),
        (rpc::MARKETPLACE_UNINSTALL, true),
        (rpc::MARKETPLACE_SUBSCRIBE, true),
        ("marketplace.list", false),
    ] {
        assert_eq!(rpc::is_valid_input(tag, &item), valid, "{tag}");
        assert!(!rpc::is_valid_input(tag, &Value::Null), "{tag}");
    }
}

#[tokio::test]
async fn an_install_and_a_write_of_node_at_the_same_time_keep_both_servers() {
    let mut node = FakeNode::new();
    let setup = Setup::beside(Some(Arc::clone(&node.calls)), catalog());
    setup.write("mcp.json", r#"{"mcpServers":{}}"#);
    let nodes_turn = Arc::clone(&node.library).lock_owned().await;
    let mut config: Value = serde_json::from_str(&setup.read("mcp.json")).unwrap();
    let mut installing = Box::pin(setup.install("mcp:memory", &[]));
    tokio::select! {
        _ = &mut installing => panic!("installed during Node's write"),
        () = node.saw("vcsWriteLease library") => {}
    }
    config["mcpServers"]["nodes"] = json!({ "command": "node" });
    setup.write("mcp.json", &config.to_string());
    drop(nodes_turn);
    installing.await.unwrap();
    let servers = setup.servers();
    let names: Vec<_> = servers.as_object().unwrap().keys().collect();
    assert_eq!(names, ["nodes", "memory"]);
    // The record belongs to the same turn, so Node never sees the server without it.
    assert!(setup.read("marketplace-state.json").contains("mcp:memory"));
    node.saw("vcsWriteRelease").await;
    assert!(node.library.try_lock().is_ok());
}

#[tokio::test]
async fn nothing_is_handed_back_once_the_library_was_written() {
    let setup = Setup::new();
    let mut turn = LibraryTurn::default();
    let unreadable = |library: &Library| library.read_state().map(|_| ());
    setup.write("marketplace-state.json", "{ not valid json");
    let first = setup.marketplace.with_library_write(&mut turn, unreadable);
    let handed_back = Err(MarketplaceFailure::HandBack(HandBack::Io));
    assert_eq!(first.await, handed_back);
    let write = |_: &Library| Ok(());
    (setup.marketplace.with_library_write(&mut turn, write).await).unwrap();
    let second = setup.marketplace.with_library_write(&mut turn, unreadable);
    assert_eq!(detail(second.await), "Marketplace operation failed.");
}

#[tokio::test]
async fn hands_back_with_the_library_untouched_when_node_keeps_its_lock() {
    let node = FakeNode::new();
    node.refuse(true);
    let setup = Setup::beside(Some(Arc::clone(&node.calls)), catalog());
    let refused = Err(MarketplaceFailure::HandBack(HandBack::Lease));
    assert_eq!(setup.install("mcp:memory", &[]).await, refused);
    assert!(!setup.library("mcp.json").exists());
    assert!(!setup.library("marketplace-state.json").exists());
}
