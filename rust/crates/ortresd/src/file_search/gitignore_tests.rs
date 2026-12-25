//! `.gitignore` files in a folder that is no repository, compared with Node's answers.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use super::*;
use crate::file_search::contents::{self, ContentIndexes};
use std::collections::BTreeMap;

#[path = "gitignore_recording.rs"]
mod recording;

struct Searches {
    cwd: String,
    paths: Arc<Indexes>,
    contents: ContentIndexes,
}

impl Searches {
    async fn answer(&self, case: &Value) -> Option<Value> {
        let mut payload = case["input"].clone();
        payload["cwd"] = json!(self.cwd);
        match case["kind"].as_str().unwrap() {
            "list" => {
                let listed = list(&self.paths, "git", "", &self.cwd).await?;
                to_json(&listed.expect("sortable"))
            }
            "search" => {
                let input = parse_input(&payload).unwrap();
                to_json(&search(&self.paths, "git", "", &input).await?)
            }
            "contents" => {
                let input = contents::parse_input(&payload).unwrap();
                contents::to_json(&contents::search(&self.contents, "git", "", &input).await?)
            }
            other => panic!("unknown kind {other}"),
        }
    }

    /// Both indexes watch the folder and have listed what changed before they did.
    async fn caught_up(&self) {
        let key = ortres_fs::ignored::workspace_root(&self.cwd, "").unwrap();
        let paths = self.paths.get("git", &key).await.unwrap();
        let contents = self.contents.index(&key).await;
        for index in [paths, contents] {
            index
                .caught_up
                .clone()
                .wait_for(|done| *done)
                .await
                .unwrap();
        }
    }

    /// The inputs left to Node; every other answer must be Node's.
    async fn compare(&self, step: &Value) -> Vec<String> {
        let mut handed_back = Vec::new();
        for case in step.as_array().unwrap() {
            let name = format!("{} {}", case["kind"], case["input"]);
            match self.answer(case).await {
                Some(answer) => assert_eq!(answer, case["answer"], "{name}"),
                None => handed_back.push(format!(
                    "{} {}",
                    case["input"]["query"].as_str().unwrap_or_default(),
                    case["input"]["limit"]
                )),
            }
        }
        handed_back
    }
}

#[tokio::test]
async fn applies_gitignore_files_outside_a_repository_like_node() {
    let recorded: Value = serde_json::from_str(recording::RECORDING).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let files: BTreeMap<String, String> =
        serde_json::from_value(recorded["files"].clone()).unwrap();
    // fff ranks files by age, so each gets the age it had for Node.
    let mut modified = std::time::UNIX_EPOCH + Duration::from_secs(1_577_836_800);
    for (name, text) in files {
        let path = dir.path().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        let file = std::fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(modified).unwrap();
        modified += Duration::from_secs(60);
    }
    let root = dir.path().join("w");
    let searches = Searches {
        cwd: root.to_str().unwrap().to_string(),
        paths: Arc::new(Indexes::default()),
        contents: ContentIndexes::default(),
    };
    // At 8 only hidden hits are left, and `*.tmp` has only hidden hits.
    assert_eq!(
        searches.compare(&recorded["before"]).await,
        ["needle 8", "*.tmp needle 100"]
    );

    searches.caught_up().await;
    std::fs::write(
        root.join(".gitignore"),
        recorded["changed"].as_str().unwrap(),
    )
    .unwrap();
    let after = recorded["after"].as_array().unwrap();
    let all_contents = after
        .iter()
        .find(|case| case["kind"] == "contents" && case["input"]["limit"] == 100)
        .unwrap();
    // Both indexes learn of the change from their own watcher.
    let deadline = Instant::now() + Duration::from_secs(60);
    for case in [&after[0], all_contents] {
        while searches.answer(case).await.as_ref() != Some(&case["answer"]) {
            assert!(Instant::now() < deadline, "the change was never seen");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
    let handed_back = searches.compare(&recorded["after"]).await;
    assert_eq!(handed_back, Vec::<String>::new());
}

#[tokio::test]
async fn a_changed_file_in_an_ignored_folder_of_a_repository_stays_hidden() {
    let dir = tempfile::tempdir().unwrap();
    let write = |name: &str| {
        let path = dir.path().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "needle\n").unwrap();
    };
    let output = std::process::Command::new("git")
        .args(["init", "-q"])
        .env_remove("GIT_DIR")
        .current_dir(dir.path())
        .output()
        .expect("git runs");
    assert!(output.status.success());
    write("src/needle.txt");
    write("nested/private/needle-old.txt");
    std::fs::write(dir.path().join("nested/.ignore"), "private/\n").unwrap();
    let searches = Searches {
        cwd: dir.path().to_str().unwrap().to_string(),
        paths: Arc::new(Indexes::default()),
        contents: ContentIndexes::default(),
    };
    let cases = [
        json!({ "kind": "list", "input": {} }),
        json!({ "kind": "search", "input": { "query": "needle", "limit": 100 } }),
        json!({ "kind": "contents", "input": {
            "query": "needle", "limit": 100,
            "caseSensitive": false, "wholeWord": false, "useRegex": false,
        } }),
    ];
    for case in &cases {
        searches.answer(case).await.expect("answered");
    }
    searches.caught_up().await;

    write("nested/private/needle-old.txt");
    write("nested/private/needle-new.txt");
    write("src/needle-last.txt");
    let deadline = Instant::now() + Duration::from_secs(60);
    for case in &cases {
        loop {
            let answer = searches.answer(case).await.expect("answered").to_string();
            assert!(!answer.contains("private"), "{answer}");
            if answer.contains("needle-last.txt") {
                break;
            }
            assert!(Instant::now() < deadline, "the change was never seen");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}
