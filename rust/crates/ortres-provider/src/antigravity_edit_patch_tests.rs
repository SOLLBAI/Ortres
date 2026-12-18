use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::*;

const PATH: &str = "/workspace/app.ts";

fn file() -> String {
    (0..20)
        .map(|i| match i {
            9 => "const target = 10;".to_owned(),
            14 => "const other = 15;".to_owned(),
            _ => format!("const line{} = {};", i + 1, i + 1),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn header() -> String {
    format!("--- {PATH}\n+++ {PATH}\n")
}

fn replace() -> Value {
    json!({ "TargetContent": "const target = 10;", "ReplacementContent": "const target = 100;" })
}

fn with(base: Value, extra: Value) -> Value {
    let mut base = base.as_object().unwrap().clone();
    for (key, value) in extra.as_object().unwrap() {
        base.insert(key.clone(), value.clone());
    }
    Value::Object(base)
}

fn patch(text: String) -> Option<AntigravityEditPatch> {
    Some(AntigravityEditPatch::Patch(text))
}

fn run(raw_input: &Value, file: Option<&str>) -> Option<AntigravityEditPatch> {
    run_at(raw_input, None, file)
}

fn run_at(
    raw_input: &Value,
    locations: Option<&Value>,
    file: Option<&str>,
) -> Option<AntigravityEditPatch> {
    let owned = file.map(str::to_owned);
    let reader = move |_: &str| owned.clone();
    let reader: Option<PreEditFileReader<'_>> = if file.is_some() { Some(&reader) } else { None };
    antigravity_edit_patch(PATH, Some(raw_input), locations, reader)
}

fn patch_text(result: Option<AntigravityEditPatch>) -> String {
    match result {
        Some(AntigravityEditPatch::Patch(text)) => text,
        other => panic!("expected a patch, got {other:?}"),
    }
}

#[test]
fn antigravity_edit_patch_finds_the_target_in_the_announced_range_in_either_casing() {
    let file = file();
    let expected = patch(format!(
        "{}@@ -10,1 +10,1 @@\n-const target = 10;\n+const target = 100;\n",
        header()
    ));
    for raw_input in [
        with(replace(), json!({ "StartLine": 5, "EndLine": 20 })),
        json!({
            "target_content": "const target = 10;",
            "replacement_content": "const target = 100;",
            "start_line": 5,
            "end_line": 20,
        }),
        json!({ "replacement_chunks": [{
            "target_content": "const target = 10;",
            "replacement_content": "const target = 100;",
            "start_line": 5,
            "end_line": 20,
        }]}),
        // Like the runtime, a present PascalCase value wins, and a 0 line means unspecified.
        with(
            replace(),
            json!({ "target_content": "const other = 15;", "StartLine": 5, "EndLine": 0 }),
        ),
    ] {
        assert_eq!(run(&raw_input, Some(&file)), expected, "{raw_input}");
    }
    let locations = json!([{ "path": PATH, "line": 5 }]);
    for raw_input in [replace(), json!({ "ReplacementChunks": [replace()] })] {
        assert_eq!(run_at(&raw_input, Some(&locations), Some(&file)), expected);
    }
    // A hunk replaces whole lines, so a match inside a line is not a placement.
    assert_eq!(
        run(
            &json!({ "TargetContent": "10", "ReplacementContent": "100" }),
            Some(&file)
        ),
        patch(format!(
            "{}@@ -1,1 +1,1 @@ snippet, line unknown\n-10\n+100\n",
            header()
        ))
    );
    // The range start is not the target's line: without the file, or outside the range, it
    // stays unplaced.
    let snippet = patch(format!(
        "{}@@ -1,1 +1,1 @@ snippet, line unknown\n-const target = 10;\n+const target = 100;\n",
        header()
    ));
    assert_eq!(
        run(
            &with(replace(), json!({ "StartLine": 5, "EndLine": 20 })),
            None
        ),
        snippet
    );
    assert_eq!(
        run(
            &with(replace(), json!({ "StartLine": 11, "EndLine": 20 })),
            Some(&file)
        ),
        snippet
    );
}

#[test]
fn antigravity_edit_patch_finds_an_unannounced_snippet_in_the_pre_edit_file() {
    let file = file();
    let expected = patch(format!(
        "{}@@ -10,1 +10,1 @@\n-const target = 10;\n+const target = 100;\n",
        header()
    ));
    assert_eq!(run(&replace(), Some(&file)), expected);
    let crlf = file.replace('\n', "\r\n");
    assert_eq!(run(&replace(), Some(&crlf)), expected);
    // A target written with CRLF previews the same lines, without carriage returns.
    assert_eq!(
        run(
            &json!({
                "TargetContent": "const target = 10;\r\n",
                "ReplacementContent": "const target = 100;\r\n",
            }),
            Some(&crlf)
        ),
        expected
    );
    // A change to the line ending alone has no LF hunk to place.
    let ending_only = json!({
        "TargetContent": "const target = 10;\r\n",
        "ReplacementContent": "const target = 10;\n",
    });
    for reader in [Some(crlf.as_str()), None] {
        assert_eq!(
            run(&ending_only, reader),
            Some(AntigravityEditPatch::Omitted)
        );
    }
    // A multi-line target written with LF still finds its lines in a CRLF file.
    assert_eq!(
        run(
            &json!({
                "TargetContent": "const line9 = 9;\nconst target = 10;",
                "ReplacementContent": "const line9 = 9;\nconst target = 100;",
            }),
            Some(&crlf)
        ),
        patch(format!(
            "{}@@ -9,2 +9,2 @@\n const line9 = 9;\n-const target = 10;\n+const target = 100;\n",
            header()
        ))
    );
}

#[test]
fn antigravity_edit_patch_omits_a_chunk_that_adds_or_removes_a_final_line_break() {
    let file = file();
    for (target, replacement) in [
        ("const line3 = 3;", "x\n"),
        ("const line3 = 3;\n", "x"),
        ("const line20 = 20;", "x\n"),
        // Clearing the last line of a file with no final newline removes the line.
        ("const line20 = 20;", ""),
    ] {
        assert_eq!(
            run(
                &json!({ "TargetContent": target, "ReplacementContent": replacement }),
                Some(&file)
            ),
            Some(AntigravityEditPatch::Omitted)
        );
    }
}

#[test]
fn antigravity_edit_patch_labels_repeated_or_unmatched_snippets() {
    let file = file();
    let snippet = patch(format!(
        "{}@@ -1,1 +1,1 @@ snippet, line unknown\n-const target = 10;\n+const target = 100;\n",
        header()
    ));
    let doubled = format!("{file}\n{file}");
    assert_eq!(run(&replace(), Some(&doubled)), snippet);
    assert_eq!(run(&replace(), Some("unrelated\n")), snippet);
    let missing = |_: &str| None;
    assert_eq!(
        antigravity_edit_patch(PATH, Some(&replace()), None, Some(&missing)),
        snippet
    );
    assert_eq!(run(&replace(), None), snippet);
}

#[test]
fn antigravity_edit_patch_places_chunks_and_shifts_later_ones() {
    let raw_input = json!({ "ReplacementChunks": [
        {
            "TargetContent": "const other = 15;\n",
            "ReplacementContent": "const other = 150;\n",
            "StartLine": 15,
            "EndLine": 15,
        },
        {
            "TargetContent": "const target = 10;\n",
            "ReplacementContent": "const target = 100;\nconst added = 1;\n",
            "StartLine": 10,
            "EndLine": 10,
        },
    ]});
    assert_eq!(
        run(&raw_input, Some(&file())),
        patch(
            [
                header().trim_end(),
                "@@ -10,1 +10,2 @@",
                "-const target = 10;",
                "+const target = 100;",
                "+const added = 1;",
                "@@ -15,1 +16,1 @@",
                "-const other = 15;",
                "+const other = 150;",
                "",
            ]
            .join("\n")
        )
    );
}

#[test]
fn antigravity_edit_patch_omits_when_only_some_chunks_are_placed() {
    let raw_input = json!({ "ReplacementChunks": [
        {
            "TargetContent": "const target = 10;\n",
            "ReplacementContent": "const target = 100;\n",
            "StartLine": 10,
            "EndLine": 10,
        },
        { "TargetContent": "missing", "ReplacementContent": "still missing" },
    ]});
    assert_eq!(
        run(&raw_input, Some(&file())),
        Some(AntigravityEditPatch::Omitted)
    );
}

#[test]
fn antigravity_edit_patch_leaves_whole_file_writes_and_unknown_inputs() {
    assert_eq!(run(&json!({ "CodeContent": "x" }), None), None);
    assert_eq!(antigravity_edit_patch(PATH, None, None, None), None);
}

fn lines(prefix: &str, count: usize) -> String {
    (0..count)
        .map(|index| format!("{prefix} {index} {}", "x".repeat(8)))
        .collect::<Vec<_>>()
        .join("\n")
}

fn big_chunk(start: u64) -> Value {
    json!({
        "TargetContent": lines(&format!("old-{start}"), 300),
        "ReplacementContent": lines(&format!("new-{start}"), 300),
        "StartLine": start,
    })
}

#[test]
fn antigravity_edit_patch_omits_edits_over_the_shared_budget() {
    // A 7,000-line wholesale replacement, as one chunk.
    assert_eq!(
        run(
            &json!({
                "TargetContent": lines("old", 7_000),
                "ReplacementContent": lines("new", 7_000),
                "StartLine": 1,
            }),
            None
        ),
        Some(AntigravityEditPatch::Omitted)
    );
    // Chunks that each fit, but not together.
    assert_eq!(
        run(
            &json!({ "ReplacementChunks": [big_chunk(1), big_chunk(1_000)] }),
            None
        ),
        Some(AntigravityEditPatch::Omitted)
    );
    // Text over the size limit is not diffed at all.
    assert_eq!(
        run(
            &json!({
                "TargetContent": "a".repeat(200_000),
                "ReplacementContent": "b".repeat(100_000),
                "StartLine": 1,
            }),
            None
        ),
        Some(AntigravityEditPatch::Omitted)
    );
    let text = patch_text(run(&json!({ "ReplacementChunks": [big_chunk(1)] }), None));
    assert!(
        text.lines()
            .any(|line| line.starts_with("@@ -1,300 +1,300 @@")),
        "{text}"
    );
}

#[test]
fn antigravity_edit_patch_reads_the_pre_edit_file_at_most_once() {
    let calls = std::cell::Cell::new(0);
    let file = file();
    let reader = |_: &str| {
        calls.set(calls.get() + 1);
        Some(file.clone())
    };
    let raw_input = json!({ "ReplacementChunks": [
        { "TargetContent": "const other = 15;\n", "ReplacementContent": "const other = 150;\n" },
        { "TargetContent": "const target = 10;\n", "ReplacementContent": "const target = 100;\n" },
    ]});
    assert!(matches!(
        antigravity_edit_patch(PATH, Some(&raw_input), None, Some(&reader)),
        Some(AntigravityEditPatch::Patch(_))
    ));
    assert_eq!(calls.get(), 1);
}

#[test]
fn antigravity_edit_patch_labels_hunk_headers_after_any_js_line_terminator() {
    assert_eq!(
        label_snippet_hunks("--- a\n+++ a\n@@ -1,1 +1,1 @@\n-x\n+y\r@@ z @@\n"),
        "--- a\n+++ a\n@@ -1,1 +1,1 @@ snippet, line unknown\n-x\n+y\r@@ z @@ snippet, line unknown\n"
    );
    assert_eq!(
        label_snippet_hunks("@@ @@\n@@  @@"),
        "@@ @@\n@@  @@ snippet, line unknown"
    );
}

// ---------------------------------------------------------------------------------------------
// Parity with the real TS `antigravityEditPatch` and jsdiff 8.0.3 `structuredPatch`
// ---------------------------------------------------------------------------------------------

fn hunks_json(hunks: &[StructuredPatchHunk]) -> Value {
    Value::Array(
        hunks
            .iter()
            .map(|hunk| {
                json!({
                    "oldStart": hunk.old_start,
                    "oldLines": hunk.old_lines,
                    "newStart": hunk.new_start,
                    "newLines": hunk.new_lines,
                    "lines": hunk.lines,
                })
            })
            .collect(),
    )
}

/// `None` when the case matches, else a description of the mismatch.
fn parity_mismatch(case: &Value) -> Option<String> {
    match case["kind"].as_str() {
        Some("structured") => {
            let max_edit_length = case["maxEditLength"].as_u64().map(|n| n as usize);
            let context = case["context"].as_u64().unwrap_or(4) as usize;
            let actual = structured_patch_hunks(
                case["old"].as_str().unwrap_or_default(),
                case["new"].as_str().unwrap_or_default(),
                context,
                max_edit_length,
            )
            .map(|hunks| hunks_json(&hunks))
            .unwrap_or(Value::Null);
            (actual != case["hunks"]).then(|| format!("{case}\n  rust: {actual}"))
        }
        _ => {
            let path = case["path"].as_str().unwrap_or_default();
            let file = case
                .get("file")
                .map(|file| file.as_str().map(str::to_owned));
            let calls = std::cell::Cell::new(0);
            let reader = |_: &str| {
                calls.set(calls.get() + 1);
                file.clone().flatten()
            };
            let reader: Option<PreEditFileReader<'_>> =
                if file.is_some() { Some(&reader) } else { None };
            let actual = match antigravity_edit_patch(
                path,
                case.get("rawInput"),
                case.get("locations"),
                reader,
            ) {
                None => Value::Null,
                Some(AntigravityEditPatch::Omitted) => json!("omitted"),
                Some(AntigravityEditPatch::Patch(text)) => json!({ "patch": text }),
            };
            if calls.get() > 1 {
                return Some(format!("{case}\n  read the file {} times", calls.get()));
            }
            (actual != case["expected"]).then(|| format!("{case}\n  rust: {actual}"))
        }
    }
}

fn check_parity(cases: &[Value]) {
    let mismatches: Vec<String> = cases.iter().filter_map(parity_mismatch).collect();
    eprintln!(
        "antigravity_edit_patch parity: {} cases, {} mismatches",
        cases.len(),
        mismatches.len()
    );
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n\n"));
}

/// A representative subset of the Node parity run, checked in.
#[test]
fn antigravity_edit_patch_parity_subset() {
    let cases: Vec<Value> = serde_json::from_str(include_str!(
        "../../../fixtures/antigravity_edit_patch/parity.json"
    ))
    .unwrap();
    assert!(cases.len() >= 50);
    check_parity(&cases);
}

/// The full Node parity run: `ORTRES_EDIT_PATCH_PARITY=<cases.json> cargo test -p ortres-provider
/// antigravity_edit_patch_parity_full -- --ignored`.
#[test]
#[ignore = "needs a cases file generated by the Node parity script"]
fn antigravity_edit_patch_parity_full() {
    let path = std::env::var("ORTRES_EDIT_PATCH_PARITY").unwrap();
    let cases: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    check_parity(&cases);
}
