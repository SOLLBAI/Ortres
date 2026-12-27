//! `orchestration.getThreadFamily`, `orchestration.getArchivedShellSnapshot` and
//! `orchestration.getOlderSettledThreads`, ported from `readOmittableShellRows`,
//! `getOrchestrationV2ArchivedShellSnapshot` and the handlers in `apps/server/src/ws.ts`, with
//! `loadShellSnapshotParts` and `loadOlderSettledThreadsPage` in
//! `apps/server/src/orchestration-v2/ShellStream.ts`. The shells come from
//! `ortres_store::shell_snapshot` (O38).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use ortres_store::shell_snapshot::get_shell_snapshot;
use ortres_store::shell_thread_rows::{ShellLocation, ShellRowOptions};
use rusqlite::Connection;
use serde_json::{Map, Value, json};

use crate::older_settled::{self, Query};
use crate::project::project_enrichment_service::RepositoryIdentityResolver;

const SAVEPOINT: &str = "ortresd_shell_snapshot_rpc";
/// `enrichProjectShells`' concurrency.
const IDENTITY_CONCURRENCY: usize = 16;
/// Longer than git needs on a slow disk, shorter than a user waits for a folder that hangs.
const IDENTITY_TIMEOUT: Duration = Duration::from_secs(3);

/// One read transaction around `read`, like `sql.withTransaction` in `loadShellSnapshotParts`.
fn in_read_transaction<T>(connection: &Connection, read: impl FnOnce() -> Option<T>) -> Option<T> {
    connection
        .execute_batch(&format!("SAVEPOINT {SAVEPOINT}"))
        .ok()?;
    let result = read();
    let released = connection
        .execute_batch(&format!("RELEASE {SAVEPOINT}"))
        .is_ok();
    if released { result } else { None }
}

fn shells(snapshot: &Value, key: &str) -> Option<Vec<Value>> {
    snapshot.get(key)?.as_array().cloned()
}

/// `getThreadFamily`: `readOmittableShellRows({ familyOf: threadId })`. `None` hands the request
/// to Node (a failed read or a payload the shell read cannot decode).
pub fn thread_family(connection: &Connection, thread_id: &str) -> Option<Value> {
    let options = ShellRowOptions {
        location: Some(ShellLocation::Active),
        family_of: Some(thread_id.to_owned()),
        ..ShellRowOptions::default()
    };
    let (snapshot, snapshot_sequence) = in_read_transaction(connection, || {
        let snapshot = get_shell_snapshot(connection, &options)?;
        Some((
            snapshot,
            older_settled::latest_application_sequence(connection)?,
        ))
    })?;
    Some(json!({
        "snapshotSequence": snapshot_sequence,
        "threads": shells(&snapshot, "threads")?,
    }))
}

/// `getArchivedShellSnapshot` before `add_repository_identities`: every project's
/// `repositoryIdentity` is still null.
pub fn archived_shell_snapshot(connection: &Connection) -> Option<Value> {
    let options = ShellRowOptions {
        location: Some(ShellLocation::Archive),
        ..ShellRowOptions::default()
    };
    let (snapshot, projects, snapshot_sequence) = in_read_transaction(connection, || {
        let snapshot = get_shell_snapshot(connection, &options)?;
        let projects = crate::project_shells::list_shells(connection, None)?;
        Some((
            snapshot,
            projects,
            older_settled::latest_application_sequence(connection)?,
        ))
    })?;
    let mut answer = Map::new();
    answer.insert(
        "schemaVersion".to_owned(),
        snapshot.get("schemaVersion")?.clone(),
    );
    answer.insert(
        "snapshotSequence".to_owned(),
        Value::from(snapshot_sequence),
    );
    answer.insert("projects".to_owned(), Value::Array(projects));
    answer.insert(
        "threads".to_owned(),
        Value::Array(shells(&snapshot, "archivedThreads")?),
    );
    Some(Value::Object(answer))
}

