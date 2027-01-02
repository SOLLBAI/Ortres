#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use pretty_assertions::assert_eq;

use super::*;

fn commit(cwd: &str) -> Value {
    json!({ "actionId": "a", "cwd": cwd, "action": "commit", "commitMessage": "Message" })
}

fn with(mut payload: Value, key: &str, value: Value) -> Value {
    payload[key] = value;
    payload
}

#[test]
fn a_body_keeps_the_indentation_of_its_first_line() {
    let message = super::Message::read("Subject\n\n    four spaces\nbody");
    assert_eq!(message.subject, "Subject");
    assert_eq!(message.body, "    four spaces\nbody");
}

#[test]
fn says_why_the_checkout_was_not_given() {
    let told =
        |detail: &str| Failure::Fail(StepError::manager("runStackedAction", "/a", detail).error);
    let busy = "The checkout is busy with another Git action. Try again when it is done.";
    let plain = "This folder is not a Git working tree.";
    assert_eq!(without_lease(NotGiven::Busy, "/a"), told(busy));
    assert_eq!(without_lease(NotGiven::Refused, "/a"), told(plain));
}

#[test]
fn reads_what_the_contract_allows() {
    let root = env!("CARGO_MANIFEST_DIR");
    let valid = commit(root);
    assert!(is_valid_input(&valid));
    for (key, value) in [
        ("featureBranch", json!(false)),
        ("featureBranch", json!(true)),
        ("threadId", json!("thread")),
        ("projectId", json!("project")),
        ("filePaths", json!(["a", " b "])),
        ("commitMessage", json!("é".repeat(10_000))),
        ("action", json!("commit_push")),
        ("action", json!("commit_push_pr")),
    ] {
        assert!(is_valid_input(&with(valid.clone(), key, value)), "{key}");
    }
    for (key, value) in [
        ("action", json!("deploy")),
        ("commitMessage", Value::Null),
        ("commitMessage", json!("")),
        ("commitMessage", json!(" padded")),
        ("commitMessage", json!("é".repeat(10_001))),
        ("featureBranch", json!("true")),
        ("featureBranch", Value::Null),
        ("filePaths", json!([])),
        ("filePaths", json!([""])),
        ("filePaths", json!([1])),
        ("filePaths", json!(["a\0b"])),
        ("threadId", json!(" ")),
        ("projectId", json!(1)),
        ("actionId", json!("")),
        ("cwd", json!("relative")),
    ] {
        assert!(!is_valid_input(&with(valid.clone(), key, value)), "{key}");
    }
    let mut unwritten = valid;
    unwritten.as_object_mut().unwrap().remove("commitMessage");
    assert_eq!(ActionInput::read(&unwritten).unwrap().message, None);
}

#[test]
fn names_a_feature_branch_from_a_message_with_a_path() {
    assert_eq!(
        feature_branch_name_from_subject("Fix apps/web crash"),
        "feature/fix-apps-web-crash"
    );
    assert_eq!(
        feature_branch_name_from_subject("Fix apps／web crash"),
        "feature/fix-apps-web-crash"
    );
    assert_eq!(
        feature_branch_name_from_subject("fix/login"),
        "feature/fix-login"
    );
    // A branch name written for the branch keeps its namespace.
    assert_eq!(
        ortres_shared::branch_names::sanitize_feature_branch_name("feature/x"),
        "feature/x"
    );
}

#[test]
fn splits_a_message_like_node() {
    let read = |message: &str| {
        let payload = with(
            commit(env!("CARGO_MANIFEST_DIR")),
            "commitMessage",
            json!(message),
        );
        let message = ActionInput::read(&payload).unwrap().message.unwrap();
        (message.subject, message.body)
    };
    assert_eq!(read("One"), ("One".to_owned(), String::new()));
    assert_eq!(
        read("One  \r\n\r\n Two\r\nThree"),
        ("One".to_owned(), " Two\nThree".to_owned())
    );
}

