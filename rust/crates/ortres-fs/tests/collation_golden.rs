//! Compares `ortres_fs::collation` under Node's Vietnamese `collationLocale` with Node's
//! `localeCompare` order in `rust/fixtures/golden/collation.vi/node.ndjson`, recorded with
//! Node 24.21 (ICU 78.3) and identical under Electron 44.10.1 (ICU 78.2).
//!
//! Each golden line compares a word with the one before it in Node's order. Matching every
//! adjacent pair matches every pair, as both collators are total preorders. Words that
//! `collation::sortable` refuses are dropped first: ortresd hands those back to Node, so the
//! test only proves the words Rust answers for. Dropping a word merges its two neighbours'
//! comparisons: `<` if either was `<`, else `=`.
//!
//! `COLLATION_GOLDEN=<file>` checks another recording of the same shape.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::cmp::Ordering;
use std::collections::HashMap;
use std::path::PathBuf;

use ortres_fs::collation::{self, COLLATOR, Collation};
use serde_json::Value;

fn golden() -> (Value, Vec<(Ordering, String)>) {
    let path = std::env::var("COLLATION_GOLDEN").map_or_else(
        |_| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../fixtures/golden/collation.vi/node.ndjson")
        },
        PathBuf::from,
    );
    let text = std::fs::read_to_string(path).expect("node.ndjson");
    let mut lines = text.lines();
    let header: Value = serde_json::from_str(lines.next().expect("header")).expect("header");
    let words = lines
        .map(|line| {
            let line: Value = serde_json::from_str(line).expect("line parses");
            let cmp = match line["cmp"].as_str() {
                None | Some("=") => Ordering::Equal,
                Some("<") => Ordering::Less,
                Some(other) => panic!("unexpected cmp {other}"),
            };
            (cmp, line["s"].as_str().expect("s").to_string())
        })
        .collect();
    (header, words)
}

#[test]
fn sorts_vietnamese_like_node() {
    let locale = std::env::var("COLLATION_LOCALE").unwrap_or_else(|_| "vi-VN".into());
    assert!(collation::set_node_locale(&locale));
    assert_eq!(
        Some(collation::current()),
        Collation::for_node_locale(&locale)
    );
    let collator = COLLATOR.as_ref().expect("collator");
    let (header, words) = golden();
    if let Some(count) = header["count"].as_u64() {
        assert_eq!(words.len() as u64, count);
    }

    let mut kept: Vec<(Ordering, &str)> = Vec::new();
    let mut pending = Ordering::Equal;
    let mut refused = 0;
    for (index, (cmp, word)) in words.iter().enumerate() {
        if index > 0 {
            pending = pending.min(*cmp);
        }
        if collation::sortable(word) {
            kept.push((pending, word));
            pending = Ordering::Equal;
        } else {
            refused += 1;
        }
    }
    eprintln!("{} words, {refused} refused", words.len());
    assert!(
        refused * 20 < words.len(),
        "the guard refuses {refused} words"
    );

    let mismatches: Vec<String> = kept
        .windows(2)
        .filter_map(|pair| {
            let (left, right, expected) = (pair[0].1, pair[1].1, pair[1].0);
            let actual = collator.compare(left, right);
            (actual != expected)
                .then(|| format!("{left:?} vs {right:?}: node {expected:?}, rust {actual:?}"))
        })
        .collect();
    assert!(
        mismatches.is_empty(),
        "{} mismatches:\n{}",
        mismatches.len(),
        mismatches[..mismatches.len().min(40)].join("\n")
    );

    // The same order out of a scrambled input, as the methods sort with `sort_by`.
    let mut class = 0;
    let classes: HashMap<&str, usize> = kept
        .iter()
        .map(|(cmp, word)| {
            if *cmp == Ordering::Less {
                class += 1;
            }
            (*word, class)
        })
        .collect();
    let mut scrambled: Vec<&str> = kept.iter().map(|(_, word)| *word).collect();
    scrambled.reverse();
    scrambled.sort_by(|left, right| collator.compare(left, right));
    assert!(
        scrambled
            .windows(2)
            .all(|pair| classes[pair[0]] <= classes[pair[1]]),
        "a scrambled sort disagrees with Node's order"
    );
}

#[test]
fn browses_vietnamese_folders_in_node_order() {
    assert!(collation::set_node_locale("vi-VN"));
    // Node's order for these names, from the golden.
    let names = [
        "anh",
        "ảnh",
        "Ảnh",
        "ăn",
        "ân",
        "Báo cáo",
        "báo_cáo",
        "dữ liệu",
        "đề_xuất",
        "Đề xuất",
        "ơn",
        "ứng dụng",
        "ưu tiên",
    ];
    let (_, words) = golden();
    let mut expected: Vec<&str> = words
        .iter()
        .map(|(_, word)| word.as_str())
        .filter(|word| names.contains(word))
        .collect();
    assert_eq!(expected.len(), names.len());

    let root = tempfile::tempdir().expect("tempdir");
    for name in names.iter().rev() {
        match std::fs::create_dir(root.path().join(name)) {
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            result => result.expect("mkdir"),
        }
    }
    let mut partial = root.path().to_str().expect("utf-8").to_string();
    partial.push(std::path::MAIN_SEPARATOR);
    let answer = ortres_fs::browse::browse(&partial, None, "/")
        .expect("answered")
        .expect("sortable");
    let got: Vec<&str> = answer["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .map(|entry| entry["name"].as_str().expect("name"))
        .collect();
    // Case-insensitive file systems would merge "ảnh" and "Ảnh".
    expected.retain(|name| got.contains(name));
    assert_eq!(got, expected);

    // A name the collators may order differently is left to Node.
    std::fs::create_dir(root.path().join("ơ\u{302}")).expect("mkdir");
    assert_eq!(
        ortres_fs::browse::browse(&partial, None, "/"),
        Some(Err(collation::Unsortable))
    );
}