/// `enrichProjectShells`. Node answers null for an identity it is still looking up; this waits for
/// it instead, since the client asks only once. `None` hands the request to Node: there is no
/// resolver, or a folder took too long. That lookup goes on, so a later request finds it cached.
pub async fn add_repository_identities(
    mut answer: Value,
    resolver: Option<Arc<dyn RepositoryIdentityResolver>>,
) -> Option<Value> {
    let projects = answer.get_mut("projects")?.as_array_mut()?;
    if projects.is_empty() {
        return Some(answer);
    }
    let resolver = resolver?;
    let roots: Vec<String> = projects
        .iter()
        .map(|project| Some(project.get("workspaceRoot")?.as_str()?.to_owned()))
        .collect::<Option<_>>()?;
    let lookups = roots.into_iter().map(|root| {
        let resolver = Arc::clone(&resolver);
        async move {
            let lookup = tokio::spawn(async move { resolver.resolve(&root, false).await });
            tokio::time::timeout(IDENTITY_TIMEOUT, lookup).await.ok()
        }
    });
    let identities: Vec<_> = futures::stream::iter(lookups)
        .buffered(IDENTITY_CONCURRENCY)
        .collect()
        .await;
    for (project, identity) in projects.iter_mut().zip(identities) {
        // A failed lookup reads as null, as `availableValue` does.
        let identity = identity?.ok().and_then(Result::ok).flatten();
        project["repositoryIdentity"] = identity.unwrap_or(Value::Null);
    }
    Some(answer)
}

