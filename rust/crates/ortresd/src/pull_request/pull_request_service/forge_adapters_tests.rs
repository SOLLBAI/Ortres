//! Node's recorded answers of each forge's provider (`apps/server/scripts/rust-pull-request-host-golden.ts`),
//! asked of its adapter over the same replies.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::HashMap;
use std::path::Path;
use std::sync::{LazyLock, Mutex, PoisonError};

use futures::StreamExt as _;
use pretty_assertions::assert_eq;
use regex::Regex;
use serde_json::{Value, json};

use super::*;
use crate::forge::source_control_azure_devops::server_driver as azure_devops;
use crate::forge::source_control_bitbucket::server_driver as bitbucket;
use crate::forge::source_control_core::server_discovery::is_vcs_process_spawn_error::HostServices;
use crate::forge::source_control_cursor_origin::server_driver as cursor_origin;
use crate::forge::source_control_cursor_origin::server_origin_cli::{
    OriginHttpClient, OriginHttpResponse,
};
use crate::forge::source_control_definitions::registry::built_in_source_control_definitions;
use crate::forge::source_control_forgejo::server_driver as forgejo;
use crate::forge::source_control_forgejo::server_forgejo_cli::{ForgejoCli, ForgejoKeysConfig};
use crate::forge::source_control_gitcafe::server_driver as gitcafe;
use crate::forge::source_control_github::server_git_hub_rest::{HttpClient, HttpResponse};
use crate::forge::source_control_tanstack_source::server_driver as tanstack_source;
use crate::mcp_apps::mcp_app_snapshot::base64_decode;
use crate::pull_request::pull_request_service::provider_api::ProviderMethod;
use crate::pull_request::pull_request_service::provider_call::each;
use crate::pull_request::pull_request_service::read_repository::preview_fields;
use crate::server_source_control_host::{SourceControlProcessInput, SourceControlProcessOutput};
use crate::source_control::source_control_services::built_in_drivers_for;
use crate::source_control::test_host::{ProbeHost, output};

/// Each has `rust/fixtures/golden/pull_request_hosts/<kind>.json`.
const RECORDED: [&str; 7] = [
    "azure-devops",
    "bitbucket",
    "cursor-origin",
    "forgejo",
    "gitcafe",
    "gitlab",
    "tanstack-source",
];

const FORGET: &str = "forgetChangeRequestReads";

fn recorded(kind: &str) -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/golden/pull_request_hosts")
        .join(format!("{kind}.json"));
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    serde_json::from_str(&text).unwrap()
}

/// JSON that was sent, without the order of its keys and with the recording's name for new ids.
fn parsed(sent: &Value) -> Value {
    static ID: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new("[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}").unwrap()
    });
    let text = ID.replace_all(sent.as_str().unwrap_or_default(), "<id>");
    serde_json::from_str(&text).unwrap_or_else(|_| json!(text))
}

/// The recording's name for a file in the temporary folder that Azure DevOps reads blobs through.
fn argument(argument: &str) -> &str {
    let name = argument.rsplit(['/', '\\']).next().unwrap_or_default();
    match (argument.contains("t3-azure-blobs-"), name) {
        (true, "ids.json") => "<blobs>/ids.json",
        (true, "blobs.zip") => "<blobs>/blobs.zip",
        _ => argument,
    }
}

fn asked(input: &SourceControlProcessInput) -> Value {
    let args: Vec<&str> = input.args.iter().map(|text| argument(text)).collect();
    let mut asked = json!({
        "command": input.command,
        "args": args,
        "cwd": input.cwd,
    });
    if let Some(stdin) = &input.stdin {
        asked["stdin"] = parsed(&json!(stdin));
    }
    if let Some(env) = &input.env {
        // Node unsets a variable with `undefined`, which the recording could not write.
        let set: HashMap<_, _> = env.iter().filter(|(_, value)| value.is_some()).collect();
        asked["env"] = json!(set);
    }
    if let Some(bytes) = input.max_output_bytes {
        asked["maxOutputBytes"] = json!(bytes);
    }
    if let Some(timeout) = input.timeout_ms {
        asked["timeoutMs"] = json!(timeout);
    }
    asked
}

