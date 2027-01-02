use std::path::PathBuf;

use pretty_assertions::assert_eq;

use super::*;

const DETECT_COMMAND: &str = "rev-parse --is-inside-work-tree --show-toplevel --git-common-dir";

type Calls = Arc<Mutex<Vec<String>>>;

fn output(exit_code: i32, stdout: &str, stderr: &str) -> VcsProcessOutput {
    VcsProcessOutput {
        exit_code,
        stdout: stdout.to_owned(),
        stderr: stderr.to_owned(),
        stdout_truncated: false,
        stderr_truncated: false,
    }
}

fn text(path: &Path) -> String {
    path.to_str().unwrap().to_owned()
}

fn at(cwd: &Path) -> VcsDriverResolveInput {
    VcsDriverResolveInput {
        cwd: text(cwd),
        requested_kind: None,
    }
}

fn requested_or_auto() -> ResolveKind {
    Arc::new(|input| {
        input
            .requested_kind
            .clone()
            .unwrap_or_else(|| "auto".to_owned())
    })
}

/// Answers from the `.git` folders on disk, looking no higher than `root_dir`.
fn disk_backed_registry(root_dir: &Path, calls: &Calls) -> VcsDriverRegistry {
    let root_dir = root_dir.to_owned();
    let calls = Arc::clone(calls);
    make(
        Arc::new(move |input| {
            let command = input.args[2..].join(" ");
            calls.lock().unwrap().push(command.clone());
            let repo_dir = Path::new(&input.cwd)
                .ancestors()
                .take_while(|folder| folder.starts_with(&root_dir))
                .find(|folder| folder.join(".git").exists());
            let answer = match repo_dir {
                None => output(128, "", "fatal: not a git repository"),
                Some(repo_dir) if command == DETECT_COMMAND => output(
                    0,
                    &format!(
                        "true\n{}\n{}\n",
                        text(repo_dir),
                        path_relative(&input.cwd, &text(&repo_dir.join(".git")))
                    ),
                    "",
                ),
                Some(_) => output(0, "", ""),
            };
            async { Ok(answer) }.boxed()
        }),
        requested_or_auto(),
    )
}

async fn detected_root(registry: &VcsDriverRegistry, cwd: &Path) -> Option<String> {
    let detected = registry.detect(&at(cwd)).await.unwrap();
    detected.map(|handle| handle.repository.root_path)
}

fn detections(calls: &Calls) -> usize {
    let calls = calls.lock().unwrap();
    calls.iter().filter(|call| *call == DETECT_COMMAND).count()
}

#[tokio::test]
async fn detects_again_when_a_cached_repository_is_removed_from_disk() {
    let repo = tempfile::tempdir().unwrap();
    std::fs::create_dir(repo.path().join(".git")).unwrap();
    let calls = Calls::default();
    let registry = disk_backed_registry(repo.path(), &calls);
    assert_eq!(
        detected_root(&registry, repo.path()).await,
        Some(text(repo.path()))
    );

    std::fs::remove_dir_all(repo.path().join(".git")).unwrap();

    assert_eq!(detected_root(&registry, repo.path()).await, None);
    assert_eq!(detections(&calls), 2);
}

#[tokio::test]
async fn detects_again_when_git_init_creates_a_repository_inside_a_cached_one() {
    let parent = tempfile::tempdir().unwrap();
    let project = parent.path().join("project");
    std::fs::create_dir(parent.path().join(".git")).unwrap();
    std::fs::create_dir(&project).unwrap();
    let registry = disk_backed_registry(parent.path(), &Calls::default());
    assert_eq!(
        detected_root(&registry, &project).await,
        Some(text(parent.path()))
    );

    std::fs::create_dir(project.join(".git")).unwrap();

    assert_eq!(
        detected_root(&registry, &project).await,
        Some(text(&project))
    );
}

#[tokio::test]
async fn detects_a_repository_created_after_a_negative_lookup() {
    let repo = tempfile::tempdir().unwrap();
    let calls = Calls::default();
    let registry = disk_backed_registry(repo.path(), &calls);
    assert_eq!(detected_root(&registry, repo.path()).await, None);

    std::fs::create_dir(repo.path().join(".git")).unwrap();

    assert_eq!(
        detected_root(&registry, repo.path()).await,
        Some(text(repo.path()))
    );
    assert_eq!(detections(&calls), 2);
}

