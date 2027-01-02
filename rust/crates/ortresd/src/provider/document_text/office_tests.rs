#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::io::{Cursor, Write};
use std::time::{Duration, Instant};

use pretty_assertions::assert_eq;
use serde_json::Value;
use sha2::{Digest, Sha256};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use super::super::extract_text;
use super::super::package::Files;
use super::*;

const TRUNCATED: &str = "\n\n[Extracted text truncated at document extraction limits.]";

fn extract(document: &[u8], extension: &str) -> Result<String, Stop> {
    // A debug build is slow, and only the test of the time is about the time.
    let deadline = Instant::now() + Duration::from_secs(600);
    extract_text(document, extension, deadline)
}

/// `[content, count]` within a list repeats a content.
fn written(content: &Value) -> String {
    let Some(pieces) = content.as_array() else {
        return content.as_str().unwrap().to_owned();
    };
    let pieces = pieces.iter().map(|piece| match piece {
        Value::Array(repeated) => {
            let count = usize::try_from(repeated[1].as_u64().unwrap()).unwrap();
            written(&repeated[0]).repeat(count)
        }
        piece => piece.as_str().unwrap().to_owned(),
    });
    pieces.collect()
}

fn archive<'a>(parts: impl IntoIterator<Item = (&'a str, Vec<u8>)>) -> Vec<u8> {
    let mut archive = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, data) in parts {
        let deflated = name.ends_with(".bmp") || name.ends_with(".bin");
        let method = if deflated {
            CompressionMethod::Deflated
        } else {
            CompressionMethod::Stored
        };
        add(&mut archive, name, method, &data);
    }
    archive.finish().unwrap().into_inner()
}

fn deflated(name: &str, data: &[u8]) -> Vec<u8> {
    let mut archive = ZipWriter::new(Cursor::new(Vec::new()));
    add(&mut archive, name, CompressionMethod::Deflated, data);
    archive.finish().unwrap().into_inner()
}

fn add(
    archive: &mut ZipWriter<Cursor<Vec<u8>>>,
    name: &str,
    method: CompressionMethod,
    data: &[u8],
) {
    let options = SimpleFileOptions::default().compression_method(method);
    archive.start_file(name, options).unwrap();
    archive.write_all(data).unwrap();
}

/// Where the entry of the first file is in the directory of an archive.
fn first_entry(archive: &[u8]) -> usize {
    let end = archive.len() - 22;
    let start = u32::from_le_bytes(archive[end + 16..end + 20].try_into().unwrap());
    usize::try_from(start).unwrap()
}

fn document(case: &Value) -> Vec<u8> {
    if let Some(source) = case.get("source") {
        let bytes = written(source);
        let bytes = bytes.chars().map(|char| u8::try_from(char).unwrap());
        return bytes.collect();
    }
    let encode = |content: &Value| -> Vec<u8> {
        let text = written(content);
        let units = text.encode_utf16();
        match case["encoding"].as_str() {
            Some("utf-16le") => units.flat_map(u16::to_le_bytes).collect(),
            Some("utf-16be") => units.flat_map(u16::to_be_bytes).collect(),
            _ => text.into_bytes(),
        }
    };
    let parts = case["parts"].as_object().unwrap().iter();
    archive(parts.map(|(name, content)| (name.as_str(), encode(content))))
}

fn cases() -> Vec<Value> {
    let recorded = include_str!("../../../../../fixtures/golden/document_text/files.json");
    serde_json::from_str(recorded).unwrap()
}

#[test]
fn extracts_what_node_extracts() {
    let mut different = Vec::new();
    for case in cases() {
        let extension = case["extension"].as_str().unwrap();
        let text = extract(&document(&case), extension);
        let expected = &case["text"];
        let same = match (&text, expected.get("sha256")) {
            (Ok(text), Some(hash)) => {
                expected["length"] == text.encode_utf16().count()
                    && *hash == hex::encode(Sha256::digest(text))
            }
            (Err(_), Some(_)) => false,
            (text, _) => text.as_deref().ok() == expected.as_str(),
        };
        if !same {
            let text = text.map(|text| text.chars().take(500).collect::<String>());
            different.push(format!(
                "{}\n  Rust: {text:?}\n  Node: {expected}",
                case["name"]
            ));
        }
    }
    assert!(different.is_empty(), "{}", different.join("\n"));
}

