//! Repeats what Node's service asked for and dispatched, minute by minute
//! (`rust/fixtures/golden/thread_pull_requests`).

use std::path::Path;

use pretty_assertions::assert_eq;
use tokio::sync::{Notify, mpsc};
use tokio::time::{Instant, sleep, sleep_until};

use super::*;
use crate::forge::source_control_definitions::registry::built_in_source_control_definitions;

const BASE: &str = "2026-11-12T12:00:00.000Z";
const MINUTE: Duration = Duration::from_secs(60);

struct World {
    state: Mutex<Value>,
    calls: Mutex<Vec<Value>>,
    started: Instant,
    released: Notify,
}

struct Fake(Arc<World>);

fn failure<T>() -> Answer<T> {
    Err("made-up failure".to_owned())
}

/// What the recording has under `key`: null for none, "fail" for a failure.
fn answer(value: &Value) -> Answer<Option<Value>> {
    if value == "fail" {
        return failure();
    }
    Ok(Some(value.clone()).filter(|value| !value.is_null()))
}

impl World {
    fn state(&self) -> MutexGuard<'_, Value> {
        self.state.lock().unwrap()
    }

    fn log(&self, call: Value) {
        self.calls.lock().unwrap().push(call);
    }

    fn take_calls(&self) -> Value {
        Value::Array(std::mem::take(&mut *self.calls.lock().unwrap()))
    }

    fn is_failing(&self, what: &str) -> bool {
        list(&self.state(), "failing").iter().any(|it| it == what)
    }

    async fn look_up(&self, key: &str, fresh: bool) -> Answer<Option<Value>> {
        loop {
            let released = self.released.notified();
            if self.state()["held"] != key {
                break;
            }
            released.await;
        }
        let state = self.state();
        let confirmed = state["confirmed"].get(key).filter(|_| fresh);
        answer(confirmed.unwrap_or(&state["branches"][key]))
    }

    fn dispatched(&self, command: &Value) -> Answer<()> {
        let mut state = self.state();
        let text = command.to_string();
        let mut refused = list(&state, "refusedCommands").iter();
        if refused.any(|it| text.contains(it.as_str().unwrap())) {
            return failure();
        }
        let threads = state["threads"].as_array_mut().unwrap();
        let mut threads = threads.iter_mut();
        let thread = threads.find(|thread| thread["id"] == command["threadId"]);
        let thread = thread.unwrap();
        if command["type"] == "thread.pull-request.sync" {
            thread["branchPullRequest"] = command["branchPullRequest"].clone();
            if let Some(linked) = command.get("linkedPullRequest") {
                thread["linkedPullRequest"] = linked.clone();
            }
        } else {
            let links = thread["pullRequests"].as_array_mut().unwrap();
            links.push(json!({
                "host": command["host"],
                "repository": command["repository"],
                "number": command["number"],
                "url": command["url"],
                "source": command["source"],
            }));
        }
        Ok(())
    }
}

fn now<'a, T: Send + 'a>(value: T) -> BoxFuture<'a, T> {
    std::future::ready(value).boxed()
}

impl Host for Fake {
    /// Whole minutes, as the clock of the recording stands still between them.
    fn now_ms(&self) -> i64 {
        let minutes = self.0.started.elapsed().as_secs() / 60;
        iso_millis(BASE).unwrap() + i64::try_from(minutes).unwrap() * 60_000
    }

    fn uuid(&self) -> String {
        "uuid".to_owned()
    }

