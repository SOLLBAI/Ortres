use serde_json::{Map, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangedFileKind {
    Code,
    Tests,
    Mocks,
    Generated,
    Docs,
}

impl ChangedFileKind {
    /// `"code"`, `"tests"`, `"mocks"`, `"generated"`, `"docs"`.
    pub fn as_str(self) -> &'static str {
        match self {
            ChangedFileKind::Code => "code",
            ChangedFileKind::Tests => "tests",
            ChangedFileKind::Mocks => "mocks",
            ChangedFileKind::Generated => "generated",
            ChangedFileKind::Docs => "docs",
        }
    }
}

const GENERATED_FILES: [&str; 20] = [
    "bun.lock",
    "bun.lockb",
    "cargo.lock",
    "composer.lock",
    "deno.lock",
    "flake.lock",
    "gemfile.lock",
    "go.sum",
    "gradle.lockfile",
    "mix.lock",
    "npm-shrinkwrap.json",
    "package-lock.json",
    "packages.lock.json",
    "pipfile.lock",
    "pnpm-lock.yaml",
    "podfile.lock",
    "poetry.lock",
    "pubspec.lock",
    "uv.lock",
    "yarn.lock",
];

const GENERATED_DIRS: [&str; 3] = ["__generated__", "_generated", "generated"];

const MOCK_NAME_PARTS: [&str; 8] = [
    "mock", "mocks", "fixture", "fixtures", "stub", "stubs", "fake", "fakes",
];

const MOCK_DIRS: [&str; 10] = [
    "__fixtures__",
    "__mocks__",
    "__snapshots__",
    "fakes",
    "fixture",
    "fixtures",
    "mock",
    "mocks",
    "stubs",
    "testdata",
];

const TEST_DIRS: [&str; 9] = [
    "__tests__",
    "__test__",
    "cypress",
    "e2e",
    "evals",
    "spec",
    "specs",
    "test",
    "tests",
];

const TEST_EXTENSION_PREV: [&str; 5] = ["test", "spec", "e2e", "eval", "stories"];

const CLASS_TEST_EXTENSIONS: [&str; 9] = [
    "java", "kt", "kts", "scala", "groovy", "cs", "php", "swift", "m",
];

const DOCS_EXTENSIONS: [&str; 6] = ["md", "mdx", "markdown", "rst", "adoc", "txt"];

fn generated_name(name: &str) -> bool {
    name.contains(".generated.")
        || name.contains(".gen.")
        || [
            ".g.dart",
            ".pb.go",
            "_pb2.py",
            "_pb2_grpc.py",
            ".pb.cc",
            ".pb.h",
            ".min.js",
            ".min.css",
            ".js.map",
            ".css.map",
        ]
        .iter()
        .any(|suffix| name.ends_with(suffix))
}

fn is_mock_name(name: &str, pieces: &[&str]) -> bool {
    let lower = name.to_lowercase();
    if lower.ends_with(".snap") {
        return true;
    }
    let count = pieces.len();
    if count >= 3 && !pieces[count - 1].is_empty() {
        let prev = pieces[count - 2].to_lowercase();
        if MOCK_NAME_PARTS.contains(&prev.as_str()) {
            return true;
        }
    }
    false
}

fn is_mock_prefix(name: &str) -> bool {
    for base in [
        "Mock", "mock", "Fixture", "fixture", "Stub", "stub", "Fake", "fake",
    ] {
        for suffix in ["", "s"] {
            let prefix = format!("{base}{suffix}");
            if let Some(rest) = name.strip_prefix(&prefix) {
                let ok = rest.is_empty()
                    || rest.starts_with(['-', '_', '.'])
                    || rest.starts_with(|c: char| c.is_ascii_uppercase());
                if ok {
                    return true;
                }
            }
        }
    }
    false
}

fn is_test_name(name: &str, pieces: &[&str]) -> bool {
    let lower = name.to_lowercase();
    let count = pieces.len();
    if count >= 3 && !pieces[count - 1].is_empty() {
        let prev = pieces[count - 2].to_lowercase();
        if TEST_EXTENSION_PREV.contains(&prev.as_str()) {
            return true;
        }
    }
    if count >= 2 && !pieces[count - 1].is_empty() {
        let prev = pieces[count - 2].to_lowercase();
        if prev.ends_with("_test") || prev.ends_with("_spec") {
            return true;
        }
    }
    if lower.starts_with("test_") && lower.ends_with(".py") && lower.len() > 8 {
        return true;
    }
    if lower == "conftest.py" {
        return true;
    }
    let lower_pieces: Vec<String> = lower.split('.').map(str::to_owned).collect();
    lower_pieces.len() == 3
        && (lower_pieces[0] == "vitest" || lower_pieces[0] == "jest")
        && lower_pieces[1] == "setup"
        && !lower_pieces[2].is_empty()
}

