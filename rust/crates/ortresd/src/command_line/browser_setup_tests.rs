//! Against what Node's command did on the made-up machines of
//! rust/fixtures/golden/browser_setup/node.json, step by step. Nothing here runs a program.

use pretty_assertions::assert_eq;

use super::*;

#[test]
fn a_new_file_is_never_written_over_another() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("profile");
    write_new(&path, "first").unwrap();
    let refused = write_new(&path, "second").unwrap_err();
    assert!(refused.contains("Remove it"), "{refused}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "first");
}

#[cfg(unix)]
#[test]
fn a_planted_link_does_not_choose_what_is_written() {
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    let folder = tempfile::tempdir().unwrap();
    let (target, link) = (folder.path().join("target"), folder.path().join("profile"));
    symlink(&target, &link).unwrap();
    // Only what the link leads to is looked at, so this one passes for a missing profile.
    assert!(!ThisMachine.exists(&link.to_string_lossy()));
    let refused = write_new(&link, "profile").unwrap_err();
    assert!(refused.contains("Remove it"), "{refused}");
    assert!(!target.exists());

    std::fs::remove_file(&link).unwrap();
    write_new(&link, "profile").unwrap();
    let mode = std::fs::metadata(&link).unwrap().permissions().mode();
    assert_eq!(mode & 0o777 & !0o644, 0);
}

/// The command is for Linux alone, and its paths are not those of Windows.
#[cfg(unix)]
mod like_node {
    use std::cell::RefCell;
    use std::collections::HashMap;

    use pretty_assertions::assert_eq;
    use serde_json::{Value, json};

    use super::*;

    const NODE: &str = include_str!("../../../../fixtures/golden/browser_setup/node.json");

    struct MadeUp<'a> {
        given: &'a Value,
        files: RefCell<HashMap<String, String>>,
        events: RefCell<Vec<Value>>,
    }

    fn line(program: &str, args: &[&str]) -> String {
        let mut words = vec![program];
        words.extend(args);
        words.join(" ")
    }

    impl MadeUp<'_> {
        fn did(&self, what: &str, text: &str) -> usize {
            let event = json!({ what: text });
            let mut events = self.events.borrow_mut();
            let before = events.iter().filter(|done| **done == event).count();
            events.push(event);
            before
        }
    }

    impl Machine for MadeUp<'_> {
        fn text(&self, path: &str) -> Option<String> {
            self.files.borrow().get(path).cloned()
        }

        fn exists(&self, path: &str) -> bool {
            self.files.borrow().contains_key(path)
        }

        fn names(&self, folder: &str) -> Vec<String> {
            let folder = format!("{folder}/");
            let files = self.files.borrow();
            let inside = files.keys().filter_map(|path| path.strip_prefix(&folder));
            let mut names: Vec<_> = inside
                .filter_map(|path| path.split('/').next())
                .map(str::to_owned)
                .collect();
            names.sort();
            names.dedup();
            names
        }

        fn write_new(&self, path: &str, text: &str) -> Result<(), String> {
            self.did("write", path);
            if let Some(detail) = self.given["writeError"].as_str() {
                return Err(detail.to_owned());
            }
            let before = self
                .files
                .borrow_mut()
                .insert(path.to_owned(), text.to_owned());
            assert_eq!(before, None);
            Ok(())
        }

        async fn read(&self, program: &str, args: &[&str], read: Read) -> String {
            let line = line(program, args);
            let what = match read {
                Read::Output | Read::OutputSoon => "read",
                Read::AllSoon => "readAll",
            };
            let before = self.did(what, &line);
            let answers = self.given["outputs"][&line].as_array();
            let answer = answers.and_then(|answers| answers.get(before).or(answers.last()));
            answer.map_or_else(String::new, |answer| answer.as_str().unwrap().to_owned())
        }

        async fn step(&self, program: &str, args: &[&str]) -> Result<i32, String> {
            let line = line(program, args);
            self.did("step", &line);
            if let Some(detail) = self.given["stepErrors"][&line].as_str() {
                return Err(detail.to_owned());
            }
            let code = self.given["exits"][&line].as_i64().unwrap_or_default();
            Ok(i32::try_from(code).unwrap())
        }

        fn print(&self, text: &str) {
            self.did("print", text);
        }
    }

    #[tokio::test]
    async fn does_the_same_in_the_same_order() {
        let golden: Value = serde_json::from_str(NODE).unwrap();
        for case in golden["cases"].as_array().unwrap() {
            let (name, given) = (&case["name"], &case["given"]);
            let texts = |value: &Value| -> HashMap<String, String> {
                serde_json::from_value(value.clone()).unwrap()
            };
            let words = |value: &Value| value.as_str().unwrap().to_owned();
            let machine = MadeUp {
                given,
                files: RefCell::new(texts(&given["files"])),
                events: RefCell::default(),
            };
            let request = Request {
                process: HostProcess {
                    environment: texts(&given["environment"]),
                    platform: words(&given["platform"]),
                    executable_path: words(&golden["executablePath"]),
                    arguments: serde_json::from_value(golden["arguments"].clone()).unwrap(),
                    is_executable: false,
                    invoked_as: String::new(),
                    working_directory: words(&golden["homeDirectory"]),
                    home_directory: words(&golden["homeDirectory"]),
                    version: String::new(),
                },
                user_id: given["userId"]
                    .as_u64()
                    .map(|id| u32::try_from(id).unwrap()),
                base_dir: given["baseDir"].as_str(),
            };
            let error = match set_up(&request, &machine).await {
                Ok(()) => Value::Null,
                Err(Failure(message)) => json!(message),
            };
            let events = Value::Array(machine.events.take());
            assert_eq!(events, case["events"], "{name}");
            assert_eq!(error, case["error"], "{name}");
            let profile = machine.files.borrow().get(APPARMOR_PROFILE_PATH).cloned();
            assert_eq!(json!(profile), case["profile"], "{name}");
        }
    }
}