#[test]
fn limits_what_a_model_reads() {
    assert_eq!(limited("four", 4), "four");
    assert_eq!(limited("fives", 4), "five\n\n[truncated]");
}

#[test]
fn hands_out_lines_across_chunks() {
    let mut lines = Lines::default();
    assert_eq!(lines.push(b"one\r"), ["one"]);
    assert_eq!(lines.push(b"\ntw\xc3"), Vec::<String>::new());
    assert_eq!(lines.push(b"\xa9\n\nthree"), ["tw\u{e9}"]);
    assert_eq!(lines.end(), ["three"]);
    assert_eq!(lines.end(), Vec::<String>::new());
}

#[test]
fn tells_the_hooks_of_nested_git_processes_apart() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let mut trace = HookTrace::new(file.path().to_path_buf());
    let write = |text: &str| {
        use std::io::Write as _;
        file.as_file().write_all(text.as_bytes()).unwrap();
    };
    write(concat!(
        r#"{"event":"child_start","sid":"a","child_id":0,"child_class":"hook","hook_name":"pre-commit"}"#,
        "\n",
        r#"{"event":"child_start","sid":"a/b","child_id":0,"child_class":"?"}"#,
        "\nnot json\n",
        r#"{"event":"child_exit","sid":"a/b","child_id":0,"code":0}"#,
        "\n",
        r#"{"event":"child_exit","sid":"a","#,
    ));
    let started = [HookEvent::Started("pre-commit".to_owned())];
    assert_eq!(trace.read(false), started);
    write(r#""child_id":0,"code":3}"#);
    assert_eq!(trace.read(false), []);
    let ended = trace.read(true);
    assert!(
        matches!(&ended[..], [HookEvent::Finished { name, exit_code: Some(3), .. }] if name == "pre-commit"),
        "{ended:?}"
    );
}

mod over_repositories {
    use std::path::Path;
    use std::process::Command;
    use std::sync::atomic::{AtomicI64, Ordering};

    use ortres_protocol::{Exit, Session};
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::project::project_clone_node::test_node::{self, FakeNode};
    use crate::project::project_service::test_fixture::{git, temp_directory};

