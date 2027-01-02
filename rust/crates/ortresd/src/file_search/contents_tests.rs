//! The content cases of `WorkspaceSearchIndex.test.ts` and `WorkspaceEntries.test.ts`.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use super::*;
use pretty_assertions::assert_eq;
use std::cell::RefCell;
use std::path::Path;
use tempfile::TempDir;

fn input(query: &str) -> ContentInput {
    ContentInput {
        cwd: String::new(),
        query: query.to_string(),
        limit: 100,
        case_sensitive: true,
        whole_word: false,
        use_regex: false,
    }
}

#[test]
fn keeps_leading_file_filters_when_folding_case() {
    let mut case_insensitive = input("");
    case_insensitive.case_sensitive = false;
    for (query, expected) in [
        ("src/ hello", "src/ (?i)hello"),
        ("!other/ hello", "!other/ (?i)hello"),
        ("*.js hel+o", "*.js (?i)hel+o"),
        ("Api/uSERS", "(?i)Api/uSERS"),
        ("src/ api/users", "src/ (?i)api/users"),
        ("/api/", r"\x00{0}(?i)/api/"),
    ] {
        case_insensitive.query = query.to_owned();
        assert_eq!(
            content_query(&case_insensitive, true),
            (expected.to_owned(), true)
        );
    }
    case_insensitive.query = "Src/ HELLO".to_owned();
    assert_eq!(
        content_query(&case_insensitive, false),
        ("Src/ hello".to_owned(), false)
    );
}

#[tokio::test]
async fn applies_a_case_insensitive_regex_under_a_leading_glob() {
    let dir = workspace(&[
        ("src/app.ts", "HELLO\n"),
        ("src/api.ts", "fetch('/API/Users')\n"),
        ("other/app.js", "HELLO\n"),
        ("other/app.ts", "HELLO\n"),
    ]);
    let search_query = |query: &str| {
        let mut request = input(query);
        request.case_sensitive = false;
        request.use_regex = true;
        search_in(&dir, request)
    };
    let paths = |contents: Contents| {
        let mut paths: Vec<String> = contents
            .matches
            .into_iter()
            .map(|found| found.path)
            .collect();
        paths.sort();
        paths
    };
    assert_eq!(paths(search_query("src/ hello").await), ["src/app.ts"]);
    assert_eq!(paths(search_query("!other/ hello").await), ["src/app.ts"]);
    assert_eq!(paths(search_query("*.js hel+o").await), ["other/app.js"]);
    assert_eq!(paths(search_query("Api/uSERS").await), ["src/api.ts"]);
}

fn workspace(files: &[(&str, &str)]) -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (name, contents) in files {
        write(dir.path(), name, contents);
    }
    dir
}

fn write(root: &Path, name: &str, contents: &str) {
    let path = root.join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, contents).unwrap();
}

fn git_init(root: &Path) {
    let output = std::process::Command::new("git")
        .args(["init", "-q"])
        .env_remove("GIT_DIR")
        .current_dir(root)
        .output()
        .expect("git runs");
    assert!(output.status.success());
}

async fn search_in(dir: &TempDir, mut input: ContentInput) -> Contents {
    input.cwd = dir.path().to_str().unwrap().to_string();
    search(&ContentIndexes::default(), "git", "", &input)
        .await
        .expect("answered in Rust")
}

/// fff's answer whatever git could say.
async fn fff_only(dir: &TempDir, input: &ContentInput) -> Contents {
    let index = create_index("git", dir.path().to_str().unwrap())
        .await
        .expect("indexed");
    assert_eq!(wait_for_index_ready(&index.picker).await, Some(true));
    search_with_fff(&index, input).await.expect("searched")
}

fn range(start: usize, end: usize) -> Range {
    Range { start, end }
}

fn found(path: &str, line_number: u64, line: &str, ranges: &[(usize, usize)]) -> ContentMatch {
    ContentMatch {
        path: path.to_string(),
        line_number,
        line_content: line.to_string(),
        ranges: ranges
            .iter()
            .map(|&(start, end)| range(start, end))
            .collect(),
    }
}