fn is_class_test_name(pieces: &[&str]) -> bool {
    let count = pieces.len();
    if count < 2 {
        return false;
    }
    let last = pieces[count - 1];
    if !CLASS_TEST_EXTENSIONS.contains(&last) {
        return false;
    }
    let prev = pieces[count - 2];
    prev.ends_with("Test") || prev.ends_with("Tests") || prev.ends_with("Spec")
}

fn is_docs_name(name: &str) -> bool {
    let lower = name.to_lowercase();
    let lower_pieces: Vec<&str> = lower.split('.').collect();
    if lower_pieces.len() < 2 {
        return false;
    }
    let last = lower_pieces[lower_pieces.len() - 1];
    if !DOCS_EXTENSIONS.contains(&last) {
        return false;
    }
    if let Some(stem) = lower.strip_suffix(".txt")
        && (stem.starts_with("requirements")
            || stem.starts_with("constraints")
            || stem == "cmakelists"
            || stem == "robots"
            || stem == "llms")
    {
        return false;
    }
    true
}

pub fn classify_changed_file(path: &str) -> ChangedFileKind {
    let replaced = path.replace('\\', "/");
    let mut segments: Vec<&str> = replaced.split('/').collect();
    let name = segments.pop().unwrap_or("");
    let dirs: Vec<String> = segments
        .iter()
        .map(|segment| segment.to_lowercase())
        .collect();
    let in_dir = |set: &[&str]| dirs.iter().any(|dir| set.contains(&dir.as_str()));
    let pieces: Vec<&str> = name.split('.').collect();

    if GENERATED_FILES.contains(&name.to_lowercase().as_str())
        || generated_name(name)
        || in_dir(&GENERATED_DIRS)
    {
        return ChangedFileKind::Generated;
    }
    if is_mock_name(name, &pieces) || is_mock_prefix(name) || in_dir(&MOCK_DIRS) {
        return ChangedFileKind::Mocks;
    }
    if is_test_name(name, &pieces) || is_class_test_name(&pieces) || in_dir(&TEST_DIRS) {
        return ChangedFileKind::Tests;
    }
    if is_docs_name(name) {
        return ChangedFileKind::Docs;
    }
    ChangedFileKind::Code
}

pub fn is_test_changed_file(path: &str) -> bool {
    matches!(
        classify_changed_file(path),
        ChangedFileKind::Tests | ChangedFileKind::Mocks
    )
}

