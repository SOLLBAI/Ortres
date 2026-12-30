#![allow(dead_code)]
//! Port of `packages/source-control-tanstack-source/src/server/tanStackSourceListing.ts`.

use std::cmp::Ordering;
use std::collections::HashSet;
use std::future::Future;

/// A row of a Source listing, which comes newest first by creation within one state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedRow {
    pub created_at: u64,
    pub number: u64,
}

const FIRST_PAGE: &str = "";

/// The page of each state, in the order that a cursor writes them.
type StatePages = Vec<(String, Option<String>)>;

fn page_of<'a>(pages: &'a [(String, Option<String>)], state: &str) -> Option<&'a Option<String>> {
    let found = pages.iter().find(|(named, _)| named == state);
    found.map(|(_, page)| page)
}

/// As a JavaScript object takes a key: one that it has keeps its place.
fn set_page(pages: &mut StatePages, state: &str, page: Option<String>) {
    match pages.iter_mut().find(|(named, _)| named == state) {
        Some((_, held)) => *held = page,
        None => pages.push((state.to_owned(), page)),
    }
}

/// Where a listing carries on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListCursor {
    pub after: Option<ListedRow>,
    pub pages: StatePages,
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
    let mut pages = StatePages::new();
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
        set_page(&mut pages, state, page);
    }
    let after = if head == "_" { None } else { position };
    Some(ListCursor { after, pages })
}

fn newer(a: &ListedRow, b: &ListedRow) -> bool {
    a.created_at > b.created_at || (a.created_at == b.created_at && a.number > b.number)
}

/// A row `read_merged` can order.
pub trait Listed: Clone {
    fn listed(&self) -> ListedRow;
}

impl Listed for ListedRow {
    fn listed(&self) -> ListedRow {
        self.clone()
    }
}

struct StateRead<A> {
    state: String,
    rows: Vec<(A, String)>,
    next: Option<String>,
    oldest: Option<A>,
}

async fn read_state<A: Listed, E, F, Fut>(
    state: &str,
    mut page: String,
    after: Option<&ListedRow>,
    limit: usize,
    max_pages: usize,
    read_page: &F,
) -> Result<StateRead<A>, E>
where
    F: Fn(String, Option<String>) -> Fut,
    Fut: Future<Output = Result<(Vec<A>, Option<String>), E>>,
{
    let is_new = |row: &A| after.is_none_or(|after| newer(after, &row.listed()));
    let mut rows: Vec<(A, String)> = Vec::new();
    let mut oldest: Option<A> = None;
    let mut pages = 0usize;
    let mut next: Option<String>;
    loop {
        let page_arg = (page != FIRST_PAGE).then(|| page.clone());
        let (items, read_next) = read_page(state.to_owned(), page_arg).await?;
        pages += 1;
        for row in &items {
            if is_new(row) {
                rows.push((row.clone(), page.clone()));
            }
        }
        oldest = items.last().cloned().or(oldest);
        next = if items.is_empty() { None } else { read_next };
        if let Some(next_page) = &next {
            page.clone_from(next_page);
        }
        if !(next.is_some() && rows.len() <= limit && pages < max_pages) {
            break;
        }
    }
    Ok(StateRead {
        state: state.to_owned(),
        rows,
        next,
        oldest,
    })
}

