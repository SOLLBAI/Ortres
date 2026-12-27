#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! `layerTest`: a project service on a migrated in-memory database.

use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use ortres_fs::read_file::node_realpath;
use ortres_orchestration::event_sink::sql_context::{self, EventSinkOptions};
use ortres_orchestration::legacy_legacy_v1_thread_importer::chunks;
use ortres_orchestration::thread_command_executor;
use ortres_shared::server_settings_pick_override_keys::apply_server_settings_patch;
use ortres_store::thread_pull_requests::{ChangeRequestHosts, ChangeRequestLink};
use serde_json::{Map, json};
use tokio::sync::Notify;

use super::super::project_enrichment_service::{
    self, FaviconResolver, RepositoryIdentity, RepositoryIdentityResolver,
};
use super::super::project_favicon_resolver::ProjectFaviconResolutionError;
use super::*;

pub struct NoHosts;

impl ChangeRequestHosts for NoHosts {
    fn parse_change_request_url(&self, _url: &str) -> Option<ChangeRequestLink> {
        None
    }

    fn canonical_repository_key(&self, key: &str) -> String {
        key.to_owned()
    }

    fn has_repository_key(&self, _key: &str) -> bool {
        false
    }
}

/// The schema and rows Node's migrations leave behind.
pub(crate) fn database() -> Connection {
    let schema: Value = serde_json::from_str(include_str!(
        "../../../../../fixtures/golden/orchestration_writes/schema.json"
    ))
    .unwrap();
    let connection = Connection::open_in_memory().unwrap();
    for statement in schema["statements"].as_array().unwrap() {
        connection
            .execute_batch(statement.as_str().unwrap())
            .unwrap();
    }
    for (table, rows) in schema["rows"].as_object().unwrap() {
        if table.starts_with("orchestration_v2_message_search") {
            continue;
        }
        for cells in rows.as_object().unwrap().values() {
            let cells: Vec<_> = (cells.as_array().unwrap().iter())
                .map(|cell| cell.as_str().unwrap())
                .collect();
            let insert = format!("INSERT INTO \"{table}\" VALUES ({})", cells.join(", "));
            connection.execute_batch(&insert).unwrap();
        }
    }
    connection
}

/// `ServerSettings.layerTest()`.
#[derive(Default)]
pub struct TestSettings(Mutex<Map<String, Value>>);

impl TestSettings {
    pub fn update(&self, patch: Value) {
        let mut settings = self.0.lock().unwrap();
        *settings = apply_server_settings_patch(&settings, patch.as_object().unwrap());
    }

    pub fn overrides(&self, project_id: &str) -> Option<Value> {
        let settings = self.0.lock().unwrap();
        let entry = settings.get("projectSettingsOverrides")?.get(project_id)?;
        Some(entry.clone())
    }
}

impl ServerSettingsService for TestSettings {
    fn get_settings(&self) -> BoxFuture<'_, Result<Value, Value>> {
        Box::pin(async { Ok(Value::Object(self.0.lock().unwrap().clone())) })
    }

    fn update_settings(&self, patch: Value) -> BoxFuture<'_, Result<Value, Value>> {
        Box::pin(async {
            self.update(patch);
            self.get_settings().await
        })
    }
}

type Answer = Box<dyn Fn(&str) -> Option<Value> + Send + Sync>;
type IconAnswer =
    Box<dyn Fn(&str) -> Result<Option<String>, ProjectFaviconResolutionError> + Send + Sync>;

pub struct Repositories(pub Answer);

impl RepositoryIdentityResolver for Repositories {
    fn resolve<'a>(
        &'a self,
        workspace_root: &'a str,
        _refresh: bool,
    ) -> BoxFuture<'a, Result<Option<RepositoryIdentity>, String>> {
        Box::pin(async move { Ok((self.0)(workspace_root)) })
    }
}

pub struct Icons(pub IconAnswer);

impl FaviconResolver for Icons {
    fn resolve_path<'a>(
        &'a self,
        workspace_root: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, ProjectFaviconResolutionError>> {
        Box::pin(async move { (self.0)(workspace_root) })
    }

    fn invalidate(&self, _workspace_root: &str) {}
}

pub fn identity(canonical_key: String, workspace_root: &str) -> Option<Value> {
    Some(json!({
        "canonicalKey": canonical_key,
        "locator": {
            "source": "git-remote",
            "remoteName": "origin",
            "remoteUrl": format!("https://{canonical_key}.git"),
        },
        "rootPath": workspace_root,
    }))
}

