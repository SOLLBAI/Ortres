use serde_json::{Map, Value};
use std::collections::HashSet;

pub fn is_js_whitespace(c: char) -> bool {
    matches!(
        c,
        '\u{9}'..='\u{d}' | '\u{20}' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}'
    )
}

pub fn js_trim(value: &str) -> &str {
    value.trim_matches(is_js_whitespace)
}

fn as_record(value: Option<&Value>) -> Option<&Map<String, Value>> {
    match value {
        Some(Value::Object(m)) => Some(m),
        _ => None,
    }
}

pub fn as_trimmed_string(value: Option<&Value>) -> Option<String> {
    let s = value?.as_str()?;
    let t = js_trim(s);
    if t.is_empty() {
        None
    } else {
        Some(t.to_owned())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeSkillInvocation {
    pub name: String,
    pub args: Option<String>,
}

pub fn claude_skill_invocation(
    tool_name: Option<&str>,
    input: Option<&Value>,
) -> Option<ClaudeSkillInvocation> {
    if tool_name != Some("Skill") {
        return None;
    }
    let record = as_record(input)?;
    let name = as_trimmed_string(record.get("skill"))?;
    let args = as_trimmed_string(record.get("args"));
    Some(ClaudeSkillInvocation { name, args })
}

pub fn is_java_script_repl_tool(tool_name: Option<&str>) -> bool {
    matches!(
        tool_name,
        Some("js") | Some("cua_repl.js") | Some("node_repl.js")
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolSource {
    pub key: &'static str,
    pub name: &'static str,
    pub kind: &'static str,
}

pub const COMPUTER_USE_TOOL_SOURCE: ToolSource = ToolSource {
    key: "computer-use",
    name: "Computer Use",
    kind: "computer",
};

fn is_ascii_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

pub fn dynamic_tool_surface(
    tool_name: Option<&str>,
    input: Option<&Value>,
) -> Option<&'static str> {
    if tool_name == Some("cua_repl.js") {
        return Some("computer");
    }
    if !is_java_script_repl_tool(tool_name) {
        return None;
    }
    let record = as_record(input)?;
    let code_val = record.get("code")?;
    let code = code_val.as_str()?;
    // Pattern 1: \bsky\s*\.
    // Need to find every occurrence of "sky" where char before (if any) not ascii word char, then zero or more js_whitespace, then '.'
    let chars: Vec<char> = code.chars().collect();
    for i in 0..chars.len().saturating_sub(2) {
        if chars[i] == 's' && chars[i + 1] == 'k' && chars[i + 2] == 'y' {
            // Check char before
            if i > 0 && is_ascii_word_char(chars[i - 1]) {
                continue;
            }
            // Check after sky
            let mut j = i + 3;
            while j < chars.len() && is_js_whitespace(chars[j]) {
                j += 1;
            }
            if j < chars.len() && chars[j] == '.' {
                return Some("computer");
            }
        }
    }
    // Pattern 2: ["']@oai/sky["']
    // Need char before @oai/sky is " or ', and char after is " or '
    let needle = "@oai/sky";
    for i in 0..chars.len() {
        if i + 8 <= chars.len() {
            let slice: String = chars[i..i + 8].iter().collect();
            if slice == needle && i > 0 && (chars[i - 1] == '"' || chars[i - 1] == '\'') && {
                let after = i + 8;
                after < chars.len() && (chars[after] == '"' || chars[after] == '\'')
            } {
                return Some("computer");
            }
        }
    }
    None
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DynamicToolTitle {
    Title { title: String },
    ComputerUse,
    RunJavaScript,
    Skill { name: String },
}

pub fn describe_dynamic_tool_title(
    tool_name: Option<&str>,
    input: Option<&Value>,
    retained_title: Option<&str>,
) -> Option<DynamicToolTitle> {
    if is_java_script_repl_tool(tool_name) {
        let title =
            retained_title.and_then(|t| as_trimmed_string(Some(&Value::String(t.to_owned()))));
        let meaningful = match title {
            Some(t) => {
                let lower = t.to_lowercase();
                if lower == "js" || tool_name.is_some_and(|tn| lower == tn.to_lowercase()) {
                    None
                } else {
                    Some(t)
                }
            }
            None => None,
        };
        let shown = {
            let record = as_record(input);
            match record {
                Some(rec) => as_trimmed_string(rec.get("title")).or(meaningful.clone()),
                None => meaningful.clone(),
            }
        };
        if let Some(t) = shown {
            return Some(DynamicToolTitle::Title { title: t });
        }
        if dynamic_tool_surface(tool_name, input).is_some() {
            Some(DynamicToolTitle::ComputerUse)
        } else {
            Some(DynamicToolTitle::RunJavaScript)
        }
    } else if let Some(inv) = claude_skill_invocation(tool_name, input) {
        Some(DynamicToolTitle::Skill { name: inv.name })
    } else {
        None
    }
}

pub fn dynamic_tool_title(
    tool_name: Option<&str>,
    input: Option<&Value>,
    retained_title: Option<&str>,
) -> Option<String> {
    match describe_dynamic_tool_title(tool_name, input, retained_title) {
        Some(DynamicToolTitle::Title { title }) => Some(title),
        Some(DynamicToolTitle::ComputerUse) => Some("Computer use".to_owned()),
        Some(DynamicToolTitle::RunJavaScript) => Some("Run JavaScript".to_owned()),
        Some(DynamicToolTitle::Skill { name }) => Some(format!("Skill: {name}")),
        None => None,
    }
}

pub fn normalize_command_value(value: Option<&Value>) -> Option<String> {
    if let Some(s) = as_trimmed_string(value) {
        return Some(s);
    }
    if let Some(Value::Array(arr)) = value {
        let mut parts = Vec::new();
        for v in arr {
            if let Some(s) = as_trimmed_string(Some(v)) {
                parts.push(s);
            }
        }
        if parts.is_empty() {
            None
        } else {
            Some(parts.join(" "))
        }
    } else {
        None
    }
}

pub fn strip_trailing_exit_code(value: Option<&str>) -> Option<String> {
    let t_raw = value?;
    let t = js_trim(t_raw);
    if t.is_empty() {
        return None;
    }
    // Check ends with '>'
    if !t.ends_with('>') {
        return Some(t.to_owned());
    }
    // Find last '<exited with exit code ' case-insensitive, single spaces as written, with digits+> before
    let _lower = t.to_ascii_lowercase();
    let _needle = "<exited with exit code ";
    // Need to find "<exited with exit code " case-insensitive, followed by digits, then '>'
    // And the part before '<' is output
    // We need to handle trailing whitespace already trimmed, so t ends with '>'
    // Search from end: find last '>' then digits then "<exited with exit code "
    // Approach: scan from start to find all occurrences of "<exited with exit code " case-insensitive, then check if after it digits + '>' and nothing else except maybe spaces? Actually spec: trimmed value ends with '>' and before that digits, before digits "<exited with exit code "
    // And output = trim of part before that '<'
    // For "a <exited with exit code 1> <exited with exit code 2>" -> output should be "a <exited with exit code 1>" meaning we take the last occurrence? Let's see spec: regex ^(?<output>[\s\S]*?)(?:\s*<exited with exit code \d+>)\s*$  with i and u. The [\s\S]*? is non-greedy, so it would match shortest output that still allows trailing "<exited...>" + optional spaces at end.
    // Since trimmed already, trailing spaces none. So it would match first occurrence? Actually [\s\S]*? non-greedy would match minimal, but we have only one trailing pattern at end. For two patterns, the second is at end, first is not at end? The regex would match up to first? Let's think: string "a <exited with exit code 1> <exited with exit code 2>" trimmed same. The pattern (?:\s*<exited...>)\s*$ at end matches the last one. The preceding [\s\S]*? is non-greedy, so it would match "a <exited with exit code 1>" as output (since that plus suffix gives full match). So we should find last occurrence? Actually non-greedy would still match up to last occurrence if it's the only way to make suffix at end? For "a X Y" where X and Y both are "<exited...>", the shortest prefix that allows suffix at end is "a X" with Y being suffix. So output is "a X".
    // So we should find the last occurrence? Or we can find all occurrences and take the last? For non-greedy, it would take first possible? But need to consider \s* before.
    // Simpler: implement as: find the last occurrence of "<exited with exit code " case-insensitive that is followed by digits then '>' and then end of string (since trimmed, no spaces after). But spec says \s* before < and \s* after >? Actually regex: \s* <exited... \d+> \s* $ . Trimmed already, so trailing \s* is zero. Leading \s* is optional before <.
    // So we need to find suffix pattern that ends at end.
    // Let's search from end backwards: if ends with '>', find digits before >, then check for "<exited with exit code " before digits.
    // But there may be spaces before <? The regex has \s* before <.
    // So we should search for last occurrence of pattern that ends exactly at end of string.
    // Implementation: look for '>' at end, then scan backwards for digits, then check preceding substring case-insensitive equals "<exited with exit code "
    // Also need to allow spaces before '<'? Actually \s* before < means there may be spaces before <. So output should be trimmed of part before that space? The output is captured as [\s\S]*? which is everything before \s*<exited... So output includes up to before spaces before <? Then output is trimmed.
    // For simplicity, we will: find the position of "<exited with exit code " case-insensitive, such that after it digits + '>' and nothing else after '>' (since trimmed). And we want the last such occurrence that ends at end? But there could be two, we want the last? Actually for "a <code 1> <code 2>", the last occurrence is code 2, output should be "a <code 1>" which corresponds to taking the last occurrence as suffix. So we should find last occurrence.
    // We'll find all positions of "<exited with exit code " case-insensitive, check if from that pos to end matches "<exited... \d+>" exactly (digits + >). Then the last such pos gives output = t[..pos].trim() ? But need to trim spaces before <? Actually [\s\S]*? is non-greedy but output trimmed later? Spec says output = js_trim(the part of t before that "<"). So we trim.
    // Let's implement: iterate positions from start to end-... but we want last that satisfies end at end. Actually we can find from end backwards: check if ends with '>' then find digits before >, then check if before digits we have "<exited with exit code " case-insensitive, then output is t[..start_of_<].trim()
    // If that fails, maybe there is spaces between digits and >? No, digits then > directly.
    // So we can attempt: if ends_with '>' then strip '>' then take trailing digits, then check if preceding substring ends with "<exited with exit code " case-insensitive (with maybe spaces before < ? Actually after stripping digits and >, remaining should end with "<exited with exit code " (case-insensitive) possibly with leading spaces? The leading \s* is before <, not part of output? Actually regex: (?<output>[\s\S]*?)(?:\s*<exited...)\s*$ . The \s* before < is not part of output, it's part of the suffix group. So output should be trimmed version of part before \s*+<.
    // So we should find "<exited with exit code " preceded by optional spaces?
    // Simpler: find the last occurrence of "<exited with exit code " (case-insensitive) where after it digits and '>' and end. Then output is t[..pos_of_<].trim() but also trimming spaces before <? Actually t[..pos] includes everything before '<', we then trim.
    // However there may be spaces before '<' that should be excluded? Example "a <exited...>" output "a" not "a " after trim, so trimming handles.
    // So we can find last '<' that starts a valid pattern ending at end, then output = trim of t[..pos].

    // Find last '<' that starts pattern
    let lower = t.to_ascii_lowercase();
    let needle_lower = "<exited with exit code ";
    // Find last occurrence of needle_lower in lower
    if let Some(pos) = lower.rfind(needle_lower) {
        let after_needle = &t[pos + needle_lower.len()..];
        // after_needle should be digits + '>' and nothing else, and t ends with '>'
        // Check after_needle: digits then '>'
        let digits_end = after_needle.find(|c: char| !c.is_ascii_digit());
        if let Some(d_end) = digits_end {
            if d_end > 0 && &after_needle[d_end..] == ">" {
                let output_part = js_trim(&t[..pos]);
                if output_part.is_empty() {
                    return None;
                } else {
                    return Some(output_part.to_owned());
                }
            }
        } else {
            // all digits and ends? But must end with > so not possible because after_needle would be all digits and no >
            // Actually if after_needle is all digits and t ends with '>', then we need '>' after digits. So digits_end None means all digits, but we need '>' after. So not match.
        }
        // Check if after_needle is digits + ">" exactly (since t trimmed, no spaces after >)
        // But our earlier find looked for digits then rest is exactly ">"?
        // Let's handle: after_needle = digits + ">" ?
        // So check if after_needle ends with '>' and all chars before last are digits
        if let Some(without_gt) = after_needle.strip_suffix('>')
            && !without_gt.is_empty()
            && without_gt.chars().all(|c| c.is_ascii_digit())
        {
            let output_part = js_trim(&t[..pos]);
            if output_part.is_empty() {
                return None;
            } else {
                return Some(output_part.to_owned());
            }
        }
    }
    // No match, return Some(t)
    Some(t.to_owned())
}

pub fn extract_command_from_title(title: Option<&str>) -> Option<String> {
    let t = title?;
    if t.is_empty() {
        return None;
    }
    let chars: Vec<char> = t.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '`' {
            // Find next backtick at j > i+1
            let mut j = i + 1;
            while j < chars.len() && chars[j] != '`' {
                j += 1;
            }
            if j < chars.len() && j > i + 1 {
                let inner: String = chars[i + 1..j].iter().collect();
                let trimmed = js_trim(&inner);
                if !trimmed.is_empty() {
                    return Some(trimmed.to_owned());
                }
                i = j + 1;
                continue;
            } else if j < chars.len() && j == i + 1 {
                // empty pair ``, continue from i+1
                i += 1;
                continue;
            } else {
                break;
            }
        } else {
            i += 1;
        }
    }
    None
}

pub fn extract_tool_command(
    data: Option<&Map<String, Value>>,
    title: Option<&str>,
) -> Option<String> {
    // 1. item = data["item"] if record; item_input = item["input"]; item_result = item["result"]; raw_input = data["rawInput"]
    let mut item: Option<&Map<String, Value>> = None;
    let mut item_input: Option<&Map<String, Value>> = None;
    let mut item_result: Option<&Map<String, Value>> = None;
    let mut raw_input: Option<&Map<String, Value>> = None;
    if let Some(d) = data {
        if let Some(Value::Object(m)) = d.get("item") {
            item = Some(m);
            if let Some(Value::Object(mm)) = m.get("input") {
                item_input = Some(mm);
            }
            if let Some(Value::Object(mm)) = m.get("result") {
                item_result = Some(mm);
            }
        }
        if let Some(Value::Object(m)) = d.get("rawInput") {
            raw_input = Some(m);
        }
    }

    let candidates = [
        item.and_then(|m| m.get("command")),
        item_input.and_then(|m| m.get("command")),
        item_result.and_then(|m| m.get("command")),
        data.and_then(|d| d.get("command")),
        raw_input.and_then(|m| m.get("command")),
    ];
    for c in candidates.into_iter().flatten() {
        if let Some(s) = normalize_command_value(Some(c)) {
            return Some(s);
        }
    }

    if let Some(ri) = raw_input {
        let exe = as_trimmed_string(ri.get("executable"));
        let args = normalize_command_value(ri.get("args"));
        match (exe, args) {
            (Some(e), Some(a)) => return Some(format!("{e} {a}")),
            (Some(e), None) => return Some(e),
            _ => {}
        }
    }

    extract_command_from_title(title)
}

pub const PATH_KEYS: [&str; 8] = [
    "path",
    "filePath",
    "file_path",
    "relativePath",
    "filename",
    "fileName",
    "newPath",
    "oldPath",
];

fn collect_paths(value: &Value, paths: &mut Vec<String>, seen: &mut HashSet<String>, depth: usize) {
    if depth > 4 || paths.len() >= 8 {
        return;
    }
    match value {
        Value::Array(arr) => {
            for entry in arr {
                collect_paths(entry, paths, seen, depth + 1);
                if paths.len() >= 8 {
                    return;
                }
            }
            return;
        }
        Value::Object(_) => {}
        _ => return,
    }
    let map = match value {
        Value::Object(m) => m,
        _ => return,
    };
    for key in PATH_KEYS {
        if let Some(v) = map.get(key)
            && let Some(candidate) = as_trimmed_string(Some(v))
            && !candidate.is_empty()
            && !seen.contains(&candidate)
        {
            seen.insert(candidate.clone());
            paths.push(candidate);
            if paths.len() >= 8 {
                return;
            }
        }
    }
    for key in [
        "locations",
        "item",
        "input",
        "result",
        "rawInput",
        "data",
        "changes",
    ] {
        if map.contains_key(key)
            && let Some(nested) = map.get(key)
        {
            collect_paths(nested, paths, seen, depth + 1);
            if paths.len() >= 8 {
                return;
            }
        }
    }
}

pub fn collect_tool_file_paths(data: &Value) -> Vec<String> {
    let mut paths = Vec::new();
    let mut seen = HashSet::new();
    collect_paths(data, &mut paths, &mut seen, 0);
    paths
}

pub fn merge_tool_activity_data(
    previous: Option<&Value>,
    next: Option<&Value>,
) -> Option<Map<String, Value>> {
    let prev = match previous {
        Some(Value::Object(m)) => Some(m),
        _ => None,
    };
    let nxt = match next {
        Some(Value::Object(m)) => Some(m),
        _ => None,
    };
    let nxt_map = match nxt {
        Some(m) => m,
        None => return prev.cloned(),
    };

    let mut merged: Map<String, Value> = match prev {
        Some(p) => p.clone(),
        None => Map::new(),
    };
    for (k, v) in nxt_map {
        merged.insert(k.clone(), v.clone());
    }
    merged.retain(|_, v| !v.is_null());

    if prev.is_none()
        || nxt
            .and_then(|m| m.get("rawInput"))
            .is_some_and(|v| v.is_null())
    {
        return Some(merged);
    }

    let prev_input = prev.and_then(|m| m.get("rawInput")).and_then(|v| match v {
        Value::Object(o) => Some(o),
        _ => None,
    });
    let next_input = nxt.and_then(|m| m.get("rawInput")).and_then(|v| match v {
        Value::Object(o) => Some(o),
        _ => None,
    });

    let raw_input: Option<&Map<String, Value>> = if let Some(ni) = next_input {
        if !ni.is_empty() { Some(ni) } else { prev_input }
    } else {
        prev_input.or(next_input)
    };

    if let Some(ri) = raw_input {
        if !ri.is_empty() {
            let cloned = ri.clone();
            // Set without changing order (key already present, insert keeps position in BTree? In preserve_order Map, insert keeps position if exists, else at end. Since key already present, position stays)
            // But we need to ensure key present: merged already has rawInput key if it was there? We need to set
            merged.insert("rawInput".to_owned(), Value::Object(cloned));
        } else {
            merged.retain(|k, _| k != "rawInput");
        }
    } else {
        merged.retain(|k, _| k != "rawInput");
    }

    Some(merged)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn surface() {
        assert_eq!(
            dynamic_tool_surface(Some("cua_repl.js"), Some(&json!({}))),
            Some("computer")
        );
        assert_eq!(
            dynamic_tool_surface(
                Some("js"),
                Some(&json!({"code":"await sky.get_app_state(app);"}))
            ),
            Some("computer")
        );
        assert_eq!(
            dynamic_tool_surface(
                Some("node_repl.js"),
                Some(&json!({"code":"const sky = await import('@oai/sky');"}))
            ),
            Some("computer")
        );
        assert_eq!(
            dynamic_tool_surface(
                Some("js"),
                Some(&json!({"code":"await fs.readFile(path);"}))
            ),
            None
        );
        assert_eq!(
            dynamic_tool_surface(
                Some("github.js"),
                Some(&json!({"code":"await sky.click(app);"}))
            ),
            None
        );
        assert_eq!(
            dynamic_tool_surface(Some("js"), Some(&json!({"code":"husky.run()"}))),
            None
        );
        assert_eq!(
            dynamic_tool_surface(Some("js"), Some(&json!({"code":"sky\n  .click()"}))),
            Some("computer")
        );
        assert_eq!(
            dynamic_tool_surface(Some("js"), Some(&json!({"code":"import(\"@oai/sky')"}))),
            Some("computer")
        );
        assert_eq!(
            dynamic_tool_surface(Some("js"), Some(&json!({"code":"_sky.x"}))),
            None
        );
        assert_eq!(
            dynamic_tool_surface(Some("js"), Some(&json!({"code":"é sky.x"}))),
            Some("computer")
        );
        assert_eq!(
            dynamic_tool_surface(Some("js"), Some(&json!({"code":"ésky.x"}))),
            Some("computer")
        );
    }

    #[test]
    fn titles() {
        assert_eq!(
            dynamic_tool_title(Some("js"), Some(&json!({"title":" Fix bug "})), None),
            Some("Fix bug".to_owned())
        );
        assert_eq!(
            dynamic_tool_title(Some("node_repl.js"), Some(&json!({})), Some("node_repl.js")),
            Some("Run JavaScript".to_owned())
        );
        assert_eq!(
            dynamic_tool_title(Some("js"), Some(&json!({"code":"sky.x"})), Some("JS")),
            Some("Computer use".to_owned())
        );
        assert_eq!(
            dynamic_tool_title(Some("js"), Some(&json!({})), Some(" Open settings ")),
            Some("Open settings".to_owned())
        );
        assert_eq!(
            dynamic_tool_title(Some("cua_repl.js"), Some(&json!({})), None),
            Some("Computer use".to_owned())
        );
        assert_eq!(
            dynamic_tool_title(
                Some("Skill"),
                Some(&json!({"skill":" pdf ","args":"x"})),
                None
            ),
            Some("Skill: pdf".to_owned())
        );
        assert_eq!(
            dynamic_tool_title(Some("Skill"), Some(&json!({})), None),
            None
        );
        assert_eq!(
            dynamic_tool_title(Some("Bash"), Some(&json!({})), None),
            None
        );
        assert_eq!(dynamic_tool_title(None, Some(&json!({})), None), None);
        assert_eq!(
            describe_dynamic_tool_title(Some("js"), Some(&json!({})), Some("")),
            Some(DynamicToolTitle::RunJavaScript)
        );
        assert_eq!(
            claude_skill_invocation(Some("Skill"), Some(&json!({"skill":"pdf","args":"  "}))),
            Some(ClaudeSkillInvocation {
                name: "pdf".to_owned(),
                args: None
            })
        );
        assert_eq!(
            claude_skill_invocation(Some("Skill"), Some(&json!("x"))),
            None
        );
    }

    #[test]
    fn paths() {
        let data = json!({"rawInput":{"path":" src/a.ts ","filePath":"src/a.ts","file_path":"src/b.ts"},"locations":[{"path":"src/c.ts"},{"path":""}],"item":{"input":{"fileName":"d.ts","changes":[{"newPath":"e.ts","oldPath":"f.ts"}]}}});
        assert_eq!(
            collect_tool_file_paths(&data),
            vec!["src/c.ts", "d.ts", "e.ts", "f.ts", "src/a.ts", "src/b.ts"]
        );

        let data = json!({"path":"1","filePath":"2","file_path":"3","relativePath":"4","filename":"5","fileName":"6","newPath":"7","oldPath":"8","rawInput":{"path":"9"}});
        assert_eq!(
            collect_tool_file_paths(&data),
            vec!["1", "2", "3", "4", "5", "6", "7", "8"]
        );

        let data = json!({"data":{"data":{"data":{"data":{"path":"deep4"},"path":"deep3"}}}});
        assert_eq!(collect_tool_file_paths(&data), vec!["deep3", "deep4"]);

        let data = json!({"data":{"data":{"data":{"data":{"data":{"path":"deep5"}}}}}});
        assert_eq!(collect_tool_file_paths(&data), Vec::<String>::new());

        assert_eq!(collect_tool_file_paths(&json!([{"path":"x"}])), vec!["x"]);
        assert_eq!(collect_tool_file_paths(&json!("s")), Vec::<String>::new());

        let data = json!({"locations":[[{"path":"a"}],[[{"path":"b"}]],[[[{"path":"c"}]]],[[[[{"path":"d"}]]]]]});
        assert_eq!(collect_tool_file_paths(&data), vec!["a", "b"]);
    }

    #[test]
    fn merge() {
        let a = json!({"rawInput":{"path":"src/a.ts"}});
        let b = json!({"rawInput":{},"kind":"read"});
        assert_eq!(
            serde_json::to_string(&merge_tool_activity_data(Some(&a), Some(&b)).unwrap()).unwrap(),
            r#"{"rawInput":{"path":"src/a.ts"},"kind":"read"}"#
        );

        let a = json!({"rawInput":{"path":"src/a.ts"}});
        let b = json!({"rawInput":{"startLine":4}});
        assert_eq!(
            serde_json::to_string(&merge_tool_activity_data(Some(&a), Some(&b)).unwrap()).unwrap(),
            r#"{"rawInput":{"startLine":4}}"#
        );

        let a = json!({"a":1,"title":"t","kind":"read","content":[1]});
        let b = json!({"kind":"edit","title":null,"z":2,"content":null});
        assert_eq!(
            serde_json::to_string(&merge_tool_activity_data(Some(&a), Some(&b)).unwrap()).unwrap(),
            r#"{"a":1,"kind":"edit","z":2}"#
        );

        assert_eq!(
            serde_json::to_string(
                &merge_tool_activity_data(None, Some(&json!({"a":null,"rawInput":{}}))).unwrap()
            )
            .unwrap(),
            r#"{"rawInput":{}}"#
        );

        assert_eq!(
            serde_json::to_string(&merge_tool_activity_data(Some(&json!({"x":1})), None).unwrap())
                .unwrap(),
            r#"{"x":1}"#
        );
        assert_eq!(merge_tool_activity_data(None, None), None);

        assert_eq!(
            serde_json::to_string(
                &merge_tool_activity_data(Some(&json!({"rawInput":"cmd"})), Some(&json!({"k":1})))
                    .unwrap()
            )
            .unwrap(),
            r#"{"k":1}"#
        );

        assert_eq!(
            serde_json::to_string(
                &merge_tool_activity_data(
                    Some(&json!({"rawInput":{"a":1},"k":0})),
                    Some(&json!({"rawInput":null,"k":1}))
                )
                .unwrap()
            )
            .unwrap(),
            r#"{"k":1}"#
        );

        assert_eq!(
            serde_json::to_string(
                &merge_tool_activity_data(Some(&json!({"k":0})), Some(&json!({"rawInput":{}})))
                    .unwrap()
            )
            .unwrap(),
            r#"{"k":0}"#
        );

        assert_eq!(
            serde_json::to_string(
                &merge_tool_activity_data(
                    Some(&json!({"k":0})),
                    Some(&json!({"rawInput":{"b":1}}))
                )
                .unwrap()
            )
            .unwrap(),
            r#"{"k":0,"rawInput":{"b":1}}"#
        );
    }

    #[test]
    fn exit_code() {
        assert_eq!(
            strip_trailing_exit_code(Some("https://x  <exited with exit code 0>")),
            Some("https://x".to_owned())
        );
        assert_eq!(
            strip_trailing_exit_code(Some("<EXITED WITH EXIT CODE 12>")),
            None
        );
        assert_eq!(
            strip_trailing_exit_code(Some("out\n\n<exited with exit code 1>\n")),
            Some("out".to_owned())
        );
        assert_eq!(
            strip_trailing_exit_code(Some(
                "a <exited with exit code 1> <exited with exit code 2>"
            )),
            Some("a <exited with exit code 1>".to_owned())
        );
        assert_eq!(
            strip_trailing_exit_code(Some("done <exited with exit code x>")),
            Some("done <exited with exit code x>".to_owned())
        );
        assert_eq!(strip_trailing_exit_code(Some("  ")), None);
    }

    #[test]
    fn command() {
        assert_eq!(
            extract_tool_command(
                Some(
                    &json!({"rawInput":{"executable":"bun","args":["run","typecheck"]}})
                        .as_object()
                        .unwrap()
                        .clone()
                ),
                Some("Terminal")
            ),
            Some("bun run typecheck".to_owned())
        );
        assert_eq!(
            extract_tool_command(
                Some(
                    &json!({"item":{"result":{"command":"r"},"input":{"command":"i"}}})
                        .as_object()
                        .unwrap()
                        .clone()
                ),
                None
            ),
            Some("i".to_owned())
        );
        assert_eq!(
            extract_tool_command(
                Some(
                    &json!({"command":["git","status"],"item":{"command":"  "}})
                        .as_object()
                        .unwrap()
                        .clone()
                ),
                None
            ),
            Some("git status".to_owned())
        );
        assert_eq!(
            extract_tool_command(None, Some("Run `ls -la`")),
            Some("ls -la".to_owned())
        );
    }
}
