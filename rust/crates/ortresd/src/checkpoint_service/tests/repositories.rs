//! The cases of `CheckpointCaptureService.test.ts` on real Git checkouts, with the diffs clients
//! then ask for.

use std::path::Path;

use ortres_orchestration::checkpoint_capture_service::{
    CaptureExecuteInput, CheckpointCaptureServiceV2, CheckpointCaptureServiceV2Shape,
};
use pretty_assertions::assert_eq;

use super::golden::{AppliedEvents, apply, capture_service};
use super::*;
use crate::project::project_service::test_fixture::{Fixture, git, native, temp_directory};
use crate::turn_diff::{Request, answer, plan};
use crate::vcs_checkpoint_store::VcsCheckpointStore;
use crate::vcs_driver_registry;

const THREAD: &str = "thread:capture";
const PROVIDER_THREAD: &str = "provider-thread:capture";
const ROOT_SCOPE: &str = "scope:capture:root";

fn write(path: &str, contents: &str) {
    std::fs::create_dir_all(Path::new(path).parent().unwrap()).unwrap();
    std::fs::write(path, contents).unwrap();
}

/// A thread on real checkouts below `root`. `tracked` is what its project tracks, read at each
/// turn.
struct World {
    root: String,
    tracked: TrackedFolders,
    events: Arc<AppliedEvents>,
    checkpoints: CheckpointService,
    captures: CheckpointCaptureServiceV2,
    root_scope: Value,
    /// The recorded scopes' labels, by id.
    labels: Mutex<HashMap<String, String>>,
    _folder: tempfile::TempDir,
}

fn seed(event_type: &str, name: &str, payload: Value) -> Value {
    json!({
        "id": format!("event:{name}"),
        "type": event_type,
        "threadId": THREAD,
        "providerInstanceId": "codex",
        "occurredAt": CREATED_AT,
        "payload": payload,
    })
}

impl World {
    async fn new() -> Self {
        let (folder, root) = temp_directory("capture-");
        let tracked = TrackedFolders::default();
        let git = vcs_driver_registry::vcs_process();
        let registry = vcs_driver_registry::make(git, Arc::new(|_| "auto".to_owned()));
        let store = Arc::new(VcsCheckpointStore::new(Arc::new(registry), "git"));
        let now: Clock = Arc::new(|| 1_785_196_800_000);
        let checkpoints = service_with(store, &root, &tracked, Arc::clone(&now));
        let events = AppliedEvents::new(Fixture::new().deps.sql.clone());
        let captures = capture_service(&events, &checkpoints, now);
        let mut root_scope = scope("capture", &root);
        root_scope["id"] = ROOT_SCOPE.into();
        root_scope["threadId"] = THREAD.into();
        let thread = json!({
            "createdBy": "user",
            "creationSource": "web",
            "id": THREAD,
            "projectId": "project",
            "title": "capture",
            "providerInstanceId": "codex",
            "modelSelection": { "instanceId": "codex", "model": "gpt-5.4" },
            "runtimeMode": "full-access",
            "interactionMode": "default",
            "branch": null,
            "worktreePath": null,
            "activeProviderThreadId": null,
            "lineage": {
                "parentThreadId": null,
                "relationshipToParent": null,
                "rootThreadId": THREAD,
            },
            "forkedFrom": null,
            "createdAt": CREATED_AT,
            "updatedAt": CREATED_AT,
            "archivedAt": null,
            "settledOverride": null,
            "settledAt": null,
            "lastVisitedAt": null,
            "deletedAt": null,
        });
        let provider_thread = json!({
            "id": PROVIDER_THREAD,
            "driver": "codex",
            "providerInstanceId": "codex",
            "providerSessionId": null,
            "appThreadId": THREAD,
            "ownerNodeId": null,
            "nativeThreadRef": null,
            "nativeConversationHeadRef": null,
            "status": "idle",
            "firstRunOrdinal": 1,
            "lastRunOrdinal": 1,
            "handoffIds": [],
            "forkedFrom": null,
            "createdAt": CREATED_AT,
            "updatedAt": CREATED_AT,
        });
        let seeds = [
            seed("thread.created", "thread", thread),
            seed(
                "provider-thread.updated",
                "provider-thread",
                provider_thread,
            ),
            seed("checkpoint-scope.created", "scope", root_scope.clone()),
        ];
        apply(&events.sql, &seeds).await;
        Self {
            root,
            tracked,
            events,
            checkpoints,
            captures,
            root_scope,
            labels: Mutex::new(HashMap::from([(ROOT_SCOPE.to_owned(), "root".to_owned())])),
            _folder: folder,
        }
    }