    pub(super) const FOLDER: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/golden/git.runStackedAction"
    );

    pub(super) struct Fixture {
        _folder: tempfile::TempDir,
        pub(super) root: String,
        pub(super) vcs: Arc<VcsState>,
        pub(super) node: FakeNode,
        pub(super) held: Arc<AtomicI64>,
    }

    /// The repositories of `script`, with a Node that answers with `answer` and else gives leases.
    pub(super) fn build(
        script: &str,
        answer: impl Fn(&str, &Value) -> Option<Exit> + Send + Sync + 'static,
    ) -> Fixture {
        let (folder, root) = temp_directory("run-stacked-action-");
        // As the cases were recorded, and as `sh` and JSON take it.
        let root = root.replace('\\', "/");
        let script = format!("{FOLDER}/{script}");
        let built = Command::new("sh").args([&script, &root]).status().unwrap();
        assert!(built.success());
        let vcs = Arc::new(VcsState::default());
        let held = Arc::new(AtomicI64::new(0));
        let leases = Arc::clone(&held);
        let node = test_node::start_on(Arc::clone(vcs.node()), move |tag, payload| {
            if let Some(answer) = answer(tag, payload) {
                return answer;
            }
            match tag {
                "vcsWriteLease" => {
                    leases.fetch_add(1, Ordering::SeqCst);
                }
                "vcsWriteRelease" => {
                    leases.fetch_sub(1, Ordering::SeqCst);
                }
                "vcsWriteLeaseRenew" => return Exit::Success(json!(true)),
                _ => {}
            }
            Exit::Success(Value::Null)
        });
        Fixture {
            _folder: folder,
            root,
            vcs,
            node,
            held,
        }
    }

    /// The recorded repositories, with a Node that gives every lease unless `refuses`.
    fn fixture(refuses: bool) -> Fixture {
        build("repos.sh", move |tag, _| {
            (refuses && tag == "vcsWriteLease").then(test_node::died)
        })
    }

    impl Fixture {
        pub(super) fn start(
            &self,
            payload: &Value,
        ) -> BoxStream<'static, Result<Vec<Value>, Failure>> {
            let input = ActionInput::read(payload).unwrap();
            stream(None, self.vcs.clone(), "git".to_owned(), input)
        }

        pub(super) async fn run(&self, payload: &Value) -> (Vec<Value>, Option<Failure>) {
            let (mut events, mut failure) = (Vec::new(), None);
            let mut items = self.start(payload);
            while let Some(item) = items.next().await {
                match item {
                    Ok(batch) => events.extend(batch),
                    Err(error) => failure = Some(error),
                }
            }
            (events, failure)
        }

        pub(super) fn git(&self, repo: &str, args: &[&str]) -> String {
            git(format!("{}/{repo}", self.root), args)
        }

        pub(super) fn head(&self, repo: &str) -> String {
            self.git(repo, &["rev-parse", "HEAD"])
        }

        pub(super) async fn released(&self) {
            let released = async {
                while self.held.load(Ordering::SeqCst) != 0 {
                    tokio::task::yield_now().await;
                }
            };
            tokio::time::timeout(Duration::from_secs(20), released)
                .await
                .unwrap();
        }
    }

    fn is_hook_change(event: &Value) -> bool {
        event["kind"] == "hook_started" || event["kind"] == "hook_finished"
    }

    /// The commit's id and how long a hook took differ in every run.
    fn masked(events: Vec<Value>) -> Vec<Value> {
        let sha = (events.iter())
            .find_map(|event| event.pointer("/result/commit/commitSha")?.as_str())
            .unwrap_or("no commit")
            .to_owned();
        let short = format!("{:.7}", sha);
        (events.into_iter())
            .map(|mut event| {
                if event.get("durationMs").is_some_and(Value::is_u64) {
                    event["durationMs"] = json!("<ms>");
                }
                let text = event.to_string();
                let text = text.replace(&sha, "<sha>").replace(&short, "<short>");
                serde_json::from_str(&text).unwrap()
            })
            .collect()
    }

    /// Node hears of a hook from a file watcher, which was late on the machine of the recording:
    /// its hook changes came after what the hook printed. So they are compared by themselves, and
    /// `names_the_hook_that_prints` holds the order.
    fn split(events: Vec<Value>) -> (Vec<Value>, Vec<Value>) {
        let (changes, mut others): (Vec<_>, Vec<_>) =
            masked(events).into_iter().partition(is_hook_change);
        for event in &mut others {
            if event["kind"] == "hook_output" {
                event["hookName"] = Value::Null;
            }
        }
        (changes, others)
    }

    pub(super) fn assert_answered(
        name: &str,
        events: Vec<Value>,
        failure: Option<Failure>,
        node: &mut Value,
    ) {
        let expected = serde_json::from_value(node["chunks"].take()).unwrap();
        assert_eq!(split(events), split(expected), "{name}");
        let mut exit = match failure {
            None => json!({ "_tag": "Success", "value": null }),
            Some(Failure::Fail(error)) => json!({
                "_tag": "Failure",
                "cause": [{ "_tag": "Fail", "error": error }],
            }),
            Some(other) => panic!("{name}: {other:?}"),
        };
        // Git's own words differ between its versions.
        for exit in [&mut exit, &mut node["exit"]] {
            if let Some(length) = exit.pointer_mut("/cause/0/error/stderrLength") {
                *length = json!("<length>");
            }
        }
        assert_eq!(exit, node["exit"], "{name}");
    }

    #[tokio::test]
    async fn answers_the_recorded_requests_as_node_does() {
        let fixture = fixture(false);
        let recorded = |file: &str| {
            let text = std::fs::read_to_string(format!("{FOLDER}/{file}")).unwrap();
            text.replace("<root>", &fixture.root)
        };
        let cases: Vec<Value> = serde_json::from_str(&recorded("cases.json")).unwrap();
        let node = recorded("node.ndjson");
        assert_eq!((cases.len(), node.lines().count()), (7, 7));
        for (case, node) in cases.iter().zip(node.lines()) {
            let name = case["name"].as_str().unwrap();
            let mut node: Value = serde_json::from_str(node).unwrap();
            assert_eq!(node["name"], case["name"]);
            let (events, failure) = fixture.run(&case["payload"]).await;
            assert_answered(name, events, failure, &mut node);
            assert_eq!(fixture.held.load(Ordering::SeqCst), 0, "{name}");
        }
        let committed = git(
            format!("{}/selected", fixture.root),
            &["show", "--format=%s", "--name-only"],
        );
        assert_eq!(committed.trim(), "Pick two\n\n[new].txt\nsub/b.txt");
        let committed = git(
            format!("{}/spaced", fixture.root),
            &["show", "--format=%s", "--name-only"],
        );
        assert_eq!(
            committed.trim(),
            "Pick the new one\n\nmy folder/new file.txt\nsub/b.txt"
        );
        let left = git(
            format!("{}/spaced", fixture.root),
            &["status", "--porcelain"],
        );
        assert_eq!(left.trim(), "M a.txt");
        let (tag, lease) = fixture.node.asked().swap_remove(0);
        assert_eq!(
            (tag.as_str(), &lease["lock"]),
            ("vcsWriteLease", &json!("checkout"))
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_selected_files_commit_succeeds_when_the_index_stays_locked() {
        use std::os::unix::fs::PermissionsExt;

        let fixture = fixture(false);
        let repo = format!("{}/selected", fixture.root);
        let before = fixture.head("selected");
        let hook = format!("{repo}/.git/hooks/post-commit");
        std::fs::write(
            &hook,
            "#!/bin/sh\n: > \"$(git rev-parse --absolute-git-dir)/index.lock\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        let payload = with(commit(&repo), "filePaths", json!(["sub/b.txt"]));
        let (events, failure) = fixture.run(&payload).await;
        assert_eq!(failure, None);
        assert_ne!(fixture.head("selected"), before);
        let result = events
            .iter()
            .find_map(|event| event.pointer("/result"))
            .unwrap();
        assert_eq!(result["commit"]["status"], "created");
        assert_eq!(
            result["toast"]["description"],
            COMMIT_INDEX_SYNC_FAILED_DESCRIPTION
        );
        let lock = format!("{repo}/.git/index.lock");
        assert!(Path::new(&lock).exists());
        std::fs::remove_file(lock).unwrap();
    }

    #[tokio::test]
    async fn a_selected_commit_keeps_other_staged_and_partly_staged_files() {
        let fixture = fixture(false);
        let repo = format!("{}/selected", fixture.root);
        fixture.git("selected", &["add", "a.txt"]);
        std::fs::write(format!("{repo}/a.txt"), "three\n").unwrap();
        let mut payload = commit(&repo);
        payload["filePaths"] = json!(["[new].txt"]);
        let (_events, failure) = fixture.run(&payload).await;
        assert_eq!(failure, None);
        let committed = fixture.git("selected", &["show", "--format=", "--name-only"]);
        assert_eq!(committed.trim(), "[new].txt");
        // Other staged files stay staged, with only the staged hunk, not the later edit.
        assert_eq!(fixture.git("selected", &["show", ":a.txt"]).trim(), "two");
        assert_eq!(
            fixture
                .git("selected", &["diff", "--cached", "--name-only"])
                .trim(),
            "a.txt"
        );
        let unstaged = fixture.git("selected", &["diff", "--name-only"]);
        assert!(unstaged.lines().any(|file| file == "a.txt"));
    }

    #[tokio::test]
    async fn names_the_hook_that_prints() {
        let fixture = fixture(false);
        let payload = commit(&format!("{}/hooked", fixture.root));
        let (events, failure) = fixture.run(&payload).await;
        assert_eq!(failure, None);
        let seen: Vec<Value> = (events.iter())
            .filter(|event| is_hook_change(event) || event["text"] == "checked")
            .map(|event| json!([event["kind"], event["hookName"]]))
            .collect();
        assert_eq!(
            seen,
            [
                json!(["hook_started", "pre-commit"]),
                json!(["hook_output", "pre-commit"]),
                json!(["hook_finished", "pre-commit"]),
            ]
        );
    }

    #[tokio::test]
    async fn refuses_a_folder_outside_a_repository() {
        let fixture = fixture(false);
        std::fs::remove_dir_all(format!("{}/all/.git", fixture.root)).unwrap();
        let (events, failure) = fixture.run(&commit(&format!("{}/all", fixture.root))).await;
        assert_eq!(events, Vec::<Value>::new());
        let outside = no_work_tree(&format!("{}/all", fixture.root));
        assert_eq!(failure, Some(outside));
        assert_eq!(fixture.held.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn refuses_without_the_checkout_lease() {
        let fixture = fixture(true);
        let (events, failure) = fixture.run(&commit(&format!("{}/all", fixture.root))).await;
        assert_eq!(events, Vec::<Value>::new());
        let refused = no_work_tree(&format!("{}/all", fixture.root));
        assert_eq!(failure, Some(refused));
    }

    #[tokio::test]
    async fn ends_the_commit_of_a_caller_that_left() {
        let fixture = fixture(false);
        let head = fixture.head("hooked");
        let mut items = fixture.start(&commit(&format!("{}/hooked", fixture.root)));
        loop {
            let batch = items.next().await.unwrap().unwrap();
            if batch.iter().any(|event| event["kind"] == "hook_started") {
                break;
            }
        }
        drop(items);
        fixture.released().await;
        assert_eq!(fixture.head("hooked"), head);
        let lock = format!("{}/hooked/.git/index.lock", fixture.root);
        assert!(!Path::new(&lock).exists(), "the next commit would fail");
    }

    #[tokio::test]
    async fn needs_to_read_the_thread_a_pull_request_is_written_from() {
        let fixture = fixture(false);
        let scopes = Arc::new(vec!["source-control:write".to_owned()]);
        let git = Arc::new(Some("git".to_owned()));
        let router = mount(Router::new(), &scopes, None, &fixture.vcs, git);
        let mut session = Session::new(Arc::new(router), Vec::new());
        session.handle_value(&json!({
            "_tag": "Request", "id": "1", "tag": GIT_RUN_STACKED_ACTION, "headers": [],
            "payload": {
                "actionId": "a", "cwd": format!("{}/all", fixture.root), "action": "create_pr",
                "threadId": "thread",
            },
        }));
        let reply = session.next().await.encode();
        let error = &reply["exit"]["cause"][0]["error"];
        assert_eq!(error["requiredPermission"], "orchestration:read", "{reply}");
        assert!(fixture.node.asked().is_empty());
    }

    #[tokio::test]
    async fn needs_the_source_control_scope() {
        let fixture = fixture(false);
        let scopes = Arc::new(vec!["orchestration:read".to_owned()]);
        let git = Arc::new(Some("git".to_owned()));
        let router = mount(Router::new(), &scopes, None, &fixture.vcs, git);
        let mut session = Session::new(Arc::new(router), Vec::new());
        session.handle_value(&json!({
            "_tag": "Request", "id": "1", "tag": GIT_RUN_STACKED_ACTION, "headers": [],
            "payload": commit(&format!("{}/all", fixture.root)),
        }));
        let reply = session.next().await.encode();
        let error = &reply["exit"]["cause"][0]["error"];
        assert_eq!(
            error["requiredPermission"], "source-control:write",
            "{reply}"
        );
        assert!(fixture.node.asked().is_empty());
    }
}

#[path = "git_stacked_message_tests.rs"]
mod messages;

#[cfg(unix)]
#[path = "git_stacked_publish_tests.rs"]
mod publishes;
