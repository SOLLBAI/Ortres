//! Repeats what the real services of Node asked a made-up model and answered
//! (`rust/fixtures/golden/texts_without_node`), in repositories made the same way.

use std::collections::HashMap;
use std::process::Command;
use std::sync::{Mutex, OnceLock};

use futures::stream::{self, BoxStream, StreamExt as _};
use ortres_provider::provider_core::server_text_generation_operations::{
    GitBranchNames, ProviderTextGeneration, Request, from_runner,
};
use ortres_provider::provider_core::server_text_generation_utils::TextGenerationError;
use pretty_assertions::assert_eq;
use tokio::sync::broadcast;

use super::git_texts::ReadTemplate;
use super::*;
use crate::forge::source_control_core::server_discovery::is_vcs_process_spawn_error::HostServices;
use crate::git_run_stacked_action::StepError;
use crate::owned_tables::now_millis;
use crate::project::project_service::test_fixture::temp_directory;
use crate::provider::provider_instance_registry::{
    ManagedServerProvider, ProviderInstance, ProviderInstanceRegistry,
};
use crate::provider::provider_registry::make_manual_provider_maintenance_capabilities;
use crate::source_control::source_control_definitions::source_control_definitions;
use crate::source_control::source_control_provider_registry::{
    SourceControlProviderRegistry, SourceControlProviderRegistryServices,
};
use crate::source_control::test_host::ProbeHost;
use crate::text_generation::text_generators::{self, GetSettings};
use crate::{provider_installation_gate, server_secret_resolver};

const DATE: &str = "2026-01-01T00:00:00Z";

fn golden() -> &'static Value {
    static GOLDEN: OnceLock<Value> = OnceLock::new();
    GOLDEN.get_or_init(|| {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/golden/texts_without_node/node.json");
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
    })
}

fn placed(root: &str, value: &Value) -> Value {
    serde_json::from_str(&value.to_string().replace('$', root)).unwrap()
}

fn named(root: &str, value: &Value) -> Value {
    let text = value.to_string().replace("\\\\", "/");
    serde_json::from_str(&text.replace(root, "$")).unwrap()
}

/// The members with a value, and without what the words of Git decide.
fn plain(value: &Value) -> Value {
    match value {
        Value::Object(members) => (members.iter())
            .filter(|(key, value)| !value.is_null() && *key != "stderrLength")
            .map(|(key, value)| (key.clone(), plain(value)))
            .collect::<Map<_, _>>()
            .into(),
        other => other.clone(),
    }
}

/// Of three reads of a range at once, any can be the first to fail in Node.
fn settled(answer: Value) -> Value {
    let error = &answer["error"];
    let operation = error["operation"].as_str().unwrap_or_default();
    if !operation.starts_with("GitVcsDriver.readRangeContext.") {
        return answer;
    }
    let (tag, cwd, exit_code) = (&error["_tag"], &error["cwd"], &error["exitCode"]);
    json!({ "error": { "_tag": tag, "cwd": cwd, "exitCode": exit_code } })
}

fn git(root: &str, step: &Value) {
    let arguments = placed(root, &step["git"]);
    let arguments = arguments.as_array().unwrap().iter();
    let mut command = Command::new("git");
    command.args(arguments.map(|argument| argument.as_str().unwrap()));
    command.current_dir(Path::new(root).join(step["in"].as_str().unwrap()));
    command.env("GIT_CONFIG_GLOBAL", "/dev/null");
    command.env("GIT_CONFIG_NOSYSTEM", "1");
    for who in ["AUTHOR", "COMMITTER"] {
        command.env(format!("GIT_{who}_NAME"), "Made Up");
        command.env(format!("GIT_{who}_EMAIL"), "made-up@example.com");
        command.env(format!("GIT_{who}_DATE"), DATE);
    }
    let output = command.output().unwrap();
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{step}: {error}");
}

fn repositories() -> (tempfile::TempDir, String) {
    let (folder, root) = temp_directory("texts-without-node-");
    let root = root.replace('\\', "/");
    for step in golden()["setup"].as_array().unwrap() {
        let Some(path) = step["write"].as_str() else {
            git(&root, step);
            continue;
        };
        let path = Path::new(&root).join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, step["text"].as_str().unwrap()).unwrap();
    }
    (folder, root)
}

struct Instances(Vec<ProviderInstance>);

impl ProviderInstanceRegistry for Instances {
    fn get_instance(&self, instance_id: &str) -> Option<ProviderInstance> {
        let mut instances = self.0.iter();
        instances
            .find(|instance| instance.instance_id == instance_id)
            .cloned()
    }

    fn list_instances(&self) -> Vec<ProviderInstance> {
        self.0.clone()
    }

    fn list_unavailable(&self) -> Vec<ServerProvider> {
        Vec::new()
    }

    fn stream_changes(&self) -> BoxStream<'static, ()> {
        stream::pending().boxed()
    }

    fn subscribe_changes(&self) -> broadcast::Receiver<()> {
        broadcast::channel(1).1
    }
}

pub(crate) type Asked = Arc<Mutex<Vec<Value>>>;

