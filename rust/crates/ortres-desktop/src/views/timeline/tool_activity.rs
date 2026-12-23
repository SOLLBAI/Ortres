//! What a tool call did, read from its name and input (`packages/shared/src/toolActivity.ts`).

use ortres_shared::js_text::js_trim;
use serde_json::{Map, Value};

use crate::i18n::I18n;

const MAX_PATHS: usize = 8;
const MAX_DEPTH: usize = 4;
const PATH_KEYS: [&str; 8] = [
    "path",
    "filePath",
    "file_path",
    "relativePath",
    "filename",
    "fileName",
    "newPath",
    "oldPath",
];
const NESTED_KEYS: [&str; 7] = [
    "locations",
    "item",
    "input",
    "result",
    "rawInput",
    "data",
    "changes",
];
const QUERY_KEYS: [&str; 6] = ["pattern", "query", "searchTerm", "regex", "grep", "needle"];
const GLOB_KEYS: [&str; 6] = [
    "glob",
    "globPattern",
    "glob_pattern",
    "include",
    "filePattern",
    "file_pattern",
];
const TARGET_KEYS: [&str; 6] = [
    "path",
    "target_directory",
    "targetDirectory",
    "directory",
    "cwd",
    "root",
];

pub fn text(value: Option<&Value>) -> Option<&str> {
    let text = js_trim(value?.as_str()?);
    (!text.is_empty()).then_some(text)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Activity {
    Command,
    Read,
    Search,
    Other,
}

/// `classifyToolActivity`, for a tool known by its name alone.
pub fn classify(tool_name: &str) -> Activity {
    let name = js_trim(tool_name);
    if name.contains("__") || name.contains(['.', '/']) {
        return Activity::Other;
    }
    let is_letter = |c: &char| !matches!(c, '_' | '-') && !c.is_whitespace();
    let name: String = name.chars().filter(is_letter).collect();
    match &*name.to_lowercase() {
        "find" | "grep" | "glob" | "rg" | "ls" => Activity::Search,
        "terminal" | "bash" | "shell" => Activity::Command,
        "read" | "readfile" => Activity::Read,
        _ => Activity::Other,
    }
}

pub fn is_java_script(tool_name: &str) -> bool {
    matches!(tool_name, "js" | "cua_repl.js" | "node_repl.js")
}

/// `dynamicToolSurface`
pub fn uses_computer(tool_name: &str, input: Option<&Value>) -> bool {
    if tool_name == "cua_repl.js" {
        return true;
    }
    let code = input.and_then(|input| input.get("code")?.as_str());
    let Some(code) = code.filter(|_| is_java_script(tool_name)) else {
        return false;
    };
    let calls_sky = code.match_indices("sky").any(|(at, word)| {
        let is_word = |c: char| c.is_ascii_alphanumeric() || c == '_';
        !code[..at].ends_with(is_word) && code[at + word.len()..].trim_start().starts_with('.')
    });
    calls_sky || code.contains("\"@oai/sky\"") || code.contains("'@oai/sky'")
}

/// `dynamicToolTitle`
pub fn title(
    tool_name: &str,
    input: Option<&Value>,
    retained: Option<&str>,
    i18n: &I18n,
) -> Option<String> {
    let of_input = |key: &str| text(input.and_then(|input| input.get(key)));
    if is_java_script(tool_name) {
        let is_own = |title: &&str| {
            !title.eq_ignore_ascii_case("js") && !title.eq_ignore_ascii_case(tool_name)
        };
        let title = of_input("title").or_else(|| retained.filter(is_own));
        return Some(match title {
            Some(title) => title.to_owned(),
            None if uses_computer(tool_name, input) => i18n.t("Computer use"),
            None => i18n.t("Run JavaScript"),
        });
    }
    let skill = of_input("skill").filter(|_| tool_name == "Skill")?;
    Some(i18n.with("Skill: {name}", &[("name", skill)]))
}

fn collect(value: &Value, paths: &mut Vec<String>, depth: usize) {
    if depth > MAX_DEPTH {
        return;
    }
    match value {
        Value::Array(items) => {
            for item in items {
                collect(item, paths, depth + 1);
            }
        }
        Value::Object(record) => {
            for path in PATH_KEYS.iter().filter_map(|key| text(record.get(*key))) {
                if paths.len() < MAX_PATHS && !paths.iter().any(|held| held == path) {
                    paths.push(path.to_owned());
                }
            }
            for nested in NESTED_KEYS.iter().filter_map(|key| record.get(*key)) {
                collect(nested, paths, depth + 1);
            }
        }
        _ => {}
    }
}

/// `collectToolFilePaths`
pub fn file_paths(input: Option<&Value>) -> Vec<String> {
    let mut paths = Vec::new();
    if let Some(input) = input {
        collect(input, &mut paths, 1);
    }
    paths
}

/// `formatReadToolLabel`
pub fn read_label(paths: &[String], i18n: &I18n) -> String {
    let Some((path, more)) = paths.split_first() else {
        return i18n.t("Read file");
    };
    if more.is_empty() {
        return i18n.with("Read {path}", &[("path", path)]);
    }
    let count = more.len().to_string();
    i18n.with(
        "Read {path} +{count} more",
        &[("path", path), ("count", &count)],
    )
}

/// `plural` fills in the count alone.
pub fn fill(message: &str, name: &str, value: &str) -> String {
    message.replace(&format!("{{{name}}}"), value)
}

/// `formatSearchToolLabel`
pub fn search_label(input: Option<&Map<String, Value>>, i18n: &I18n) -> Option<String> {
    let first = |keys: &[&str]| keys.iter().find_map(|key| text(input?.get(*key)));
    let query = first(&QUERY_KEYS);
    let glob = first(&GLOB_KEYS);
    let target = first(&TARGET_KEYS).and_then(|target| {
        let mut parts = target.rsplit(['/', '\\']);
        parts.find(|part| !part.is_empty() && *part != ".")
    });
    Some(match (query, glob, target) {
        (Some(query), _, Some(target)) => i18n.with(
            "Searched {query} in {target}",
            &[("query", query), ("target", target)],
        ),
        (None, Some(glob), Some(target)) => i18n.with(
            "Searched files {glob} in {target}",
            &[("glob", glob), ("target", target)],
        ),
        (_, Some(glob), None) => i18n.with("Searched files {glob}", &[("glob", glob)]),
        (Some(query), None, None) => i18n.with("Searched {query}", &[("query", query)]),
        (None, None, Some(target)) => i18n.with("Searched in {target}", &[("target", target)]),
        (None, None, None) => return None,
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn classifies_tools_by_name() {
        for (name, activity) in [
            ("Read", Activity::Read),
            ("read_file", Activity::Read),
            ("Bash", Activity::Command),
            ("Glob", Activity::Search),
            ("mcp__files__read", Activity::Other),
            ("server.read", Activity::Other),
            ("WebFetch", Activity::Other),
        ] {
            assert_eq!(classify(name), activity, "{name}");
        }
    }

    #[test]
    fn names_scripts_and_skills() {
        let i18n = I18n::default();
        let name = |tool, input: Value, held| title(tool, Some(&input), held, &i18n);
        assert_eq!(
            name("js", json!({"code": "1"}), Some("js")).as_deref(),
            Some("Run JavaScript")
        );
        assert_eq!(
            name("js", json!({"code": "await sky.click()"}), None).as_deref(),
            Some("Computer use")
        );
        assert_eq!(
            name("js", json!({"code": "husky.x"}), None).as_deref(),
            Some("Run JavaScript")
        );
        assert_eq!(
            name("js", json!({"title": "Open the page"}), None).as_deref(),
            Some("Open the page")
        );
        assert_eq!(
            name("Skill", json!({"skill": "review"}), None).as_deref(),
            Some("Skill: review")
        );
        assert_eq!(name("Task", json!({}), Some("x")), None);
    }

    #[test]
    fn finds_the_files_a_call_names() {
        let input = json!({"file_path": "a.rs", "changes": [{"path": "b.rs"}, {"path": "a.rs"}]});
        let paths = file_paths(Some(&input));
        assert_eq!(paths, ["a.rs", "b.rs"]);
        let i18n = I18n::default();
        assert_eq!(read_label(&paths, &i18n), "Read a.rs +1 more");
        assert_eq!(read_label(&[], &i18n), "Read file");
    }

    #[test]
    fn names_searches_by_what_and_where() {
        let label = |input: Value| search_label(input.as_object(), &I18n::default());
        for (input, wanted) in [
            (
                json!({"pattern": "fn", "path": "/a/src/"}),
                "Searched fn in src",
            ),
            (
                json!({"glob": "*.rs", "path": "src"}),
                "Searched files *.rs in src",
            ),
            (
                json!({"query": "fn", "glob": "*.rs"}),
                "Searched files *.rs",
            ),
            (json!({"query": "fn"}), "Searched fn"),
            (json!({"cwd": "C:\\a\\b"}), "Searched in b"),
        ] {
            assert_eq!(label(input).as_deref(), Some(wanted));
        }
        assert_eq!(label(json!({})), None);
    }
}