/// What one step asked of the host that nobody has asked yet, and what only this server asked.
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
            for reply in [
                "stdout",
                "stdoutTruncated",
                "failureKind",
                "exitCode",
                "stderr",
                "files",
                "missing",
                "status",
                "reply",
                "replyHeaders",
            ] {
                fields.remove(reply);
            }
            for sent in ["stdin", "body"] {
                if let Some(sent) = fields.get_mut(sent) {
                    *sent = parsed(sent);
                }
            }
            if let Some(headers) = fields.get_mut("headers").and_then(Value::as_object_mut) {
                headers.remove("content-length");
            }
            (asked, call.clone())
        });
        Self {
            left: left.collect(),
            unexpected: Vec::new(),
        }
    }

    fn answer(&mut self, asked: Value) -> Option<Value> {
        let found = self.left.iter().position(|(call, _)| *call == asked);
        if let Some(found) = found {
            return Some(self.left.remove(found).1);
        }
        self.unexpected.push(asked);
        None
    }
}

type Shared = Arc<Mutex<Replay>>;

fn answer(replay: &Shared, asked: Value) -> Option<Value> {
    let mut replay = replay.lock().unwrap_or_else(PoisonError::into_inner);
    replay.answer(asked)
}

/// What a command found in its files and left there.
fn exchange_files(input: &SourceControlProcessInput, files: &Value) {
    let after = |flag: &str| {
        let at = input.args.iter().position(|text| text == flag).unwrap();
        &input.args[at + 1]
    };
    let found = std::fs::read_to_string(after("--in-file")).unwrap();
    let found: Value = serde_json::from_str(&found).unwrap();
    assert_eq!(found, files["in"]);
    let left = base64_decode(files["out"].as_str().unwrap());
    std::fs::write(after("--out-file"), left).unwrap();
}

fn process_reply(
    input: &SourceControlProcessInput,
    reply: &Value,
) -> Result<SourceControlProcessOutput, Value> {
    let failed = |exit_code: &Value, kind: &str| {
        json!({
            "_tag": "VcsProcessExitError",
            "operation": input.operation,
            "command": input.command,
            "cwd": input.cwd,
            "exitCode": exit_code,
            "detail": "made up",
            "failureKind": kind,
        })
    };
    if reply["missing"] == true {
        return Err(json!({
            "_tag": "VcsProcessSpawnError",
            "operation": input.operation,
            "command": input.command,
            "cwd": input.cwd,
            "cause": {
                "_tag": "PlatformError",
                "reason": {
                    "_tag": "NotFound",
                    "module": "ChildProcess",
                    "method": "spawn",
                    "pathOrDescriptor": input.command,
                },
            },
        }));
    }
    if let Some(kind) = reply["failureKind"].as_str() {
        return Err(failed(&json!(1), kind));
    }
    let stderr = reply["stderr"].as_str().unwrap_or_default();
    let code = reply.get("exitCode").cloned().unwrap_or(json!(0));
    if code != 0 && input.allow_non_zero_exit != Some(true) {
        let classify = input.classify_failure.as_ref();
        let kind = classify.and_then(|classify| classify(stderr));
        return Err(failed(&code, kind.as_deref().unwrap_or("command-failed")));
    }
    if let Some(files) = reply.get("files") {
        exchange_files(input, files);
    }
    let mut done = output(reply["stdout"].as_str().unwrap().to_owned());
    done.exit_code = code;
    done.stderr = stderr.to_owned();
    done.stdout_truncated = reply["stdoutTruncated"] == true;
    Ok(done)
}

fn host(replay: &Shared) -> Arc<dyn SourceControlHost> {
    let replay = Arc::clone(replay);
    let mut host = ProbeHost::versions(|_| None);
    host.run = Arc::new(move |input| {
        let reply = answer(&replay, asked(&input))
            .unwrap_or_else(|| json!({ "failureKind": "command-failed" }));
        Box::pin(std::future::ready(process_reply(&input, &reply)))
    });
    host.settings = Arc::new(Mutex::new(json!({})));
    Arc::new(host)
}

struct WebReply {
    status: u16,
    headers: HashMap<String, String>,
    body: String,
}