/// An instance whose model writes `reply`, or fails as it says.
fn instance(snapshot: &Value, reply: &Value, asked: &Asked) -> ProviderInstance {
    let instance_id = snapshot["instanceId"].as_str().unwrap().to_owned();
    let (id, reply, asked) = (instance_id.clone(), reply.clone(), Arc::clone(asked));
    let run = move |request: Request| {
        let operation = request.operation.as_str().to_owned();
        let investigate = request.investigate.map(|investigate| {
            json!({ "timeoutMs": investigate.timeout_ms, "projectCwd": investigate.project_cwd })
        });
        asked.lock().unwrap().push(json!({
            "instanceId": id,
            "operation": operation,
            "cwd": request.cwd,
            "prompt": request.prompt,
            "modelSelection": request.model_selection,
            "investigate": investigate,
        }));
        let written = match reply["failed"].as_str() {
            Some(detail) => Err(TextGenerationError {
                operation,
                detail: detail.to_owned(),
                cause: None,
            }),
            None => Ok(reply.clone()),
        };
        std::future::ready(written).boxed()
    };
    let texts = Arc::new(from_runner(Arc::new(run), Arc::new(GitBranchNames)));
    let shown = snapshot.clone();
    let get_snapshot = Arc::new(move || std::future::ready(shown.clone()).boxed());
    ProviderInstance {
        instance_id,
        driver_kind: snapshot["driver"].as_str().unwrap().to_owned(),
        enabled: snapshot["enabled"] == true,
        display_name: Arc::new(|| None),
        accent_color: Arc::new(|| None),
        snapshot: ManagedServerProvider {
            get_snapshot: get_snapshot.clone(),
            refresh: get_snapshot,
            stream_changes: Arc::new(|| stream::pending().boxed()),
            is_awaiting_first_check: None,
            resolve_maintenance: Arc::new(|_| {
                std::future::ready(make_manual_provider_maintenance_capabilities("fake")).boxed()
            }),
        },
        snapshot_for_cwd: None,
        workspace_rescans: None,
        refresh_models: None,
        invalidate_caches: None,
        after_update: None,
        driver_members: Arc::new(texts),
    }
}

/// The threads of the recording, and its one project, in this folder.
struct Recorded(String);

impl Threads for Recorded {
    fn project_of<'a>(&'a self, thread_id: &'a str) -> BoxFuture<'a, Option<String>> {
        let project = &golden()["threads"][thread_id]["thread"]["projectId"];
        std::future::ready(project.as_str().map(str::to_owned)).boxed()
    }

    fn project_at<'a>(&'a self, cwd: &'a str) -> BoxFuture<'a, Option<String>> {
        let project = (cwd == self.0).then(|| "shop".to_owned());
        std::future::ready(project).boxed()
    }

    fn projection<'a>(&'a self, thread_id: &'a str) -> BoxFuture<'a, Option<Value>> {
        std::future::ready(golden()["threads"].get(thread_id).cloned()).boxed()
    }

    fn runs<'a>(&'a self, thread_id: &'a str) -> BoxFuture<'a, Vec<Value>> {
        let runs = golden()["records"][thread_id].as_array().cloned();
        std::future::ready(runs.unwrap_or_default()).boxed()
    }
}

fn source_control() -> SourceControlProviderRegistry {
    let services = SourceControlProviderRegistryServices {
        cwd: "/server".to_owned(),
        host: Arc::new(ProbeHost::versions(|_| None)),
        definitions: Arc::new(source_control_definitions().unwrap()),
        host_services: Arc::new(HostServices::process),
        clock: Arc::new(std::time::Instant::now),
    };
    SourceControlProviderRegistry::with_providers(services, Vec::new())
}

fn templates(host: &Value, treeishes: &Arc<Mutex<Vec<String>>>) -> Templates {
    let (host, treeishes) = (host.clone(), Arc::clone(treeishes));
    Arc::new(move |_| {
        let (template, treeishes) = (host["template"].clone(), Arc::clone(&treeishes));
        let failed = host["failed"].as_str().map(|detail| StepError {
            error: json!({
                "_tag": "SourceControlProviderError",
                "provider": "github",
                "operation": "resolve",
                "cwd": "$",
                "detail": detail,
            }),
            message: format!("Source control provider github failed in resolve: {detail}"),
        });
        let read: ReadTemplate = Box::new(move |input| {
            treeishes.lock().unwrap().push(input.treeish);
            std::future::ready(template.as_str().map(str::to_owned)).boxed()
        });
        std::future::ready(failed.map_or(Ok(read), Err)).boxed()
    })
}

/// The settings and the providers of the recording.
pub(crate) fn fake_settings() -> Value {
    golden()["settings"].clone()
}

pub(crate) fn fake_providers() -> Vec<Value> {
    golden()["providers"].as_array().unwrap().clone()
}

