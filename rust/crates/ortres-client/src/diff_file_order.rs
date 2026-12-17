use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};

use crate::locale_compare::locale_compare;

pub const MAX_SAFE_INTEGER: usize = 9007199254740991;
pub const GENERATED_FILE_NAMES: &[&str] = &[
    "pnpm-lock.yaml",
    "yarn.lock",
    "package-lock.json",
    "bun.lockb",
    "Cargo.lock",
];
pub const GENERATED_DIRECTORIES: &[&str] =
    &["__snapshots__", "dist", "build", "vendor", "generated"];
pub const TEST_DIRECTORIES: &[&str] = &["__tests__", "test", "tests", "__mocks__"];
pub const MODULE_EXTENSIONS: &[&str] =
    &[".mts", ".cts", ".mjs", ".cjs", ".tsx", ".jsx", ".ts", ".js"];

pub trait OrderableDiffFile {
    fn path(&self) -> &str;
    fn addition_lines(&self) -> &[String];
    fn deletion_lines(&self) -> &[String];
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Tier {
    Source,
    Test,
    Generated,
}

fn diff_file_tier(path: &str) -> Tier {
    let segs: Vec<&str> = path.split('/').collect();
    let name = segs.last().copied().unwrap_or("");
    let dirs = if segs.len() > 1 {
        &segs[..segs.len() - 1]
    } else {
        &[]
    };
    if GENERATED_FILE_NAMES.contains(&name)
        || name.ends_with(".snap")
        || name.ends_with(".min.js")
        || name.ends_with(".min.css")
        || name.contains(".generated.")
        || dirs.iter().any(|d| GENERATED_DIRECTORIES.contains(d))
    {
        return Tier::Generated;
    }
    if name.contains(".test.")
        || name.contains(".spec.")
        || dirs.iter().any(|d| TEST_DIRECTORIES.contains(d))
    {
        return Tier::Test;
    }
    Tier::Source
}

fn base_name(p: &str) -> &str {
    p.rsplit('/').next().unwrap_or(p)
}

fn strip_module_extension(p: &str) -> &str {
    for ext in MODULE_EXTENSIONS {
        if let Some(s) = p.strip_suffix(ext) {
            return s;
        }
    }
    p
}

fn module_name(p: &str) -> String {
    let stripped = strip_module_extension(p);
    base_name(stripped).to_owned()
}

fn resolve_relative(from: &str, spec: &str) -> String {
    let mut dirs: Vec<&str> = from.split('/').collect();
    if !dirs.is_empty() {
        dirs.pop();
    }
    for part in spec.split('/') {
        if part == "." || part.is_empty() {
            continue;
        } else if part == ".." {
            if !dirs.is_empty() {
                dirs.pop();
            }
        } else {
            dirs.push(part);
        }
    }
    dirs.join("/")
}

fn is_js_space(c: char) -> bool {
    (c.is_whitespace() && c != '\u{85}') || c == '\u{FEFF}'
}

fn is_ascii_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn imported_paths_for_line(line: &str) -> Vec<String> {
    let chars: Vec<char> = line.chars().collect();
    let mut out = Vec::new();
    let mut p = 0;
    while p < chars.len() {
        if p > 0 && is_ascii_word_char(chars[p - 1]) {
            p += 1;
            continue;
        }
        let rest = &chars[p..];
        let rest_str: String = rest.iter().collect();
        let lower = rest_str.to_lowercase();
        let mut after = 0usize;
        if lower.starts_with("from") {
            after = 4;
        } else if lower.starts_with("import") {
            after = 6;
        } else if lower.starts_with("require") {
            let mut idx = 7;
            while idx < chars.len() - p && is_js_space(chars[p + idx]) {
                idx += 1;
            }
            if idx < chars.len() - p && chars[p + idx] == '(' {
                after = idx + 1;
            } else {
                p += 1;
                continue;
            }
        } else {
            p += 1;
            continue;
        }
        let mut idx = after;
        while idx < rest.len() && is_js_space(rest[idx]) {
            idx += 1;
        }
        if idx < rest.len() && rest[idx] == '(' {
            idx += 1;
            while idx < rest.len() && is_js_space(rest[idx]) {
                idx += 1;
            }
        }
        if idx >= rest.len() {
            p += 1;
            continue;
        }
        let quote = rest[idx];
        if quote != '"' && quote != '\'' {
            p += 1;
            continue;
        }
        idx += 1;
        let start = idx;
        while idx < rest.len() && rest[idx] != '"' && rest[idx] != '\'' {
            idx += 1;
        }
        if idx >= rest.len() || idx == start {
            p += 1;
            continue;
        }
        let capture: String = rest[start..idx].iter().collect();
        out.push(capture);
        p += idx + 1;
    }
    out
}

fn order_by_imports(paths: Vec<String>, imports: &HashMap<String, HashSet<String>>) -> Vec<String> {
    let mut sorted = paths.clone();
    sorted.sort_by(|a, b| locale_compare(a, b));
    let n = sorted.len();
    let mut index_by_path: HashMap<String, usize> = HashMap::new();
    for (i, p) in sorted.iter().enumerate() {
        index_by_path.insert(p.clone(), i);
    }
    let mut indegree = vec![0usize; n];
    let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (i, path) in sorted.iter().enumerate() {
        if let Some(imps) = imports.get(path) {
            for imp in imps {
                if let Some(&dep_idx) = index_by_path.get(imp) {
                    indegree[i] += 1;
                    dependents[dep_idx].push(i);
                }
            }
        }
    }
    let mut ready: BinaryHeap<Reverse<usize>> = BinaryHeap::new();
    for (i, deg) in indegree.iter().enumerate() {
        if *deg == 0 {
            ready.push(Reverse(i));
        }
    }
    let mut emitted = vec![false; n];
    let mut result: Vec<String> = Vec::with_capacity(n);
    let mut next_candidate = 0usize;
    for _ in 0..n {
        let idx = if let Some(Reverse(i)) = ready.pop() {
            i
        } else {
            while next_candidate < n && emitted[next_candidate] {
                next_candidate += 1;
            }
            if next_candidate < n {
                let i = next_candidate;
                next_candidate += 1;
                i
            } else {
                break;
            }
        };
        emitted[idx] = true;
        result.push(sorted[idx].clone());
        for &dep in &dependents[idx] {
            if !emitted[dep] {
                indegree[dep] -= 1;
                if indegree[dep] == 0 {
                    ready.push(Reverse(dep));
                }
            }
        }
    }
    result
}

fn tested_source_position(path: &str, source_positions: &HashMap<String, usize>) -> usize {
    let mut name = base_name(path).to_owned();
    let mut cut_idx: Option<usize> = None;
    for needle in [".test.", ".spec."] {
        if let Some(idx) = name.find(needle) {
            if cut_idx.is_none_or(|c| idx < c) {
                cut_idx = Some(idx);
            }
        }
    }
    if let Some(idx) = cut_idx {
        name.truncate(idx);
    }
    loop {
        if let Some(&pos) = source_positions.get(&name) {
            return pos;
        }
        let dot = name.rfind('.');
        match dot {
            None => return MAX_SAFE_INTEGER,
            Some(0) => return MAX_SAFE_INTEGER,
            Some(d) => {
                name.truncate(d);
            }
        }
    }
}

pub fn diff_file_tree_positions(paths: &[&str]) -> HashMap<String, usize> {
    let mut positions: HashMap<String, usize> = HashMap::new();
    for (i, path) in paths.iter().enumerate() {
        positions.insert((*path).to_owned(), i);
        let segments: Vec<&str> = path.split('/').collect();
        if segments.len() <= 1 {
            continue;
        }
        let mut prefix = String::new();
        for seg in &segments[..segments.len() - 1] {
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(seg);
            let dir = format!("{}/", prefix);
            positions.entry(dir).or_insert(i);
        }
    }
    positions
}

fn order_like_tree(paths: Vec<String>) -> Vec<String> {
    let refs: Vec<&str> = paths.iter().map(|s| s.as_str()).collect();
    let positions = diff_file_tree_positions(&refs);
    let mut keyed: Vec<(String, Vec<usize>)> = Vec::new();
    for path in &paths {
        let segments: Vec<&str> = path.split('/').collect();
        let mut key = Vec::new();
        let mut prefix = String::new();
        for seg in &segments[..segments.len().saturating_sub(1)] {
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(seg);
            let dir = format!("{}/", prefix);
            if let Some(&pos) = positions.get(&dir) {
                key.push(pos);
            }
        }
        if let Some(&pos) = positions.get(path) {
            key.push(pos);
        }
        keyed.push((path.clone(), key));
    }
    keyed.sort_by(|a, b| {
        for (va, vb) in a.1.iter().zip(b.1.iter()) {
            if va != vb {
                return va.cmp(vb);
            }
        }
        a.1.len().cmp(&b.1.len())
    });
    keyed.into_iter().map(|(p, _)| p).collect()
}

pub fn order_diff_files_for_review<F: OrderableDiffFile>(files: &[F]) -> Vec<&F> {
    let mut by_path: Vec<(String, Vec<usize>)> = Vec::new();
    let mut path_index: HashMap<String, usize> = HashMap::new();
    for (i, file) in files.iter().enumerate() {
        let path = file.path().to_owned();
        if let Some(&idx) = path_index.get(&path) {
            by_path[idx].1.push(i);
        } else {
            path_index.insert(path.clone(), by_path.len());
            by_path.push((path, vec![i]));
        }
    }
    let source_paths: Vec<String> = by_path
        .iter()
        .filter(|(p, _)| diff_file_tier(p) == Tier::Source)
        .map(|(p, _)| p.clone())
        .collect();
    let mut by_module_path: HashMap<String, String> = HashMap::new();
    let mut ambiguous: HashSet<String> = HashSet::new();
    let mut by_module_name: HashMap<String, String> = HashMap::new();
    let mut seen_module_names: HashSet<String> = HashSet::new();
    for path in &source_paths {
        let stripped = strip_module_extension(path).to_owned();
        by_module_path.insert(stripped, path.clone());
        let name = module_name(path);
        if seen_module_names.contains(&name) {
            ambiguous.insert(name.clone());
        } else {
            seen_module_names.insert(name.clone());
        }
        by_module_name.insert(name, path.clone());
    }
    for amb in &ambiguous {
        by_module_name.remove(amb);
    }
    let mut imports: HashMap<String, HashSet<String>> = HashMap::new();
    for (path, indices) in &by_path {
        let mut all_specs = HashSet::new();
        for &idx in indices {
            let file = &files[idx];
            for line in file
                .addition_lines()
                .iter()
                .chain(file.deletion_lines().iter())
            {
                for spec in imported_paths_for_line(line) {
                    let mut s = spec.clone();
                    if let Some(q) = s.find('?') {
                        s.truncate(q);
                    }
                    let resolved = if s.starts_with('.') {
                        resolve_relative(path, &s)
                    } else {
                        s.clone()
                    };
                    let stripped = strip_module_extension(&resolved).to_owned();
                    all_specs.insert(stripped);
                }
            }
        }
        let mut mapped = HashSet::new();
        for spec in all_specs {
            let target = if let Some(p) = by_module_path.get(&spec) {
                Some(p.clone())
            } else if let Some(p) = by_module_path.get(&format!("{}/index", spec)) {
                Some(p.clone())
            } else if let Some(p) = by_module_name.get(&module_name(&spec)) {
                Some(p.clone())
            } else {
                None
            };
            if let Some(t) = target {
                if t != *path {
                    mapped.insert(t);
                }
            }
        }
        if !mapped.is_empty() {
            imports.insert(path.clone(), mapped);
        }
    }
    let ordered_source = order_by_imports(source_paths, &imports);
    let mut source_positions: HashMap<String, usize> = HashMap::new();
    for (i, path) in ordered_source.iter().enumerate() {
        let base = base_name(path).to_owned();
        source_positions.entry(base).or_insert(i);
    }
    let test_paths: Vec<String> = by_path
        .iter()
        .filter(|(p, _)| diff_file_tier(p) == Tier::Test)
        .map(|(p, _)| p.clone())
        .collect();
    let mut sorted_tests = test_paths;
    sorted_tests.sort_by(|a, b| {
        let pa = tested_source_position(a, &source_positions);
        let pb = tested_source_position(b, &source_positions);
        if pa != pb {
            pa.cmp(&pb)
        } else {
            locale_compare(a, b)
        }
    });
    let generated_paths: Vec<String> = by_path
        .iter()
        .filter(|(p, _)| diff_file_tier(p) == Tier::Generated)
        .map(|(p, _)| p.clone())
        .collect();
    let mut sorted_generated = generated_paths;
    sorted_generated.sort_by(|a, b| locale_compare(a, b));
    let mut ordered_paths = Vec::new();
    ordered_paths.extend(ordered_source);
    ordered_paths.extend(sorted_tests);
    ordered_paths.extend(sorted_generated);
    let tree_ordered = order_like_tree(ordered_paths);
    let mut result: Vec<&F> = Vec::new();
    for path in &tree_ordered {
        if let Some(&idx) = path_index.get(path) {
            for &file_idx in &by_path[idx].1 {
                result.push(&files[file_idx]);
            }
        }
    }
    result
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    struct TestFile {
        name: String,
        addition_lines: Vec<String>,
        deletion_lines: Vec<String>,
    }

    impl OrderableDiffFile for TestFile {
        fn path(&self) -> &str {
            &self.name
        }
        fn addition_lines(&self) -> &[String] {
            &self.addition_lines
        }
        fn deletion_lines(&self) -> &[String] {
            &self.deletion_lines
        }
    }

    fn make_file(name: &str, addition: Vec<&str>, deletion: Vec<&str>) -> TestFile {
        TestFile {
            name: name.to_owned(),
            addition_lines: addition.into_iter().map(|s| s.to_owned()).collect(),
            deletion_lines: deletion.into_iter().map(|s| s.to_owned()).collect(),
        }
    }

    fn order_files(files: Vec<TestFile>) -> Vec<String> {
        order_diff_files_for_review(&files)
            .iter()
            .map(|f| f.name.clone())
            .collect()
    }

    #[test]
    fn cases() {
        let source = vec!["src/app.ts", "src/dist.ts", "src/testing.ts"];
        let tests = vec![
            "src/__tests__/app.ts",
            "src/app.spec.tsx",
            "src/app.test.ts",
            "test/app.ts",
            "tests/helpers/app.ts",
        ];
        let generated = vec![
            "apps/web/package-lock.json",
            "dist/app.js",
            "packages/core/vendor/lib.js",
            "pnpm-lock.yaml",
            "public/app.min.js",
            "src/__snapshots__/app.ts",
            "src/api.generated.ts",
            "src/app.test.ts.snap",
        ];
        let mut input: Vec<String> = Vec::new();
        input.extend(generated.iter().rev().cloned().map(|s| s.to_owned()));
        input.extend(tests.iter().rev().cloned().map(|s| s.to_owned()));
        input.extend(source.iter().rev().cloned().map(|s| s.to_owned()));
        let files: Vec<TestFile> = input
            .into_iter()
            .map(|n| make_file(&n, vec![], vec![]))
            .collect();
        assert_eq!(
            order_files(files),
            vec![
                "src/app.ts",
                "src/dist.ts",
                "src/testing.ts",
                "src/__tests__/app.ts",
                "src/app.spec.tsx",
                "src/app.test.ts",
                "src/__snapshots__/app.ts",
                "src/api.generated.ts",
                "src/app.test.ts.snap",
                "test/app.ts",
                "tests/helpers/app.ts",
                "apps/web/package-lock.json",
                "dist/app.js",
                "packages/core/vendor/lib.js",
                "pnpm-lock.yaml",
                "public/app.min.js"
            ]
        );

        let files = vec![
            make_file("CLAUDE.md", vec![], vec![]),
            make_file("AGENTS.md", vec![], vec!["# Agents"]),
            make_file("AGENTS.md", vec!["CLAUDE.md"], vec![]),
        ];
        let result = order_diff_files_for_review(&files);
        assert_eq!(result[0].deletion_lines[0], "# Agents");
        assert_eq!(result[1].addition_lines[0], "CLAUDE.md");
        assert_eq!(result[2].name, "CLAUDE.md");

        let files = vec![
            make_file("server/device/Host.ts", vec![], vec![]),
            make_file("web/settings.ts", vec![], vec![]),
            make_file("server/ws.ts", vec![], vec![]),
            make_file("server/device/Host.test.ts", vec![], vec![]),
            make_file("web/settings.test.ts", vec![], vec![]),
        ];
        assert_eq!(
            order_files(files),
            vec![
                "server/device/Host.ts",
                "server/device/Host.test.ts",
                "server/ws.ts",
                "web/settings.ts",
                "web/settings.test.ts"
            ]
        );

        let files = vec![
            make_file(
                "src/ui/a.ts",
                vec!["import { b } from \"../lib/b\";"],
                vec![],
            ),
            make_file("src/lib/b.ts", vec![], vec![]),
        ];
        assert_eq!(order_files(files), vec!["src/lib/b.ts", "src/ui/a.ts"]);

        let files = vec![
            make_file("src/b.ts", vec!["import { a } from \"./a\";"], vec![]),
            make_file("src/a.ts", vec!["import { b } from \"./b\";"], vec![]),
        ];
        assert_eq!(order_files(files), vec!["src/a.ts", "src/b.ts"]);
    }

    #[test]
    fn tree_positions() {
        let positions =
            diff_file_tree_positions(&["b/x.ts", "a/y/z.ts", "b/c/d.ts", "a/w.ts", "top.ts"]);
        let expected: HashMap<String, usize> = [
            ("b/x.ts".to_owned(), 0),
            ("b/".to_owned(), 0),
            ("a/y/z.ts".to_owned(), 1),
            ("a/".to_owned(), 1),
            ("a/y/".to_owned(), 1),
            ("b/c/d.ts".to_owned(), 2),
            ("b/c/".to_owned(), 2),
            ("a/w.ts".to_owned(), 3),
            ("top.ts".to_owned(), 4),
        ]
        .into_iter()
        .collect();
        assert_eq!(positions, expected);
    }
}
