//! Against what the Node commands printed and left behind
//! (rust/fixtures/golden/command_line/theme.json).

use pretty_assertions::assert_eq;
use regex::Regex;
use serde_json::json;

use super::super::tests::{Machine, invocation, plain, refuses_as_node_does};
use super::*;

const NODE: &str = include_str!("../../../../fixtures/golden/command_line/theme.json");
const NIGHTFALL: &str =
    r##"{"name":"Nightfall","appearance":"dark","canvas":"#1a1b26","accent":"#7aa2f7"}"##;

fn golden() -> Value {
    serde_json::from_str(NODE).unwrap()
}

/// With the paths of the default home alike too, as the recorder makes them.
fn shown(text: &str, folder: &str) -> String {
    let separators = Regex::new(r"\\+").unwrap();
    let paths = Regex::new(r"\.ortres[\\/][^\s'.)]*").unwrap();
    let text = plain(text, folder);
    let text = paths.replace_all(&text, |path: &regex::Captures<'_>| {
        separators.replace_all(&path[0], "/").into_owned()
    });
    text.into_owned()
}

fn names_in(folder: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    let names = entries.map(|entry| entry.unwrap().file_name().into_string().unwrap());
    let mut names: Vec<_> = names.collect();
    names.sort();
    names
}

/// The settings and the published themes of every home, by path.
fn left(root: &str) -> Value {
    let mut found = Map::new();
    for state in ["home/userdata", "user/.ortres/userdata", "user/.ortres/dev"] {
        let mut names = vec![format!("{state}/settings.json")];
        let published = names_in(&Path::new(root).join(state).join("themes"));
        names.extend(
            published
                .iter()
                .map(|name| format!("{state}/themes/{name}")),
        );
        for name in names {
            let path = Path::new(root).join(&name);
            if path.is_file() {
                let text = std::fs::read_to_string(path).unwrap();
                found.insert(name, Value::from(plain(&text, root)));
            }
        }
    }
    Value::Object(found)
}

async fn repeats(name: &str) {
    let machine = Machine::new().await;
    let root = &machine.root;
    let unnamed = Host::new(
        Vec::new(),
        machine.host.home_directory.clone(),
        machine.host.working_directory.clone(),
    );
    let host = if name == "dev" {
        &unnamed
    } else {
        &machine.host
    };
    for step in golden()["flows"][name].as_array().unwrap() {
        for (path, text) in step["files"].as_object().unwrap() {
            let path = Path::new(root).join(path);
            let Some(text) = text.as_str() else {
                std::fs::create_dir_all(path).unwrap();
                continue;
            };
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let text = text.replace("{pid}", &std::process::id().to_string());
            std::fs::write(path, text).unwrap();
        }
        let args: Vec<String> = serde_json::from_value(step["args"].clone()).unwrap();
        let args: Vec<_> = args.iter().map(|arg| arg.replacen('$', root, 1)).collect();
        let args: Vec<_> = args.iter().map(String::as_str).collect();
        let printed = match answer(&invocation(&args), host) {
            Ok(stdout) => json!([shown(&format!("{stdout}\n"), root), null]),
            Err(Failure(message)) => {
                let own = host.command("theme", &[]);
                json!([null, shown(&message.replace(&own, "t3 theme"), root)])
            }
        };
        assert_eq!(
            printed,
            json!([step["stdout"], step["message"]]),
            "{}",
            step["args"]
        );
        assert_eq!(left(root), step["left"], "after {}", step["args"]);
    }
}

#[test]
fn reads_and_refuses_command_lines_as_node_does() {
    refuses_as_node_does(&golden()["parsed"]);
}

#[tokio::test]
async fn theme_set_names_the_clear_command_for_the_same_home() {
    let machine = Machine::new().await;
    let base = machine.home.base_dir.to_string_lossy().into_owned();
    let args = ["theme", "set", "  ", "--base-dir", &base];
    let Failure(error) = answer(&invocation(&args), &machine.host).unwrap_err();
    let clear =
        super::super::service::command(&invocation(&args), &machine.host, "theme clear", &[]);
    assert!(clear.contains("--base-dir"));
    assert!(
        error.contains(&format!("run `{clear}` to remove the theme")),
        "{error}"
    );

    let Failure(error) = answer(&invocation(&["theme", "set", "  "]), &machine.host).unwrap_err();
    let clear = super::super::service::command(
        &invocation(&["theme", "set", "  "]),
        &machine.host,
        "theme clear",
        &[],
    );
    assert!(!clear.contains("--base-dir"));
    assert!(
        error.contains(&format!("run `{clear}` to remove the theme")),
        "{error}"
    );
}

