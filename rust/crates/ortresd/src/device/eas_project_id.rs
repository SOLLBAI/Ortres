#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use regex::Regex;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

pub const CONFIG_FILES: &[&str] = &[
    "app.config.ts",
    "app.config.mts",
    "app.config.js",
    "app.config.mjs",
    "app.config.cjs",
];
pub const JSON_CONFIG_FILES: &[&str] = &["app.config.json", "app.json"];
pub static UUID: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$").unwrap()
});
pub static QUOTED_PROJECT_ID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)\bprojectId["']?\s*:\s*["'`]([^"'`\n]*)["'`]"#).unwrap());
pub static PROJECT_ID_MENTION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\bprojectId\b").unwrap());
pub const MAX_CONFIG_LENGTH: usize = 256 * 1024;
pub const MAX_MENTIONS: usize = 32;
pub static SPREAD_LATER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\.\.\.").unwrap());
pub static SPREAD_FILLER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:\s+|//[^\n\r\u2028\u2029]*|/\*.*?\*/|\()").unwrap());
pub const EXTRA_OF_CONFIG: &str = r#"config(?:\s*\.\s*extra|\s*\[\s*["']extra["']\s*\])"#;
pub const EAS_OF_CONFIG: &str =
    r#"config(?:\s*\.\s*extra|\s*\[\s*["']extra["']\s*\])(?:\s*\.\s*eas|\s*\[\s*["']eas["']\s*\])"#;
