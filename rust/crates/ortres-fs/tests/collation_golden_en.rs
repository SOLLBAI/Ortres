//! Compares `ortres_fs::collation` under Node's English `collationLocale` with Node's
//! `localeCompare` order in `rust/fixtures/golden/collation.en/node.ndjson`, recorded with
//! Node 24.21 (ICU 78.3). A separate test binary from `collation_golden.rs`, as the collation
//! is chosen once per process.
//!
//! As there, each golden line compares a word with the one before it in Node's order, and the
//! words `collation::sortable` refuses are dropped first, merging their neighbours'
//! comparisons. The list also holds Han ideographs and code points assigned in only one
//! Unicode version, which icu4x orders unlike Node: the test shows that the guard refuses
//! every word of each pair the raw collator gets wrong, and still answers for ASCII and Latin.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::cmp::Ordering;
use std::path::PathBuf;

use ortres_fs::collation::{self, COLLATOR, Collation};
use serde_json::Value;

fn golden() -> Vec<(Ordering, String)> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/golden/collation.en/node.ndjson");
    let text = std::fs::read_to_string(path).expect("node.ndjson");
    let mut lines = text.lines();
    let header: Value = serde_json::from_str(lines.next().expect("header")).expect("header");
    assert_eq!(header["resolved"]["locale"], "en");
    let words: Vec<(Ordering, String)> = lines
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
    assert_eq!(Some(words.len() as u64), header["count"].as_u64());
    words
}

/// The adjacent pairs of `words` (Node's order) that `compare` orders differently.
fn mismatches<'a>(
    words: &[(Ordering, &'a str)],
    compare: impl Fn(&str, &str) -> Ordering,
) -> Vec<(&'a str, &'a str)> {
    words
        .windows(2)
        .filter(|pair| compare(pair[0].1, pair[1].1) != pair[1].0)
        .map(|pair| (pair[0].1, pair[1].1))
        .collect()
}

#[test]
fn sorts_english_like_node_and_refuses_what_icu4x_gets_wrong() {
    assert!(collation::set_node_locale("en-US"));
    assert!(collation::ported());
    assert_eq!(collation::current(), Collation::English);
    let collator = COLLATOR.as_ref().expect("collator");
    let words = golden();

    // Without the guard, icu4x disagrees with Node on some pairs, each with a refused word.
    let all: Vec<(Ordering, &str)> = words.iter().map(|(cmp, w)| (*cmp, w.as_str())).collect();
    let raw = mismatches(&all, |left, right| collator.compare(left, right));
    eprintln!("{} words, {} raw mismatches", words.len(), raw.len());
    assert!(
        !raw.is_empty(),
        "the golden no longer shows why the guard exists"
    );
    for (left, right) in &raw {
        assert!(
            !collation::sortable(left) || !collation::sortable(right),
            "the guard answers for {left:?} vs {right:?}"
        );
    }

    // With the guard, what is answered matches Node pair by pair.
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
            // Only words with a character outside the proven ranges are refused.
            assert!(!word.is_ascii(), "{word:?}");
        }
    }
    eprintln!("{refused} refused");
    let wrong = mismatches(&kept, |left, right| collator.compare(left, right));
    assert!(
        wrong.is_empty(),
        "{} mismatches:\n{:?}",
        wrong.len(),
        &wrong[..wrong.len().min(40)]
    );
    // The common case is answered: every ASCII word and the Latin file names.
    for name in [
        "README.md",
        "café",
        "Ångström",
        "Straße",
        "résumé.txt",
        "file10",
    ] {
        assert!(kept.iter().any(|(_, word)| *word == name), "{name}");
    }
}

#[test]
fn browse_hands_back_han_folder_names_under_english() {
    assert!(collation::set_node_locale("en"));
    let root = tempfile::tempdir().expect("tempdir");
    for name in ["beta", "Alpha", "café"] {
        std::fs::create_dir(root.path().join(name)).expect("mkdir");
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
    assert_eq!(got, ["Alpha", "beta", "café"]);

    std::fs::create_dir(root.path().join("文档")).expect("mkdir");
    assert_eq!(
        ortres_fs::browse::browse(&partial, None, "/"),
        Some(Err(collation::Unsortable))
    );
}