#[tokio::test]
async fn reads_only_a_failed_work_tree_probe_as_no_repository() {
    let failing_registry = |detect_output: VcsProcessOutput| {
        make(
            Arc::new(move |input| {
                let answer = if input.args[2..].join(" ") == DETECT_COMMAND {
                    Ok(detect_output.clone())
                } else {
                    Err(VcsError::ProcessExit {
                        context: Box::new(VcsProcessErrorContext {
                            operation: input.operation.to_owned(),
                            command: "git".to_owned(),
                            cwd: input.cwd,
                            argument_count: None,
                        }),
                        exit_code: 128,
                        detail: "fatal: bad config line 1 in file .git/config".to_owned(),
                        failure_kind: None,
                        retryable: false,
                        stderr_length: None,
                        stderr_truncated: None,
                    })
                };
                async { answer }.boxed()
            }),
            requested_or_auto(),
        )
    };
    // It must exist: a missing cwd is no repository before the failure is even looked at.
    let cwd = tempfile::tempdir().unwrap();
    let probe_failure = failing_registry(output(
        128,
        "",
        "fatal: bad config line 1 in file .git/config",
    ))
    .detect(&at(cwd.path()))
    .await
    .unwrap();
    assert!(probe_failure.is_none());

    // A newline in the root path makes detection ask for it again, and main surfaced that failure.
    let fallback_failure = failing_registry(output(0, "true\n/re\npo\n.git\n", ""))
        .detect(&at(cwd.path()))
        .await
        .err()
        .unwrap();
    assert_eq!(fallback_failure.tag(), "VcsProcessExitError");
}

#[tokio::test]
async fn keeps_a_found_repository_and_shares_a_lookup_in_progress() {
    let repo = tempfile::tempdir().unwrap();
    std::fs::create_dir(repo.path().join(".git")).unwrap();
    let calls = Calls::default();
    let registry = disk_backed_registry(repo.path(), &calls);
    let input = at(repo.path());
    let (first, second) = tokio::join!(registry.detect(&input), registry.detect(&input));
    assert!(first.unwrap().is_some() && second.unwrap().is_some());
    assert!(registry.detect(&input).await.unwrap().is_some());
    assert_eq!(detections(&calls), 1);
}

#[tokio::test]
async fn names_the_kind_that_has_no_driver_or_no_repository() {
    let folder = tempfile::tempdir().unwrap();
    let registry = disk_backed_registry(folder.path(), &Calls::default());
    let cwd = text(folder.path());
    let failure = async |kind: Option<&str>| {
        let input = VcsDriverResolveInput {
            cwd: cwd.clone(),
            requested_kind: kind.map(str::to_owned),
        };
        registry.resolve(&input).await.err().unwrap().message()
    };
    assert!(registry.get("git").is_ok());
    assert_eq!(
        failure(Some("jj")).await,
        "VCS operation is unsupported for jj in VcsDriverRegistry.get: No jj VCS driver is registered."
    );
    assert_eq!(
        failure(Some("git")).await,
        format!(
            "VCS operation is unsupported for git in VcsDriverRegistry.resolve: No git repository was detected at {cwd}."
        )
    );
    for kind in [None, Some("auto")] {
        assert_eq!(
            failure(kind).await,
            format!(
                "VCS operation is unsupported for unknown in VcsDriverRegistry.resolve: No supported VCS repository was detected at {cwd}."
            )
        );
    }
}

#[test]
fn looks_for_nested_repositories_between_cwd_and_the_root() {
    let root = std::env::temp_dir().join("root");
    let folders = |cwd: &Path| folders_below_root(&text(cwd), &text(&root));
    assert_eq!(folders(&root), [text(&root)]);
    assert_eq!(
        folders(&root.join("a").join("b")),
        [text(&root.join("a").join("b")), text(&root.join("a"))]
    );
    let outside = root.with_file_name("other");
    assert_eq!(folders(&outside), [text(&outside)]);
}

// ---- real Git ----

/// The test machine's own Git config and hooks must not decide what is detected.
fn isolated_env() -> Vec<(OsString, OsString)> {
    std::env::vars_os()
        .filter(|(name, _)| !name.to_string_lossy().to_uppercase().starts_with("GIT_"))
        .chain([
            ("GIT_CONFIG_GLOBAL".into(), "/dev/null".into()),
            ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
        ])
        .collect()
}

