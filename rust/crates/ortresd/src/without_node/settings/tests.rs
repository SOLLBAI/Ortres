#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::{BTreeMap, HashMap};
use std::io;
use std::pin::pin;

use futures::FutureExt as _;
use ortres_shared::js_json;
use pretty_assertions::assert_eq;
use serde_json::{Map, json};

use super::answers::answer;
use super::home::ProjectRow;
use super::view::for_client;
use super::*;
use crate::auth_server_secret_store::SecretStoreError;
use crate::device_test_host::DeviceTestHost;
use crate::device_test_host::tests::{REMOTE, THIS_MACHINE, host};
use crate::provider::built_in_drivers::tests::no_name;
use crate::provider::drivers::antigravity_driver::driver_tests::{Fixture, soon};
use crate::provider::provider_instance_registry_hydration::tests::hydrate_from;
use crate::server_settings::{GET_SETTINGS, SettingsClient};
use crate::server_settings_codec::patch::{decode_instance_mutation, decode_server_patch};
use crate::server_settings_codec::{default_server_settings, encode_server_settings};
use crate::server_update_settings::UPDATE_SETTINGS;
use crate::server_update_settings::secrets::SecretFiles;

const GOLDEN: &str = include_str!("../../../../../fixtures/golden/settings_owner/node.json");

/// `file` and `secrets` as the recorder writes them.
fn read_home(state_dir: &Path) -> Value {
    let file = std::fs::read_to_string(state_dir.join("settings.json")).ok();
    let secrets: BTreeMap<String, String> = std::fs::read_dir(state_dir.join("secrets"))
        .unwrap()
        .map(|entry| {
            let path = entry.unwrap().path();
            let name = path.file_stem().unwrap().to_str().unwrap().to_owned();
            (name, std::fs::read_to_string(path).unwrap())
        })
        .collect();
    json!({ "file": file, "secrets": secrets })
}

fn write_home(state_dir: &Path, home: &Value) {
    let secrets = state_dir.join("secrets");
    std::fs::create_dir_all(&secrets).unwrap();
    if let Some(file) = home["file"].as_str() {
        std::fs::write(state_dir.join("settings.json"), file).unwrap();
    }
    for (name, value) in home["secrets"].as_object().into_iter().flatten() {
        let path = secrets.join(format!("{name}.bin"));
        std::fs::write(path, value.as_str().unwrap()).unwrap();
    }
}

fn write_database(path: &Path, case: &Value) {
    let database = rusqlite::Connection::open(path).unwrap();
    database
        .execute_batch(
            "CREATE TABLE projection_thread_sessions (
               provider_name TEXT, provider_instance_id TEXT);
             CREATE TABLE provider_session_runtime (
               provider_name TEXT, provider_instance_id TEXT);
             CREATE TABLE projection_projects (
               project_id TEXT PRIMARY KEY, default_model_selection_json TEXT,
               default_thread_env_mode TEXT, auto_pull INTEGER NOT NULL DEFAULT 0,
               scripts_json TEXT NOT NULL DEFAULT '[]', deleted_at TEXT);",
        )
        .unwrap();
    for used in case["used"].as_array().into_iter().flatten() {
        database
            .execute(
                "INSERT INTO projection_thread_sessions VALUES (?1, ?2)",
                (used[0].as_str(), used[1].as_str()),
            )
            .unwrap();
    }
    for project in case["projects"].as_array().into_iter().flatten() {
        database
            .execute(
                "INSERT INTO projection_projects VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                (
                    project["project_id"].as_str(),
                    project["default_model_selection_json"].as_str(),
                    project["default_thread_env_mode"].as_str(),
                    project["auto_pull"].as_i64().unwrap_or(0),
                    project["scripts_json"].as_str().unwrap_or("[]"),
                    project["deleted_at"].as_str(),
                ),
            )
            .unwrap();
    }
}

#[derive(Default)]
struct Log {
    failing: Option<String>,
    /// The home before each write, and what is written.
    writes: Vec<(String, Value)>,
}

/// Writes down each write, and fails the one it is told to.
struct Watched {
    files: HomeFiles,
    log: Arc<Mutex<Log>>,
}

impl Watched {
    fn about(&self, name: &str) -> bool {
        let mut log = self.log.lock().unwrap();
        let goes = log.failing.as_deref() != Some(name);
        if goes {
            let before = read_home(self.files.path().parent().unwrap());
            log.writes.push((name.to_owned(), before));
        }
        goes
    }

