//! Built-in tools: read, write, edit, list, glob, grep, shell.

use std::path::{Path, PathBuf};
use std::time::Duration;

use agent_client_protocol::v1::schema::ToolKind;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::governor::Governor;
use crate::llm::ToolSpec;

/// Hard cap on a tool result sent back to the model.
pub const MAX_RESULT: usize = 30_000;

pub struct ToolCtx<'a> {
    pub cwd: &'a Path,
    pub governor: &'a Governor,
    pub cancel: &'a CancellationToken,
}

pub fn builtin_specs() -> Vec<ToolSpec> {
    fn spec(name: &str, description: &str, parameters: Value) -> ToolSpec {
        ToolSpec {
            name: name.into(),
            description: description.into(),
            parameters,
        }
    }
    vec![
        spec(
            "read",
            "Read a text file. Returns numbered lines. Use offset/limit (1-based lines) for large files.",
            json!({"type":"object","properties":{"path":{"type":"string"},"offset":{"type":"integer"},"limit":{"type":"integer"}},"required":["path"]}),
        ),
        spec(
            "write",
            "Create or overwrite a file with the given content. Parent directories are created.",
            json!({"type":"object","properties":{"path":{"type":"string"},"content":{"type":"string"}},"required":["path","content"]}),
        ),
        spec(
            "edit",
            "Replace old_string with new_string in a file. old_string must be unique unless replace_all is true.",
            json!({"type":"object","properties":{"path":{"type":"string"},"old_string":{"type":"string"},"new_string":{"type":"string"},"replace_all":{"type":"boolean"}},"required":["path","old_string","new_string"]}),
        ),
        spec(
            "list",
            "List the entries of a directory (default: the working directory). Directories end with '/'.",
            json!({"type":"object","properties":{"path":{"type":"string"}}}),
        ),
        spec(
            "glob",
            "Find files matching a glob pattern such as '**/*.rs', honoring .gitignore.",
            json!({"type":"object","properties":{"pattern":{"type":"string"},"path":{"type":"string"}},"required":["pattern"]}),
        ),
        spec(
            "grep",
            "Search file contents with a regular expression, honoring .gitignore. Returns path:line:text.",
            json!({"type":"object","properties":{"pattern":{"type":"string"},"path":{"type":"string"},"glob":{"type":"string"},"case_insensitive":{"type":"boolean"}},"required":["pattern"]}),
        ),
        spec(
            "shell",
            "Run a shell command in the working directory (cmd.exe on Windows, /bin/sh elsewhere). Memory-capped; the process tree is killed on timeout.",
            json!({"type":"object","properties":{"command":{"type":"string"},"timeout_secs":{"type":"integer"}},"required":["command"]}),
        ),
    ]
}

pub fn is_builtin(name: &str) -> bool {
    matches!(
        name,
        "read" | "write" | "edit" | "list" | "glob" | "grep" | "shell"
    )
}

pub fn kind_of(name: &str) -> ToolKind {
    match name {
        "read" | "list" => ToolKind::Read,
        "write" | "edit" => ToolKind::Edit,
        "glob" | "grep" => ToolKind::Search,
        "shell" => ToolKind::Execute,
        _ => ToolKind::Other,
    }
}

pub fn title_of(name: &str, args: &Value) -> String {
    let s = |k: &str| args.get(k).and_then(Value::as_str).unwrap_or("");
    match name {
        "read" | "write" | "edit" => format!("{name} {}", s("path")),
        "list" => format!(
            "list {}",
            if s("path").is_empty() { "." } else { s("path") }
        ),
        "glob" | "grep" => format!("{name} {}", s("pattern")),
        "shell" => {
            let c: String = s("command").chars().take(80).collect();
            format!("$ {c}")
        }
        other => other.to_string(),
    }
}

fn resolve(cwd: &Path, p: &str) -> PathBuf {
    let p = Path::new(p);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        cwd.join(p)
    }
}

pub fn truncate(mut s: String, max: usize) -> String {
    if s.len() > max {
        let mut cut = max;
        while !s.is_char_boundary(cut) {
            cut -= 1;
        }
        s.truncate(cut);
        s.push_str("\n…[truncated]");
    }
    s
}

#[derive(Deserialize)]
struct ReadArgs {
    path: String,
    offset: Option<usize>,
    limit: Option<usize>,
}
#[derive(Deserialize)]
struct WriteArgs {
    path: String,
    content: String,
}
#[derive(Deserialize)]
struct EditArgs {
    path: String,
    old_string: String,
    new_string: String,
    #[serde(default)]
    replace_all: bool,
}
#[derive(Deserialize)]
struct PathArgs {
    path: Option<String>,
}
#[derive(Deserialize)]
struct GlobArgs {
    pattern: String,
    path: Option<String>,
}
#[derive(Deserialize)]
struct GrepArgs {
    pattern: String,
    path: Option<String>,
    glob: Option<String>,
    #[serde(default)]
    case_insensitive: bool,
}
#[derive(Deserialize)]
struct ShellArgs {
    command: String,
    timeout_secs: Option<u64>,
}