    fn snapshot<'a>(
        &'a self,
        thread_id: Option<&'a str>,
        unsettled_only: bool,
    ) -> BoxFuture<'a, Answer<Value>> {
        self.0.log(json!(["snapshot", thread_id, unsettled_only]));
        if self.0.is_failing("snapshot") {
            return now(failure());
        }
        let threads: Vec<Value> = list(&self.0.state(), "threads")
            .iter()
            .filter(|thread| thread_id.is_none_or(|id| thread["id"] == id))
            .filter(|thread| !unsettled_only || !is_settled(thread))
            .cloned()
            .collect();
        now(Ok(json!({ "snapshotSequence": 5, "threads": threads })))
    }

    fn changed_repositories<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Answer<Vec<ChangedRepository>>> {
        self.0.log(json!(["scopes", thread_id]));
        let state = self.0.state();
        let scopes = &state["scopes"][thread_id];
        if scopes == "fail" {
            return now(failure());
        }
        let scopes = scopes.as_array().into_iter().flatten();
        let scopes = scopes.filter_map(|scope| {
            Some(ChangedRepository {
                path: scope[0].as_str()?.to_owned(),
                cwd: scope[1].as_str()?.to_owned(),
            })
        });
        now(Ok(scopes.collect()))
    }

    fn projects(&self) -> BoxFuture<'_, Answer<Vec<Value>>> {
        if self.0.is_failing("projects") {
            return now(failure());
        }
        now(Ok(list(&self.0.state(), "projects").to_vec()))
    }

    fn project<'a>(&'a self, project_id: &'a str) -> BoxFuture<'a, Answer<Option<Value>>> {
        self.0.log(json!(["project", project_id]));
        let state = self.0.state();
        if let Some(current) = state["currentProjects"].get(project_id) {
            return now(answer(current));
        }
        let mut projects = list(&state, "projects").iter();
        now(Ok(projects.find(|it| it["id"] == project_id).cloned()))
    }

    fn identity<'a>(
        &'a self,
        workspace_root: &'a str,
        refresh: bool,
    ) -> BoxFuture<'a, Option<RepositoryIdentity>> {
        self.0.log(json!(["identity", workspace_root, refresh]));
        let state = self.0.state();
        let confirmed = state["confirmedIdentities"].get(workspace_root);
        let identity = confirmed.filter(|_| refresh);
        let identity = identity.unwrap_or(&state["identities"][workspace_root]);
        now(serde_json::from_value(identity.clone()).unwrap())
    }

    fn has_git<'a>(&'a self, worktree: &'a str) -> BoxFuture<'a, bool> {
        self.0.log(json!(["hasGit", worktree]));
        let state = self.0.state();
        let is_in = |key: &str| list(&state, key).iter().any(|it| it == worktree);
        now(is_in("gitFolders") || is_in("unreadableFolders"))
    }

    fn local_status<'a>(&'a self, cwd: &'a str) -> BoxFuture<'a, Answer<Value>> {
        self.0.log(json!(["localStatus", cwd]));
        let status = self.0.state()["local"].get(cwd).cloned();
        now(status.map_or_else(failure, Ok))
    }

    fn branch_pull_request<'a>(
        &'a self,
        cwd: &'a str,
        branch: &'a str,
        options: BranchOptions,
    ) -> BoxFuture<'a, Answer<Option<Value>>> {
        async move {
            let BranchOptions {
                refresh,
                fresh_git_state,
                confirm_terminal,
            } = options;
            self.0.log(json!([
                "branch",
                cwd,
                branch,
                refresh,
                fresh_git_state,
                confirm_terminal
            ]));
            let key = format!("{cwd} {branch}");
            self.0.look_up(&key, fresh_git_state).await
        }
        .boxed()
    }

    fn checked_out_pull_request<'a>(
        &'a self,
        cwd: &'a str,
        branch: &'a str,
    ) -> BoxFuture<'a, Option<String>> {
        self.0.log(json!(["checkedOut", cwd, branch]));
        let state = self.0.state();
        let url = state["checkedOut"][format!("{cwd} {branch}")].as_str();
        now(url.map(str::to_owned))
    }

    fn summary<'a>(&'a self, reference: &'a Value) -> BoxFuture<'a, Answer<Value>> {
        self.0.log(json!(["summary", reference, false]));
        let state = self.0.state();
        let summary = state["summaries"].get(reference["number"].to_string());
        let summary = summary.filter(|summary| *summary != "fail").cloned();
        now(summary.map_or_else(failure, Ok))
    }

    fn dispatch(&self, command: Value) -> BoxFuture<'_, Answer<()>> {
        self.0.log(json!(["dispatch", command]));
        now(self.0.dispatched(&command))
    }
}

/// Lets everything run that does not wait for a later minute.
async fn settle(world: &World) -> Value {
    sleep(Duration::from_millis(10)).await;
    world.take_calls()
}

async fn repeat(case: &Value) {
    let name = case["name"].as_str().unwrap();
    let started = Instant::now();
    let world = Arc::new(World {
        state: Mutex::new(case["world"].clone()),
        calls: Mutex::default(),
        started,
        released: Notify::new(),
    });
    let definitions = Arc::new(built_in_source_control_definitions().unwrap());
    let service = Service::new(Fake(Arc::clone(&world)), definitions);
    let (tell, told) = mpsc::unbounded_channel::<Value>();
    let events = stream::unfold(told, |mut told| async move {
        let event = told.recv().await?;
        Some((event, told))
    });
    let clients = Arc::clone(&world);
    let may_sweep: ShouldRunOpportunisticWork = Arc::new(move || {
        let has_client = clients.state()["hasClient"] == true;
        now(has_client)
    });
    let running = tokio::spawn(async move { service.run(events.boxed(), may_sweep).await });

    let mut expected = case["calls"].as_array().unwrap().iter();
    let seen = settle(&world).await;
    assert_eq!(&seen, expected.next().unwrap(), "{name}, at the start");
    let mut minutes = 0;
    for (index, step) in case["steps"].as_array().unwrap().iter().enumerate() {
        let seen = if let Some(changes) = step["set"].as_object() {
            for (key, value) in changes {
                world.state()[key] = value.clone();
            }
            world.released.notify_waiters();
            settle(&world).await
        } else if let Some(events) = step["events"].as_array() {
            for event in events {
                tell.send(event.clone()).unwrap();
            }
            settle(&world).await
        } else {
            // As the recorder: only the minutes in which something else happens than before.
            let mut seen = serde_json::Map::new();
            let mut before = json!([]);
            for minute in 1..=step["minutes"].as_u64().unwrap() {
                minutes += 1;
                // Between two minutes, so that all that is due by then has run.
                sleep_until(started + MINUTE * minutes + MINUTE / 2).await;
                let calls = world.take_calls();
                if calls != before {
                    seen.insert(minute.to_string(), calls.clone());
                }
                before = calls;
            }
            Value::Object(seen)
        };
        assert_eq!(&seen, expected.next().unwrap(), "{name}, step {index}");
    }
    assert!(expected.next().is_none(), "{name}");
    assert!(!running.is_finished(), "{name}");
    running.abort();
}

#[tokio::test(start_paused = true)]
async fn asks_and_saves_as_node_did() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/golden/thread_pull_requests/node.json");
    let cases: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let cases = cases.as_array().unwrap();
    assert_eq!(cases.len(), 20);
    for case in cases {
        repeat(case).await;
    }
}
