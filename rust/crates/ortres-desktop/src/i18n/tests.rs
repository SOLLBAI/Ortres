use std::path::{Path, PathBuf};

use ortres_i18n::contains;
use ortres_i18n::locales::SUPPORTED_LOCALES;

use super::*;

/// Strings of this app that the web app's catalogs do not hold; they show in English. An entry
/// leaves this list when the catalogs gain it.
const NOT_IN_CATALOGS: &[&str] = &["This command only works in the web app for now."];

/// The English catalogs the embedded ones are made from: the web app's and its desktop shell's.
fn english_files() -> [PathBuf; 2] {
    ["web", "desktop"].map(|app| {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(format!("../../../apps/{app}/src/i18n/translations/en.json"))
    })
}

fn sources(folder: &Path, found: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sources(&path, found);
        } else if path.extension().is_some_and(|kind| kind == "rs") && !path.ends_with("tests.rs") {
            found.push(path);
        }
    }
}

/// The literal after `i18n.t(`, `i18n.with(` or `msg(`, however rustfmt broke the lines, and the
/// context of `i18n.in_context(` and `i18n.in_context_with(`. Helpers that pass their own
/// arguments on are found by the names `said(` and `ago(`.
fn literals(code: &str) -> Vec<(Option<String>, String)> {
    let mut out = Vec::new();
    for (marker, needs_call) in [("i18n", true), ("msg(", false)] {
        for (at, _) in code.match_indices(marker) {
            // `msg(` must be the whole name.
            let before = code[..at].chars().next_back();
            if !needs_call && before.is_some_and(|c| c.is_alphanumeric() || c == '_') {
                continue;
            }
            let mut rest = code[at + marker.len()..].trim_start();
            if needs_call {
                let Some(method) = rest.strip_prefix('.') else {
                    continue;
                };
                let method = method.trim_start();
                let Some(call) = method
                    .strip_prefix("t")
                    .or_else(|| method.strip_prefix("with"))
                    .or_else(|| method.strip_prefix("plural"))
                    .and_then(|call| call.trim_start().strip_prefix('('))
                else {
                    continue;
                };
                rest = call;
            }
            if let Some(literal) = rest.trim_start().strip_prefix('"') {
                out.push((None, unescape(literal)));
            }
        }
    }
    for marker in ["in_context(", "in_context_with(", "said(", "ago("] {
        for (at, _) in code.match_indices(marker) {
            let before = code[..at].chars().next_back();
            if before.is_some_and(|c| c.is_alphanumeric() || c == '_') {
                continue;
            }
            let rest = code[at + marker.len()..].trim_start();
            let Some(rest) = rest.strip_prefix('"') else {
                continue;
            };
            let Some((context, rest)) = rest.split_once('"') else {
                continue;
            };
            let Some(rest) = rest.trim_start().strip_prefix(',') else {
                continue;
            };
            if let Some(message) = rest.trim_start().strip_prefix('"') {
                out.push((Some(context.to_owned()), unescape(message)));
            }
        }
    }
    out
}

/// A Rust string literal's value, from just after its opening quote.
fn unescape(literal: &str) -> String {
    let mut out = String::new();
    let mut chars = literal.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => break,
            '\\' => match chars.next() {
                Some('n') => out.push('\n'),
                Some('\n' | '\r') => {
                    while chars.peek().is_some_and(|c| c.is_whitespace()) {
                        chars.next();
                    }
                }
                Some('u') => {
                    let hex: String = chars.by_ref().skip(1).take_while(|c| *c != '}').collect();
                    out.extend(u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32));
                }
                Some(other) => out.push(other),
                None => break,
            },
            c => out.push(c),
        }
    }
    out
}

#[test]
fn finds_the_strings_however_they_are_written() {
    let code = "cx.i18n.t(\"a\"); self.i18n\n .with(\n \"b {x}\", &[]); msg(\"c\\\"d\"); \
                i18n.t(name); nomsg(\"e\")";
    let mut found: Vec<String> = literals(code).into_iter().map(|(_, text)| text).collect();
    found.sort();
    assert_eq!(found, ["a", "b {x}", "c\"d"]);
    let with_context = literals("cx.i18n\n .in_context(\n \"where\",\n \"word\")");
    assert_eq!(
        with_context,
        [(Some("where".to_owned()), "word".to_owned())]
    );
}

