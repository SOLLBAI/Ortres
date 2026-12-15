//! Detect a file's type from its first bytes, as `filesystem.getMetadata` does.

/// `bytes` is at most the first 512 bytes of the file.
pub fn file_header_mime_type(bytes: &[u8]) -> Option<&'static str> {
    if starts_with(bytes, &[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a], 0) {
        return Some("image/png");
    }
    if starts_with(bytes, &[0xff, 0xd8, 0xff], 0) {
        return Some("image/jpeg");
    }
    if starts_with(bytes, &[0x50, 0x4b, 0x03, 0x04], 0) {
        return Some("application/zip");
    }
    if starts_with(bytes, b"RIFF", 0) && starts_with(bytes, b"WEBP", 8) {
        return Some("image/webp");
    }
    let header = String::from_utf8_lossy(bytes);
    if header.starts_with("GIF87a") || header.starts_with("GIF89a") {
        return Some("image/gif");
    }
    if header.starts_with("%PDF-") {
        return Some("application/pdf");
    }
    if header.starts_with("SQLite format 3\0") {
        return Some("application/vnd.sqlite3");
    }
    if !header.starts_with("#!") {
        return None;
    }
    let interpreter = header.split('\n').next().unwrap_or("");
    if has_python_word(interpreter) {
        return Some("text/x-python");
    }
    if has_word(interpreter, "node") || has_word(interpreter, "nodejs") {
        return Some("text/javascript");
    }
    if has_word(interpreter, "ruby") {
        return Some("text/x-ruby");
    }
    if ["sh", "bash", "zsh", "fish"]
        .iter()
        .any(|word| has_word(interpreter, word))
    {
        return Some("text/x-shellscript");
    }
    None
}

fn starts_with(bytes: &[u8], signature: &[u8], offset: usize) -> bool {
    bytes.get(offset..offset + signature.len()) == Some(signature)
}

fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// `\bword\b`, with `\b` as an ASCII word boundary like the original regular expression.
fn has_word(text: &str, word: &str) -> bool {
    let bytes = text.as_bytes();
    text.match_indices(word).any(|(start, _)| {
        let end = start + word.len();
        (start == 0 || !is_word_byte(bytes[start - 1]))
            && (end == bytes.len() || !is_word_byte(bytes[end]))
    })
}

/// `\bpython[\d.]*\b`, including the backtracking that lets a trailing dot end the match.
fn has_python_word(text: &str) -> bool {
    let bytes = text.as_bytes();
    text.match_indices("python").any(|(start, _)| {
        if start > 0 && is_word_byte(bytes[start - 1]) {
            return false;
        }
        let after_python = start + "python".len();
        let mut greedy_end = after_python;
        while greedy_end < bytes.len()
            && (bytes[greedy_end].is_ascii_digit() || bytes[greedy_end] == b'.')
        {
            greedy_end += 1;
        }
        (after_python..=greedy_end).any(|end| end == bytes.len() || !is_word_byte(bytes[end]))
    })
}

#[cfg(test)]
mod tests {
    use super::file_header_mime_type;
    use pretty_assertions::assert_eq;

    #[test]
    fn recognizes_byte_signatures_in_order() {
        assert_eq!(
            file_header_mime_type(&[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x01,]),
            Some("image/png"),
        );
        assert_eq!(
            file_header_mime_type(&[0xff, 0xd8, 0xff]),
            Some("image/jpeg"),
        );
        assert_eq!(
            file_header_mime_type(&[0x50, 0x4b, 0x03, 0x04]),
            Some("application/zip"),
        );
        assert_eq!(
            file_header_mime_type(b"RIFF\0\0\0\0WEBP"),
            Some("image/webp"),
        );
        assert_eq!(file_header_mime_type(b"RIFF\0\0\0\0WAVE"), None);
    }

    #[test]
    fn recognizes_text_signatures() {
        assert_eq!(file_header_mime_type(b"GIF89a;"), Some("image/gif"));
        assert_eq!(file_header_mime_type(b"GIF87a;"), Some("image/gif"));
        assert_eq!(file_header_mime_type(b"%PDF-1.7"), Some("application/pdf"));
        assert_eq!(
            file_header_mime_type(b"SQLite format 3\0"),
            Some("application/vnd.sqlite3"),
        );
        assert_eq!(file_header_mime_type(b"SQLite format 3"), None);
        assert_eq!(file_header_mime_type(b""), None);
        assert_eq!(file_header_mime_type(&[0xff, 0xfe, 0x23, 0x21]), None);
    }

    #[test]
    fn reads_only_the_first_shebang_line() {
        assert_eq!(
            file_header_mime_type(b"#!/usr/bin/env python3\nprint()"),
            Some("text/x-python"),
        );
        assert_eq!(
            file_header_mime_type(b"#!/usr/bin/python3.11"),
            Some("text/x-python"),
        );
        assert_eq!(
            file_header_mime_type(b"#!/usr/bin/env python3.4.x"),
            Some("text/x-python"),
        );
        assert_eq!(file_header_mime_type(b"#!/usr/bin/env pythonx"), None);
        assert_eq!(file_header_mime_type(b"#!/bin/mypython"), None);
        assert_eq!(file_header_mime_type(b"echo\n#!/bin/sh"), None);
        assert_eq!(
            file_header_mime_type(b"#!/usr/bin/env perl\n# python"),
            None
        );
    }

    #[test]
    fn recognizes_each_interpreter_in_order() {
        assert_eq!(
            file_header_mime_type(b"#!/usr/bin/env node"),
            Some("text/javascript"),
        );
        assert_eq!(
            file_header_mime_type(b"#!/usr/bin/env nodejs"),
            Some("text/javascript"),
        );
        assert_eq!(file_header_mime_type(b"#!/usr/bin/env nodex"), None);
        assert_eq!(
            file_header_mime_type(b"#!/usr/bin/ruby -w"),
            Some("text/x-ruby"),
        );
        assert_eq!(
            file_header_mime_type(b"#!/bin/sh -e"),
            Some("text/x-shellscript"),
        );
        assert_eq!(
            file_header_mime_type(b"#!/usr/bin/fish"),
            Some("text/x-shellscript"),
        );
        assert_eq!(
            file_header_mime_type(b"#!/usr/bin/env bash"),
            Some("text/x-shellscript"),
        );
        assert_eq!(
            file_header_mime_type(b"#!/usr/bin/env zsh"),
            Some("text/x-shellscript"),
        );
        assert_eq!(file_header_mime_type(b"#!/usr/bin/env perl"), None);
    }
}