/// `layerMetadata`.
pub fn metadata() -> (Arc<Repositories>, Arc<Icons>) {
    (
        Arc::new(Repositories(Box::new(|root| {
            let name = root.rsplit('/').next().unwrap_or_default();
            identity(format!("github.com/t3tools/{name}"), root)
        }))),
        Arc::new(Icons(Box::new(|root| {
            Ok(Some(format!("{root}/favicon.svg")))
        }))),
    )
}

/// The `thread.created` event of a thread without a branch.
pub fn native_thread_created(project_id: &str, thread_id: &str) -> Value {
    let created_at = "2026-01-01T00:00:00.000Z";
    json!({
        "id": format!("created:{thread_id}"),
        "type": "thread.created",
        "threadId": thread_id,
        "providerInstanceId": "codex",
        "occurredAt": created_at,
        "payload": {
            "createdBy": "user",
            "creationSource": "web",
            "id": thread_id,
            "projectId": project_id,
            "title": thread_id,
            "providerInstanceId": "codex",
            "modelSelection": { "instanceId": "codex", "model": "gpt-5" },
            "runtimeMode": "full-access",
            "interactionMode": "default",
            "branch": null,
            "worktreePath": null,
            "activeProviderThreadId": null,
            "lineage": {
                "parentThreadId": null,
                "relationshipToParent": null,
                "rootThreadId": thread_id,
            },
            "forkedFrom": null,
            "createdAt": created_at,
            "updatedAt": created_at,
            "archivedAt": null,
            "settledOverride": null,
            "settledAt": null,
            "lastVisitedAt": null,
            "deletedAt": null,
        },
    })
}

/// A project service's dependencies and what a test looks at behind them.
pub struct Fixture {
    pub deps: ProjectServiceDeps,
    pub sink: Arc<SqlEventSink>,
    pub settings: Arc<TestSettings>,
    pub clock: Arc<AtomicI64>,
    /// Every root normalized, with `createIfMissing`.
    pub normalized_roots: Arc<Mutex<Vec<(String, bool)>>>,
}

impl Fixture {
    pub fn new() -> Self {
        let (repositories, icons) = metadata();
        Self::with_metadata(repositories, icons)
    }

    pub fn with_metadata(
        repositories: Arc<dyn RepositoryIdentityResolver>,
        icons: Arc<dyn FaviconResolver>,
    ) -> Self {
        let clock = Arc::new(AtomicI64::new(0));
        let now: Clock = {
            let clock = Arc::clone(&clock);
            Arc::new(move || clock.load(Ordering::SeqCst))
        };
        let sql = SqlClient::new(database());
        let sink = Arc::new(sql_context::layer(
            sql.clone(),
            EventSinkOptions {
                hosts: Arc::new(NoHosts),
                now: Arc::clone(&now),
                batch_provider_commits: true,
                is_viewed: Arc::new(|_| false),
            },
        ));
        let settings = Arc::new(TestSettings::default());
        let normalized_roots = Arc::new(Mutex::new(Vec::new()));
        let deps = ProjectServiceDeps {
            legacy_importer: Arc::new(chunks::layer(
                sql.clone(),
                Arc::clone(&sink),
                Arc::new(NoHosts),
                Arc::clone(&now),
            )),
            sql,
            event_sink: Arc::clone(&sink) as Arc<dyn ProjectEventSink>,
            thread_commands: Arc::new(thread_command_executor::layer()),
            project_enrichment: Arc::new(project_enrichment_service::layer(repositories, icons)),
            server_settings: Arc::clone(&settings) as Arc<dyn ServerSettingsService>,
            normalize_workspace_root: {
                let roots = Arc::clone(&normalized_roots);
                Arc::new(move |root, create| {
                    roots.lock().unwrap().push((root.to_owned(), create));
                    Ok(root.strip_suffix('/').unwrap_or(root).to_owned())
                })
            },
            now,
            worktrees_dir: "/work/worktrees".to_owned(),
            home_directory: "/work/home".to_owned(),
            is_windows: false,
        };
        Self {
            deps,
            sink,
            settings,
            clock,
            normalized_roots,
        }
    }

    pub fn service(&self) -> ProjectService {
        make(self.deps.clone())
    }

