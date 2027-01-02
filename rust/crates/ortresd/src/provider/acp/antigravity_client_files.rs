#![allow(dead_code)]

//! Port of `apps/server/src/provider/acp/AntigravityClientFiles.ts`: resolve and read a
//! text file requested by an ACP client, confined to the session workspace roots.

use std::path::{Component, Path, PathBuf};

use serde_json::{Map, Value};

pub const CLIENT_FILE_MAX_BYTES: u64 = 8 * 1024 * 1024;

fn acp_error(code: i64, error_message: String) -> Value {
    let mut error = Map::new();
    error.insert(
        "_tag".to_string(),
        Value::String("AcpRequestError".to_string()),
    );
    error.insert("code".to_string(), Value::Number(code.into()));
    error.insert("errorMessage".to_string(), Value::String(error_message));
    Value::Object(error)
}

fn invalid_params(message: String) -> Value {
    acp_error(-32602, message)
}

fn resource_not_found(message: String) -> Value {
    acp_error(-32002, message)
}

fn internal_error(message: String) -> Value {
    acp_error(-32603, message)
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        match std::env::current_dir() {
            Ok(current) => current.join(path),
            Err(_) => path.to_path_buf(),
        }
    };
    let mut normalized = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::Prefix(prefix) => normalized.push(prefix.as_os_str()),
            Component::RootDir => normalized.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(
                    normalized.components().next_back(),
                    Some(Component::Normal(_))
                ) {
                    normalized.pop();
                }
            }
            Component::Normal(part) => normalized.push(part),
        }
    }
    normalized
}

#[cfg(windows)]
fn strip_verbatim_prefix(path: PathBuf) -> PathBuf {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    match text.strip_prefix(r"\\?\") {
        Some(rest) => PathBuf::from(rest),
        None => path,
    }
}

#[cfg(not(windows))]
fn strip_verbatim_prefix(path: PathBuf) -> PathBuf {
    path
}

#[cfg(windows)]
fn component_eq(left: Component<'_>, right: Component<'_>) -> bool {
    match (left, right) {
        (Component::Prefix(a), Component::Prefix(b)) => a
            .as_os_str()
            .to_string_lossy()
            .eq_ignore_ascii_case(&b.as_os_str().to_string_lossy()),
        (Component::Normal(a), Component::Normal(b)) => a
            .to_string_lossy()
            .eq_ignore_ascii_case(&b.to_string_lossy()),
        _ => left == right,
    }
}

#[cfg(not(windows))]
fn component_eq(left: Component<'_>, right: Component<'_>) -> bool {
    left == right
}

fn relative_path(root: &Path, candidate: &Path) -> PathBuf {
    let root = normalize_lexical(root);
    let candidate = normalize_lexical(candidate);
    let root_components: Vec<Component<'_>> = root.components().collect();
    let candidate_components: Vec<Component<'_>> = candidate.components().collect();
    let mut common = 0_usize;
    while common < root_components.len()
        && common < candidate_components.len()
        && component_eq(root_components[common], candidate_components[common])
    {
        common += 1;
    }
    let root_prefix = root_components.first();
    let candidate_prefix = candidate_components.first();
    if matches!(root_prefix, Some(Component::Prefix(_)))
        || matches!(candidate_prefix, Some(Component::Prefix(_)))
    {
        let same_prefix = match (root_prefix, candidate_prefix) {
            (Some(left @ Component::Prefix(_)), Some(right @ Component::Prefix(_))) => {
                component_eq(*left, *right)
            }
            (None, None) => true,
            _ => false,
        };
        if !same_prefix {
            return candidate;
        }
    }
    let mut parts: Vec<String> = Vec::new();
    for component in root_components.iter().skip(common) {
        if matches!(component, Component::Normal(_)) {
            parts.push("..".to_string());
        }
    }
    for component in candidate_components.iter().skip(common) {
        if let Component::Normal(part) = component {
            parts.push(part.to_string_lossy().into_owned());
        }
    }
    let mut relative = PathBuf::new();
    for part in parts {
        relative.push(part);
    }
    relative
}

fn is_inside_root(root: &str, candidate: &str) -> bool {
    let relative = relative_path(Path::new(root), Path::new(candidate));
    !relative.is_absolute()
        && relative
            .components()
            .all(|component| matches!(component, Component::Normal(_) | Component::CurDir))
}

fn canonical_or_none(path: &Path) -> Option<PathBuf> {
    std::fs::canonicalize(path).ok().map(strip_verbatim_prefix)
}

fn entry_exists(candidate: &Path) -> bool {
    if std::fs::read_link(candidate).is_ok() {
        return true;
    }
    match std::fs::metadata(candidate) {
        Ok(_) => true,
        Err(error) => error.kind() != std::io::ErrorKind::NotFound,
    }
}