fn ranges(contents: &Contents) -> Vec<Vec<(usize, usize)>> {
    contents
        .matches
        .iter()
        .map(|found| found.ranges.iter().map(|r| (r.start, r.end)).collect())
        .collect()
}

fn lines(contents: &Contents) -> Vec<(&str, u64)> {
    contents
        .matches
        .iter()
        .map(|found| (found.path.as_str(), found.line_number))
        .collect()
}

#[test]
fn validates_input_like_the_schema() {
    let base = json!({
        "cwd": "C:/p", "query": " a", "limit": 500,
        "caseSensitive": true, "wholeWord": false, "useRegex": false,
    });
    assert!(is_valid_input(&base));
    assert_eq!(parse_input(&base).unwrap().query, " a");
    for (key, value) in [
        ("cwd", json!(" ")),
        ("query", json!("")),
        ("query", json!("a".repeat(257))),
        ("limit", json!(0)),
        ("limit", json!(501)),
        ("limit", json!(1.5)),
        ("caseSensitive", Value::Null),
        ("wholeWord", json!("yes")),
    ] {
        let mut bad = base.clone();
        bad[key] = value;
        assert!(!is_valid_input(&bad), "{bad}");
    }
    let mut missing = base;
    missing.as_object_mut().unwrap().remove("useRegex");
    assert!(!is_valid_input(&missing));
}

#[test]
fn encodes_results_like_node() {
    let mut contents = Contents {
        matches: vec![found("a.ts", 2, "x y", &[(0, 1)])],
        truncated: true,
        regex_fallback_error: None,
    };
    assert_eq!(
        to_json(&contents).unwrap().to_string(),
        r#"{"matches":[{"path":"a.ts","lineNumber":2,"lineContent":"x y","matchRanges":[{"start":0,"end":1}]}],"truncated":true}"#
    );
    contents.regex_fallback_error = Some("bad".to_string());
    assert_eq!(to_json(&contents).unwrap()["regexFallbackError"], "bad");
    contents.matches = vec![found(" a.ts", 1, "x", &[])];
    assert_eq!(to_json(&contents), None);
}

#[test]
fn continues_whole_word_searches_after_a_filtered_page() {
    let calls = RefCell::new(Vec::new());
    let mut query = input("needle");
    query.limit = 1;
    query.whole_word = true;
    let result = page_through(&query, &HashSet::new(), None, |call| {
        calls
            .borrow_mut()
            .push((call.query.to_string(), call.regex, call.file_offset));
        let first = call.file_offset == 0;
        Some(GrepPage {
            items: vec![GrepItem {
                path: "src/words.ts".to_string(),
                line_number: 1,
                line_content: if first { "needleSuffix" } else { "needle" }.to_string(),
                byte_ranges: vec![(0, 6)],
            }],
            next_file_offset: usize::from(first),
            regex_fallback_error: None,
            literal_fallback: false,
        })
    });
    assert_eq!(
        result.unwrap(),
        Contents {
            matches: vec![found("src/words.ts", 1, "needle", &[(0, 6)])],
            truncated: false,
            regex_fallback_error: None,
        }
    );
    let pattern = r"(?-u)\bneedle\b".to_string();
    assert_eq!(
        calls.into_inner(),
        [(pattern.clone(), true, 0), (pattern, true, 1)]
    );
}

