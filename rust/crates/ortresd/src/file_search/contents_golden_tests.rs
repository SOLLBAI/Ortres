//! Node's answers in `rust/fixtures/golden/projects.searchContents`.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use super::*;
use pretty_assertions::assert_eq;
use std::collections::BTreeMap;
use std::path::PathBuf;
use tempfile::TempDir;

fn golden(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/golden/projects.searchContents")
        .join(name);
    std::fs::read_to_string(path).unwrap()
}

/// Every case with the engine Node answered it with, and Node's answer.
fn recorded() -> Vec<(Value, Value)> {
    let cases: Vec<Value> = serde_json::from_str(&golden("cases.json")).unwrap();
    let answers: Vec<Value> = golden("node.ndjson")
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(cases.len(), answers.len());
    for (case, answer) in cases.iter().zip(&answers) {
        assert_eq!(case["name"], answer["name"]);
        assert_eq!(case["payload"], answer["payload"]);
    }
    cases.into_iter().zip(answers).collect()
}

fn recorded_folders() -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    let tree: Value = serde_json::from_str(&golden("tree.json")).unwrap();
    let files: BTreeMap<String, String> = serde_json::from_value(tree["files"].clone()).unwrap();
    // fff ranks files by age, so each gets the age it had for Node.
    let mut modified = std::time::UNIX_EPOCH + Duration::from_secs(1_577_836_800);
    for (name, contents) in files {
        let path = dir.path().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, contents).unwrap();
        let file = std::fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(modified).unwrap();
        modified += Duration::from_secs(60);
    }
    let repository = dir.path().join("repository");
    let output = std::process::Command::new("git")
        .args(["init", "-q"])
        .env_remove("GIT_DIR")
        .current_dir(&repository)
        .output()
        .expect("git runs");
    assert!(output.status.success());
    std::fs::write(repository.join(".git/info/exclude"), "excluded.txt\n").unwrap();
    dir
}

fn local_input(dir: &TempDir, case: &Value) -> ContentInput {
    let mut payload = case["payload"].clone();
    let folder = payload["cwd"].as_str().unwrap().strip_prefix("<root>/");
    payload["cwd"] = json!(dir.path().join(folder.unwrap()).to_str().unwrap());
    assert!(is_valid_input(&payload), "{payload}");
    parse_input(&payload).unwrap()
}

#[tokio::test]
async fn each_engine_answers_like_node() {
    let dir = recorded_folders();
    let mut ready = HashMap::new();
    for (case, answer) in recorded() {
        let input = local_input(&dir, &case);
        let found = match case["engine"].as_str().unwrap() {
            "git-grep" => {
                let run = |args| run_git_grep("git", &input.cwd, args);
                search_with_git(&input.cwd, &input, run).await.flatten()
            }
            "fff" => {
                if !ready.contains_key(&input.cwd) {
                    let index = create_index("git", &input.cwd).await.expect("indexed");
                    assert_eq!(wait_for_index_ready(&index.picker).await, Some(true));
                    ready.insert(input.cwd.clone(), index);
                }
                search_with_fff(&ready[&input.cwd], &input).await
            }
            "none" => continue,
            other => panic!("unknown engine {other}"),
        };
        let found = found.unwrap_or_else(|| panic!("{} was not answered", case["name"]));
        assert_eq!(
            json!({ "ok": to_json(&found) }),
            answer["exit"],
            "{}",
            case["name"]
        );
    }
}

fn is_exact_limit(name: &str) -> bool {
    name.starts_with("repository/") && name.ends_with("/limit-is-the-count")
}

/// Which engine answers a repository depends on how far fff has read it, in Node too.
#[tokio::test]
async fn whole_searches_answer_like_node_and_leave_its_errors_to_it() {
    let dir = recorded_folders();
    let recorded = recorded();
    let indexes = ContentIndexes::default();
    for (case, answer) in &recorded {
        let input = local_input(&dir, case);
        let found = search(&indexes, "git", "", &input).await;
        if answer["exit"].get("err").is_some() {
            assert_eq!(found, None, "{}", case["name"]);
            continue;
        }
        // fff's watcher may add the hidden file late. As the only hit past the limit it
        // leaves the answer to Node.
        if found.is_none() && case["name"].as_str().is_some_and(is_exact_limit) {
            continue;
        }
        let found = found.unwrap_or_else(|| panic!("{} was not answered", case["name"]));
        let found = json!({ "ok": to_json(&found) });
        assert!(
            recorded
                .iter()
                .any(|(other, answer)| other["payload"] == case["payload"]
                    && answer["exit"] == found),
            "{}: {found}",
            case["name"]
        );
    }
}