/// `getOlderSettledThreads`: `loadOlderSettledThreadsPage`. A listing without thread ids is
/// O3's empty answer; otherwise the listed active shells come back in listing order.
pub fn older_settled_page(connection: &Connection, query: &Query) -> Option<Value> {
    let read = in_read_transaction(connection, || {
        let listing = older_settled::list(connection, query)?;
        if listing.thread_ids.is_empty() {
            return Some(Err(older_settled::answer(connection, query)?));
        }
        let options = ShellRowOptions {
            location: Some(ShellLocation::Active),
            thread_ids: Some(listing.thread_ids.clone()),
            ..ShellRowOptions::default()
        };
        let snapshot = get_shell_snapshot(connection, &options)?;
        let snapshot_sequence = older_settled::latest_application_sequence(connection)?;
        Some(Ok((listing, snapshot, snapshot_sequence)))
    })?;
    let (listing, snapshot, snapshot_sequence) = match read {
        Err(empty_page) => return Some(empty_page),
        Ok(read) => read,
    };
    let order: HashMap<&str, usize> = listing
        .thread_ids
        .iter()
        .enumerate()
        .map(|(index, id)| (id.as_str(), index))
        .collect();
    let mut threads = shells(&snapshot, "threads")?;
    // `toSorted` is stable; every shell read here was listed.
    let position = |shell: &Value| {
        shell
            .get("id")
            .and_then(Value::as_str)
            .and_then(|id| order.get(id).copied())
    };
    if threads.iter().any(|shell| position(shell).is_none()) {
        return None;
    }
    threads.sort_by_key(|shell| position(shell).unwrap_or(usize::MAX));
    let counts: Vec<Value> = listing
        .counts
        .iter()
        .map(|(project_id, count)| json!({ "projectId": project_id, "count": count }))
        .collect();
    Some(json!({
        "snapshotSequence": snapshot_sequence,
        "threads": threads,
        "counts": counts,
    }))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    const FIXTURES: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/golden/shell_snapshot"
    );

    fn fixture(name: &str) -> String {
        std::fs::read_to_string(format!("{FIXTURES}/{name}")).unwrap()
    }

    fn open(world: &str) -> Connection {
        let connection = Connection::open_in_memory().unwrap();
        connection.execute_batch(&fixture("schema.sql")).unwrap();
        connection
            .execute_batch(&fixture(&format!("{world}.sql")))
            .unwrap();
        connection
    }

    /// Node's answers for the world, keyed `archived`, `family:<id>` and `older:<case>`.
    fn answers(world: &str) -> Map<String, Value> {
        let text = fixture(&format!("{world}_rpcs.json"));
        serde_json::from_str::<Value>(&text)
            .unwrap()
            .as_object()
            .unwrap()
            .clone()
    }

    fn render(value: &Value) -> String {
        serde_json::to_string(value).unwrap()
    }

    fn check_world(world: &str) {
        let connection = open(world);
        for (key, expected) in answers(world) {
            let actual = if key == "archived" {
                archived_shell_snapshot(&connection).unwrap()
            } else if let Some(thread_id) = key.strip_prefix("family:") {
                thread_family(&connection, thread_id).unwrap()
            } else {
                let query = older_settled::parse_input(&expected["input"]).unwrap();
                let actual = older_settled_page(&connection, &query).unwrap();
                assert_eq!(
                    render(&actual),
                    render(&expected["output"]),
                    "{world} {key}"
                );
                continue;
            };
            assert_eq!(render(&actual), render(&expected), "{world} {key}");
        }
    }

    #[test]
    fn shell_snapshot_rpcs_world_matches_node() {
        check_world("world");
    }

    #[test]
    fn shell_snapshot_rpcs_world2_matches_node() {
        check_world("world2");
    }

    #[test]
    fn shell_snapshot_rpcs_older_settled_matches_node() {
        check_world("world3");
    }

    #[test]
    fn shell_snapshot_rpcs_older_settled_lists_in_listing_order() {
        let connection = open("world3");
        let query = older_settled::parse_input(&json!({
            "before": { "settledAt": "2026-01-02T00:00:00.000Z" },
            "limit": 10
        }))
        .unwrap();
        let page = older_settled_page(&connection, &query).unwrap();
        let ids: Vec<&str> = page["threads"]
            .as_array()
            .unwrap()
            .iter()
            .map(|shell| shell["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["s2", "s3", "s1"]);
        assert_eq!(page["counts"], json!([]));
    }

    #[test]
    fn shell_snapshot_rpcs_empty_page_is_o3_answer() {
        let connection = open("world3");
        for payload in [
            json!({ "before": { "settledAt": "2026-01-02T00:00:00.000Z" }, "limit": 0 }),
            json!({ "before": { "settledAt": "2025-01-01T00:00:00.000Z" }, "limit": 5 }),
            json!({ "before": { "settledAt": "2026-01-02T00:00:00.000Z" }, "projectIds": [], "limit": 5 }),
        ] {
            let query = older_settled::parse_input(&payload).unwrap();
            assert_eq!(
                older_settled_page(&connection, &query),
                older_settled::answer(&connection, &query),
            );
        }
    }

    const PROJECTS: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/golden/archived_projects"
    );

    fn git(cwd: &std::path::Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(cwd)
            .args(args)
            .envs(git_env())
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    /// This machine's own git config must not rewrite the remotes.
    fn git_env() -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
        std::env::vars_os()
            .filter(|(name, _)| !name.to_string_lossy().to_uppercase().starts_with("GIT_"))
            .chain([
                ("GIT_CONFIG_GLOBAL".into(), "/dev/null".into()),
                ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
            ])
            .collect()
    }

    fn resolver() -> Arc<crate::project::repository_identity::RepositoryIdentityResolver> {
        use crate::project::repository_identity::{RepositoryIdentityResolverOptions, make};
        let options = RepositoryIdentityResolverOptions {
            env: Some(git_env()),
            ..RepositoryIdentityResolverOptions::default()
        };
        Arc::new(make(options).unwrap())
    }

    /// The repositories of `cases.json`, and the database Node stored for the projects on them.
    fn project_world() -> (tempfile::TempDir, String, Connection) {
        let dir = tempfile::tempdir().unwrap();
        let root = ortres_fs::read_file::node_realpath(&dir.path().to_string_lossy()).unwrap();
        let read = |name: &str| std::fs::read_to_string(format!("{PROJECTS}/{name}")).unwrap();
        let cases: Value = serde_json::from_str(&read("cases.json")).unwrap();
        for repository in cases["repositories"].as_array().unwrap() {
            let path = std::path::Path::new(&root).join(repository["folder"].as_str().unwrap());
            std::fs::create_dir(&path).unwrap();
            for folder in repository["folders"].as_array().into_iter().flatten() {
                std::fs::create_dir(path.join(folder.as_str().unwrap())).unwrap();
            }
            if repository["git"] == false {
                continue;
            }
            git(&path, &["init", "-q"]);
            for remote in repository["remotes"].as_array().unwrap() {
                let (name, url) = (remote[0].as_str().unwrap(), remote[1].as_str().unwrap());
                git(&path, &["remote", "add", name, url]);
            }
        }
        let connection = Connection::open_in_memory().unwrap();
        connection.execute_batch(&fixture("schema.sql")).unwrap();
        connection
            .execute_batch(&read("world.sql").replace("<repos>", &root))
            .unwrap();
        (dir, root, connection)
    }

    #[tokio::test]
    async fn shell_snapshot_rpcs_archived_with_projects_matches_node() {
        let (_dir, root, connection) = project_world();
        let answer = archived_shell_snapshot(&connection).unwrap();
        let actual = add_repository_identities(answer, Some(resolver()))
            .await
            .unwrap();
        let escaped = render(&json!(root));
        let slashed = |text: &str| text.replace("\\\\", "/");
        let actual =
            slashed(&render(&actual)).replace(&slashed(escaped.trim_matches('"')), "<repos>");
        let expected = std::fs::read_to_string(format!("{PROJECTS}/node.json")).unwrap();
        // Compared as rendered, so that the order of the keys counts too.
        let expected: Value = serde_json::from_str(&expected).unwrap();
        assert_eq!(actual, render(&expected));
    }

    #[tokio::test]
    async fn shell_snapshot_rpcs_archived_asks_git_again_once_forgotten() {
        let (_dir, root, connection) = project_world();
        let resolver = resolver();
        let origin = async || {
            let answer = archived_shell_snapshot(&connection).unwrap();
            let answer = add_repository_identities(answer, Some(resolver.clone()))
                .await
                .unwrap();
            let project = answer["projects"]
                .as_array()
                .unwrap()
                .iter()
                .find(|project| project["id"] == "github")
                .unwrap()
                .clone();
            (
                project["repositoryIdentity"]["canonicalKey"].clone(),
                project["workspaceRoot"].as_str().unwrap().to_owned(),
            )
        };
        let (key, folder) = origin().await;
        assert_eq!(key, "github.com/example/one");
        let path = std::path::Path::new(&root).join("github");
        let moved = "https://github.com/example/two.git";
        git(&path, &["remote", "set-url", "origin", moved]);
        assert_eq!(origin().await.0, "github.com/example/one");
        resolver.forget(&folder);
        assert_eq!(origin().await.0, "github.com/example/two");
    }

    struct Hanging;

    impl RepositoryIdentityResolver for Hanging {
        fn resolve<'a>(
            &'a self,
            _workspace_root: &'a str,
            _refresh: bool,
        ) -> futures::future::BoxFuture<'a, Result<Option<Value>, String>> {
            Box::pin(std::future::pending())
        }
    }

    #[tokio::test(start_paused = true)]
    async fn shell_snapshot_rpcs_archived_hands_back_without_the_identities() {
        let answer = json!({ "projects": [{ "workspaceRoot": "/repo" }], "threads": [] });
        assert_eq!(add_repository_identities(answer.clone(), None).await, None);
        let hanging = Some(Arc::new(Hanging) as Arc<dyn RepositoryIdentityResolver>);
        assert_eq!(add_repository_identities(answer, hanging).await, None);
        let empty = json!({ "projects": [], "threads": [] });
        assert_eq!(
            add_repository_identities(empty.clone(), None).await,
            Some(empty)
        );
    }
}
