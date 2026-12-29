#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::time::Duration;

use pretty_assertions::assert_eq;
use serde_json::Map;

use super::*;
use crate::keybindings_config::default_resolved;
use crate::server_keybindings::{REMOVE_KEYBINDING, UPSERT_KEYBINDING};

const GOLDEN: &str = include_str!("../../../../fixtures/golden/keybindings_owner/node.json");

/// As the recorder shortens a list: a default as its place, a made-up script as its number.
fn short(entries: &[Value], defaults: &[Value]) -> Value {
    let shorten = |entry: &Value| {
        if let Some(place) = defaults.iter().position(|default| default == entry) {
            return json!(place);
        }
        let number = entry["command"]
            .as_str()
            .and_then(|command| command.strip_prefix("script.s")?.strip_suffix(".run"));
        number.map_or_else(|| entry.clone(), |number| json!(format!("s{number}")))
    };
    entries.iter().map(shorten).collect()
}

fn shown(state: &KeybindingsState) -> Map<String, Value> {
    let defaults: Vec<Value> = default_resolved()
        .iter()
        .map(|rule| rule.to_json())
        .collect();
    let keybindings = state.keybindings_json();
    let shown = json!({
        "keybindings": short(keybindings.as_array().unwrap(), &defaults),
        "issues": state.issues,
    });
    shown.as_object().unwrap().clone()
}

fn left(path: &Path, given: &Value) -> Value {
    let text = std::fs::read_to_string(path).ok();
    let file = text.map(|text| {
        if given.as_str() == Some(&text) {
            return json!("<as given>");
        }
        let defaults: Vec<Value> = default_rules().iter().map(rule_json).collect();
        match serde_json::from_str::<Value>(&text) {
            Ok(Value::Array(entries)) => {
                let written = js_json::stringify_pretty(&Value::Array(entries.clone())).unwrap();
                if format!("{written}\n") == text {
                    short(&entries, &defaults)
                } else {
                    json!(text)
                }
            }
            _ => json!(text),
        }
    });
    let migrations = std::fs::read_to_string(path.with_file_name("keybindings-migrations")).ok();
    json!({ "file": file, "migrations": migrations })
}

/// Node's words for an entry its schema refuses are not ported.
fn without_messages(mut result: Value) -> Value {
    let told = result["told"].as_array_mut().into_iter().flatten();
    for state in told {
        drop_messages(state);
    }
    drop_messages(&mut result);
    result
}

fn drop_messages(state: &mut Value) {
    for issue in state["issues"].as_array_mut().into_iter().flatten() {
        if issue["kind"] == "keybindings.invalid-entry" {
            issue.as_object_mut().unwrap().shift_remove("message");
        }
    }
}

fn result_of(state: Outcome<Arc<KeybindingsState>>) -> Map<String, Value> {
    match state {
        Ok(state) => shown(&state),
        Err(detail) => Map::from_iter([("error".to_owned(), json!(detail))]),
    }
}

#[test]
fn owns_the_keybindings_as_node_does() {
    let cases: Vec<Value> = serde_json::from_str(GOLDEN).unwrap();
    for case in &cases {
        let name = case["name"].as_str().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("keybindings.json");
        if let Some(file) = case["file"].as_str() {
            std::fs::write(&path, file).unwrap();
        }
        if let Some(migrations) = case["migrations"].as_str() {
            std::fs::write(folder.path().join("keybindings-migrations"), migrations).unwrap();
        }
        let results = case["results"].as_array().unwrap();
        let keybindings = Keybindings::of(path.clone());
        let owner = &keybindings.0;
        let started = || {
            owner.start().unwrap();
            let mut state = result_of(owner.read_state());
            state.insert("left".to_owned(), left(&path, &case["file"]));
            without_messages(state.into())
        };
        assert_eq!(started(), without_messages(results[0].clone()), "{name}");

        // As a stop between the write of the file and that of the settled changes leaves them.
        let settled = folder.path().join("keybindings-migrations");
        match case["migrations"].as_str() {
            Some(migrations) => std::fs::write(&settled, migrations).unwrap(),
            None => _ = std::fs::remove_file(&settled),
        }
        let expected = without_messages(case["restarted"].clone());
        assert_eq!(started(), expected, "{name}: restarted");

        let mut changes = keybindings.changes();
        let steps = case["steps"].as_array().into_iter().flatten();
        for (step, expected) in steps.zip(&results[1..]) {
            let change = [("upsert", UPSERT_KEYBINDING), ("remove", REMOVE_KEYBINDING)]
                .into_iter()
                .find_map(|(key, tag)| Change::read(tag, step.get(key)?));
            let mut result = if let Some(change) = change {
                result_of(owner.change(&change))
            } else {
                match step["outside"].as_str() {
                    Some(text) => std::fs::write(&path, text).unwrap(),
                    None => std::fs::remove_file(&path).unwrap(),
                }
                owner.read_outside_edit().unwrap();
                result_of(owner.read_state())
            };
            let told = changes.has_changed().unwrap().then(|| {
                let state = changes.borrow_and_update();
                Value::from(shown(state.as_deref().unwrap()))
            });
            result.insert("told".to_owned(), told.into_iter().collect());
            result.insert("left".to_owned(), left(&path, &case["file"]));
            let result = without_messages(result.into());
            let expected = without_messages(expected.clone());
            assert_eq!(result, expected, "{name}: {step}");
        }
    }
}

#[tokio::test]
async fn sees_an_edit_from_outside_and_answers_for_node() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("keybindings.json");
    let keybindings = Keybindings::of(path.clone());
    let _watch = keybindings.start().await.unwrap();
    let mut changes = keybindings.changes();
    std::fs::write(&path, "{}").unwrap();
    let changed = tokio::time::timeout(Duration::from_secs(30), changes.changed()).await;
    changed.expect("no change").unwrap();
    assert_eq!(
        changes.borrow_and_update().as_ref().unwrap().issues.len(),
        1
    );

    let answer = keybindings.answer_here();
    let rule = json!({ "key": "mod+shift+y", "command": "chat.find" });
    let failed = answer(UPSERT_KEYBINDING, &rule).unwrap().await.unwrap_err();
    let error = config_error(&path, "expected JSON array");
    assert_eq!(failed, [CauseReason::Fail(error)]);
    std::fs::remove_file(&path).unwrap();
    let saved = answer(UPSERT_KEYBINDING, &rule).unwrap().await.unwrap();
    assert_eq!(saved["issues"], json!([]));
    assert!(answer("anotherTag", &rule).is_none());
}