pub const HOLDER_END: &str = "";
pub static HOLDER_AT_EXTRA: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!("{}{}", EXTRA_OF_CONFIG, HOLDER_END)).unwrap());
pub static HOLDER_AT_EAS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!("{}{}", EAS_OF_CONFIG, HOLDER_END)).unwrap());
pub static CONFIG_AT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!("config{}", HOLDER_END)).unwrap());
pub static CONFIG_PART_AT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r#"config(?:\s*\??\.\s*([A-Za-z_$][A-Za-z0-9_$\u{{200c}}\u{{200d}}]*))+{}"#,
        HOLDER_END
    ))
    .unwrap()
});
pub static PART_OPENER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?:[{,]\s*["']?([A-Za-z_$][A-Za-z0-9_$\u{200c}\u{200d}]*)["']?\s*:\s*[\[{]\s*)"#)
        .unwrap()
});
pub static ASSIGNS_OVER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\bObject\s*\.\s*assign\b|\bassign\s*\(").unwrap());
pub static REPLACES_HOLDER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?:\.\s*(?:extra|eas)|\[\s*["'](?:extra|eas)["']\s*\])\s*=|\bdelete\b|\brequire\s*\(|\bimport\s*\("#)
        .unwrap()
});
pub static EXTRA_OR_EAS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?:\b(extra|eas)|["'](extra|eas)["']\s*\]?)\s*:\s*"#).unwrap());
pub static SHORTHAND_EXTRA_OR_EAS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(extra|eas)\s*[,}]").unwrap());

fn is_js_whitespace(c: char) -> bool {
    matches!(
        c,
        '\u{0009}'
            | '\u{000A}'
            | '\u{000B}'
            | '\u{000C}'
            | '\u{000D}'
            | '\u{0020}'
            | '\u{00A0}'
            | '\u{1680}'
            | '\u{2000}'
            ..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
    )
}

fn skip_whitespace_and_comments(s: &str, mut idx: usize) -> usize {
    let chars: Vec<char> = s.chars().collect();
    while idx < chars.len() {
        let c = chars[idx];
        if is_js_whitespace(c) {
            idx += 1;
            continue;
        }
        if c == '/' && idx + 1 < chars.len() && chars[idx + 1] == '/' {
            idx += 2;
            while idx < chars.len() {
                let cc = chars[idx];
                if cc == '\n' || cc == '\r' || cc == '\u{2028}' || cc == '\u{2029}' {
                    break;
                }
                idx += 1;
            }
            continue;
        }
        if c == '/' && idx + 1 < chars.len() && chars[idx + 1] == '*' {
            idx += 2;
            while idx + 1 < chars.len() {
                if chars[idx] == '*' && chars[idx + 1] == '/' {
                    idx += 2;
                    break;
                }
                idx += 1;
            }
            continue;
        }
        break;
    }
    idx
}

fn is_valid_quoted_ending(s: &str, after_quote_idx: usize) -> bool {
    let idx = skip_whitespace_and_comments(s, after_quote_idx);
    let chars: Vec<char> = s.chars().collect();
    if idx >= chars.len() {
        return true;
    }
    let c = chars[idx];
    matches!(c, ',' | ';' | '}' | ']')
}

#[derive(Debug, Clone)]
pub struct Extra {
    pub eas: Option<Eas>,
}
#[derive(Debug, Clone)]
pub struct Eas {
    pub project_id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct AppJson {
    pub expo: Option<Expo>,
    pub extra: Option<Extra>,
}
#[derive(Debug, Clone)]
pub struct Expo {
    pub extra: Option<Extra>,
}

fn decode_app_json(s: &str) -> Option<AppJson> {
    let v: serde_json::Value = serde_json::from_str(s).ok()?;
    let obj = v.as_object()?;
    let mut app = AppJson {
        expo: None,
        extra: None,
    };
    if let Some(expo_val) = obj.get("expo")
        && let Some(expo_obj) = expo_val.as_object()
    {
        let mut expo = Expo { extra: None };
        if let Some(extra_val) = expo_obj.get("extra")
            && let Some(extra_obj) = extra_val.as_object()
        {
            let mut extra = Extra { eas: None };
            if let Some(eas_val) = extra_obj.get("eas")
                && let Some(eas_obj) = eas_val.as_object()
            {
                let mut eas = Eas { project_id: None };
                if let Some(pid) = eas_obj.get("projectId")
                    && let Some(pid_str) = pid.as_str()
                {
                    eas.project_id = Some(pid_str.to_string());
                }
                extra.eas = Some(eas);
            }
            expo.extra = Some(extra);
        }
        app.expo = Some(expo);
    }
    if let Some(extra_val) = obj.get("extra")
        && let Some(extra_obj) = extra_val.as_object()
    {
        let mut extra = Extra { eas: None };
        if let Some(eas_val) = extra_obj.get("eas")
            && let Some(eas_obj) = eas_val.as_object()
        {
            let mut eas = Eas { project_id: None };
            if let Some(pid) = eas_obj.get("projectId")
                && let Some(pid_str) = pid.as_str()
            {
                eas.project_id = Some(pid_str.to_string());
            }
            extra.eas = Some(eas);
        }
        app.extra = Some(extra);
    }
    Some(app)
}

fn static_config_use(source: &str) -> &'static str {
    let mut spreads = 0;
    let mut at = 0;
    let chars: Vec<char> = source.chars().collect();
    let s = source;
    loop {
        let next_opt = s[at..].find("...");
        let next = match next_opt {
            Some(idx) => at + idx,
            None => {
                return if spreads > 0 { "spreads" } else { "unclear" };
            }
        };
        at = next + 3;
        loop {
            let before = at;
            while at < chars.len() && is_js_whitespace(chars[at]) {
                at += 1;
            }
            if at + 1 < chars.len() && chars[at] == '/' && chars[at + 1] == '/' {
                at += 2;
                while at < chars.len() {
                    let cc = chars[at];
                    if cc == '\n' || cc == '\r' || cc == '\u{2028}' || cc == '\u{2029}' {
                        break;
                    }
                    at += 1;
                }
                continue;
            }
            if at + 1 < chars.len() && chars[at] == '/' && chars[at + 1] == '*' {
                at += 2;
                while at + 1 < chars.len() {
                    if chars[at] == '*' && chars[at + 1] == '/' {
                        at += 2;
                        break;
                    }
                    at += 1;
                }
                continue;
            }
            if at < chars.len() && chars[at] == '(' {
                at += 1;
                continue;
            }
            if at == before {
                break;
            }
        }
        if s[at..].starts_with("config") {
            spreads += 1;
            continue;
        }
        let remaining = &s[at..];
        if remaining.starts_with("extra") || remaining.starts_with("eas") {
            spreads += 1;
            continue;
        }
        return "replaces";
    }
}

fn keeps_static_extra(source: &str) -> bool {
    let chars: Vec<char> = source.chars().collect();
    for i in 0..chars.len() {
        let substr = &source[i..];
        let is_extra = substr.starts_with("extra");
        let is_eas = substr.starts_with("eas");
        if !is_extra && !is_eas {
            continue;
        }
        let keyword_len = if is_extra { 5 } else { 3 };
        let after_keyword = i + keyword_len;
        if after_keyword >= chars.len() {
            continue;
        }
        if i > 0 {
            let prev = chars[i - 1];
            if prev == '.' || prev == '$' || prev.is_alphanumeric() || prev == '_' {
                continue;
            }
        }
        let mut j = after_keyword;
        while j < chars.len() && is_js_whitespace(chars[j]) {
            j += 1;
        }
        if j < chars.len() && (chars[j] == ',' || chars[j] == '}') {
            return false;
        }
    }
    let mut entries = 0;
    for cap in EXTRA_OR_EAS.captures_iter(source) {
        entries += 1;
        if entries > MAX_MENTIONS {
            eprintln!("keeps false too many entries");
            return false;
        }
        let full_match = cap.get(0).unwrap();
        let at = full_match.end();
        if at >= source.len() {
            eprintln!("keeps false at >= len");
            return false;
        }
        let remaining = &source[at..].trim_start_matches(|c: char| is_js_whitespace(c));
        if !remaining.starts_with('{') {
            eprintln!(
                "keeps false not {{ after extra/eas, remaining: {:?}",
                &remaining[..remaining.len().min(50)]
            );
            return false;
        }
        let mut idx = at + (source[at..].len() - remaining.len()) + 1;
        idx = skip_whitespace_and_comments(source, idx);
        if !source[idx..].starts_with("...") {
            eprintln!(
                "keeps false not ... after {{, got {:?}",
                source[idx..].chars().take(20).collect::<String>()
            );
            return false;
        }
        idx += 3;
        idx = skip_whitespace_and_comments(source, idx);
        if !source[idx..].contains("config") {
            eprintln!("keeps false no config after ...");
            return false;
        }
    }
    true
}

pub fn project_ids_of(dir: &Path) -> Option<Vec<String>> {
    let mut config_path: Option<PathBuf> = None;
    for file in CONFIG_FILES {
        let p = dir.join(file);
        if p.exists() {
            config_path = Some(p);
            break;
        }
    }

    let mut ids: Vec<String> = Vec::new();

    if let Some(config_file) = config_path {
        let source =
            std::fs::read_to_string(&config_file).unwrap_or_else(|_| "projectId".to_string());
        if source.len() > MAX_CONFIG_LENGTH {
            eprintln!("too long");
            return None;
        }
        let mentions = PROJECT_ID_MENTION.find_iter(&source).count();
        if mentions > MAX_MENTIONS {
            eprintln!("too many mentions");
            return None;
        }

        let mut quoted_values: Vec<(String, usize, usize)> = Vec::new();
        for mat in QUOTED_PROJECT_ID.captures_iter(&source) {
            let full = mat.get(0).unwrap();
            let value = mat.get(1).unwrap().as_str().to_string();
            let start = full.start();
            let end = full.end();
            if !is_valid_quoted_ending(&source, end) {
                continue;
            }
            quoted_values.push((value, start, end));
        }

        let quoted = quoted_values
            .iter()
            .map(|(v, _, _)| v.clone())
            .collect::<Vec<_>>();

        if quoted.len() != mentions {
            return None;
        }
        if quoted.iter().any(|id| id.contains("${")) {
            return None;
        }
        if ASSIGNS_OVER.is_match(&source) || REPLACES_HOLDER.is_match(&source) {
            return None;
        }
        for (_, _, end) in &quoted_values {
            let after = &source[*end..];
            if SPREAD_LATER.is_match(after) {
                return None;
            }
        }

        let has_uuid = quoted.iter().any(|id| UUID.is_match(id));
        if !has_uuid {
            let use_type = static_config_use(&source);
            if use_type != "spreads" || !keeps_static_extra(&source) {
                return None;
            }
        }

        ids.extend(
            quoted
                .into_iter()
                .filter(|id| UUID.is_match(id))
                .map(|id| id.to_lowercase()),
        );
    }

    for file in JSON_CONFIG_FILES {
        let p = dir.join(file);
        let json_content = match std::fs::read_to_string(&p) {
            Ok(s) => Some(s),
            Err(e) => {
                if e.kind() == std::io::ErrorKind::NotFound {
                    continue;
                } else {
                    return None;
                }
            }
        };
        if let Some(json_str) = json_content {
            let decoded = decode_app_json(&json_str)?;
            let id_opt = decoded
                .expo
                .as_ref()
                .and_then(|e| e.extra.as_ref())
                .and_then(|ex| ex.eas.as_ref())
                .and_then(|eas| eas.project_id.as_ref())
                .or_else(|| {
                    decoded
                        .extra
                        .as_ref()
                        .and_then(|ex| ex.eas.as_ref())
                        .and_then(|eas| eas.project_id.as_ref())
                });
            if let Some(id) = id_opt
                && UUID.is_match(id)
            {
                ids.push(id.to_lowercase());
            }
            break;
        }
    }

    Some(ids)
}

pub fn find_eas_project_id(workspace_root: &Path) -> Option<String> {
    let mut directories: Vec<PathBuf> = vec![workspace_root.to_path_buf()];

    for sub in &["apps", "packages"] {
        let parent = workspace_root.join(sub);
        if let Ok(entries) = std::fs::read_dir(&parent) {
            for entry in entries.flatten() {
                if let Ok(meta) = entry.metadata()
                    && meta.is_dir()
                {
                    directories.push(entry.path());
                }
            }
        }
    }

    let mut all_ids: Vec<Option<Vec<String>>> = Vec::new();
    for dir in &directories {
        all_ids.push(project_ids_of(dir));
    }

    if all_ids.iter().any(|opt| opt.is_none()) {
        return None;
    }

    let mut distinct: HashSet<String> = HashSet::new();
    for opt in all_ids.into_iter().flatten() {
        for id in opt {
            distinct.insert(id);
        }
    }

    if distinct.len() == 1 {
        distinct.into_iter().next()
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    const ID_A: &str = "d763fcb8-d37c-41ea-a773-b54a0ab4a454";
    const ID_B: &str = "54d70eaf-b0a3-477a-a9cd-2cf81a5c84c9";

    fn workspace_with_files(files: &[(&str, &str)]) -> TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (file, content) in files {
            let path = dir.path().join(file);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(&path, content).unwrap();
        }
        dir
    }

    #[test]
    fn reads_literal_project_id_without_running_it() {
        let dir = TempDir::new().unwrap();
        let mobile_dir = dir.path().join("apps/mobile");
        fs::create_dir_all(&mobile_dir).unwrap();
        let config_path = mobile_dir.join("app.config.ts");
        let marker = dir.path().join("config-ran");
        fs::write(
            &config_path,
            format!(
                r#"import {{ writeFileSync }} from "node:fs";
        writeFileSync("{}", "");
        export default {{ extra: {{ eas: {{ projectId: "{}" }} }} }};"#,
                marker.display(),
                ID_A
            ),
        )
        .unwrap();
        let result = find_eas_project_id(dir.path());
        assert_eq!(result, Some(ID_A.to_string()));
        assert!(!marker.exists());
    }

    #[test]
    fn falls_back_to_app_json_and_does_not_compute() {
        let dir = workspace_with_files(&[(
            "app.json",
            &format!(
                r#"{{"expo":{{"extra":{{"eas":{{"projectId":"{}"}}}}}}}}"#,
                ID_B
            ),
        )]);
        assert_eq!(find_eas_project_id(dir.path()), Some(ID_B.to_string()));

        let dir2 = workspace_with_files(&[(
            "app.config.ts",
            &format!(
                r#"const parts = {};
        export default {{ extra: {{ eas: {{ projectId: parts.join("-") }} }} }};"#,
                serde_json::to_string(&ID_A.split('-').collect::<Vec<_>>()).unwrap()
            ),
        )]);
        assert_eq!(find_eas_project_id(dir2.path()), None);
    }

    #[test]
    fn reads_one_project_id_whatever_else_it_holds() {
        let dir = workspace_with_files(&[
            (
                "app.config.js",
                &format!(
                    r#"export default {{
        assetBundlePatterns: ["**/*"],
        extra: {{ eas: {{ projectId: "{}" }}, firebase: {{ projectId: "my-app-12345" }} }},
      }};
      /** docs */"#,
                    ID_A
                ),
            ),
            (
                "app.json",
                &format!(
                    r#"{{"expo":{{"extra":{{"eas":{{"projectId":"{}"}}}}}}}}"#,
                    ID_A
                ),
            ),
        ]);
        assert_eq!(find_eas_project_id(dir.path()), Some(ID_A.to_string()));
    }

    #[test]
    fn gives_no_answer_when_comment_keeps_old_project_id() {
        let dir = workspace_with_files(&[(
            "app.config.js",
            &format!(
                r#"// projectId: "{}" (the old production project)
        export default {{ extra: {{ eas: {{ projectId: "{}" }} }} }};"#,
                ID_B, ID_A
            ),
        )]);
        assert_eq!(find_eas_project_id(dir.path()), None);
    }

    #[test]
    fn gives_no_answer_when_sets_from_variable() {
        let dir = workspace_with_files(&[
            (
                "apps/mobile/app.config.ts",
                r#"export default {
        extra: { eas: { projectId: process.env.EAS_PROJECT_ID } },
      };"#,
            ),
            (
                "apps/kiosk/app.json",
                &format!(
                    r#"{{"expo":{{"extra":{{"eas":{{"projectId":"{}"}}}}}}}}"#,
                    ID_B
                ),
            ),
        ]);
        assert_eq!(find_eas_project_id(dir.path()), None);
    }

    #[test]
    fn gives_no_answer_when_spread_after_id_may_replace() {
        let dir = workspace_with_files(&[(
            "apps/mobile/app.config.js",
            &format!(
                r#"import {{ eas }} from "./app.shared.js";
        export default {{ extra: {{ eas: {{ projectId: "{}", ...eas }} }} }};"#,
                ID_A
            ),
        )]);
        assert_eq!(find_eas_project_id(dir.path()), None);
    }

    #[test]
    fn reads_app_json_id_through_extra_and_eas_spreads() {
        let dir = workspace_with_files(&[
            (
                "app.config.js",
                r#"module.exports = ({ config }) => ({
        ...config,
        extra: { ...config?.["extra"], eas: { ...config.extra?.eas, build: { experimental: true } }, other: 1 },
      });"#,
            ),
            (
                "app.json",
                &format!(
                    r#"{{"expo":{{"extra":{{"eas":{{"projectId":"{}"}}}}}}}}"#,
                    ID_A
                ),
            ),
        ]);
        assert_eq!(find_eas_project_id(dir.path()), Some(ID_A.to_string()));
    }

    #[test]
    fn uses_app_json_when_config_never_mentions_id() {
        let dir = workspace_with_files(&[
            (
                "app.config.js",
                r#"export default ({ config }) => ({ ...config, name: "Mobile" });"#,
            ),
            (
                "app.json",
                &format!(
                    r#"{{"expo":{{"extra":{{"eas":{{"projectId":"{}"}}}}}}}}"#,
                    ID_B
                ),
            ),
        ]);
        assert_eq!(find_eas_project_id(dir.path()), Some(ID_B.to_string()));
    }

    #[test]
    fn does_not_guess_between_apps_different_projects() {
        let dir = workspace_with_files(&[
            (
                "apps/one/app.json",
                &format!(
                    r#"{{"expo":{{"extra":{{"eas":{{"projectId":"{}"}}}}}}}}"#,
                    ID_A
                ),
            ),
            (
                "apps/two/app.json",
                &format!(
                    r#"{{"expo":{{"extra":{{"eas":{{"projectId":"{}"}}}}}}}}"#,
                    ID_B
                ),
            ),
        ]);
        assert_eq!(find_eas_project_id(dir.path()), None);
    }
}