/// The models of `snapshots`, which all write `reply` and say in `asked` for whom.
pub(crate) fn fake_writer(
    snapshots: &[Value],
    reply: &Value,
    asked: &Asked,
    settings: ReadSettings,
) -> GetWriter {
    let instances = snapshots
        .iter()
        .map(|snapshot| instance(snapshot, reply, asked));
    let get_settings: GetSettings = Arc::new(move || {
        let settings = settings();
        async move { Some(settings.await?.as_ref().clone()) }.boxed()
    });
    let secrets = server_secret_resolver::layer(Vec::new(), HashMap::new);
    let texts = Arc::new(TextGeneration {
        registry: Arc::new(Instances(instances.collect())),
        text_generation: Arc::new(|instance| {
            let texts = (instance.driver_members).downcast_ref::<Arc<ProviderTextGeneration>>();
            Arc::clone(texts.unwrap())
        }),
        source_control: Arc::new(source_control()),
        get_settings: Arc::clone(&get_settings),
        installation_gate: Arc::new(provider_installation_gate::layer()),
        text_generators: Arc::new(text_generators::make(get_settings, None, secrets)),
        clock: Arc::new(now_millis),
    });
    let snapshots = snapshots.to_vec();
    Arc::new(move || {
        let texts = Arc::clone(&texts);
        let providers = snapshots.clone();
        std::future::ready(Some(Writer { texts, providers })).boxed()
    })
}

async fn repeat(root: &str, case: &Value) {
    let (asked, treeishes) = (Asked::default(), Arc::<Mutex<Vec<String>>>::default());
    let mut settings = golden()["settings"].clone();
    for (key, value) in case["settings"].as_object().unwrap() {
        settings[key] = value.clone();
    }
    let settings = Arc::new(settings);
    let settings: ReadSettings =
        Arc::new(move || std::future::ready(Some(Arc::clone(&settings))).boxed());
    let writer = fake_writer(
        golden()["providers"].as_array().unwrap(),
        &case["reply"],
        &asked,
        Arc::clone(&settings),
    );
    let answers = answer_here(Inputs {
        settings,
        writer,
        threads: Arc::new(Recorded(format!("{root}/work"))),
        git: Arc::new(|| Some("git".to_owned())),
        definitions: Arc::new(source_control_definitions().unwrap()),
        templates: templates(&case["host"], &treeishes),
        triage_host: Value::Null,
    });
    let tag = case["ask"].as_str().unwrap();
    let answer = answers(tag, &placed(root, &case["payload"])).unwrap();
    let answer = settled(named(root, &answer.await.unwrap()));
    let place = &case["name"];
    let asked: Vec<Value> = (asked.lock().unwrap().iter())
        .map(|asked| plain(&named(root, asked)))
        .collect();
    let expected = case["asked"].as_array().unwrap().iter();
    assert_eq!(asked, expected.map(plain).collect::<Vec<_>>(), "{place}");
    assert_eq!(plain(&answer), plain(&case["answer"]), "{place}");
    assert_eq!(
        json!(*treeishes.lock().unwrap()),
        case["treeishes"],
        "{place}"
    );
}

async fn repeat_all(root: &str, tag: &str) {
    let cases = golden()["cases"].as_array().unwrap().iter();
    let cases: Vec<&Value> = cases.filter(|case| case["ask"] == tag).collect();
    assert!(!cases.is_empty(), "no case asks {tag}");
    for case in cases {
        repeat(root, case).await;
    }
}

#[tokio::test]
async fn writes_commit_messages_as_node_does() {
    let (_folder, root) = repositories();
    repeat_all(&root, "stackedActionCommitText").await;
}

#[tokio::test]
async fn writes_pull_requests_as_node_does() {
    let (_folder, root) = repositories();
    repeat_all(&root, "stackedActionPullRequestText").await;
}

#[tokio::test]
async fn plans_and_writes_review_guides_as_node_does() {
    let (_folder, root) = repositories();
    for tag in [
        "reviewGuidePlan",
        "reviewGuideWrite",
        "reviewGuidePullRequest",
    ] {
        repeat_all(&root, tag).await;
    }
}

#[test]
fn an_unread_host_has_no_pull_request_to_show() {
    let answer = guides::pull_request(&json!({ "read": "detail", "reference": {} }));
    let error = &answer["error"];
    assert_eq!(error["_tag"], "PullRequestOperationError");
    assert_eq!(error["operation"], "detail");
    assert_eq!(error.get("message"), None);
}

/// `server.prepareTriage` reads every one of them.
#[test]
fn names_the_files_of_this_server() {
    let home = Path::new("home");
    let host = triage_host(home, "1.2.3");
    let inside = |parts: &str| {
        let path = parts
            .split('/')
            .fold(home.to_owned(), |path, part| path.join(part));
        json!(path.to_string_lossy())
    };
    assert_eq!(host["dbPath"], inside("userdata/statev2.sqlite"));
    assert_eq!(
        host["providerEventLogPath"],
        inside("userdata/logs/provider/events.log")
    );
    assert_eq!(host["serverLogPath"], inside("userdata/logs/server.ndjson"));
    assert_eq!(host["secretsDir"], inside("userdata/secrets"));
    assert_eq!(host["serverVersion"], "1.2.3");
    assert_eq!(host["pid"], std::process::id());
}