fn outside_error(request_path: &str) -> Value {
    invalid_params(format!(
        "Path '{request_path}' is outside the session workspace."
    ))
}

/// `resolveClientFilePath`: resolve symlinks, including the final component, before checking
/// workspace containment.
pub fn resolve_client_file_path(
    allowed_roots: &[String],
    request_path: &str,
) -> Result<String, Value> {
    let request = Path::new(request_path);
    let resolved = if request.is_absolute() {
        normalize_lexical(request)
    } else {
        let Some(cwd) = allowed_roots.first() else {
            return Err(outside_error(request_path));
        };
        normalize_lexical(&Path::new(cwd).join(request))
    };
    let outside = || outside_error(request_path);
    let mut candidate = resolved.clone();
    let mut missing_suffix: Vec<String> = Vec::new();
    let real: PathBuf;
    loop {
        if let Some(canonical) = canonical_or_none(&candidate) {
            let mut joined = canonical;
            for part in &missing_suffix {
                joined.push(part);
            }
            real = joined;
            break;
        }
        let exists = entry_exists(&candidate);
        let Some(parent) = candidate.parent() else {
            return Err(outside());
        };
        if exists || parent == candidate.as_path() {
            return Err(outside());
        }
        if let Some(name) = candidate.file_name() {
            missing_suffix.insert(0, name.to_string_lossy().into_owned());
        }
        candidate = parent.to_path_buf();
    }
    let roots: Vec<PathBuf> = allowed_roots
        .iter()
        .map(|root| canonical_or_none(Path::new(root)).unwrap_or_else(|| PathBuf::from(root)))
        .collect();
    let real_text = real.to_string_lossy().into_owned();
    if !roots
        .iter()
        .any(|root| is_inside_root(&root.to_string_lossy(), &real_text))
    {
        return Err(outside());
    }
    Ok(real_text)
}

fn optional_number(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Null => None,
        Value::Number(number) => number.as_f64(),
        _ => None,
    }
}

