#![allow(dead_code)]
//! Port of `packages/source-control-tanstack-source/src/server/tanStackSourceListing.ts`.

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashSet};

/// A row of a Source listing, which comes newest first by creation within one state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedRow {
    pub created_at: u64,
    pub number: u64,
}

const FIRST_PAGE: &str = "";

/// Where a listing carries on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListCursor {
    pub after: Option<ListedRow>,
    pub pages: BTreeMap<String, Option<String>>,
}

const BASE64URL_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn base64url_encode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::new();
    let mut index = 0;
    while index < bytes.len() {
        let remaining = bytes.len() - index;
        let b0 = bytes[index];
        let b1 = if remaining > 1 { bytes[index + 1] } else { 0 };
        let b2 = if remaining > 2 { bytes[index + 2] } else { 0 };
        out.push(char::from(BASE64URL_ALPHABET[usize::from(b0 >> 2)]));
        out.push(char::from(
            BASE64URL_ALPHABET[usize::from(((b0 & 0x03) << 4) | (b1 >> 4))],
        ));
        if remaining > 1 {
            out.push(char::from(
                BASE64URL_ALPHABET[usize::from(((b1 & 0x0f) << 2) | (b2 >> 6))],
            ));
        }
        if remaining > 2 {
            out.push(char::from(BASE64URL_ALPHABET[usize::from(b2 & 0x3f)]));
        }
        index += 3;
    }
    out
}

fn base64url_value(character: char) -> Option<u8> {
    match character {
        'A'..='Z' => Some(character as u8 - b'A'),
        'a'..='z' => Some(character as u8 - b'a' + 26),
        '0'..='9' => Some(character as u8 - b'0' + 52),
        '-' => Some(62),
        '_' => Some(63),
        _ => None,
    }
}

fn base64url_decode(input: &str) -> Option<String> {
    let characters: Vec<char> = input.chars().collect();
    if characters.len() % 4 == 1 {
        return None;
    }
    let mut bytes = Vec::new();
    let mut index = 0;
    while index < characters.len() {
        let remaining = characters.len() - index;
        let v0 = base64url_value(characters[index])?;
        let v1 = if remaining > 1 {
            base64url_value(characters[index + 1])?
        } else {
            0
        };
        let v2 = if remaining > 2 {
            base64url_value(characters[index + 2])?
        } else {
            0
        };
        let v3 = if remaining > 3 {
            base64url_value(characters[index + 3])?
        } else {
            0
        };
        bytes.push((v0 << 2) | (v1 >> 4));
        if remaining > 2 {
            bytes.push((v1 << 4) | (v2 >> 2));
        }
        if remaining > 3 {
            bytes.push((v2 << 6) | v3);
        }
        index += 4;
    }
    String::from_utf8(bytes).ok()
}

pub fn encode_cursor(cursor: &ListCursor) -> String {
    let after = match &cursor.after {
        None => "_".to_owned(),
        Some(after) => format!("{}.{}", after.created_at, after.number),
    };
    let pages: String = cursor
        .pages
        .iter()
        .map(|(state, page)| {
            let page_text = match page {
                None => "-".to_owned(),
                Some(page) if page == FIRST_PAGE => "0".to_owned(),
                Some(page) => format!("p{}", base64url_encode(page)),
            };
            format!("~{state}:{page_text}")
        })
        .collect();
    format!("{after}{pages}")
}

fn parse_unsigned_digits(text: &str) -> Option<u64> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

pub fn decode_cursor(raw: &str) -> Option<ListCursor> {
    let mut segments = raw.split('~');
    let head = segments.next().unwrap_or("");
    let position = if head == "_" {
        None
    } else {
        let (created, number) = head.split_once('.')?;
        let created = parse_unsigned_digits(created)?;
        let number = parse_unsigned_digits(number)?;
        Some(ListedRow {
            created_at: created,
            number,
        })
    };
    if head != "_" && position.is_none() {
        return None;
    }
    let mut pages = BTreeMap::new();
    for entry in segments {
        let (state, value) = entry.split_once(':')?;
        if state.is_empty() || !state.bytes().all(|byte| byte.is_ascii_lowercase()) {
            return None;
        }
        let page = if value == "-" {
            None
        } else if value == "0" {
            Some(FIRST_PAGE.to_owned())
        } else {
            let token = value.strip_prefix('p')?;
            if !token
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
            {
                return None;
            }
            Some(base64url_decode(token)?)
        };
        pages.insert(state.to_owned(), page);
    }
    let after = if head == "_" { None } else { position };
    Some(ListCursor { after, pages })
}

fn newer(a: &ListedRow, b: &ListedRow) -> bool {
    a.created_at > b.created_at || (a.created_at == b.created_at && a.number > b.number)
}

struct StateRead {
    state: String,
    rows: Vec<(ListedRow, String)>,
    next: Option<String>,
    oldest: Option<ListedRow>,
}