fn web_reply(replay: &Shared, asked: Value) -> Result<WebReply, String> {
    let reply = answer(replay, asked).ok_or("Node did not send this.")?;
    let headers = reply["replyHeaders"].as_object().into_iter().flatten();
    Ok(WebReply {
        status: u16::try_from(reply["status"].as_u64().unwrap()).unwrap(),
        headers: headers
            .map(|(name, value)| (name.clone(), value.as_str().unwrap().to_owned()))
            .collect(),
        body: reply["reply"].as_str().unwrap().to_owned(),
    })
}

fn web(replay: &Shared) -> HttpClient {
    let replay = Arc::clone(replay);
    Arc::new(move |request| {
        let headers: HashMap<String, String> = (request.headers.into_iter())
            .filter(|(name, _)| name != "content-length")
            .collect();
        let body = String::from_utf8(request.body.unwrap_or_default()).unwrap();
        let reply = web_reply(
            &replay,
            json!({
                "method": request.method.as_str(),
                "url": request.url,
                "headers": headers,
                "body": parsed(&json!(body)),
            }),
        );
        let reply = reply.map(|reply| HttpResponse {
            status: reply.status,
            headers: reply.headers,
            body: futures::stream::iter([Ok(reply.body.into_bytes())]).boxed(),
        });
        Box::pin(async move {
            // As on a network, the requests beside this one are sent before its reply arrives.
            tokio::task::yield_now().await;
            reply
        })
    })
}

/// The address as the recorder's `URL` writes it, with the `/` of an empty path.
fn written(url: &str) -> String {
    reqwest::Url::parse(url).unwrap().to_string()
}

fn origin_web(replay: &Shared) -> OriginHttpClient {
    let replay = Arc::clone(replay);
    Arc::new(move |request| {
        let mut headers = json!({});
        if let Some(bearer) = &request.bearer {
            headers["authorization"] = json!(format!("Bearer {}", bearer.value()));
            headers["accept"] = json!("application/json");
        }
        if request.body.is_some() {
            headers["content-type"] = json!("application/json");
        }
        let reply = web_reply(
            &replay,
            json!({
                "method": request.method,
                "url": written(&request.url),
                "headers": headers,
                "body": request.body.unwrap_or(json!("")),
            }),
        );
        let reply = reply.map(|reply| OriginHttpResponse {
            status: reply.status,
            headers: reply.headers,
            body: reply.body,
            truncated: false,
        });
        Box::pin(std::future::ready(reply))
    })
}

/// The recorder's server.
fn server() -> HostServices {
    let environment = [
        ("ORTRES_BITBUCKET_EMAIL", "ada@example.test"),
        ("ORTRES_BITBUCKET_API_TOKEN", "made-up"),
    ];
    HostServices {
        platform: "linux".to_owned(),
        architecture: "x64".to_owned(),
        environment: environment
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .into(),
        resolve_executable: Arc::new(|name, _, _| Some(name.to_owned())),
    }
}

const WORKING_DIRECTORY: &str = "/server";

/// A data folder with the accounts of the `fj` command.
fn forgejo_accounts() -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    let folder = home.path().join("forgejo-cli");
    std::fs::create_dir(&folder).unwrap();
    let hosts = json!({ "git.example.test": { "type": "Application", "token": "made-up" } });
    let keys = json!({ "hosts": hosts }).to_string();
    std::fs::write(folder.join("keys.json"), keys).unwrap();
    home
}

async fn adapter(kind: &str, replay: &Shared, home: &Path) -> Arc<dyn PullRequestProviderApi> {
    let (host, server) = (host(replay), Arc::new(server()));
    let definitions = built_in_source_control_definitions().unwrap();
    let mut drivers = built_in_drivers_for(&definitions, true, &host)
        .await
        .unwrap()
        .to_vec();
    for entry in &mut drivers {
        let host = Arc::clone(&host);
        let instance = match entry.driver.kind.as_str() {
            "azure-devops" => azure_devops::instance_over(host, &server, std::env::temp_dir()),
            "bitbucket" => {
                let definitions = definitions.definitions().iter();
                let mut named = definitions.filter(|named| named.definition().kind == "bitbucket");
                let definition = Arc::clone(named.next().unwrap());
                bitbucket::instance_over(definition, host, web(replay), &server)
            }
            "cursor-origin" => {
                cursor_origin::instance_over(host, origin_web(replay), Arc::clone(&server))
            }
            "forgejo" => {
                let keys = ForgejoKeysConfig {
                    data_home: Some(home.to_str().unwrap().to_owned()),
                    app_data: None,
                };
                let cli = ForgejoCli::make_on(
                    Arc::clone(&host),
                    keys,
                    server.platform.clone(),
                    "/home/ada".to_owned(),
                    web(replay),
                );
                forgejo::instance_over(cli, host, Arc::clone(&server))
            }
            "tanstack-source" => tanstack_source::instance_over(
                host,
                web(replay),
                Arc::clone(&server),
                WORKING_DIRECTORY.to_owned(),
            ),
            _ => continue,
        };
        entry.instance = instance;
    }
    let cafe = gitcafe::make(
        Arc::clone(&host),
        web(replay),
        Arc::clone(&server),
        server.environment.clone(),
        WORKING_DIRECTORY.to_owned(),
    );
    let adapters = adapters(&drivers, &Arc::new(cafe.pull_requests), &host).unwrap();
    let found = adapters.into_iter().find(|(found, _)| found == kind);
    found.expect("an adapter").1
}