fn request_path(request: &Value) -> String {
    request
        .get("path")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn slice_lines(text: &str, line: Option<f64>, limit: Option<f64>) -> String {
    let lines: Vec<&str> = text.split('\n').collect();
    let start_raw = (line.unwrap_or(1.0) - 1.0).max(0.0).trunc();
    let start = if start_raw >= lines.len() as f64 {
        lines.len()
    } else if start_raw < 0.0 {
        0
    } else {
        start_raw as usize
    };
    let end = match limit {
        None => lines.len(),
        Some(limit) => {
            let end_raw = (start_raw + limit).min(lines.len() as f64);
            let end = if end_raw < 0.0 {
                (lines.len() as f64 + end_raw.trunc()).max(0.0)
            } else if end_raw >= lines.len() as f64 {
                lines.len() as f64
            } else {
                end_raw.trunc()
            };
            end as usize
        }
    };
    if end <= start {
        return String::new();
    }
    lines
        .get(start..end)
        .map(|slice| slice.join("\n"))
        .unwrap_or_default()
}

/// `readAntigravityClientTextFile`: `request` is the ACP `ReadTextFileRequest` JSON value.
pub fn read_antigravity_client_text_file(
    allowed_roots: &[String],
    request: &Value,
) -> Result<Value, Value> {
    let requested_path = request_path(request);
    let file_path = resolve_client_file_path(allowed_roots, &requested_path)?;
    let metadata = match std::fs::metadata(Path::new(&file_path)) {
        Ok(metadata) => metadata,
        Err(_) => {
            return Err(resource_not_found(format!(
                "File '{requested_path}' not found."
            )));
        }
    };
    if !metadata.is_file() || metadata.len() > CLIENT_FILE_MAX_BYTES {
        return Err(invalid_params(format!(
            "File '{requested_path}' is not a readable text file under {CLIENT_FILE_MAX_BYTES} bytes."
        )));
    }
    let mut bytes = match std::fs::read(Path::new(&file_path)) {
        Ok(bytes) => bytes,
        Err(_) => {
            return Err(internal_error(format!(
                "Could not read '{requested_path}'."
            )));
        }
    };
    let text = match String::from_utf8(std::mem::take(&mut bytes)) {
        Ok(text) => text,
        Err(_) => {
            return Err(invalid_params(format!(
                "File '{requested_path}' is not a UTF-8 text file."
            )));
        }
    };
    let text = match text.strip_prefix('\u{feff}') {
        Some(rest) => rest.to_string(),
        None => text,
    };
    if text.contains('\0') {
        return Err(invalid_params(format!(
            "File '{requested_path}' contains binary data."
        )));
    }
    let line = optional_number(request.get("line"));
    let limit = optional_number(request.get("limit"));
    let content = if line.is_none() && limit.is_none() {
        text
    } else {
        slice_lines(&text, line, limit)
    };
    let mut response = Map::new();
    response.insert("content".to_string(), Value::String(content));
    Ok(Value::Object(response))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;
    use tempfile::tempdir;

    fn roots(dir: &tempfile::TempDir) -> Vec<String> {
        vec![dir.path().to_string_lossy().into_owned()]
    }

    fn request(path: &Path) -> Value {
        json!({"path": path.to_string_lossy()})
    }

    #[test]
    fn checks_containment_lexically() {
        assert!(is_inside_root("/workspace/project", "/workspace/project"));
        assert!(is_inside_root(
            "/workspace/project",
            "/workspace/project/src/main.rs"
        ));
        assert!(!is_inside_root(
            "/workspace/project",
            "/workspace/other/main.rs"
        ));
        assert!(!is_inside_root(
            "/workspace/project",
            "/workspace/project/../outside.rs"
        ));
        assert!(!is_inside_root("/a", "/b"));
        assert!(is_inside_root(
            "/workspace/project",
            "/workspace/project/..notes"
        ));
        assert!(!is_inside_root(
            "/workspace/project",
            "/workspace/project/../notes"
        ));
        assert!(!is_inside_root("/workspace/project", "/workspace"));
        assert!(!is_inside_root(
            "/workspace/project",
            "/workspace/project-upstream/file"
        ));
    }

    #[test]
    fn resolves_relative_paths_against_the_workspace_and_reads_added_folders() {
        let dir = tempdir().unwrap();
        let root = roots(&dir);
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        let inside = dir.path().join("src").join("inside.txt");
        std::fs::write(&inside, "inside").unwrap();
        let relative = Path::new("src").join("inside.txt");
        assert_eq!(
            resolve_client_file_path(&root, &relative.to_string_lossy()).unwrap(),
            inside.to_string_lossy()
        );
        let dotdot = dir.path().join("..notes.txt");
        std::fs::write(&dotdot, "dotdot").unwrap();
        assert_eq!(
            resolve_client_file_path(&root, "..notes.txt").unwrap(),
            dotdot.to_string_lossy()
        );
        let error = resolve_client_file_path(&root, "../escape.txt").unwrap_err();
        assert_eq!(error["code"], json!(-32602));

        let added = tempdir().unwrap();
        let added_file = added.path().join("note.txt");
        std::fs::write(&added_file, "from added").unwrap();
        let allowed = vec![root[0].clone(), added.path().to_string_lossy().into_owned()];
        assert_eq!(
            resolve_client_file_path(&allowed, &added_file.to_string_lossy()).unwrap(),
            added_file.to_string_lossy()
        );
        assert_eq!(
            read_antigravity_client_text_file(&allowed, &request(&added_file)).unwrap(),
            json!({ "content": "from added" })
        );
    }

    #[test]
    fn resolves_existing_and_missing_paths_inside_the_root() {
        let dir = tempdir().unwrap();
        let root = roots(&dir);
        let existing = dir.path().join("file.txt");
        std::fs::write(&existing, "hello").unwrap();
        assert_eq!(
            resolve_client_file_path(&root, &existing.to_string_lossy()).unwrap(),
            existing.to_string_lossy()
        );
        let missing = dir.path().join("missing").join("deep").join("file.txt");
        assert_eq!(
            resolve_client_file_path(&root, &missing.to_string_lossy()).unwrap(),
            missing.to_string_lossy()
        );
    }

    #[test]
    fn rejects_paths_outside_allowed_roots_with_the_exact_message() {
        let dir = tempdir().unwrap();
        let other = tempdir().unwrap();
        let outside = other.path().join("secret.txt");
        std::fs::write(&outside, "secret").unwrap();
        let error = resolve_client_file_path(&roots(&dir), &outside.to_string_lossy()).unwrap_err();
        assert_eq!(
            error["errorMessage"],
            json!(format!(
                "Path '{}' is outside the session workspace.",
                outside.to_string_lossy()
            ))
        );
        assert_eq!(error["code"], json!(-32602));
        assert_eq!(error["_tag"], json!("AcpRequestError"));
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinks_that_escape_the_root_and_missing_directories_behind_them() {
        use std::os::unix::fs::symlink;
        let dir = tempdir().unwrap();
        let other = tempdir().unwrap();
        let outside_file = other.path().join("outside.txt");
        std::fs::write(&outside_file, "secret").unwrap();
        let link = dir.path().join("link");
        symlink(&outside_file, &link).unwrap();
        let error = resolve_client_file_path(&roots(&dir), &link.to_string_lossy()).unwrap_err();
        assert_eq!(error["code"], json!(-32602));

        let outside_dir = other.path().join("dir");
        std::fs::create_dir(&outside_dir).unwrap();
        let link_dir = dir.path().join("link-dir");
        symlink(&outside_dir, &link_dir).unwrap();
        let behind = link_dir.join("missing").join("file.txt");
        let error = resolve_client_file_path(&roots(&dir), &behind.to_string_lossy()).unwrap_err();
        assert_eq!(error["code"], json!(-32602));

        let inside = dir.path().join("inside.txt");
        std::fs::write(&inside, "ok").unwrap();
        let inside_link = dir.path().join("inside-link");
        symlink(&inside, &inside_link).unwrap();
        assert_eq!(
            resolve_client_file_path(&roots(&dir), &inside_link.to_string_lossy()).unwrap(),
            inside.to_string_lossy()
        );
    }

    #[test]
    fn reads_full_text_and_requested_line_ranges() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("notes.txt");
        std::fs::write(&path, "one\ntwo\nthree\n").unwrap();
        let root = roots(&dir);
        assert_eq!(
            read_antigravity_client_text_file(&root, &request(&path)).unwrap(),
            json!({"content": "one\ntwo\nthree\n"})
        );
        let mut sliced = request(&path);
        sliced["line"] = json!(2);
        assert_eq!(
            read_antigravity_client_text_file(&root, &sliced).unwrap(),
            json!({"content": "two\nthree\n"})
        );
        sliced["limit"] = json!(1);
        assert_eq!(
            read_antigravity_client_text_file(&root, &sliced).unwrap(),
            json!({"content": "two"})
        );
        sliced["line"] = json!(99);
        sliced["limit"] = json!(1);
        assert_eq!(
            read_antigravity_client_text_file(&root, &sliced).unwrap(),
            json!({"content": ""})
        );
        let mut zero_limit = request(&path);
        zero_limit["limit"] = json!(0);
        assert_eq!(
            read_antigravity_client_text_file(&root, &zero_limit).unwrap(),
            json!({"content": ""})
        );
        let mut null_extras = request(&path);
        null_extras["line"] = Value::Null;
        null_extras["limit"] = Value::Null;
        assert_eq!(
            read_antigravity_client_text_file(&root, &null_extras).unwrap(),
            json!({"content": "one\ntwo\nthree\n"})
        );
    }

    #[test]
    fn strips_utf8_bom_and_rejects_binary_or_invalid_utf8() {
        let dir = tempdir().unwrap();
        let root = roots(&dir);
        let bom = dir.path().join("bom.txt");
        std::fs::write(&bom, [0xEF, 0xBB, 0xBF, b'h', b'i']).unwrap();
        assert_eq!(
            read_antigravity_client_text_file(&root, &request(&bom)).unwrap(),
            json!({"content": "hi"})
        );
        let binary = dir.path().join("binary.txt");
        std::fs::write(&binary, b"a\0b").unwrap();
        let error = read_antigravity_client_text_file(&root, &request(&binary)).unwrap_err();
        assert_eq!(error["code"], json!(-32602));
        assert_eq!(
            error["errorMessage"],
            json!(format!(
                "File '{}' contains binary data.",
                binary.to_string_lossy()
            ))
        );
        let invalid = dir.path().join("invalid.txt");
        std::fs::write(&invalid, [0xFF, 0xFE]).unwrap();
        let error = read_antigravity_client_text_file(&root, &request(&invalid)).unwrap_err();
        assert_eq!(error["code"], json!(-32602));
        assert_eq!(
            error["errorMessage"],
            json!(format!(
                "File '{}' is not a UTF-8 text file.",
                invalid.to_string_lossy()
            ))
        );
    }

    #[test]
    fn reports_missing_non_file_and_oversized_files() {
        let dir = tempdir().unwrap();
        let root = roots(&dir);
        let missing = dir.path().join("missing.txt");
        let error = read_antigravity_client_text_file(&root, &request(&missing)).unwrap_err();
        assert_eq!(error["code"], json!(-32002));
        assert_eq!(
            error["errorMessage"],
            json!(format!("File '{}' not found.", missing.to_string_lossy()))
        );
        let directory = dir.path().join("folder");
        std::fs::create_dir(&directory).unwrap();
        let error = read_antigravity_client_text_file(&root, &request(&directory)).unwrap_err();
        assert_eq!(error["code"], json!(-32602));
        assert_eq!(
            error["errorMessage"],
            json!(format!(
                "File '{}' is not a readable text file under 8388608 bytes.",
                directory.to_string_lossy()
            ))
        );
        let large = dir.path().join("large.txt");
        let file = std::fs::File::create(&large).unwrap();
        file.set_len(CLIENT_FILE_MAX_BYTES + 1).unwrap();
        let error = read_antigravity_client_text_file(&root, &request(&large)).unwrap_err();
        assert_eq!(error["code"], json!(-32602));
        assert_eq!(
            error["errorMessage"],
            json!(format!(
                "File '{}' is not a readable text file under 8388608 bytes.",
                large.to_string_lossy()
            ))
        );
    }
}