/// Reads `states` and merges them newest first.
#[allow(clippy::type_complexity)]
pub fn read_merged(
    states: &[String],
    cursor: Option<&str>,
    limit: usize,
    max_pages: usize,
    read_page: &mut dyn FnMut(
        &str,
        Option<&str>,
    ) -> Result<(Vec<ListedRow>, Option<String>), String>,
    mut keep: Option<&mut dyn FnMut(&ListedRow) -> bool>,
) -> Result<(Vec<ListedRow>, Option<String>), String> {
    let resumed = cursor.and_then(decode_cursor);
    let after = resumed.as_ref().and_then(|cursor| cursor.after.clone());
    let is_new = |row: &ListedRow| after.as_ref().is_none_or(|after| newer(after, row));
    let mut reads = Vec::new();
    for state in states {
        let active = resumed
            .as_ref()
            .is_none_or(|cursor| cursor.pages.get(state).is_none_or(|page| page.is_some()));
        if !active {
            continue;
        }
        let mut page: String = resumed
            .as_ref()
            .and_then(|cursor| cursor.pages.get(state))
            .and_then(|page| page.clone())
            .unwrap_or_default();
        let mut rows: Vec<(ListedRow, String)> = Vec::new();
        let mut oldest: Option<ListedRow> = None;
        let mut pages = 0usize;
        let mut next: Option<String>;
        loop {
            let page_arg = if page == FIRST_PAGE {
                None
            } else {
                Some(page.as_str())
            };
            let (items, read_next) = read_page(state, page_arg)?;
            pages += 1;
            for row in &items {
                if is_new(row) {
                    rows.push((row.clone(), page.clone()));
                }
            }
            oldest = items.last().cloned().or(oldest);
            next = if items.is_empty() { None } else { read_next };
            if let Some(next_page) = &next {
                page = next_page.clone();
            }
            if !(next.is_some() && rows.len() <= limit && pages < max_pages) {
                break;
            }
        }
        reads.push(StateRead {
            state: state.clone(),
            rows,
            next,
            oldest,
        });
    }
    let mut cutoff: Option<ListedRow> = None;
    for read in &reads {
        if read.next.is_some()
            && let Some(oldest) = &read.oldest
            && cutoff.as_ref().is_none_or(|latest| newer(oldest, latest))
        {
            cutoff = Some(oldest.clone());
        }
    }
    let mut merged: Vec<(ListedRow, String)> = reads
        .iter()
        .flat_map(|read| {
            read.rows
                .iter()
                .map(move |(row, page)| (row.clone(), page.clone(), read.state.clone()))
        })
        .filter(|(row, _, _)| cutoff.as_ref().is_none_or(|cutoff| !newer(cutoff, row)))
        .map(|(row, page, _)| (row, page))
        .collect();
    merged.sort_by(|(a, _), (b, _)| {
        if newer(a, b) {
            Ordering::Less
        } else if newer(b, a) {
            Ordering::Greater
        } else {
            Ordering::Equal
        }
    });
    let mut seen = HashSet::new();
    let merged: Vec<ListedRow> = merged
        .into_iter()
        .map(|(row, _)| row)
        .filter(|row| seen.insert(row.number))
        .collect();
    let mut delivered: Vec<ListedRow> = Vec::new();
    let mut consumed = 0usize;
    for row in &merged {
        if delivered.len() >= limit {
            break;
        }
        consumed += 1;
        let keep_row = match keep.as_mut() {
            Some(keep) => keep(row),
            None => true,
        };
        if keep_row {
            delivered.push(row.clone());
        }
    }
    let last: Option<ListedRow> = if consumed == 0 {
        None
    } else {
        merged.get(consumed - 1).cloned()
    };
    let mut pages: BTreeMap<String, Option<String>> = resumed
        .as_ref()
        .map(|cursor| cursor.pages.clone())
        .unwrap_or_default();
    for read in &reads {
        let pending = read
            .rows
            .iter()
            .find(|(row, _)| last.as_ref().is_none_or(|last| newer(last, row)));
        pages.insert(
            read.state.clone(),
            match pending {
                Some((_, page)) => Some(page.clone()),
                None => read.next.clone(),
            },
        );
    }
    let more = pages.values().any(Option::is_some) || consumed < merged.len();
    let next = if more {
        Some(encode_cursor(&ListCursor {
            after: match &last {
                Some(last) => Some(last.clone()),
                None => after,
            },
            pages,
        }))
    } else {
        None
    };
    Ok((delivered, next))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn row(created_at: u64) -> ListedRow {
        ListedRow {
            created_at,
            number: created_at,
        }
    }

    #[test]
    fn holds_back_a_row_until_every_state_with_more_pages_is_read_past_it() {
        let mut pages = HashMap::new();
        pages.insert(
            ("open".to_owned(), String::new()),
            (vec![row(100)], Some("o2".to_owned())),
        );
        pages.insert(("open".to_owned(), "o2".to_owned()), (vec![row(90)], None));
        pages.insert(("closed".to_owned(), String::new()), (vec![row(40)], None));
        let reads = std::rc::Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
        let reads_for = std::rc::Rc::clone(&reads);
        let mut read_page = move |state: &str, page: Option<&str>| {
            reads_for
                .borrow_mut()
                .push(format!("{state}:{}", page.unwrap_or("")));
            let key = (state.to_owned(), page.unwrap_or("").to_owned());
            let (items, next) = pages.get(&key).cloned().unwrap_or_default();
            Ok((items, next))
        };
        let states = vec!["open".to_owned(), "closed".to_owned()];
        let (first_items, first_next) =
            read_merged(&states, None, 10, 1, &mut read_page, None).expect("first");
        assert_eq!(first_items, vec![row(100)]);
        let (second_items, second_next) =
            read_merged(&states, first_next.as_deref(), 10, 1, &mut read_page, None)
                .expect("second");
        assert_eq!(second_items, vec![row(90), row(40)]);
        assert_eq!(second_next, None);
        assert_eq!(
            *reads.borrow(),
            vec!["open:", "closed:", "open:o2", "closed:"]
        );
    }

    #[test]
    fn moves_past_rows_a_filter_drops_so_the_scan_budget_never_pins_it_in_place() {
        let mut pages = HashMap::new();
        pages.insert(
            ("closed".to_owned(), String::new()),
            (vec![row(50), row(49)], Some("c2".to_owned())),
        );
        pages.insert(
            ("closed".to_owned(), "c2".to_owned()),
            (vec![row(48)], Some("c3".to_owned())),
        );
        pages.insert(
            ("closed".to_owned(), "c3".to_owned()),
            (vec![row(47)], None),
        );
        let mut reads = Vec::new();
        let mut read_page = move |state: &str, page: Option<&str>| {
            reads.push(format!("{state}:{}", page.unwrap_or("")));
            let key = (state.to_owned(), page.unwrap_or("").to_owned());
            let (items, next) = pages.get(&key).cloned().unwrap_or_default();
            Ok((items, next))
        };
        let states = vec!["closed".to_owned()];
        let mut keep = |item: &ListedRow| item.created_at == 47;
        let (mut items, mut next) =
            read_merged(&states, None, 1, 1, &mut read_page, Some(&mut keep)).expect("first");
        let mut seen: Vec<u64> = items.iter().map(|item| item.created_at).collect();
        let mut calls = 0;
        while calls < 5 {
            let Some(cursor) = next.take() else {
                break;
            };
            let (page_items, page_next) = read_merged(
                &states,
                Some(&cursor),
                1,
                1,
                &mut read_page,
                Some(&mut keep),
            )
            .expect("page");
            seen.extend(page_items.iter().map(|item| item.created_at));
            items = page_items;
            next = page_next;
            calls += 1;
        }
        let _ = items;
        assert_eq!(seen, vec![47]);
        assert_eq!(next, None);
    }

    #[test]
    fn hands_over_a_row_seen_in_two_states_once() {
        let mut pages = HashMap::new();
        pages.insert(
            ("open".to_owned(), String::new()),
            (vec![row(90), row(80)], None),
        );
        pages.insert(("closed".to_owned(), String::new()), (vec![row(90)], None));
        let mut read_page = move |state: &str, page: Option<&str>| {
            let key = (state.to_owned(), page.unwrap_or("").to_owned());
            let (items, next) = pages.get(&key).cloned().unwrap_or_default();
            Ok((items, next))
        };
        let (items, _) = read_merged(
            &["open".to_owned(), "closed".to_owned()],
            None,
            10,
            1,
            &mut read_page,
            None,
        )
        .expect("merged");
        assert_eq!(
            items.iter().map(|item| item.number).collect::<Vec<_>>(),
            vec![90, 80]
        );
    }

    #[test]
    fn writes_cursors_the_pull_request_service_accepts_and_reads_them_back() {
        let allowed = |cursor: &str| {
            !cursor.is_empty()
                && cursor.len() <= 128
                && cursor.chars().all(|character| {
                    character.is_ascii_alphanumeric()
                        || matches!(character, '_' | '.' | ':' | '~' | '+' | '-')
                })
        };
        let mut closed_pages = BTreeMap::new();
        closed_pages.insert("open".to_owned(), Some("2047".to_owned()));
        closed_pages.insert("closed".to_owned(), None);
        let first = ListCursor {
            after: Some(ListedRow {
                created_at: 1795239489187,
                number: 2221,
            }),
            pages: closed_pages,
        };
        let mut pages = BTreeMap::new();
        pages.insert("open".to_owned(), Some(String::new()));
        pages.insert("closed".to_owned(), Some("a/b=c?".to_owned()));
        let second = ListCursor { after: None, pages };
        for cursor in [first, second] {
            let written = encode_cursor(&cursor);
            assert!(allowed(&written), "{written}");
            assert_eq!(decode_cursor(&written), Some(cursor));
        }
    }
}