    fn path(&self, relative: &str) -> String {
        match relative {
            "" => self.root.clone(),
            _ => native(format!("{}/{relative}", self.root)),
        }
    }

    fn write(&self, relative: &str, contents: &str) {
        write(&self.path(relative), contents);
    }

    fn init_repository(&self, relative: &str) {
        let cwd = self.path(relative);
        write(&native(format!("{cwd}/README.md")), "# start\n");
        git(&cwd, &["init", "-q", "-b", "main"]);
        git(&cwd, &["add", "."]);
        git(&cwd, &["commit", "-q", "-m", "initial commit"]);
    }

    fn track(&self, name: &str, relative: &str, is_git_repository: bool) {
        self.tracked.lock().unwrap().push(Tracked {
            name: name.to_owned(),
            path: self.path(relative),
            is_git_repository,
        });
    }

    async fn capture(&self, ordinal: i64) {
        let input = CaptureExecuteInput {
            thread_id: THREAD.to_owned(),
            run_id: format!("run:{ordinal}"),
            scope_id: ROOT_SCOPE.to_owned(),
        };
        self.captures.execute(&input).await.unwrap();
    }

    /// One turn: its baseline, its edits, then the capture. Answers the scopes it recorded, by
    /// label, and the checkpoints as `[label, ordinal, of a run, status, files]`.
    async fn turn(&self, ordinal: i64, edits: impl FnOnce()) -> Vec<Value> {
        let run = json!({
            "id": format!("run:{ordinal}"),
            "threadId": THREAD,
            "ordinal": ordinal,
            "providerInstanceId": "codex",
            "modelSelection": { "instanceId": "codex", "model": "gpt-5.4" },
            "providerThreadId": PROVIDER_THREAD,
            "userMessageId": format!("message:{ordinal}"),
            "rootNodeId": format!("node:{ordinal}"),
            "activeAttemptId": null,
            "status": "waiting",
            "requestedAt": CREATED_AT,
            "startedAt": CREATED_AT,
            "completedAt": null,
            "checkpointId": null,
            "contextHandoffId": null,
        });
        let node = json!({
            "id": format!("node:{ordinal}"),
            "threadId": THREAD,
            "runId": format!("run:{ordinal}"),
            "parentNodeId": null,
            "rootNodeId": format!("node:{ordinal}"),
            "kind": "root_turn",
            "status": "waiting",
            "countsForRun": true,
            "providerThreadId": PROVIDER_THREAD,
            "providerTurnId": null,
            "nativeItemRef": null,
            "runtimeRequestId": null,
            "checkpointScopeId": ROOT_SCOPE,
            "startedAt": CREATED_AT,
            "completedAt": null,
        });
        let seeds = [
            seed("run.updated", &format!("run:{ordinal}"), run),
            seed("node.updated", &format!("node:{ordinal}"), node),
        ];
        apply(&self.events.sql, &seeds).await;
        let thread = json!({ "projectId": "project", "worktreePath": null });
        let baseline = (self.checkpoints.0).capture_baseline(
            self.root_scope.clone(),
            ordinal - 1,
            Some(thread),
        );
        baseline.await.unwrap();
        edits();
        self.capture(ordinal).await;
        let mut commands = self.events.taken();
        assert_eq!(commands.len(), 1);
        let mut labels = self.labels.lock().unwrap();
        let recorded = commands.remove(0).events.into_iter().filter_map(|event| {
            let payload = &event["payload"];
            match text(&event["type"]) {
                "checkpoint-scope.created" => {
                    let label = text(&payload["label"]).to_owned();
                    labels.insert(text(&payload["id"]).to_owned(), label.clone());
                    Some(json!({ "scope": label }))
                }
                "checkpoint.captured" => {
                    let files = payload["files"].as_array().unwrap().iter();
                    let files: Vec<_> = files.map(|file| file["path"].clone()).collect();
                    Some(json!([
                        labels[text(&payload["scopeId"])],
                        payload["ordinalWithinScope"],
                        !payload["runId"].is_null(),
                        payload["status"],
                        files,
                    ]))
                }
                _ => None,
            }
        });
        recorded.collect()
    }