/// Run a built-in tool. `Err` means the tool failed; the message goes back to the model.
pub async fn run_builtin(name: &str, args: &str, ctx: &ToolCtx<'_>) -> Result<String, String> {
    let args = if args.trim().is_empty() { "{}" } else { args };
    let parse_err = |e: serde_json::Error| format!("invalid arguments for {name}: {e}");
    let out = match name {
        "read" => {
            let a: ReadArgs = serde_json::from_str(args).map_err(parse_err)?;
            let text = tokio::fs::read_to_string(resolve(ctx.cwd, &a.path))
                .await
                .map_err(|e| format!("read {}: {e}", a.path))?;
            let start = a.offset.unwrap_or(1).max(1);
            let limit = a.limit.unwrap_or(2000);
            let mut out = String::new();
            for (i, line) in text.lines().enumerate().skip(start - 1).take(limit) {
                out.push_str(&format!("{:>6}\t{}\n", i + 1, line));
            }
            if out.is_empty() {
                "(empty)".to_string()
            } else {
                out
            }
        }
        "write" => {
            let a: WriteArgs = serde_json::from_str(args).map_err(parse_err)?;
            let p = resolve(ctx.cwd, &a.path);
            if let Some(dir) = p.parent() {
                tokio::fs::create_dir_all(dir)
                    .await
                    .map_err(|e| e.to_string())?;
            }
            tokio::fs::write(&p, a.content.as_bytes())
                .await
                .map_err(|e| format!("write {}: {e}", a.path))?;
            format!("wrote {} bytes to {}", a.content.len(), a.path)
        }
        "edit" => {
            let a: EditArgs = serde_json::from_str(args).map_err(parse_err)?;
            let p = resolve(ctx.cwd, &a.path);
            let text = tokio::fs::read_to_string(&p)
                .await
                .map_err(|e| format!("read {}: {e}", a.path))?;
            let count = text.matches(&a.old_string).count();
            if a.old_string.is_empty() || count == 0 {
                return Err(format!("old_string not found in {}", a.path));
            }
            if count > 1 && !a.replace_all {
                return Err(format!(
                    "old_string occurs {count} times in {}; make it unique or set replace_all",
                    a.path
                ));
            }
            let new = if a.replace_all {
                text.replace(&a.old_string, &a.new_string)
            } else {
                text.replacen(&a.old_string, &a.new_string, 1)
            };
            tokio::fs::write(&p, new).await.map_err(|e| e.to_string())?;
            format!(
                "edited {} ({} replacement{})",
                a.path,
                if a.replace_all { count } else { 1 },
                if a.replace_all && count > 1 { "s" } else { "" }
            )
        }
        "list" => {
            let a: PathArgs = serde_json::from_str(args).map_err(parse_err)?;
            let p = resolve(ctx.cwd, a.path.as_deref().unwrap_or("."));
            let mut rd = tokio::fs::read_dir(&p)
                .await
                .map_err(|e| format!("list {}: {e}", p.display()))?;
            let mut names = Vec::new();
            while let Ok(Some(e)) = rd.next_entry().await {
                let mut n = e.file_name().to_string_lossy().into_owned();
                if e.file_type().await.map(|t| t.is_dir()).unwrap_or(false) {
                    n.push('/');
                }
                names.push(n);
            }
            names.sort();
            if names.is_empty() {
                "(empty directory)".into()
            } else {
                names.join("\n")
            }
        }
        "glob" => {
            let a: GlobArgs = serde_json::from_str(args).map_err(parse_err)?;
            let root = resolve(ctx.cwd, a.path.as_deref().unwrap_or("."));
            tokio::task::spawn_blocking(move || glob_files(&root, &a.pattern))
                .await
                .map_err(|e| e.to_string())??
        }
        "grep" => {
            let a: GrepArgs = serde_json::from_str(args).map_err(parse_err)?;
            let root = resolve(ctx.cwd, a.path.as_deref().unwrap_or("."));
            tokio::task::spawn_blocking(move || {
                grep_files(&root, &a.pattern, a.glob.as_deref(), a.case_insensitive)
            })
            .await
            .map_err(|e| e.to_string())??
        }
        "shell" => {
            let a: ShellArgs = serde_json::from_str(args).map_err(parse_err)?;
            let out = ctx
                .governor
                .run(
                    &a.command,
                    ctx.cwd,
                    a.timeout_secs.map(Duration::from_secs),
                    ctx.cancel,
                )
                .await
                .map_err(|e| format!("shell failed to start: {e}"))?;
            let mut s = String::new();
            if !out.stdout.is_empty() {
                s.push_str(&out.stdout);
            }
            if !out.stderr.is_empty() {
                if !s.is_empty() {
                    s.push('\n');
                }
                s.push_str("[stderr]\n");
                s.push_str(&out.stderr);
            }
            match out.exit_code {
                Some(0) => {}
                Some(c) => s.push_str(&format!("\n[exit code {c}]")),
                None => s.push_str("\n[no exit code]"),
            }
            if out.timed_out || out.cancelled || out.exit_code.is_some_and(|c| c != 0) {
                return Err(truncate(s, MAX_RESULT));
            }
            if s.is_empty() {
                "(no output)".into()
            } else {
                s
            }
        }
        other => return Err(format!("unknown tool {other}")),
    };
    Ok(truncate(out, MAX_RESULT))
}