/// `(path, additions, deletions)` per file.
/// `{"code":{"additions","deletions"},"tests":…,"mocks":…,"generated":…,"docs":…}` in that key order.
pub fn summarize_changed_files(files: &[(&str, i64, i64)]) -> Value {
    let kinds = [
        ChangedFileKind::Code,
        ChangedFileKind::Tests,
        ChangedFileKind::Mocks,
        ChangedFileKind::Generated,
        ChangedFileKind::Docs,
    ];
    let mut buckets: Vec<(ChangedFileKind, i64, i64)> =
        kinds.iter().map(|kind| (*kind, 0, 0)).collect();
    for (path, additions, deletions) in files {
        let kind = classify_changed_file(path);
        if let Some(bucket) = buckets
            .iter_mut()
            .find(|(candidate, _, _)| *candidate == kind)
        {
            bucket.1 += additions;
            bucket.2 += deletions;
        }
    }
    let mut breakdown = Map::new();
    for (kind, additions, deletions) in buckets {
        let mut bucket = Map::new();
        bucket.insert("additions".to_owned(), Value::from(additions));
        bucket.insert("deletions".to_owned(), Value::from(deletions));
        breakdown.insert(kind.as_str().to_owned(), Value::Object(bucket));
    }
    Value::Object(breakdown)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    #[test]
    fn classifies_changed_files_by_path() {
        let table: &[(&str, ChangedFileKind)] = &[
            ("src/app.ts", ChangedFileKind::Code),
            ("pnpm-lock.yaml", ChangedFileKind::Generated),
            ("rust/Cargo.lock", ChangedFileKind::Generated),
            ("Cargo.LOCK", ChangedFileKind::Generated),
            ("src/api.generated.ts", ChangedFileKind::Generated),
            ("lib/x.g.dart", ChangedFileKind::Generated),
            ("pkg/a.pb.go", ChangedFileKind::Generated),
            ("x_pb2_grpc.py", ChangedFileKind::Generated),
            ("dist/app.min.js", ChangedFileKind::Generated),
            ("app.js.map", ChangedFileKind::Generated),
            ("src/__generated__/a.ts", ChangedFileKind::Generated),
            ("Generated/x.ts", ChangedFileKind::Generated),
            ("tests/__snapshots__/a.snap", ChangedFileKind::Mocks),
            ("src/api.mock.ts", ChangedFileKind::Mocks),
            ("src/MockClock.ts", ChangedFileKind::Mocks),
            ("src/Mockup.ts", ChangedFileKind::Code),
            ("fixtures/data.json", ChangedFileKind::Mocks),
            ("src/fakes.ts", ChangedFileKind::Mocks),
            ("src/stub_server.go", ChangedFileKind::Mocks),
            ("src/a.test.ts", ChangedFileKind::Tests),
            ("src/a_test.go", ChangedFileKind::Tests),
            ("test_util.py", ChangedFileKind::Tests),
            ("conftest.py", ChangedFileKind::Tests),
            ("vitest.setup.ts", ChangedFileKind::Tests),
            ("FooTest.java", ChangedFileKind::Tests),
            ("Latest.java", ChangedFileKind::Code),
            ("FooSpec.scala", ChangedFileKind::Tests),
            ("e2e/login.ts", ChangedFileKind::Tests),
            ("src/TESTS/a.ts", ChangedFileKind::Tests),
            ("README.md", ChangedFileKind::Docs),
            ("docs/guide.MDX", ChangedFileKind::Docs),
            ("notes.txt", ChangedFileKind::Docs),
            ("requirements-dev.txt", ChangedFileKind::Code),
            ("CMakeLists.txt", ChangedFileKind::Code),
            ("LLMS.txt", ChangedFileKind::Code),
            ("win\\path\\a.spec.tsx", ChangedFileKind::Tests),
            ("src\\__mocks__\\fs.ts", ChangedFileKind::Mocks),
            ("a.stories.tsx", ChangedFileKind::Tests),
            ("testdata/in.txt", ChangedFileKind::Mocks),
            ("src/Fixture.ts", ChangedFileKind::Mocks),
            ("src/fixtureLoader.ts", ChangedFileKind::Mocks),
            ("x.FIXTURE.json", ChangedFileKind::Mocks),
            ("evals/case.ts", ChangedFileKind::Tests),
        ];
        for (path, expected) in table {
            let kind = classify_changed_file(path);
            assert_eq!(kind, *expected, "{path}");
            assert_eq!(kind.as_str(), expected.as_str(), "{path}");
        }
    }

    #[test]
    fn reports_tests_and_mocks_as_test_files() {
        let table: &[(&str, ChangedFileKind)] = &[
            ("src/a.test.ts", ChangedFileKind::Tests),
            ("tests/__snapshots__/a.snap", ChangedFileKind::Mocks),
            ("src/app.ts", ChangedFileKind::Code),
            ("README.md", ChangedFileKind::Docs),
            ("pnpm-lock.yaml", ChangedFileKind::Generated),
        ];
        for (path, kind) in table {
            assert_eq!(
                is_test_changed_file(path),
                *kind == ChangedFileKind::Tests || *kind == ChangedFileKind::Mocks,
                "{path}"
            );
        }
    }

    #[test]
    fn summarizes_additions_and_deletions_per_kind() {
        let files = [
            ("src/a.ts", 10, 2),
            ("src/a.test.ts", 5, 1),
            ("pnpm-lock.yaml", 100, 50),
            ("README.md", 3, 0),
            ("src/b.ts", 1, 1),
        ];
        assert_eq!(
            serde_json::to_string(&summarize_changed_files(&files)).unwrap(),
            r#"{"code":{"additions":11,"deletions":3},"tests":{"additions":5,"deletions":1},"mocks":{"additions":0,"deletions":0},"generated":{"additions":100,"deletions":50},"docs":{"additions":3,"deletions":0}}"#
        );
        assert_eq!(
            summarize_changed_files(&[]),
            json!({
                "code": {"additions": 0, "deletions": 0},
                "tests": {"additions": 0, "deletions": 0},
                "mocks": {"additions": 0, "deletions": 0},
                "generated": {"additions": 0, "deletions": 0},
                "docs": {"additions": 0, "deletions": 0},
            })
        );
    }
}