#[tokio::test]
async fn sets_shows_and_clears_a_theme_as_node_does() {
    repeats("ids").await;
}

#[tokio::test]
async fn publishes_theme_files_as_node_does() {
    repeats("files").await;
}

#[tokio::test]
async fn keeps_the_other_settings_as_node_does() {
    repeats("settings").await;
}

#[tokio::test]
async fn never_writes_over_settings_that_it_cannot_read() {
    repeats("unreadable").await;
}

#[tokio::test]
async fn follows_a_dev_server_in_the_default_home() {
    repeats("dev").await;
}

struct Publishing {
    machine: Machine,
    themes: PathBuf,
    published: PathBuf,
}

impl Publishing {
    async fn new() -> Self {
        let machine = Machine::new().await;
        let app = Path::new(&machine.root).join("app");
        std::fs::write(app.join("nightfall.json"), NIGHTFALL).unwrap();
        let themes = machine.home.state_dir.join("themes");
        Self {
            published: themes.join("nightfall.json"),
            themes,
            machine,
        }
    }

    /// `then` runs in place of the write of the settings, which fails.
    fn fail_after(&self, then: impl FnOnce()) {
        let set_theme = invocation(&["theme", "set", "app/nightfall.json"]);
        let failure = set(&set_theme, &self.machine.host, |_, theme_id| {
            assert_eq!(theme_id, Some("nightfall"));
            assert_eq!(std::fs::read_to_string(&self.published).unwrap(), NIGHTFALL);
            then();
            Err(Failure("not written".to_owned()))
        });
        assert_eq!(failure, Err(Failure("not written".to_owned())));
    }
}

#[tokio::test]
async fn puts_the_previous_theme_back_when_the_settings_are_not_written() {
    let publishing = Publishing::new().await;
    std::fs::create_dir_all(&publishing.themes).unwrap();
    std::fs::write(&publishing.published, "previous").unwrap();
    publishing.fail_after(|| {});
    let kept = std::fs::read_to_string(&publishing.published).unwrap();
    assert_eq!(kept, "previous");
    assert_eq!(names_in(&publishing.themes), ["nightfall.json"]);
}

#[tokio::test]
async fn takes_a_new_theme_away_when_the_settings_are_not_written() {
    let publishing = Publishing::new().await;
    publishing.fail_after(|| {});
    assert!(names_in(&publishing.themes).is_empty());
}

#[tokio::test]
async fn leaves_a_theme_that_someone_else_published_meanwhile() {
    for has_previous in [false, true] {
        let publishing = Publishing::new().await;
        if has_previous {
            std::fs::create_dir_all(&publishing.themes).unwrap();
            std::fs::write(&publishing.published, "previous").unwrap();
        }
        publishing.fail_after(|| {
            let other = publishing.themes.join("other");
            std::fs::write(&other, "other").unwrap();
            std::fs::rename(&other, &publishing.published).unwrap();
        });
        let kept = std::fs::read_to_string(&publishing.published).unwrap();
        assert_eq!(kept, "other");
        assert_eq!(names_in(&publishing.themes), ["nightfall.json"]);
    }
}

#[tokio::test]
async fn refuses_a_file_that_is_too_large() {
    let publishing = Publishing::new().await;
    let file = Path::new(&publishing.machine.root).join("app/large.json");
    std::fs::write(file, " ".repeat(MAX_THEME_FILE_BYTES as usize + 1)).unwrap();
    let set_theme = invocation(&["theme", "set", "app/large.json"]);
    let expected =
        "app/large.json is larger than 616384 bytes, which is more than a theme can publish.";
    assert_eq!(
        answer(&set_theme, &publishing.machine.host),
        Err(Failure(expected.to_owned()))
    );
    assert!(!publishing.themes.exists() || names_in(&publishing.themes).is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn never_writes_through_a_link_at_the_staging_path() {
    let publishing = Publishing::new().await;
    std::fs::create_dir_all(&publishing.themes).unwrap();
    let victim = Path::new(&publishing.machine.root).join("victim.txt");
    std::fs::write(&victim, "precious").unwrap();
    let staging = format!("nightfall.json.staging-{}", std::process::id());
    std::os::unix::fs::symlink(&victim, publishing.themes.join(staging)).unwrap();
    let set_theme = invocation(&["theme", "set", "app/nightfall.json"]);
    answer(&set_theme, &publishing.machine.host).unwrap();
    assert_eq!(std::fs::read_to_string(&victim).unwrap(), "precious");
    let published = std::fs::read_to_string(&publishing.published).unwrap();
    assert_eq!(published, NIGHTFALL);
}