fn rel(root: &Path, p: &Path) -> String {
    p.strip_prefix(root)
        .unwrap_or(p)
        .to_string_lossy()
        .replace('\\', "/")
}

fn glob_files(root: &Path, pattern: &str) -> Result<String, String> {
    let matcher = globset::GlobBuilder::new(pattern)
        .literal_separator(false)
        .build()
        .map_err(|e| e.to_string())?
        .compile_matcher();
    let mut out = Vec::new();
    for entry in ignore::WalkBuilder::new(root)
        .hidden(false)
        .filter_entry(|e| e.file_name() != ".git")
        .build()
        .flatten()
    {
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let r = rel(root, entry.path());
        if matcher.is_match(&r) {
            out.push(r);
            if out.len() >= 500 {
                out.push("…[more results truncated]".into());
                break;
            }
        }
    }
    Ok(if out.is_empty() {
        "no files matched".into()
    } else {
        out.join("\n")
    })
}

fn grep_files(
    root: &Path,
    pattern: &str,
    glob: Option<&str>,
    case_insensitive: bool,
) -> Result<String, String> {
    use grep_regex::RegexMatcherBuilder;
    use grep_searcher::sinks::UTF8;
    use grep_searcher::{BinaryDetection, SearcherBuilder};

    let matcher = RegexMatcherBuilder::new()
        .case_insensitive(case_insensitive)
        .build(pattern)
        .map_err(|e| e.to_string())?;
    let glob = match glob {
        Some(g) => Some(
            globset::Glob::new(g)
                .map_err(|e| e.to_string())?
                .compile_matcher(),
        ),
        None => None,
    };
    let mut searcher = SearcherBuilder::new()
        .binary_detection(BinaryDetection::quit(b'\x00'))
        .line_number(true)
        .build();
    let mut out: Vec<String> = Vec::new();
    let limit = 300;
    let walk = ignore::WalkBuilder::new(root)
        .hidden(false)
        .filter_entry(|e| e.file_name() != ".git")
        .build();
    'files: for entry in walk.flatten() {
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let r = rel(root, entry.path());
        if let Some(g) = &glob {
            let name = entry.file_name().to_string_lossy();
            if !g.is_match(&r) && !g.is_match(name.as_ref()) {
                continue;
            }
        }
        let mut hit_limit = false;
        let _ = searcher.search_path(
            &matcher,
            entry.path(),
            UTF8(|line_no, line| {
                let line = line.trim_end();
                let line: String = line.chars().take(300).collect();
                out.push(format!("{r}:{line_no}:{line}"));
                if out.len() >= limit {
                    hit_limit = true;
                    return Ok(false);
                }
                Ok(true)
            }),
        );
        if hit_limit {
            out.push("…[more matches truncated]".into());
            break 'files;
        }
    }
    Ok(if out.is_empty() {
        "no matches".into()
    } else {
        out.join("\n")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn file_tools_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let g = Governor::new(1, 256 << 20, 30);
        let tok = CancellationToken::new();
        let ctx = ToolCtx {
            cwd: dir.path(),
            governor: &g,
            cancel: &tok,
        };
        run_builtin(
            "write",
            r#"{"path":"src/a.txt","content":"alpha\nbeta\ngamma\n"}"#,
            &ctx,
        )
        .await
        .unwrap();
        let r = run_builtin("read", r#"{"path":"src/a.txt","offset":2,"limit":1}"#, &ctx)
            .await
            .unwrap();
        assert!(r.contains("beta") && !r.contains("alpha"));
        run_builtin(
            "edit",
            r#"{"path":"src/a.txt","old_string":"beta","new_string":"BETA"}"#,
            &ctx,
        )
        .await
        .unwrap();
        assert!(
            run_builtin(
                "edit",
                r#"{"path":"src/a.txt","old_string":"nope","new_string":"x"}"#,
                &ctx
            )
            .await
            .is_err()
        );
        let l = run_builtin("list", "{}", &ctx).await.unwrap();
        assert_eq!(l, "src/");
        let gl = run_builtin("glob", r#"{"pattern":"**/*.txt"}"#, &ctx)
            .await
            .unwrap();
        assert_eq!(gl, "src/a.txt");
        let gr = run_builtin("grep", r#"{"pattern":"BET[A]"}"#, &ctx)
            .await
            .unwrap();
        assert_eq!(gr, "src/a.txt:2:BETA");
        let sh = run_builtin("shell", r#"{"command":"echo from-shell"}"#, &ctx)
            .await
            .unwrap();
        assert!(sh.contains("from-shell"));
    }
}