#[test]
fn an_archive_that_says_too_much_is_cut() {
    let document = archive([("word/document.xml", b"<d>text</d>".to_vec())]);
    let end = document.len() - 22;
    let start = first_entry(&document);

    let mut entries = document.clone();
    entries[end + 8..end + 12].copy_from_slice(&[1, 8, 1, 8]);
    let mut expanded = document;
    expanded[start + 10] = 8;
    expanded[start + 24..start + 28].copy_from_slice(&(33_u32 * 1024 * 1024).to_le_bytes());
    for document in [entries, expanded] {
        assert_eq!(extract(&document, "docx").as_deref(), Ok(TRUNCATED));
    }
}

#[test]
fn an_archive_that_unpacks_to_more_than_the_limit_is_cut() {
    let bomb = "<d>".to_owned() + &" ".repeat(33 * 1024 * 1024) + "</d>";
    let document = deflated("word/document.xml", bomb.as_bytes());
    assert!(document.len() < 1024 * 1024);
    assert_eq!(extract(&document, "docx").as_deref(), Ok(TRUNCATED));
}

#[test]
fn an_archive_that_holds_more_than_it_says_is_rejected() {
    let bomb = "<d>".to_owned() + &" ".repeat(33 * 1024 * 1024) + "</d>";
    let mut document = deflated("word/document.xml", bomb.as_bytes());
    let start = first_entry(&document);
    document[start + 24..start + 28].copy_from_slice(&1024_u32.to_le_bytes());
    let rejected = extract(&document, "docx");
    assert_eq!(rejected, Err(Stop::Rejected("Invalid archive entry")));
}

#[test]
fn a_broken_archive_never_panics() {
    let document = archive([
        ("_rels/.rels", b"<Relationships/>".to_vec()),
        ("word/document.xml", b"<d><p>text</p></d>".to_vec()),
        ("word/black.bmp", vec![0; 100]),
    ]);
    for length in 0..document.len() {
        assert!(extract(&document[..length], "docx").is_err(), "{length}");
    }
    for at in 0..document.len() {
        for value in [0, 1, 0x7f, 0xff] {
            let mut changed = document.clone();
            changed[at] = value;
            // Any answer will do.
            let _ = extract(&changed, "docx");
        }
    }
}

#[test]
fn a_word_part_past_the_node_limit_keeps_the_paragraphs_before_it() {
    let mut source = String::from("<w:document><w:body>");
    for _ in 0..70_000 {
        source.push_str("<w:p><w:r><w:t>lead</w:t></w:r></w:p>");
    }
    source.push_str("</w:body></w:document>");
    let document = archive([("word/document.xml", source.into_bytes())]);
    let text = extract(&document, "docx").expect("the partial document");
    assert!(text.starts_with("lead"), "{}", &text[..text.len().min(80)]);
    assert!(text.matches("lead").count() > 60_000);
    assert!(text.ends_with(TRUNCATED));
}

#[test]
fn a_document_that_repeats_much_for_nothing_stops_in_time() {
    let nested = "<b>".repeat(120) + "<script/>" + &"</b>".repeat(120);
    let source = format!(
        "<d><table><table-row number-rows-repeated=\"9999\"><table-cell \
         number-columns-repeated=\"100\">{}</table-cell><table-cell><p>a</p></table-cell>\
         </table-row></table></d>",
        nested.repeat(1500)
    );
    let document = archive([("content.xml", source.into_bytes())]);
    let deadline = Instant::now() + Duration::from_secs(2);
    let stopped = extract_text(&document, "odt", deadline);
    assert_eq!(stopped, Err(Stop::TimedOut));
    assert!(deadline.elapsed() < Duration::from_secs(10));
}

#[test]
fn notes_of_skipped_parts_end_where_the_text_does() {
    let files = Files::read(&archive([]), Instant::now() + Duration::from_secs(60)).unwrap();
    let mut package = Package {
        files: &files,
        extension: "xlsx",
        entities: None,
        skipped: Vec::new(),
        noted: 0,
        truncated: false,
    };
    let name = "x".repeat(100_000);
    for _ in 0..1000 {
        package.skip(&name);
    }
    // Ten notes are the first to be longer than the text can be.
    assert_eq!(package.skipped.len(), 10);
}