#[tokio::test]
async fn answers_with_git_grep_while_the_index_builds() {
    let dir = workspace(&[
        (".gitignore", "ignored.txt\n"),
        ("src/a.ts", "const Needle = 1;\r\nneedles(a.b);\nnone\n"),
        ("ignored.txt", "needle\n"),
        (".ignore", "out/\n"),
        ("out/deep/g.txt", "needle\n"),
    ]);
    git_init(dir.path());
    let cwd = dir.path().to_str().unwrap();
    let ask = |query: &str| ContentInput {
        limit: 10,
        case_sensitive: false,
        ..input(query)
    };
    let search = async |input: ContentInput| {
        search_with_git(cwd, &input, |args| run_git_grep("git", cwd, args))
            .await
            .expect("not handed back")
            .expect("git searched")
    };
    let first = search(ask("needle")).await;
    assert_eq!(
        first,
        Contents {
            matches: vec![
                found("src/a.ts", 1, "const Needle = 1;", &[(6, 12)]),
                found("src/a.ts", 2, "needles(a.b);", &[(0, 6)]),
            ],
            truncated: false,
            regex_fallback_error: None,
        }
    );
    // fff finds the same once its index is ready.
    assert_eq!(fff_only(&dir, &ask("needle")).await.matches, first.matches);

    let mut whole = ask("needle");
    whole.case_sensitive = true;
    whole.whole_word = true;
    assert_eq!(search(whole).await.matches, []);
    assert_eq!(ranges(&search(ask("a.b")).await), [[(8, 11)]]);
    let regex = |query: &str| ContentInput {
        use_regex: true,
        ..ask(query)
    };
    assert_eq!(
        ranges(&search(regex("ne+dles?")).await),
        [[(6, 12)], [(0, 7)]]
    );
    assert_eq!(
        ranges(&search(regex("[a-z]e")).await),
        [
            vec![(4, 6)],
            vec![(6, 8), (10, 12)],
            vec![(0, 2), (4, 6)],
            vec![(2, 4)],
        ]
    );
    let invalid = search(regex("a.b(")).await;
    assert_eq!(invalid.matches, []);
    assert!(invalid.regex_fallback_error.is_some());
    let mut limited = ask("needle");
    limited.limit = 1;
    let limited = search(limited).await;
    assert_eq!((limited.matches.len(), limited.truncated), (1, true));
}

#[tokio::test]
async fn leaves_regexes_git_cannot_answer_to_fff() {
    let dir = workspace(&[("src/a.ts", "const Needle = 1;\r\nneedles(a.b);\nnone\n")]);
    git_init(dir.path());
    let cwd = dir.path().to_str().unwrap();
    let query = ContentInput {
        limit: 10,
        case_sensitive: false,
        whole_word: true,
        use_regex: true,
        ..input("ne+dles?")
    };
    let failing = async |argument: &str, code: i32, stdout: &str, stderr: &str| {
        search_with_git(cwd, &query, |args| {
            let fails = args.iter().any(|arg| arg == argument);
            let failed = GrepRun {
                code,
                stdout: stdout.to_string(),
                stderr: stderr.to_string(),
                truncated: code == 0,
            };
            async move {
                if fails {
                    Some(failed)
                } else {
                    run_git_grep("git", cwd, args).await
                }
            }
        })
        .await
        .expect("not handed back")
    };
    let no_pcre = "fatal: cannot use Perl-compatible regexes when not compiled with USE_LIBPCRE\n";
    assert_eq!(failing("-P", 128, "", no_pcre).await, None);
    let no_ranges = failing("-o", 128, "", "fatal: unexpected failure\n").await;
    assert_eq!(no_ranges, None);
    // Ranges output cut off after line 1: line 2 is left out and the result says so.
    let cut = "src/a.ts\u{0}1\u{0}7\u{0}Needle\nsrc/a.ts\u{0}2";
    assert_eq!(
        failing("-o", 0, cut, "").await,
        Some(Contents {
            matches: vec![found("src/a.ts", 1, "const Needle = 1;", &[(6, 12)])],
            truncated: true,
            regex_fallback_error: None,
        })
    );
}