fn without(value: &mut Value, keys: &[&str]) {
    if let Some(fields) = value.as_object_mut() {
        for key in keys {
            fields.remove(*key);
        }
    }
}

/// What the service reads of an answer: Node's providers answer more in places, such as the whole
/// detail for a preview.
fn read(method: &str, answer: &Value) -> Value {
    let mut answer = answer.clone();
    match method {
        "getChangeRequestPreview" => {
            answer = preview_fields(&answer);
            without(&mut answer, &["projectId", "repository"]);
        }
        "listChangeRequests" => each(&mut answer, "items", |item| {
            without(item, &["headSha", "autoMergeEnabled"]);
        }),
        "getChangeRequestSummary" | "runAction" => without(
            &mut answer,
            &[
                "assignees",
                "body",
                "checks",
                "createdAt",
                "diffRefs",
                "divergedCommits",
                "headPipeline",
                "headRepositoryNameWithOwner",
                "labels",
                "reviewRequestLogins",
                "reviewerIds",
                "reviewerUsers",
                "reviewers",
                "viewerCanEditLabels",
                "viewerCanMerge",
                "visibility",
            ],
        ),
        "getChangeRequest" => without(&mut answer, &["assignees"]),
        "getChangeRequestActivity" => each(&mut answer, "reviewThreads", |thread| {
            each(thread, "comments", |comment| {
                without(comment, &["kind", "path", "reviewState"]);
            });
        }),
        "getDiffFileContents" => without(&mut answer, &["binary"]),
        _ => {}
    }
    answer
}

/// A recorded error, whose time JavaScript wrote as a whole number.
fn recorded_error(error: &Value) -> Value {
    let mut error = error.clone();
    if let Some(at) = error["retryAt"].as_f64() {
        error["retryAt"] = json!(at);
    }
    without_null(error)
}

fn without_null(mut value: Value) -> Value {
    if let Some(fields) = value.as_object_mut() {
        fields.retain(|_, held| !held.is_null());
    }
    value
}

/// What the service always sends to list, where the recorder left it out of the input.
fn asked_by_the_service(method: &str, input: &Value) -> Value {
    let mut input = input.clone();
    if method == "listChangeRequests" {
        let always = json!({ "state": "open", "involvement": "all", "viewer": "ada", "limit": 20 });
        for (key, value) in always.as_object().unwrap() {
            if input.get(key).is_none() {
                input[key] = value.clone();
            }
        }
        if let Some(cursor) = input.get_mut("cursor").and_then(Value::as_object_mut) {
            let before = cursor.entry("updatedBefore");
            before.or_insert_with(|| json!("2026-07-01T10:00:00.000Z"));
        }
    }
    input
}

async fn ask(adapter: &Arc<dyn PullRequestProviderApi>, method: &str, input: &Value) -> Value {
    if method == FORGET {
        let forgotten = adapter.forget_change_request_reads(Some(input.clone()));
        forgotten.await;
        return json!({ "answer": null });
    }
    let methods = ProviderMethod::ALL.iter();
    let named = methods.copied().find(|named| named.name() == method);
    let input = asked_by_the_service(method, input);
    match adapter.call(named.expect("a method"), input).await {
        Ok(answer) => json!({ "answer": read(method, &answer) }),
        Err(error) => json!({ "error": without_null(json!({
            "provider": error.provider,
            "operation": error.operation,
            "reason": error.reason,
            "detail": error.detail,
            "retryAt": error.retry_at,
            "accessHint": error.access_hint,
        }))}),
    }
}