/// Reads `states` (Source lists open and closed apart) and merges them newest first. A row is
/// handed over only once every state that has more pages has been read past it, so a later page
/// can never hold a row that belonged earlier. The cursor survives rows above it closing.
pub async fn read_merged<A: Listed, E, F, Fut>(
    states: &[&str],
    cursor: Option<&str>,
    limit: usize,
    max_pages: usize,
    read_page: F,
    mut keep: impl FnMut(&A) -> bool,
) -> Result<(Vec<A>, Option<String>), E>
where
    F: Fn(String, Option<String>) -> Fut,
    Fut: Future<Output = Result<(Vec<A>, Option<String>), E>>,
{
    let resumed = cursor.and_then(decode_cursor);
    let after = resumed.as_ref().and_then(|cursor| cursor.after.clone());
    let reads = states
        .iter()
        .filter(|state| {
            resumed
                .as_ref()
                .is_none_or(|cursor| page_of(&cursor.pages, state).is_none_or(Option::is_some))
        })
        .map(|state| {
            let page = resumed
                .as_ref()
                .and_then(|cursor| page_of(&cursor.pages, state)?.clone())
                .unwrap_or_default();
            read_state(state, page, after.as_ref(), limit, max_pages, &read_page)
        });
    let reads: Vec<StateRead<A>> = futures::future::try_join_all(reads).await?;
    // Rows older than the oldest one read from a state that has more may yet be beaten by its
    // next page, so they wait for a later call.
    let mut cutoff: Option<ListedRow> = None;
    for read in &reads {
        if read.next.is_some()
            && let Some(oldest) = read.oldest.as_ref().map(Listed::listed)
            && cutoff.as_ref().is_none_or(|latest| newer(&oldest, latest))
        {
            cutoff = Some(oldest);
        }
    }
    let mut merged: Vec<&A> = reads
        .iter()
        .flat_map(|read| read.rows.iter().map(|(row, _)| row))
        .filter(|row| {
            cutoff
                .as_ref()
                .is_none_or(|cutoff| !newer(cutoff, &row.listed()))
        })
        .collect();
    merged.sort_by(|a, b| {
        let (a, b) = (a.listed(), b.listed());
        if newer(&a, &b) {
            Ordering::Less
        } else if newer(&b, &a) {
            Ordering::Greater
        } else {
            Ordering::Equal
        }
    });
    // A row that changed state between the reads of two states is in both; it is one row.
    let mut seen = HashSet::new();
    merged.retain(|row| seen.insert(row.listed().number));
    let mut delivered: Vec<A> = Vec::new();
    let mut consumed = 0usize;
    for row in &merged {
        if delivered.len() >= limit {
            break;
        }
        consumed += 1;
        if keep(row) {
            delivered.push((*row).clone());
        }
    }
    let last: Option<ListedRow> = consumed
        .checked_sub(1)
        .and_then(|index| merged.get(index))
        .map(|row| row.listed());
    let mut pages: StatePages = resumed
        .as_ref()
        .map(|cursor| cursor.pages.clone())
        .unwrap_or_default();
    for read in &reads {
        let pending = read
            .rows
            .iter()
            .find(|(row, _)| last.as_ref().is_none_or(|last| newer(last, &row.listed())));
        let page = match pending {
            Some((_, page)) => Some(page.clone()),
            None => read.next.clone(),
        };
        set_page(&mut pages, &read.state, page);
    }
    let more = pages.iter().any(|(_, page)| page.is_some()) || consumed < merged.len();
    let next = more.then(|| {
        encode_cursor(&ListCursor {
            after: last.or(after),
            pages,
        })
    });
    Ok((delivered, next))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use super::*;

    type Pages = HashMap<(String, String), (Vec<ListedRow>, Option<String>)>;

    fn pages<const N: usize>(entries: [(&str, &str, Vec<ListedRow>, Option<&str>); N]) -> Pages {
        entries
            .into_iter()
            .map(|(state, page, items, next)| {
                (
                    (state.to_owned(), page.to_owned()),
                    (items, next.map(str::to_owned)),
                )
            })
            .collect()
    }

    /// One `read_merged` with one page of each state per call.
    async fn merge(
        states: &[&str],
        cursor: Option<&str>,
        limit: usize,
        pages: &Pages,
        reads: &Mutex<Vec<String>>,
        keep: impl FnMut(&ListedRow) -> bool,
    ) -> (Vec<ListedRow>, Option<String>) {
        let read_page = |state: String, page: Option<String>| {
            let page = page.unwrap_or_default();
            reads.lock().unwrap().push(format!("{state}:{page}"));
            std::future::ready(Ok::<_, std::convert::Infallible>(
                pages.get(&(state, page)).cloned().unwrap_or_default(),
            ))
        };
        read_merged(states, cursor, limit, 1, read_page, keep)
            .await
            .unwrap()
    }

    fn row(created_at: u64) -> ListedRow {
        ListedRow {
            created_at,
            number: created_at,
        }
    }

    // tanStackSourceListing.test.ts
    #[tokio::test]
    async fn holds_back_a_row_until_every_state_with_more_pages_is_read_past_it() {
        let pages = pages([
            ("open", "", vec![row(100)], Some("o2")),
            ("open", "o2", vec![row(90)], None),
            ("closed", "", vec![row(40)], None),
        ]);
        let reads = Mutex::new(Vec::new());
        let states = ["open", "closed"];
        let (first_items, first_next) = merge(&states, None, 10, &pages, &reads, |_| true).await;
        assert_eq!(first_items, vec![row(100)]);
        let (second_items, second_next) =
            merge(&states, first_next.as_deref(), 10, &pages, &reads, |_| true).await;
        assert_eq!(second_items, vec![row(90), row(40)]);
        assert_eq!(second_next, None);
        assert_eq!(
            reads.lock().unwrap().clone(),
            vec!["open:", "closed:", "open:o2", "closed:"]
        );
    }

    #[tokio::test]
    async fn moves_past_rows_a_filter_drops_so_the_scan_budget_never_pins_it_in_place() {
        let pages = pages([
            ("closed", "", vec![row(50), row(49)], Some("c2")),
            ("closed", "c2", vec![row(48)], Some("c3")),
            ("closed", "c3", vec![row(47)], None),
        ]);
        let reads = Mutex::new(Vec::new());
        let keep = |item: &ListedRow| item.created_at == 47;
        let (items, mut next) = merge(&["closed"], None, 1, &pages, &reads, keep).await;
        let mut seen: Vec<u64> = items.iter().map(|item| item.created_at).collect();
        for _ in 0..5 {
            let Some(cursor) = next.take() else {
                break;
            };
            let (items, page_next) =
                merge(&["closed"], Some(&cursor), 1, &pages, &reads, keep).await;
            seen.extend(items.iter().map(|item| item.created_at));
            next = page_next;
        }
        assert_eq!(seen, vec![47]);
        assert_eq!(next, None);
    }

    #[tokio::test]
    async fn hands_over_a_row_seen_in_two_states_once() {
        let pages = pages([
            ("open", "", vec![row(90), row(80)], None),
            ("closed", "", vec![row(90)], None),
        ]);
        let reads = Mutex::new(Vec::new());
        let (items, _) = merge(&["open", "closed"], None, 10, &pages, &reads, |_| true).await;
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
        let closed_pages = vec![
            ("open".to_owned(), Some("2047".to_owned())),
            ("closed".to_owned(), None),
        ];
        let first = ListCursor {
            after: Some(ListedRow {
                created_at: 1795239489187,
                number: 2221,
            }),
            pages: closed_pages,
        };
        let pages = vec![
            ("open".to_owned(), Some(String::new())),
            ("closed".to_owned(), Some("a/b=c?".to_owned())),
        ];
        let second = ListCursor { after: None, pages };
        for cursor in [first, second] {
            let written = encode_cursor(&cursor);
            assert!(allowed(&written), "{written}");
            assert_eq!(decode_cursor(&written), Some(cursor));
        }
    }
}