#[tokio::test]
async fn waits_for_fff_where_git_cannot_search() {
    let dir = workspace(&[("a.txt", "needle\n")]);
    let cwd = dir.path().to_str().unwrap();
    for git in ["git", "ortres-no-such-git"] {
        let mut query = input("needle");
        let answer = search_with_git(cwd, &query, |args| run_git_grep(git, cwd, args)).await;
        assert_eq!(answer, Some(None), "{git}");
        query.cwd = cwd.to_string();
        let indexes = ContentIndexes::default();
        let result = search(&indexes, git, "", &query).await.unwrap();
        assert_eq!(result.matches, [found("a.txt", 1, "needle", &[(0, 6)])]);
        // The index is kept, and stays ready.
        let index = indexes.get(git, cwd).await.unwrap();
        assert!(indexes.is_ready(&index).await);
        assert_eq!(indexes.ready.lock().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn matches_whole_words_in_a_real_workspace() {
    let dir = workspace(&[
        ("words.ts", "needleSuffix\nneedle, needle.\n\u{e9}needle\n"),
        ("notes.md", "needle *.ts\n"),
        ("fold.txt", "\u{17f}\ns\n\u{212a}\nk\n"),
    ]);
    let both: &[&str] = &["notes.md:1:0-6", "words.ts:2:0-6,8-14"];
    for (query, case_sensitive, expected) in [
        ("needle", true, both),
        ("NEEDLE", false, both),
        ("*.ts needle", true, &["words.ts:2:0-6,8-14"]),
        ("s", false, &["fold.txt:2:0-1"]),
        ("k", false, &["fold.txt:4:0-1"]),
    ] {
        let result = search_in(
            &dir,
            ContentInput {
                limit: 500,
                case_sensitive,
                whole_word: true,
                ..input(query)
            },
        )
        .await;
        let mut described: Vec<String> = result
            .matches
            .iter()
            .map(|found| {
                let ranges: Vec<String> = found
                    .ranges
                    .iter()
                    .map(|range| format!("{}-{}", range.start, range.end))
                    .collect();
                format!("{}:{}:{}", found.path, found.line_number, ranges.join(","))
            })
            .collect();
        described.sort();
        assert_eq!(described, expected, "{query}");
    }
}

#[tokio::test]
async fn returns_paths_line_numbers_and_ranges() {
    let dir = workspace(&[
        (
            "src/shapes.ts",
            "export const square = 4;\nexport const Square = 16;\nexport const squareSize = 8;\n",
        ),
        ("src/other.ts", "const circle = true;\n"),
    ]);
    let result = search_in(
        &dir,
        ContentInput {
            case_sensitive: false,
            whole_word: true,
            ..input("Square")
        },
    )
    .await;
    assert_eq!(lines(&result), [("src/shapes.ts", 1), ("src/shapes.ts", 2)]);
    assert_eq!(result.matches[0].ranges, [range(13, 19)]);
    assert!(!result.truncated);
}

#[tokio::test]
async fn honors_case_and_git_ignore_rules() {
    let dir = workspace(&[
        (".gitignore", "ignored.txt\n"),
        ("src/keep.ts", "square\nSquare\n"),
        ("ignored.txt", "Square\n"),
        ("info-excluded.txt", "Square\n"),
    ]);
    git_init(dir.path());
    write(dir.path(), ".git/info/exclude", "info-excluded.txt\n");
    for result in [
        search_in(&dir, input("Square")).await,
        fff_only(&dir, &input("Square")).await,
    ] {
        assert_eq!(lines(&result), [("src/keep.ts", 2)]);
    }
}

#[tokio::test]
async fn finds_whole_words_after_rejected_matches() {
    let dir = workspace(&[("src/words.ts", &format!("{}foo\n", "afoo\n".repeat(10)))]);
    let result = search_in(
        &dir,
        ContentInput {
            limit: 1,
            whole_word: true,
            ..input("foo")
        },
    )
    .await;
    assert_eq!(
        result.matches,
        [found("src/words.ts", 11, "foo", &[(0, 3)])]
    );
}

#[tokio::test]
async fn judges_word_edges_like_node() {
    for (query, line, expected) in [
        ("foo", "\u{10400}foo foo foo\u{10400}", vec![(6, 9)]),
        (
            "-foo-",
            "-foo- -foo- -foo-",
            vec![(0, 5), (6, 11), (12, 17)],
        ),
    ] {
        let dir = workspace(&[("src/words.ts", &format!("{line}\n"))]);
        let query = ContentInput {
            whole_word: true,
            ..input(query)
        };
        let result = search_in(&dir, query).await;
        assert_eq!(result.matches, [found("src/words.ts", 1, line, &expected)]);
    }
}

#[tokio::test]
async fn caps_matches_per_file() {
    let dir = workspace(&[
        ("src/dense.ts", &"needle\n".repeat(300)),
        ("src/other.ts", "needle\n"),
    ]);
    let query = ContentInput {
        limit: 500,
        ..input("needle")
    };
    let result = search_in(&dir, query).await;
    let count = |path: &str| {
        result
            .matches
            .iter()
            .filter(|found| found.path == path)
            .count()
    };
    assert_eq!((count("src/dense.ts"), count("src/other.ts")), (100, 1));
    assert!(result.truncated);
}

#[tokio::test]
async fn reports_a_file_past_the_per_file_cap_as_truncated_in_both_backends() {
    let dir = workspace(&[
        ("dense.ts", &"overcap\n".repeat(150)),
        ("exact.ts", &"exactcap\n".repeat(100)),
        ("other.ts", "overcap\nexactcap\n"),
    ]);
    git_init(dir.path());
    let limit = |query: &str| ContentInput {
        limit: 500,
        ..input(query)
    };
    let check = |contents: &Contents, query: &str, total: usize, truncated: bool| {
        assert_eq!(contents.matches.len(), total, "{query}");
        assert_eq!(contents.truncated, truncated, "{query}");
        if query == "overcap" {
            let dense = contents
                .matches
                .iter()
                .filter(|found| found.path == "dense.ts")
                .count();
            assert_eq!(dense, 100);
        }
    };
    let git_over = search_in(&dir, limit("overcap")).await;
    check(&git_over, "overcap", 101, true);
    let git_exact = search_in(&dir, limit("exactcap")).await;
    check(&git_exact, "exactcap", 101, false);

    let fff_over = fff_only(&dir, &limit("overcap")).await;
    check(&fff_over, "overcap", 101, true);
    let fff_exact = fff_only(&dir, &limit("exactcap")).await;
    check(&fff_exact, "exactcap", 101, false);
}

#[tokio::test]
async fn searches_regexes_without_case() {
    let dir = workspace(&[
        ("src/shapes.ts", "Square\nsquare\n"),
        ("src/calls.ts", "call(Foo(bar));\n"),
    ]);
    let regex = |query: &str| ContentInput {
        case_sensitive: false,
        use_regex: true,
        ..input(query)
    };
    let escaped = search_in(&dir, regex(r"\SQUARE")).await;
    assert_eq!(
        lines(&escaped),
        [("src/shapes.ts", 1), ("src/shapes.ts", 2)]
    );
    let invalid = search_in(&dir, regex("foo(")).await;
    assert!(invalid.regex_fallback_error.is_some());
    assert_eq!(
        invalid.matches,
        [found("src/calls.ts", 1, "call(Foo(bar));", &[(5, 9)])]
    );
}

#[tokio::test]
async fn maps_multibyte_lines_to_utf16_ranges() {
    let line = "const label = \"h\u{e9}llo w\u{f6}rld\";";
    let dir = workspace(&[("src/notes.ts", &format!("{line}\n"))]);
    let result = search_in(&dir, input("w\u{f6}rld")).await;
    assert_eq!(
        result.matches,
        [found("src/notes.ts", 1, line, &[(21, 26)])]
    );
}

#[tokio::test]
async fn keeps_matches_past_the_cut_of_a_long_line() {
    let line = format!("{} needleSuffix\n", "x".repeat(600));
    let dir = workspace(&[("dist/app.min.js", &line)]);
    let plain = search_in(&dir, input("needle")).await;
    assert_eq!(lines(&plain), [("dist/app.min.js", 1)]);
    let whole = ContentInput {
        whole_word: true,
        ..input("needle")
    };
    assert_eq!(search_in(&dir, whole).await.matches, []);
}

#[test]
fn cuts_lines_and_reads_records_like_node() {
    let line = "x".repeat(511);
    assert_eq!(cut_line(&line), Some(line.as_str()));
    assert_eq!(cut_line(&format!("{line}yz")), Some(&*format!("{line}y")));
    assert_eq!(cut_line(&format!("{line}\u{1f600}")), None);
    assert_eq!(
        parse_records::<3>("a\u{0}1\u{0}x\u{0}y\nshort\nb\u{0}2", false),
        [["a", "1", "x\u{0}y"]]
    );
    assert_eq!(
        parse_records::<3>("a\u{0}1\u{0}x\nb\u{0}2\u{0}cut", true),
        [["a", "1", "x"]]
    );
}