/// Lets what a provider reads in the background ask for it; every reply is there at once.
async fn settle(replay: &Shared) {
    for _ in 0..1000 {
        if replay.lock().unwrap().left.is_empty() {
            return;
        }
        tokio::task::yield_now().await;
    }
}

fn has_failed(call: &Value) -> bool {
    call.get("failureKind").is_some()
        || call.get("missing").is_some()
        || call["exitCode"].as_i64().is_some_and(|code| code != 0)
        || call["status"].as_u64().is_some_and(|status| status >= 400)
}

async fn compare(kind: &str) {
    let mut differences = Vec::new();
    let home = forgejo_accounts();
    for case in recorded(kind)["cases"].as_array().unwrap() {
        let replay = Shared::default();
        let adapter = adapter(kind, &replay, home.path()).await;
        for step in case["steps"].as_array().unwrap() {
            let method = step["method"].as_str().unwrap();
            *replay.lock().unwrap() = Replay::of(&step["calls"]);
            let answer = ask(&adapter, method, &step["input"]).await;
            let expected = match step.get("answer") {
                Some(answer) => json!({ "answer": read(method, answer) }),
                None => json!({ "error": recorded_error(&step["error"]) }),
            };
            let place = format!("{kind}, {}, {method}", case["name"]);
            if answer != expected {
                differences.push(format!("{place}:\n  Node {expected}\n  here {answer}"));
            }
            // A host that fails ends the reads beside it, sooner or later.
            let failed = expected.get("error").is_some()
                && step["calls"].as_array().unwrap().iter().any(has_failed);
            settle(&replay).await;
            let replay = std::mem::take(&mut *replay.lock().unwrap());
            if !failed && !(replay.left.is_empty() && replay.unexpected.is_empty()) {
                let left: Vec<_> = replay.left.into_iter().map(|(asked, _)| asked).collect();
                differences.push(format!(
                    "{place}:\n  only Node asked {}\n  only asked here {}",
                    json!(left),
                    json!(replay.unexpected)
                ));
            }
        }
    }
    assert!(differences.is_empty(), "{}", differences.join("\n"));
}

macro_rules! answers_as_nodes_provider_over_the_same_host {
    ($($name:ident $kind:literal,)*) => {
        mod answers_as_nodes_provider_over_the_same_host {
            $(#[tokio::test]
            async fn $name() {
                super::compare($kind).await;
            })*

            #[test]
            fn for_every_recorded_forge() {
                assert_eq!([$($kind),*], super::RECORDED);
            }
        }
    };
}

// One test a forge, so that a difference in one does not hide those of the next.
answers_as_nodes_provider_over_the_same_host! {
    azure_devops "azure-devops",
    bitbucket "bitbucket",
    cursor_origin "cursor-origin",
    forgejo "forgejo",
    gitcafe "gitcafe",
    gitlab "gitlab",
    tanstack_source "tanstack-source",
}

#[tokio::test]
async fn offers_what_nodes_provider_offers() {
    let home = forgejo_accounts();
    let at = json!({ "cwd": "/work/web", "repository": "acme/web", "host": "h", "number": 7 });
    for kind in RECORDED {
        let provider = &recorded(kind)["provider"];
        let adapter = adapter(kind, &Shared::default(), home.path()).await;
        assert_eq!(adapter.kind(), kind);
        assert_eq!(adapter.capabilities(), &provider["capabilities"], "{kind}");
        assert_eq!(
            json!(adapter.unavailable_requirement()),
            provider["unavailableRequirement"],
            "{kind}"
        );
        assert_eq!(
            adapter.reads_public_host_without_checkout(),
            provider["readsPublicHostWithoutCheckout"] == true,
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
        assert_eq!(
            adapter.change_request_events(at.clone()).is_some(),
            has("changeRequestEvents"),
            "{kind}"
        );
        for (host, serves) in provider["servesHost"].as_object().unwrap() {
            assert_eq!(adapter.serves_host(host), *serves == true, "{kind}, {host}");
        }
    }
}