    /// `getTurnDiff`, or `getFullThreadDiff` without `from`.
    async fn diff(&self, from: Option<i64>, to: i64) -> Value {
        let mut payload = json!({ "threadId": THREAD, "toTurnCount": to });
        let request = match from {
            Some(from) => {
                payload["fromTurnCount"] = from.into();
                Request::turn(&payload)
            }
            None => Request::full_thread(&payload),
        };
        let request = request.unwrap();
        let planned = (self.events.sql).read(|connection| plan(connection, &request));
        let planned = planned.await.expect("the range is planned here");
        let answered = answer("git", &request, planned).await;
        answered.expect("the diff is answered here").unwrap()
    }
}

/// The run's own checkpoints, as `[label, files]`.
fn of_run(recorded: &[Value]) -> Vec<Value> {
    (recorded.iter())
        .filter(|entry| entry[2] == true)
        .map(|entry| json!([entry[0], entry[4]]))
        .collect()
}

#[tokio::test]
async fn keeps_edits_made_between_turns_out_of_the_next_turns_diff() {
    let world = World::new().await;
    world.init_repository("");

    let first = world.turn(1, || world.write("README.md", "# turn one\n"));
    assert_eq!(of_run(&first.await), [json!(["root", ["README.md"]])]);
    assert!(
        world.diff(Some(0), 1).await["diff"]
            .as_str()
            .unwrap()
            .contains("+# turn one")
    );

    // Another thread edits the checkout after turn 1 ends.
    world.write("README.md", "# another thread\n");
    let second = world.turn(2, || {});
    second.await;
    assert_eq!(world.diff(Some(1), 2).await["diff"], "");
    let refs = |world: &World| {
        git(
            &world.root,
            &[
                "for-each-ref",
                "refs/t3/orchestration-v2/checkpoints",
                "--format=%(refname)",
            ],
        )
    };
    assert!(refs(&world).contains("ordinal/2-start"));
    // Turn 1 still shows its own change, and revert still has its checkpoint.
    assert!(
        world.diff(Some(0), 1).await["diff"]
            .as_str()
            .unwrap()
            .contains("+# turn one")
    );
    assert!(refs(&world).contains("ordinal/1"));

    // Leaving the folder as it was creates no turn-start snapshot.
    let third = world.turn(3, || {});
    third.await;
    assert!(!refs(&world).contains("ordinal/3-start"));
    assert_eq!(world.diff(Some(2), 3).await["diff"], "");
}