    fn about_secret(&self, name: &str) -> Result<(), SecretStoreError> {
        let failed = || SecretStoreError::Persist {
            resource: format!("secret {name}"),
            cause: "made-up".to_owned(),
            already_exists: false,
        };
        self.about(name).then_some(()).ok_or_else(failed)
    }
}

impl SecretFiles for Watched {
    fn get(&self, name: &str) -> Result<Option<Vec<u8>>, SecretStoreError> {
        self.files.get(name)
    }

    fn set(&self, name: &str, value: &[u8]) -> Result<(), SecretStoreError> {
        self.about_secret(name)?;
        self.files.set(name, value)
    }

    fn remove(&self, name: &str) -> Result<(), SecretStoreError> {
        self.about_secret(name)?;
        self.files.remove(name)
    }
}

impl Home for Watched {
    fn path(&self) -> &Path {
        self.files.path()
    }

    fn read_file(&self) -> io::Result<Option<Vec<u8>>> {
        self.files.read_file()
    }

    fn write_file(&self, text: &str) -> io::Result<()> {
        if !self.about("settings.json") {
            return Err(io::Error::other("made-up"));
        }
        self.files.write_file(text)
    }

    fn used_providers(&self) -> rusqlite::Result<Vec<(String, Option<String>)>> {
        self.files.used_providers()
    }

    fn projects(&self) -> rusqlite::Result<Vec<ProjectRow>> {
        self.files.projects()
    }
}

/// Numbers and key order as JavaScript has them, for a readable difference.
fn plain(value: &Value) -> Value {
    let text = js_json::stringify(value).unwrap();
    js_json::parse(&text).unwrap()
}

/// What differs from the defaults, as the recorder writes it.
fn changed(encoded: &Value) -> Value {
    let defaults = plain(&encode_server_settings(default_server_settings()).unwrap());
    let encoded = plain(encoded);
    let defaults = defaults.as_object().unwrap();
    let encoded = encoded.as_object().unwrap();
    let missing = defaults
        .keys()
        .filter(|key| !encoded.contains_key(*key))
        .map(|key| (key.clone(), json!("<missing>")));
    encoded
        .iter()
        .filter(|(key, value)| defaults.get(*key) != Some(*value))
        .map(|(key, value)| (key.clone(), value.clone()))
        .chain(missing)
        .collect::<Map<_, _>>()
        .into()
}

fn seen(settings: &Value) -> Value {
    changed(&encode_server_settings(settings).unwrap())
}

fn result_of(settings: Result<Settings, SettingsError>) -> Map<String, Value> {
    let result = match settings {
        Ok(settings) => json!({ "settings": seen(&settings) }),
        Err(error) => {
            let mut wire = json!({ "operation": error.operation });
            if let Some(id) = error.provider_instance_id {
                wire["providerInstanceId"] = id.into();
            }
            if let Some(name) = error.environment_variable {
                wire["environmentVariable"] = name.into();
            }
            json!({ "error": wire })
        }
    };
    result.as_object().unwrap().clone()
}

fn made_up(name: &str) -> Option<String> {
    (name == "PATH").then(|| "/made-up".to_owned())
}

struct Case {
    _folder: tempfile::TempDir,
    state_dir: PathBuf,
    log: Arc<Mutex<Log>>,
    service: SettingsService,
}