    pub fn service_over(&self, event_sink: Arc<dyn ProjectEventSink>) -> ProjectService {
        make(ProjectServiceDeps {
            event_sink,
            ..self.deps.clone()
        })
    }

    pub fn set_time(&self, iso: &str) {
        let millis = ortres_store::payload_scalars::iso_millis(iso).unwrap();
        self.clock.store(millis, Ordering::SeqCst);
    }

    pub async fn execute(&self, statements: &str) {
        self.deps
            .sql
            .run(|connection| connection.execute_batch(statements))
            .await
            .unwrap();
    }

    /// Every row as its columns' JSON values, in order.
    pub async fn rows(&self, query: &str) -> Vec<Vec<Value>> {
        use rusqlite::types::ValueRef;
        self.deps
            .sql
            .run(|connection| {
                let mut statement = connection.prepare(query).unwrap();
                let columns = statement.column_count();
                let rows = statement
                    .query_map([], |row| {
                        (0..columns)
                            .map(|column| {
                                Ok(match row.get_ref(column)? {
                                    ValueRef::Null => Value::Null,
                                    ValueRef::Integer(number) => json!(number),
                                    ValueRef::Text(text) => json!(String::from_utf8_lossy(text)),
                                    other => panic!("unexpected column {other:?}"),
                                })
                            })
                            .collect()
                    })
                    .unwrap();
                rows.collect::<Result<_, _>>().unwrap()
            })
            .await
    }
}

/// `gatedSink`: holds back the project commits `held` picks until `release`, and tells `reached`
/// that one got there. `settled` hears of each commit `watched` picks, however it ended.
pub struct GatedSink {
    pub sink: Arc<SqlEventSink>,
    pub held: fn(&CommitProjectCommandInput) -> bool,
    pub watched: fn(&CommitProjectCommandInput) -> bool,
    pub reached: Notify,
    pub release: Notify,
    pub settled: Notify,
}

impl GatedSink {
    pub fn new(fixture: &Fixture, held: fn(&CommitProjectCommandInput) -> bool) -> Self {
        Self {
            sink: Arc::clone(&fixture.sink),
            held,
            watched: |_| false,
            reached: Notify::new(),
            release: Notify::new(),
            settled: Notify::new(),
        }
    }
}

impl ProjectEventSink for GatedSink {
    fn commit_project_command(
        &self,
        input: CommitProjectCommandInput,
    ) -> BoxFuture<'_, Result<CommitProjectCommandResult, EventSinkWriteError>> {
        Box::pin(async move {
            if (self.held)(&input) {
                self.reached.notify_one();
                self.release.notified().await;
            }
            let watched = (self.watched)(&input);
            let committed = self.sink.commit_project_command(input).await;
            if watched {
                self.settled.notify_one();
            }
            committed
        })
    }

    fn commit_rejected_project_command(
        &self,
        input: CommitRejectedProjectCommandInput,
    ) -> BoxFuture<'_, Result<ProjectCommandReceiptV2, EventSinkWriteError>> {
        Box::pin(self.sink.commit_rejected_project_command(input))
    }

    fn commit_command(
        &self,
        input: CommitCommandInput,
    ) -> BoxFuture<'_, Result<CommitCommandResult, EventSinkWriteError>> {
        Box::pin(self.sink.commit_command(input))
    }
}

/// Lets the other tasks run until `reached`, for a state no notification tells of.
pub async fn until(reached: impl Fn() -> bool) {
    let waiting = async {
        while !reached() {
            tokio::task::yield_now().await;
        }
    };
    (tokio::time::timeout(Duration::from_secs(30), waiting).await).expect("the state is reached");
}

pub fn temp_directory(prefix: &str) -> (tempfile::TempDir, String) {
    let folder = tempfile::Builder::new().prefix(prefix).tempdir().unwrap();
    let path = node_realpath(folder.path().to_str().unwrap()).unwrap();
    (folder, path)
}

/// `path` with the separators of this host, as the code under test returns paths.
pub fn native(path: String) -> String {
    path.replace('/', std::path::MAIN_SEPARATOR_STR)
}

/// Runs git with an identity and no configuration of this machine's.
pub fn git(cwd: impl AsRef<Path>, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(cwd.as_ref())
        .args(["-c", "user.email=t@t", "-c", "user.name=t"])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}