/// The real process, spawning `command` wherever the driver runs git.
fn process_spawning(command: &str, inherited: Vec<(OsString, OsString)>) -> VcsProcessRun {
    let command = command.to_owned();
    Arc::new(move |mut input| {
        input.command.clone_from(&command);
        let env = server_git_env(&inherited, &input.env, host_process::platform());
        run_git(input, env).boxed()
    })
}

fn real_git() -> VcsProcessRun {
    process_spawning("git", isolated_env())
}

fn git(cwd: &Path, args: &[&str]) {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(args)
        .env_clear()
        .envs(isolated_env())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn make_repository(parent: &Path, name: &str) -> PathBuf {
    let repo = parent.join(name);
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init"]);
    repo
}

fn same_folder(left: &str, right: &Path) -> bool {
    std::fs::canonicalize(left).unwrap() == std::fs::canonicalize(right).unwrap()
}

#[tokio::test]
async fn finds_a_real_repository_from_a_folder_inside_it() {
    let root = tempfile::tempdir().unwrap();
    let repo = make_repository(root.path(), "repo");
    let nested = repo.join("a").join("b");
    std::fs::create_dir_all(&nested).unwrap();
    // A selector inherited from a Git hook must not redirect detection.
    let mut inherited = isolated_env();
    inherited.push(("GIT_DIR".into(), root.path().join("elsewhere").into()));
    let registry = make(process_spawning("git", inherited), requested_or_auto());
    for cwd in [&repo, &nested] {
        let handle = registry.resolve(&at(cwd)).await.unwrap();
        assert_eq!(handle.kind, "git");
        assert_eq!(handle.repository.freshness.source, "live-local");
        assert!(same_folder(&handle.repository.root_path, &repo));
        let metadata = path_resolve(&[&text(cwd), &handle.repository.metadata_path.unwrap()]);
        assert!(same_folder(&metadata, &repo.join(".git")));
    }
    let outside = tempfile::tempdir().unwrap();
    assert!(
        registry
            .detect(&at(outside.path()))
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn follows_the_kind_a_project_configures() {
    let root = tempfile::tempdir().unwrap();
    let repo = make_repository(root.path(), "repo");
    std::fs::create_dir(repo.join(".t3code")).unwrap();
    let config = repo.join(".t3code").join("vcs.json");
    let project_config = vcs_project_config::make();
    let registry = make(
        real_git(),
        Arc::new(move |input| project_config.resolve_kind(input)),
    );

    std::fs::write(&config, r#"{"vcs":{"kind":"jj"}}"#).unwrap();
    let error = registry.detect(&at(&repo)).await.err().unwrap();
    assert_eq!(error.tag(), "VcsUnsupportedOperationError");
    let explicit = VcsDriverResolveInput {
        cwd: text(&repo),
        requested_kind: Some("git".to_owned()),
    };
    assert!(registry.detect(&explicit).await.unwrap().is_some());

    std::fs::write(&config, r#"{"vcs":{"kind":"git"}}"#).unwrap();
    assert!(registry.detect(&at(&repo)).await.unwrap().is_some());
}

#[tokio::test]
async fn treats_a_missing_git_executable_as_outside_any_repository() {
    let cwd = tempfile::tempdir().unwrap();
    let missing = text(&cwd.path().join("git"));
    let driver = GitVcsDriver::new(process_spawning(&missing, isolated_env()));
    assert_eq!(driver.detect_repository(&text(cwd.path())).await, Ok(None));
}

#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn waits_ten_seconds_for_a_slow_git_and_answers_a_non_repository_at_once() {
    let cwd = tempfile::tempdir().unwrap();
    let timeouts = Arc::new(Mutex::new(Vec::new()));
    let recorder = Arc::clone(&timeouts);
    let slow = GitVcsDriver::new(Arc::new(move |input| {
        recorder.lock().unwrap().push(input.timeout);
        async move {
            tokio::time::sleep(Duration::from_secs(10)).await;
            Ok(output(0, "true\n/repo\n.git\n", ""))
        }
        .boxed()
    }));
    let repository = slow
        .detect_repository(&text(cwd.path()))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(repository.root_path, "/repo");
    assert!(timeouts.lock().unwrap()[0] >= Duration::from_secs(60));

    let timeouts = Arc::new(Mutex::new(Vec::new()));
    let recorder = Arc::clone(&timeouts);
    let none = GitVcsDriver::new(Arc::new(move |input| {
        recorder.lock().unwrap().push(input.timeout);
        async move { Ok(output(128, "", "fatal: not a git repository")) }.boxed()
    }));
    let started = std::time::Instant::now();
    assert_eq!(none.detect_repository(&text(cwd.path())).await, Ok(None));
    assert!(started.elapsed() < Duration::from_millis(500));
    assert!(timeouts.lock().unwrap()[0] >= Duration::from_secs(60));
}

#[tokio::test]
async fn detects_a_repository_whose_path_contains_a_newline() {
    let parent = tempfile::tempdir().unwrap();
    let cwd = make_repository(parent.path(), "multi\nline");
    let repository = GitVcsDriver::new(real_git())
        .detect_repository(&text(&cwd))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        repository.root_path,
        text(&std::fs::canonicalize(&cwd).unwrap())
    );
    assert_eq!(repository.metadata_path.as_deref(), Some(".git"));
}

#[cfg(unix)]
#[tokio::test]
async fn keeps_whitespace_at_the_end_of_repository_paths() {
    let parent = tempfile::tempdir().unwrap();
    let driver = GitVcsDriver::new(real_git());
    // The newline name takes the per-path fallback; the others take the one-spawn answer.
    for name in ["repo ", "repo\r", "multi\nline "] {
        let cwd = parent.path().join(name);
        let git_dir = parent
            .path()
            .join(format!("{} metadata\u{a0}", name.replace('\n', "")));
        std::fs::create_dir(&cwd).unwrap();
        git(
            &cwd,
            &["init", &format!("--separate-git-dir={}", text(&git_dir))],
        );
        let repository = driver
            .detect_repository(&text(&cwd))
            .await
            .unwrap()
            .unwrap();
        let real = |path: &Path| text(&std::fs::canonicalize(path).unwrap());
        assert_eq!(repository.root_path, real(&cwd));
        assert_eq!(repository.metadata_path, Some(real(&git_dir)));
    }
}

#[cfg(unix)]
#[tokio::test]
async fn still_fails_detection_when_git_exists_but_cannot_be_spawned() {
    // A file without the execute bit fails to spawn with a permission error.
    let not_executable = tempfile::NamedTempFile::new().unwrap();
    let driver = GitVcsDriver::new(process_spawning(
        &text(not_executable.path()),
        isolated_env(),
    ));
    let error = driver.detect_repository("/").await.unwrap_err();
    assert_eq!(error.tag(), "VcsProcessSpawnError");
}

#[tokio::test]
async fn fails_when_git_cannot_read_the_repository_config() {
    let root = tempfile::tempdir().unwrap();
    // The included file's path appears in Git's message and must not read as "no repository".
    let include_dir = root.path().join("not a git repository");
    std::fs::create_dir(&include_dir).unwrap();
    std::fs::write(include_dir.join("included"), "invalid config\n").unwrap();
    let included = text(&include_dir.join("included")).replace('\\', "/");
    let driver = GitVcsDriver::new(real_git());
    for (name, config) in [
        ("direct", "invalid config\n".to_owned()),
        ("included", format!("[include]\n\tpath = {included}\n")),
    ] {
        let cwd = make_repository(root.path(), name);
        std::fs::write(cwd.join(".git").join("config"), config).unwrap();
        let error = driver.detect_repository(&text(&cwd)).await.unwrap_err();
        let VcsError::ProcessExit {
            context, detail, ..
        } = error
        else {
            panic!("{name}: {error}");
        };
        assert_eq!(context.operation, WORK_TREE_PROBE_OPERATION);
        assert!(detail.contains("bad config"), "{detail}");
    }
}

#[tokio::test]
async fn reports_no_repository_for_a_deleted_cwd_or_a_bare_repository() {
    let root = tempfile::tempdir().unwrap();
    let bare = root.path().join("bare.git");
    std::fs::create_dir(&bare).unwrap();
    git(&bare, &["init", "--bare"]);
    let driver = GitVcsDriver::new(real_git());
    for cwd in [root.path().join("deleted"), bare] {
        assert_eq!(driver.detect_repository(&text(&cwd)).await, Ok(None));
    }
}

#[tokio::test]
async fn reports_no_repository_when_old_git_answers_false_before_failing() {
    // Git before 2.38 ignores safe.bareRepository, so a bare repo prints "false" and exits 128.
    let driver = GitVcsDriver::new(Arc::new(|_| {
        let answer = output(
            128,
            "false\n",
            "fatal: this operation must be run in a work tree\n",
        );
        async { Ok(answer) }.boxed()
    }));
    let cwd = text(&std::env::current_dir().unwrap());
    assert_eq!(driver.detect_repository(&cwd).await, Ok(None));
}

#[test]
fn adds_the_server_git_settings_after_inherited_ones() {
    let inherited = [
        ("GIT_DIR", "/elsewhere"),
        ("GIT_CONFIG_COUNT", "1"),
        ("GIT_CONFIG_KEY_0", "user.name"),
        ("GIT_CONFIG_VALUE_0", "t"),
        ("LANGUAGE", "de"),
    ]
    .map(|(name, value)| (name.into(), value.into()));
    let env = server_git_env(&inherited, &[("LC_ALL", "C")], "linux");
    let value = |name: &str| {
        let mut values = env.iter().filter(|(key, _)| key == name);
        let value = values.next().map(|(_, value)| value.to_str().unwrap());
        assert!(values.next().is_none(), "{name} is set twice");
        value
    };
    for (name, expected) in [
        ("GIT_DIR", None),
        ("LANGUAGE", Some("C")),
        ("LC_ALL", Some("C")),
        ("GIT_CONFIG_COUNT", Some("4")),
        ("GIT_CONFIG_KEY_0", Some("user.name")),
        ("GIT_CONFIG_KEY_1", Some("safe.bareRepository")),
        ("GIT_CONFIG_VALUE_1", Some("explicit")),
        ("GIT_CONFIG_KEY_2", Some("maintenance.auto")),
        ("GIT_CONFIG_VALUE_2", Some("false")),
        ("GIT_CONFIG_KEY_3", Some("gc.auto")),
        ("GIT_CONFIG_VALUE_3", Some("0")),
    ] {
        assert_eq!(value(name), expected, "{name}");
    }
}

#[test]
fn describes_a_failed_exit_without_the_process_output() {
    let describe = |stderr: &str| {
        let context = Box::new(VcsProcessErrorContext {
            operation: "Test.run".to_owned(),
            command: "git".to_owned(),
            cwd: "/repo".to_owned(),
            argument_count: Some(1),
        });
        let error = exit_error(context, &output(128, "", stderr));
        let tag = "VcsProcessExitError";
        let context = vcs_process::error_context(tag, "Test.run", "git", "/repo", 1);
        let encoded = vcs_process::exit_error(context, 128, stderr, false, None, None);
        assert_eq!(error.encode(), encoded);
        match error {
            VcsError::ProcessExit {
                detail, retryable, ..
            } => (detail, retryable),
            error => panic!("{error}"),
        }
    };
    let failed = "Process exited with a non-zero status.";
    for (stderr, detail, retryable) in [
        (
            "fatal: Authentication failed for /x",
            "Authentication failed.",
            false,
        ),
        ("HTTP 429", "API rate limit exceeded.", false),
        ("fatal: secret path", failed, false),
        (
            "error: open(\"a\"): No such file or directory",
            failed,
            true,
        ),
        (
            "fatal: Unable to create '/r/.git/refs/a.lock': File exists.",
            failed,
            true,
        ),
        (
            "warning\r\nfatal: Unable to create '/r/.git/index.lock': File exists.\r\n\r\nAnother",
            GIT_INDEX_LOCKED_DETAIL,
            true,
        ),
    ] {
        assert_eq!(describe(stderr), (detail.to_owned(), retryable), "{stderr}");
    }
}

#[tokio::test]
async fn a_relative_folder_gets_its_repository_in_that_folder_only() {
    let process_cwd = std::env::current_dir().unwrap();
    let dir = tempfile::Builder::new()
        .prefix("vcs-init-")
        .tempdir_in(process_cwd)
        .unwrap();
    let name = dir.path().file_name().unwrap().to_string_lossy();
    std::fs::create_dir(dir.path().join(&*name)).unwrap();
    init_repository(&name).await.unwrap();
    assert!(dir.path().join(".git/HEAD").exists());
    assert!(!dir.path().join(&*name).join(".git").exists());
}