impl Case {
    fn new(case: &Value, home: &Value) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let state_dir = folder.path().join("userdata");
        write_home(&state_dir, home);
        let database = state_dir.join("statev2.sqlite");
        write_database(&database, case);
        let log = Arc::<Mutex<Log>>::default();
        let service = SettingsService::of(Box::new(Watched {
            files: HomeFiles::open(&state_dir, database).unwrap(),
            log: Arc::clone(&log),
        }));
        Self {
            _folder: folder,
            state_dir,
            log,
            service,
        }
    }

    async fn outside(&self, text: Option<&str>) -> Map<String, Value> {
        let path = self.state_dir.join("settings.json");
        match text {
            Some(text) => std::fs::write(path, text).unwrap(),
            None => std::fs::remove_file(path).unwrap(),
        }
        self.service.0.read_outside_edit();
        result_of(self.service.get().await)
    }

    async fn step(&self, step: &Value) -> Map<String, Value> {
        let service = &self.service;
        if step.get("read").is_some() {
            let settings = service.get().await;
            let mut result = result_of(settings.clone());
            if let Ok(settings) = settings {
                let shown = |new: bool| {
                    let client = SettingsClient {
                        secret_references: new,
                        http_usage_limit_sources: new,
                    };
                    seen(&for_client(&settings, client))
                };
                let clients = json!({ "old": shown(false), "new": shown(true) });
                result.insert("clients".to_owned(), clients);
            }
            return result;
        }
        if let Some(tag) = step["ask"].as_str() {
            let payload = step.get("payload").cloned().unwrap_or_else(|| json!({}));
            let answered = answer(service.clone(), tag, &payload, made_up)
                .expect(tag)
                .await;
            let result = match answered {
                Err(_) => json!({ "died": true }),
                Ok(answer) if tag.starts_with("orchestration") => {
                    json!({ "answer": changed(&answer) })
                }
                Ok(answer) => json!({ "answer": plain(&answer) }),
            };
            return result.as_object().unwrap().clone();
        }
        if let Some(patch) = step.get("update").or(step.get("instance")) {
            let (patch, instance) = if step.get("instance").is_some() {
                let given = step.get("patch").cloned().unwrap_or_else(|| json!({}));
                (given, Some(decode_instance_mutation(patch).unwrap()))
            } else {
                (patch.clone(), None)
            };
            let update = Update {
                patch: decode_server_patch(&patch).unwrap(),
                instance_mutation: instance,
            };
            return result_of(service.update(update).await);
        }
        if let Some(text) = step.get("outside") {
            return self.outside(text.as_str()).await;
        }
        if let Some(name) = step["secret"].as_str() {
            let path = self.state_dir.join("secrets").join(format!("{name}.bin"));
            std::fs::write(path, step["value"].as_str().unwrap()).unwrap();
        } else {
            let failing = step["failing"].as_str().unwrap().to_owned();
            self.log.lock().unwrap().failing = Some(failing);
        }
        Map::new()
    }
}

/// Node drops the keys it does not know with its next write. This server keeps those that are in the
/// file `before` it writes.
fn with_kept_keys(before: Option<&str>, expected: &Value) -> Value {
    const UNKNOWN: [&str; 2] = ["fromLater", "showReasoning"];
    let read = |text: &str| js_json::parse(text.trim_start_matches('\u{feff}'));
    let mut expected = expected.clone();
    let before = before.and_then(read).unwrap_or_default();
    let Some(Value::Object(mut file)) = expected["home"]["file"].as_str().and_then(read) else {
        return expected;
    };
    let kept: Vec<_> = UNKNOWN
        .into_iter()
        .filter(|key| !file.contains_key(*key))
        .filter_map(|key| Some((key.to_owned(), before.get(key)?.clone())))
        .collect();
    if !kept.is_empty() {
        file.extend(kept);
        let text = js_json::stringify_pretty(&Value::Object(file)).unwrap();
        expected["home"]["file"] = json!(format!("{text}\n"));
    }
    expected
}

#[tokio::test]
async fn owns_the_settings_as_node_does() {
    let cases: Vec<Value> = serde_json::from_str(GOLDEN).unwrap();
    for case in &cases {
        let name = case["name"].as_str().unwrap();
        let given = json!({ "file": case["file"], "secrets": case["secrets"] });
        let running = Case::new(case, &given);
        let results = case["results"].as_array().unwrap();
        let mut first = result_of(running.service.get().await);
        first.insert("home".to_owned(), read_home(&running.state_dir));
        let expected = with_kept_keys(case["file"].as_str(), &results[0]);
        assert_eq!(Value::from(first), plain(&expected), "{name}");
        let mut before = expected["home"]["file"].clone();

        let mut changes = running.service.changes();
        let steps = case["steps"].as_array().into_iter().flatten();
        for (step, expected) in steps.zip(&results[1..]) {
            let mut result = running.step(step).await;
            let told = changes.has_changed().unwrap().then(|| {
                let settings = changes.borrow_and_update();
                seen(settings.as_deref().unwrap())
            });
            result.insert("told".to_owned(), told.into_iter().collect());
            result.insert("home".to_owned(), read_home(&running.state_dir));
            let before_step = step.get("outside").unwrap_or(&before);
            let expected = with_kept_keys(before_step.as_str(), expected);
            assert_eq!(Value::from(result), plain(&expected), "{name}: {step}");
            before = expected["home"]["file"].clone();
        }

        let writes = std::mem::take(&mut running.log.lock().unwrap().writes);
        let names: Vec<&String> = writes.iter().map(|(name, _)| name).collect();
        assert_eq!(json!(names), case["writes"], "{name}");

        // Stopped right before each of these writes and started again.
        let restarted = case["restarted"].as_array().into_iter().flatten();
        for ((_, left), expected) in writes.iter().zip(restarted) {
            let before = &expected["before"];
            assert_eq!(*left, expected["left"], "{name}, stopped before {before}");
            let again = Case::new(case, left);
            let mut then = result_of(again.service.get().await);
            then.insert("home".to_owned(), read_home(&again.state_dir));
            let then = Value::from(then);
            assert_eq!(
                then,
                plain(&expected["next"]),
                "{name}, stopped before {before}"
            );
        }
    }
}