#[tokio::test]
async fn checkpoints_the_repositories_a_folder_that_is_not_a_repository_holds() {
    let world = World::new().await;
    for name in ["api", "web", "docs"] {
        world.init_repository(name);
    }
    world.write("notes/todo.md", "plain folder\n");
    world.track("api", "api", true);
    world.track("web", "web", true);
    world.track("notes", "notes", false);

    // Only the repository the turn changed is recorded; `web` and the plain folder are not.
    let first = world.turn(1, || world.write("api/README.md", "# first\n"));
    assert_eq!(
        first.await,
        [
            json!({ "scope": "api" }),
            json!(["api", 0, false, "ready", []]),
            json!(["api", 1, true, "ready", ["README.md"]]),
            json!(["root", 0, false, "missing", []]),
            json!(["root", 1, true, "missing", []]),
        ]
    );
    // An at-least-once retry of a settled run commits nothing more.
    world.capture(1).await;
    assert_eq!(world.events.taken().len(), 0);

    // `docs` joins the project mid-thread and starts from this turn's baseline. `api` keeps the
    // scope it had, and the checkpoint its first turn recorded is this turn's baseline.
    world.track("docs", "docs", true);
    let second = world.turn(2, || {
        // The agent commits its work in `api` and leaves `docs` uncommitted.
        world.write("api/src/main.ts", "export {};\n");
        git(world.path("api"), &["add", "."]);
        git(
            world.path("api"),
            &["commit", "-q", "-m", "the turn's own commit"],
        );
        world.write("docs/README.md", "# docs\n");
    });
    assert_eq!(
        second.await,
        [
            json!(["api", 2, true, "ready", ["src/main.ts"]]),
            json!({ "scope": "docs" }),
            json!(["docs", 1, false, "ready", []]),
            json!(["docs", 2, true, "ready", ["README.md"]]),
            json!(["root", 0, false, "missing", []]),
            json!(["root", 2, true, "missing", []]),
        ]
    );
    let recorded: HashSet<_> = world.labels.lock().unwrap().keys().cloned().collect();
    let mut expected: HashSet<_> = (["api", "docs"].iter())
        .map(|name| allocate::checkpoint_scope(THREAD, &format!("repository:{}", world.path(name))))
        .collect();
    expected.insert(ROOT_SCOPE.to_owned());
    assert_eq!(recorded, expected);

    let last_turn = world.diff(Some(1), 2).await;
    assert_eq!(last_turn["diff"], "");
    let mut repositories = last_turn["repositories"].as_array().unwrap().clone();
    let api = repositories[0]["diff"].as_str().unwrap().to_owned();
    assert!(api.contains("b/src/main.ts") && !api.contains("README.md"));
    for repository in &mut repositories {
        repository.as_object_mut().unwrap().remove("diff");
    }
    let expected = ["api", "docs"].map(
        |name| json!({ "name": name, "repositoryPath": world.path(name), "relativePath": name }),
    );
    assert_eq!(repositories, expected);
    // The whole thread: both of `api`'s turns, and `docs` from the turn it joined.
    let whole_thread = world.diff(None, 2).await;
    let repositories = whole_thread["repositories"].as_array().unwrap();
    let names: Vec<_> = repositories.iter().map(|found| &found["name"]).collect();
    assert_eq!(names, ["api", "docs"]);
    let api = repositories[0]["diff"].as_str().unwrap();
    assert!(api.contains("b/README.md") && api.contains("b/src/main.ts"));
}

#[tokio::test]
async fn keeps_a_clone_inside_a_git_project_folder_out_of_that_folders_checkpoint() {
    let world = World::new().await;
    world.init_repository("");
    world.init_repository("vendor/lib");
    world.track("lib", "vendor/lib", true);
    // Neither the user's index nor their branches may change.
    let state = |relative: &str| {
        let cwd = world.path(relative);
        [
            git(&cwd, &["ls-files", "--stage"]),
            git(&cwd, &["for-each-ref", "refs/heads", "refs/stash"]),
            git(&cwd, &["symbolic-ref", "HEAD"]),
        ]
    };
    let before = [state(""), state("vendor/lib")];

    let recorded = world.turn(1, || {
        world.write("README.md", "# project\n");
        world.write("vendor/lib/README.md", "# clone\n");
    });

    // The project folder lists its own file, not the clone as a gitlink or an untracked tree.
    assert_eq!(
        of_run(&recorded.await),
        [
            json!(["lib", ["README.md"]]),
            json!(["root", ["README.md"]]),
        ]
    );
    assert_eq!([state(""), state("vendor/lib")], before);
    let turn = world.diff(Some(0), 1).await;
    assert!(!turn["diff"].as_str().unwrap().contains("vendor/lib"));
    let repositories = turn["repositories"].as_array().unwrap();
    assert_eq!(repositories.len(), 1);
    assert_eq!(repositories[0]["relativePath"], "vendor/lib");
}

#[tokio::test]
async fn keeps_a_submodules_pin_in_its_repositorys_checkpoint() {
    let world = World::new().await;
    world.init_repository("");
    world.init_repository("vendor/lib");
    world.write(
        ".gitmodules",
        "[submodule \"lib\"]\n\tpath = vendor/lib\n\turl = ../lib\n",
    );
    git(&world.root, &["add", ".gitmodules", "vendor/lib"]);
    git(&world.root, &["commit", "-q", "-m", "Add lib"]);
    world.track("lib", "vendor/lib", true);

    let recorded = world.turn(1, || {
        world.write("vendor/lib/README.md", "# lib\n");
        let submodule = world.path("vendor/lib");
        git(&submodule, &["add", "README.md"]);
        git(&submodule, &["commit", "-q", "-m", "Describe lib"]);
    });

    assert_eq!(
        of_run(&recorded.await),
        [
            json!(["lib", ["README.md"]]),
            json!(["root", ["vendor/lib"]]),
        ]
    );
}