#[test]
fn every_translated_string_is_in_the_english_catalog() {
    let catalogs = english_files().map(|path| Catalog::load(&path).expect("an English catalog"));
    let mut files = Vec::new();
    sources(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut files,
    );
    let mut used = Vec::new();
    for file in files {
        let code = std::fs::read_to_string(&file).unwrap();
        let code = code.split("\nmod tests {").next().unwrap_or_default();
        used.extend(literals(code).into_iter().map(|text| (file.clone(), text)));
    }
    assert!(used.len() > 10, "the scan found too little");
    let held = |text: &str| catalogs.iter().any(|catalog| contains(catalog, text));
    let [english, _] = english_files().map(|path| std::fs::read_to_string(path).unwrap());
    let missing: Vec<_> = used
        .iter()
        .filter(|(_, (context, text))| match context {
            Some(context) => {
                let key = ortres_i18n::message_key(text, Some(context));
                !english.contains(&format!("\"{key}\""))
            }
            None => !held(text) && !NOT_IN_CATALOGS.contains(&text.as_str()),
        })
        .collect();
    assert!(missing.is_empty(), "not in en.json: {missing:#?}");
    for text in NOT_IN_CATALOGS {
        assert!(
            !held(text),
            "{text:?} is in en.json now; drop it from the list"
        );
        assert!(
            used.iter().any(|(_, (_, used))| used == text),
            "{text:?} is unused"
        );
    }
}

#[test]
fn a_plural_takes_the_languages_form() {
    let message = "{count, plural, one {{count} older thread} other {{count} older threads}}";
    let mut i18n = I18n::default();
    assert_eq!(i18n.plural(message, 1), "1 older thread");
    assert_eq!(i18n.plural(message, 2), "2 older threads");
    i18n.set_language("ru", &[]).unwrap();
    let forms: Vec<_> = [1, 2, 5, 11, 21]
        .map(|count| i18n.plural(message, count))
        .into();
    assert_ne!(forms[0], forms[1].replace('2', "1"));
    assert_eq!(forms[4], forms[0].replace('1', "21"));
    assert!(forms.iter().all(|text| !text.contains('{')), "{forms:?}");
}

#[test]
fn every_language_has_an_embedded_catalog() {
    for locale in SUPPORTED_LOCALES.iter().filter(|locale| **locale != "en") {
        assert!(!load(locale).unwrap().is_empty(), "{locale}");
    }
}

#[test]
fn follows_the_setting_and_the_system_without_a_restart() {
    let mut i18n = I18n::default();
    let german = ["de-AT".to_owned()];
    i18n.set_language("system", &german).unwrap();
    assert_eq!(i18n.locale(), "de");
    let translated = i18n.t("Projects");
    assert_ne!(translated, "Projects");
    i18n.set_language("en", &german).unwrap();
    assert_eq!(i18n.t("Projects"), "Projects");
    i18n.set_language("de", &[]).unwrap();
    assert_eq!(i18n.t("Projects"), translated);
    i18n.set_language("system", &["xx".to_owned()]).unwrap();
    assert_eq!(i18n.locale(), "en");
}

#[test]
fn a_string_with_a_context_is_found_under_it() {
    let [path, _] = english_files();
    let text = std::fs::read_to_string(path).unwrap();
    let key = ortres_i18n::message_key("Zen", Some("tool call visibility"));
    assert!(text.contains(&format!("\"{key}\"")));
}

#[test]
fn the_words_of_the_app_itself_are_translated() {
    let english = I18n::default();
    for locale in SUPPORTED_LOCALES.iter().filter(|locale| **locale != "en") {
        let mut i18n = I18n::default();
        i18n.set_language(locale, &[]).unwrap();
        let quit = |i18n: &I18n| i18n.with("Quit {app}", &[("app", "Ortres")]);
        assert_ne!(quit(&i18n), quit(&english), "{locale}");
        for text in ["Not connected", "Choose a thread", "Change theme"] {
            assert_ne!(i18n.t(text), text, "{locale}");
        }
    }
}