async fn next(changes: &mut watch::Receiver<Option<Settings>>) -> Settings {
    let changed = tokio::time::timeout(Duration::from_secs(30), changes.changed()).await;
    changed.expect("no change").unwrap();
    changes.borrow_and_update().clone().unwrap()
}

#[tokio::test]
async fn sees_an_edit_from_outside() {
    let running = Case::new(&json!({}), &json!({ "file": "{}" }));
    let _watch = running.service.start().await.unwrap();
    let mut changes = running.service.changes();
    let path = running.state_dir.join("settings.json");
    // As an editor does that writes another file first.
    let other = running.state_dir.join("other");
    std::fs::write(&other, r#"{ "branchNamePrefix": "edited" }"#).unwrap();
    std::fs::rename(&other, &path).unwrap();
    assert_eq!(next(&mut changes).await["branchNamePrefix"], "edited");
    let settings = running.service.get().await.unwrap();
    assert_eq!(settings["branchNamePrefix"], "edited");
}

#[cfg(unix)]
#[tokio::test]
async fn sees_an_edit_of_the_file_a_link_leads_to() {
    let running = Case::new(&json!({}), &json!({}));
    let folder = running.state_dir.parent().unwrap().join("dotfiles");
    std::fs::create_dir(&folder).unwrap();
    let real = folder.join("ortres.json");
    std::fs::write(&real, "{}").unwrap();
    std::os::unix::fs::symlink(&real, running.state_dir.join("settings.json")).unwrap();
    let _watch = running.service.start().await.unwrap();
    let mut changes = running.service.changes();
    std::fs::write(&real, r#"{ "branchNamePrefix": "edited" }"#).unwrap();
    // The write may be seen before its text is there.
    while next(&mut changes).await["branchNamePrefix"] != "edited" {}
}

#[tokio::test]
async fn says_which_read_of_the_database_failed() {
    let running = Case::new(&json!({}), &json!({}));
    std::fs::remove_file(running.state_dir.join("statev2.sqlite")).unwrap();
    let error = running.service.get().await.unwrap_err();
    assert_eq!(error.operation, "read-provider-history");
}

#[tokio::test]
async fn writes_nothing_while_the_settings_are_held() {
    let running = Case::new(&json!({}), &json!({}));
    let service = &running.service;
    let (before, held) = service.hold().await.unwrap();
    let patch = json!({ "enableProviderUpdateChecks": false });
    let mut updating = pin!(service.update(Update {
        patch: decode_server_patch(&patch).unwrap(),
        instance_mutation: None,
    }));
    assert!(updating.as_mut().now_or_never().is_none());
    assert_eq!(seen(&service.get().await.unwrap()), seen(&before));

    drop(held);
    let saved = soon(updating).await.unwrap();
    assert_eq!(seen(&saved)["enableProviderUpdateChecks"], false);
    assert!(soon(service.hold()).await.is_ok());
}

/// With a made-up driver, whose agent has no on/off choice in the file yet.
#[tokio::test]
async fn builds_and_follows_the_provider_instances() {
    let file = r#"{ "providerInstances": { "noname": { "driver": "noname" } } }"#;
    let running = Case::new(&json!({}), &json!({ "file": file }));
    let _watch = running.service.start().await.unwrap();
    let fixture = Fixture::new();
    let (driver, _up) = no_name(&fixture);
    let service = Arc::new(running.service.clone());
    let (services, scope, _) = hydrate_from(service, HashMap::new(), driver).await;
    let is_on = || {
        let instance = services.registry.get_instance("noname");
        instance.unwrap().enabled
    };
    assert!(is_on());
    let path = running.state_dir.join("settings.json");
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(saved["providerInstances"]["noname"]["enabled"], true);

    let mut changes = services.registry.subscribe_changes();
    let mut edited = saved;
    edited["providerInstances"]["noname"]["enabled"] = json!(false);
    std::fs::write(&path, edited.to_string()).unwrap();
    while is_on() {
        soon(changes.recv()).await.unwrap();
    }
    scope.close().await;
}

#[test]
fn leaves_what_is_not_about_the_settings_to_others() {
    let running = Case::new(&json!({}), &json!({}));
    for tag in ["applySecret", "vcsWriteLease"] {
        let answered = answer(running.service.clone(), tag, &json!({}), made_up);
        assert!(answered.is_none(), "{tag}");
    }
}

#[tokio::test]
async fn keeps_only_the_device_hosts_that_are_other_machines() {
    let home = tempfile::tempdir().unwrap();
    write_home(home.path(), &json!({}));
    let database = home.path().join("statev2.sqlite");
    write_database(&database, &json!({}));
    let service = SettingsService::open(home.path(), database).unwrap();
    let added = json!({ "kind": "ssh", "id": "lab", "label": "Lab", "target": "me@lab.test" });
    for (config, kept) in [(REMOTE, vec!["me@lab.test"]), (THIS_MACHINE, Vec::new())] {
        let (device_hosts, _) = host(config, Value::Null, home.path());
        let about = clients::answer_here(service.clone(), Arc::new(device_hosts));
        let input = json!({ "patch": { "deviceHosts": [added] } });
        let saved = about(UPDATE_SETTINGS, &json!({ "input": input })).unwrap();
        let saved = saved.await.unwrap();
        let hosts = saved["deviceHosts"].as_array().unwrap();
        let targets: Vec<_> = hosts
            .iter()
            .map(|host| host["target"].as_str().unwrap())
            .collect();
        assert_eq!(targets, kept, "{config}");
    }
}

#[test]
fn names_the_file_that_cannot_be_read() {
    let home = tempfile::tempdir().unwrap();
    let file = home.path().join("settings.json");
    std::fs::create_dir(&file).unwrap();
    let service = SettingsService::open(home.path(), home.path().join("statev2.sqlite")).unwrap();
    assert_eq!(
        clients::read_now(&service, SettingsClient::default()),
        Err(json!({
            "_tag": "ServerSettingsError",
            "settingsPath": file.to_str().unwrap(),
            "operation": "read-file",
        }))
    );
}

#[tokio::test]
async fn keeps_keys_written_by_hand() {
    let by_hand = json!({ "kept": "by hand" });
    // `providers` is moved while the file is loaded, which writes it too.
    let file = json!({
        "ownerHandWritten": by_hand,
        "addProjectBaseDirectory": "~/before",
        "providers": { "codex": { "enabled": false } },
    });
    let given = json!({ "file": file.to_string(), "secrets": {} });
    let running = Case::new(&json!({}), &given);
    let saved = || -> Value {
        let path = running.state_dir.join("settings.json");
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    };
    running.service.get().await.unwrap();
    assert_eq!(saved()["ownerHandWritten"], by_hand);
    assert_eq!(saved().get("providers"), None);

    let update = |directory: &str| {
        let patch = json!({
            "addProjectBaseDirectory": directory,
            "cloudSpeechCredentials": { "openai": "fake-new" },
        });
        running.service.update(Update {
            patch: decode_server_patch(&patch).unwrap(),
            instance_mutation: None,
        })
    };
    let settings = update("~/after").await.unwrap();
    assert_eq!(settings.get("ownerHandWritten"), None);
    assert_eq!(saved()["ownerHandWritten"], by_hand);
    assert_eq!(saved()["addProjectBaseDirectory"], "~/after");

    // What the user takes out stays out.
    let mut edited = saved();
    edited.as_object_mut().unwrap().remove("ownerHandWritten");
    std::fs::write(running.state_dir.join("settings.json"), edited.to_string()).unwrap();
    update("~/last").await.unwrap();
    assert_eq!(saved().get("ownerHandWritten"), None);
}

/// What a client is shown of each kind of setting is among the golden cases.
#[tokio::test]
async fn answers_a_client_that_reads_after_a_write() {
    let home = tempfile::tempdir().unwrap();
    write_home(home.path(), &json!({}));
    let database = home.path().join("statev2.sqlite");
    write_database(&database, &json!({}));
    let service = SettingsService::open(home.path(), database).unwrap();
    let mut changes = service.changes();
    let device_hosts = Arc::new(DeviceTestHost::new(home.path()));
    let about = clients::answer_here(service, device_hosts);
    let ask = |tag: &str, input: Value| {
        let client = json!({
            "secretReferences": true,
            "httpUsageLimitSources": true,
            "input": input,
        });
        about(tag, &client).unwrap()
    };
    let before = ask(GET_SETTINGS, Value::Null).await.unwrap();
    assert_eq!(before["enableProviderUpdateChecks"], true);

    let patch = json!({ "patch": { "enableProviderUpdateChecks": false } });
    let saved = ask(UPDATE_SETTINGS, patch).await.unwrap();
    assert_eq!(saved["enableProviderUpdateChecks"], false);
    assert!(soon(changes.changed()).await.is_ok());
    assert_eq!(ask(GET_SETTINGS, Value::Null).await, Ok(saved));
    assert!(about("server.getConfig", &json!({})).is_none());
}

fn managed_policy() -> ManagedPolicy {
    crate::policy::managed_policy::from_document(
        "/test/policy.json",
        Some(json!({
            "schemaVersion": 1,
            "organization": "Example Corp",
            "settings": {
                "storageCleanup.logsAfterDays": { "value": 30, "locked": true },
                "enablePreviewTunnel": { "value": true },
            },
            "limits": { "providers": { "allowedDrivers": ["claudeAgent"] } },
        })),
        "linux",
    )
    .unwrap()
}

fn service_with_policy(
    home: &Value,
    policy: ManagedPolicy,
) -> (tempfile::TempDir, SettingsService) {
    let folder = tempfile::tempdir().unwrap();
    let state_dir = folder.path().join("userdata");
    write_home(&state_dir, home);
    let database = state_dir.join("statev2.sqlite");
    write_database(&database, &json!({}));
    let service =
        SettingsService::open_with_policy(&state_dir, database, Some(Arc::new(policy))).unwrap();
    (folder, service)
}

#[tokio::test]
async fn applies_the_managed_policy_to_settings_and_providers() {
    let (_folder, service) = service_with_policy(
        &json!({ "file": r#"{"storageCleanup":{"logsAfterDays":7}}"#, "secrets": {} }),
        managed_policy(),
    );
    let settings = service.get().await.unwrap();
    assert_eq!(settings["storageCleanup"]["logsAfterDays"], json!(30));
    assert_eq!(settings["enablePreviewTunnel"], json!(true));
    assert_eq!(settings["textGenerators"], json!({}));
    let summary = service.managed_policy_summary();
    assert_eq!(
        summary.as_ref().unwrap()["organization"],
        json!("Example Corp")
    );
    assert!(
        crate::policy::managed_providers::disallowed_driver_reason(summary.as_ref(), "codex")
            .is_some()
    );
    assert!(
        crate::policy::managed_providers::disallowed_driver_reason(summary.as_ref(), "claudeAgent")
            .is_none()
    );
}

#[tokio::test]
async fn refuses_writes_a_managed_policy_locks_or_does_not_allow() {
    let (_folder, service) = service_with_policy(&json!({}), managed_policy());
    let locked = Update {
        patch: json!({ "storageCleanup": { "logsAfterDays": 9 } })
            .as_object()
            .unwrap()
            .clone(),
        instance_mutation: None,
    };
    let locked = service.update(locked).await.unwrap_err();
    assert_eq!(locked.operation, "write-managed-setting");

    let disallowed = Update {
        patch:
            json!({ "providerInstances": { "my-codex": { "driver": "codex", "enabled": true } } })
                .as_object()
                .unwrap()
                .clone(),
        instance_mutation: None,
    };
    let disallowed = service.update(disallowed).await.unwrap_err();
    assert_eq!(disallowed.operation, "use-disallowed-provider");
    assert_eq!(disallowed.provider_instance_id.as_deref(), Some("my-codex"));

    let allowed = Update {
        patch: json!({ "enableProviderUpdateChecks": false })
            .as_object()
            .unwrap()
            .clone(),
        instance_mutation: None,
    };
    let saved = service.update(allowed).await.unwrap();
    assert_eq!(saved["enableProviderUpdateChecks"], json!(false));
}
