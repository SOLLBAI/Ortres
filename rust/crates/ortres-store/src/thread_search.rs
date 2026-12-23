//! The store side of thread search, ported from
//! `apps/server/src/orchestration-v2/ThreadSearch.ts` (request building, `messageHitsQuery` and
//! the service's other reads) and the read fragments of
//! `apps/server/src/orchestration-v2/messageSearchIndex.ts`.
//!
//! Every read returns `None` when SQLite fails or a row does not decode as the TypeScript's
//! schemas decode it, so the caller can hand the request to Node for Node's own answer.

use std::collections::HashSet;
use std::sync::OnceLock;

use icu_normalizer::DecomposingNormalizerBorrowed;
use icu_properties::CodePointMapData;
use icu_properties::props::GeneralCategory;
use ortres_shared::palette_search::{fold_search_query, message_search_tokens};
use rusqlite::types::Value as Sql;
use rusqlite::{Connection, Row, params_from_iter};
use serde_json::{Value, json};

/// `MESSAGE_HIT_LIMIT`: the newest hits read per query.
pub const MESSAGE_HIT_LIMIT: i64 = 2000;
/// `MESSAGE_CANDIDATE_LIMIT`: index hits the filters may pass over to fill the hit limit.
pub const MESSAGE_CANDIDATE_LIMIT: i64 = 10_000;
/// `MESSAGE_SCAN_LIMIT`: without the index, how many of the newest messages a search scans.
pub const MESSAGE_SCAN_LIMIT: i64 = 20_000;

/// `ATTACHMENT_ONLY_BOOTSTRAP_PROMPT` in `packages/shared/src/composerContextReferences.ts`.
const ATTACHMENT_ONLY_BOOTSTRAP_PROMPT: &str = "[User attached one or more files without additional text. Respond using the conversation context and the attached files.]";

/// `BOOTSTRAP_PREFIX_WHITESPACE` in `messageSearchIndex.ts`.
const BOOTSTRAP_PREFIX_WHITESPACE: &str = "\t\n\u{b}\u{c}\r \u{a0}\u{1680}\u{2000}\u{2001}\u{2002}\u{2003}\u{2004}\u{2005}\u{2006}\u{2007}\u{2008}\u{2009}\u{200a}\u{2028}\u{2029}\u{202f}\u{205f}\u{3000}\u{feff}";

/// `/[\u0080-\uffff]/`: any UTF-16 unit outside ASCII, so astral characters count too.
fn is_non_ascii(token: &str) -> bool {
    token.chars().any(|character| u32::from(character) >= 0x80)
}

fn is_mark(character: char) -> bool {
    matches!(
        CodePointMapData::<GeneralCategory>::new().get(character),
        GeneralCategory::NonspacingMark
            | GeneralCategory::SpacingMark
            | GeneralCategory::EnclosingMark
    )
}

/// `char.normalize("NFD").replace(/\p{M}/gu, "")`.
fn without_marks(text: &str) -> String {
    DecomposingNormalizerBorrowed::new_nfd()
        .normalize(text)
        .chars()
        .filter(|character| !is_mark(*character))
        .collect()
}

/// `shortTokenSpellings`: SQLite's `lower()` folds ASCII only, so a short word is checked as each
/// spelling it can match, in the TypeScript's order without repeats.
pub fn short_token_spellings(token: &str) -> Vec<String> {
    let mut prefixes = vec![String::new()];
    for character in token.chars() {
        let original = character.to_string();
        let plain = without_marks(&original);
        let forms = [
            original.clone(),
            original.to_uppercase(),
            plain.clone(),
            plain.to_uppercase(),
        ];
        prefixes = prefixes
            .iter()
            .flat_map(|prefix| forms.iter().map(move |form| format!("{prefix}{form}")))
            .collect();
    }
    let mut seen = HashSet::new();
    prefixes
        .into_iter()
        .filter(|spelling| seen.insert(spelling.clone()))
        .collect()
}

/// A lone ASCII lowercase letter, `/^[a-z]$/`.
fn ascii_letter(text: &str) -> Option<char> {
    let mut characters = text.chars();
    match (characters.next(), characters.next()) {
        (Some(letter), None) if letter.is_ascii_lowercase() => Some(letter),
        _ => None,
    }
}

/// `accentedForms`: Latin-1 Supplement and Extended-A/B/Additional letters that fold to an ASCII
/// letter, grouped by that letter in first-seen order, as `Map.groupBy` keeps them.
fn accented_forms() -> &'static Vec<(char, Vec<char>)> {
    static FORMS: OnceLock<Vec<(char, Vec<char>)>> = OnceLock::new();
    FORMS.get_or_init(|| {
        let mut groups: Vec<(char, Vec<char>)> = Vec::new();
        for code in (0xc0..0x250).chain(0x1e00..0x1f00) {
            let Some(character) = char::from_u32(code) else {
                continue;
            };
            let Some(letter) = ascii_letter(&fold_search_query(&character.to_string())) else {
                continue;
            };
            match groups.iter_mut().find(|(key, _)| *key == letter) {
                Some((_, forms)) => forms.push(character),
                None => groups.push((letter, vec![character])),
            }
        }
        groups
    })
}

/// `MESSAGE_HOLDS_ACCENTED_LATIN`: text that may hold one of those letters, by UTF-8 lead byte.
fn message_holds_accented_latin() -> &'static str {
    static CONDITION: OnceLock<String> = OnceLock::new();
    CONDITION.get_or_init(|| {
        let mut leads: Vec<u8> = Vec::new();
        for character in accented_forms().iter().flat_map(|(_, forms)| forms) {
            let mut buffer = [0u8; 4];
            let lead = character.encode_utf8(&mut buffer).as_bytes()[0];
            if !leads.contains(&lead) {
                leads.push(lead);
            }
        }
        leads
            .iter()
            .map(|lead| format!("instr(CAST(message.text AS BLOB), x'{lead:02x}') > 0"))
            .collect::<Vec<_>>()
            .join(" OR ")
    })
}

/// `accentInsensitiveGlob`: a GLOB pattern for `token` anywhere, in any case and with or without
/// Latin accents.
pub fn accent_insensitive_glob(token: &str) -> String {
    let mut pattern = String::from("*");
    for character in token.chars() {
        if let Some(letter) = ascii_letter(&fold_search_query(&character.to_string())) {
            pattern.push('[');
            pattern.push(letter);
            pattern.push(letter.to_ascii_uppercase());
            if let Some((_, forms)) = accented_forms().iter().find(|(key, _)| *key == letter) {
                pattern.extend(forms);
            }
            pattern.push(']');
        } else if matches!(character, '*' | '?' | '[') {
            pattern.push('[');
            pattern.push(character);
            pattern.push(']');
        } else {
            pattern.push(character);
        }
    }
    pattern.push('*');
    pattern
}

/// A token every hit must contain, as typed or as its GLOB folding case and Latin accents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Substring {
    pub token: String,
    pub accent_insensitive: String,
}

/// The SQL inputs for a message search (`SearchRequest` without the scope fields).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageSearch {
    /// The FTS5 query, or `None` to scan messages instead.
    pub r#match: Option<String>,
    pub substrings: Vec<Substring>,
    /// For each short word outside ASCII, the spellings a hit must contain one of.
    pub short_spellings: Vec<Vec<String>>,
}

/// `buildMessageSearch`: `None` when the query has no token long enough to search. Tokens of three
/// or more characters go to the trigram index as quoted phrases; shorter ones, and every token when
/// the index cannot serve the query, are checked as substrings of the hits.
pub fn build_message_search(query: &str, has_index: bool) -> Option<MessageSearch> {
    let tokens = message_search_tokens(query);
    if tokens.long.is_empty() {
        return None;
    }
    // Two-character CJK words are too short for trigrams.
    let indexed = has_index && tokens.long.iter().all(|token| token.chars().count() >= 3);
    let narrowing: Vec<&String> = tokens
        .short
        .iter()
        .filter(|token| !is_non_ascii(token))
        .collect();
    let substring_tokens: Vec<&String> = if indexed {
        narrowing
    } else {
        tokens.long.iter().chain(narrowing).collect()
    };
    Some(MessageSearch {
        r#match: indexed.then(|| {
            tokens
                .long
                .iter()
                .map(|token| format!("\"{}\"", token.replace('"', "\"\"")))
                .collect::<Vec<_>>()
                .join(" ")
        }),
        substrings: substring_tokens
            .into_iter()
            .map(|token| Substring {
                token: token.clone(),
                accent_insensitive: accent_insensitive_glob(token),
            })
            .collect(),
        short_spellings: tokens
            .short
            .iter()
            .filter(|token| is_non_ascii(token))
            .map(|token| short_token_spellings(token))
            .collect(),
    })
}

/// `nonPlaceholderMessageCondition(sql, row)`.
fn non_placeholder_message_condition(row: &str) -> String {
    format!(
        "
  CASE
    WHEN substr(json_extract({row}.payload_json, '$.text'), 1, 11) = 'Ultrathink:' COLLATE NOCASE
      THEN ltrim(substr(json_extract({row}.payload_json, '$.text'), 12), '{BOOTSTRAP_PREFIX_WHITESPACE}')
    ELSE json_extract({row}.payload_json, '$.text')
  END COLLATE BINARY <> '{}'
",
        ATTACHMENT_ONLY_BOOTSTRAP_PROMPT.replace('\'', "''")
    )
}

/// `indexedMessageCondition(sql, row)`.
pub(crate) fn indexed_message_condition(row: &str) -> String {
    format!(
        "
  {row}.streaming = 0
  AND (
    {row}.role = 'assistant'
    OR (
      {row}.role = 'user'
      AND COALESCE(json_extract({row}.payload_json, '$.createdBy'), 'user') = 'user'
    )
  )
  AND NOT EXISTS (
    SELECT 1 FROM orchestration_v2_projection_threads AS subagent_threads
    WHERE subagent_threads.thread_id = {row}.thread_id
      AND json_extract(subagent_threads.payload_json, '$.lineage.relationshipToParent') = 'subagent'
  )

  AND {}",
        non_placeholder_message_condition(row)
    )
}

/// `readableText(row)`.
fn readable_text(row: &str) -> String {
    format!("COALESCE({row}.search_text, json_extract({row}.payload_json, '$.text'))")
}

/// `foldedMessageSearchText(sql, row)`: curly apostrophes straight, as the index stores them.
pub(crate) fn folded_message_search_text(row: &str) -> String {
    format!(
        "replace(replace({}, '\u{2019}', ''''), '\u{2018}', '''')",
        readable_text(row)
    )
}

/// `latestUserMessageAt`: when the user last wrote in the thread aliased `threads`.
const LATEST_USER_MESSAGE_AT: &str = "(
  SELECT messages.updated_at
  FROM orchestration_v2_projection_messages AS messages
  WHERE messages.thread_id = threads.thread_id
    AND messages.role = 'user'
    AND COALESCE(json_extract(messages.payload_json, '$.createdBy'), 'user') = 'user'
  ORDER BY messages.updated_at DESC, messages.message_id DESC
  LIMIT 1
)";

/// The text `messageHitsQuery` runs. Parameters: ?1 project id, ?2 excluded thread ids (JSON),
/// ?3 the FTS5 match, ?4 substrings (JSON), ?5 short spellings (JSON).
fn message_hits_sql(indexed: bool) -> String {
    let source = if indexed {
        format!(
            "
          SELECT
            orchestration_v2_message_search.rowid AS \"messageRowid\",
            messages.message_id AS \"messageId\",
            messages.thread_id AS \"threadId\",
            eligible.project_id AS \"projectId\",
            messages.role AS source,
            {text} AS text,
            messages.created_at AS \"messageCreatedAt\"
          FROM orchestration_v2_message_search
          INNER JOIN orchestration_v2_projection_messages AS messages
            ON messages.rowid = orchestration_v2_message_search.rowid
          INNER JOIN eligible ON eligible.thread_id = messages.thread_id
          WHERE orchestration_v2_message_search MATCH ?3
            AND orchestration_v2_message_search.rowid >= coalesce((
              SELECT orchestration_v2_message_search.rowid FROM orchestration_v2_message_search
              WHERE orchestration_v2_message_search MATCH ?3
              ORDER BY orchestration_v2_message_search.rowid DESC
              LIMIT 1 OFFSET {offset}
            ), 0)
            AND {non_placeholder}
        ",
            text = readable_text("messages"),
            offset = MESSAGE_CANDIDATE_LIMIT - 1,
            non_placeholder = non_placeholder_message_condition("messages"),
        )
    } else {
        format!(
            "
          SELECT
            messages.rowid AS \"messageRowid\",
            messages.message_id AS \"messageId\",
            messages.thread_id AS \"threadId\",
            eligible.project_id AS \"projectId\",
            messages.role AS source,
            {text} AS text,
            messages.created_at AS \"messageCreatedAt\"
          FROM orchestration_v2_projection_messages AS messages
          INNER JOIN eligible ON eligible.thread_id = messages.thread_id
          WHERE {indexed_condition}
            AND messages.rowid > (
              SELECT coalesce(max(rowid), 0) FROM orchestration_v2_projection_messages
            ) - {MESSAGE_SCAN_LIMIT}
        ",
            text = readable_text("messages"),
            indexed_condition = indexed_message_condition("messages"),
        )
    };
    format!(
        "
    WITH eligible AS MATERIALIZED (
      SELECT threads.thread_id, threads.project_id
      FROM orchestration_v2_projection_threads AS threads
      INNER JOIN projection_projects AS projects
        ON projects.project_id = threads.project_id
      WHERE threads.deleted_at IS NULL
        AND threads.archived_at IS NULL
        AND projects.deleted_at IS NULL
        AND (?1 IS NULL OR threads.project_id = ?1)
        AND threads.thread_id NOT IN (SELECT value FROM json_each(?2))
        AND json_extract(threads.payload_json, '$.lineage.relationshipToParent')
          IS NOT 'subagent'
        AND json_extract(threads.payload_json, '$.lineage.sideChat') IS NOT 1
    )
    {source}
      AND messages.message_id NOT LIKE 'async-answer:%'
      AND NOT EXISTS (
        SELECT 1 FROM orchestration_v2_projection_runs AS runs
        WHERE runs.run_id = messages.run_id
          AND (
            runs.status = 'rolled_back'
            OR (
              runs.status = 'cancelled'
              AND NOT EXISTS (
                SELECT 1 FROM orchestration_v2_projection_turn_items AS items
                WHERE items.thread_id = messages.thread_id
                  AND items.type IN ('user_message', 'assistant_message')
                  AND json_valid(items.payload_json)
                  AND json_extract(items.payload_json, '$.messageId') = +messages.message_id
                  AND items.run_id = runs.run_id
                  AND (
                    json_extract(items.payload_json, '$.inputIntent') IS NOT 'queued_turn'
                    OR json_extract(runs.payload_json, '$.startedAt') IS NOT NULL
                  )
              )
            )
          )
      )
      AND NOT EXISTS (
        SELECT 1 FROM (SELECT {folded} AS text) AS message,
          json_each(?4) AS substring
        WHERE instr(lower(message.text), json_extract(substring.value, '$.token')) = 0
          AND NOT (
            ({accented})
            AND message.text GLOB json_extract(substring.value, '$.accentInsensitive')
          )
      )
      AND NOT EXISTS (
        SELECT 1 FROM json_each(?5) AS token
        WHERE NOT EXISTS (
          SELECT 1 FROM json_each(token.value) AS spelling
          WHERE instr({folded}, spelling.value) > 0
        )
      )
    ORDER BY \"messageRowid\" DESC
    LIMIT {MESSAGE_HIT_LIMIT}
  ",
        folded = folded_message_search_text("messages"),
        accented = message_holds_accented_latin(),
    )
}

/// Whether the database has the FTS5 message index.
pub fn has_message_search_index(connection: &Connection) -> Option<bool> {
    connection
        .prepare("SELECT 1 FROM sqlite_master WHERE name = 'orchestration_v2_message_search'")
        .and_then(|mut statement| statement.exists([]))
        .ok()
}

/// A `SearchRow`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchRow {
    pub message_rowid: i64,
    pub message_id: String,
    pub thread_id: String,
    pub project_id: String,
    /// `"user"` or `"assistant"`.
    pub source: String,
    pub text: String,
    pub message_created_at: Option<String>,
}

fn text_column(row: &Row<'_>, index: usize) -> rusqlite::Result<Option<String>> {
    // Schema.String rejects anything but text; such a row hands the search back.
    match row.get::<_, Sql>(index)? {
        Sql::Text(text) => Ok(Some(text)),
        _ => Ok(None),
    }
}

fn nullable_text_column(row: &Row<'_>, index: usize) -> rusqlite::Result<Option<Option<String>>> {
    match row.get::<_, Sql>(index)? {
        Sql::Null => Ok(Some(None)),
        Sql::Text(text) => Ok(Some(Some(text))),
        _ => Ok(None),
    }
}

fn collect<T>(
    connection: &Connection,
    sql: &str,
    params: &[Sql],
    decode: impl Fn(&Row<'_>) -> rusqlite::Result<Option<T>>,
) -> Option<Vec<T>> {
    let mut statement = connection.prepare(sql).ok()?;
    let rows = statement
        .query_map(params_from_iter(params.iter()), |row| decode(row))
        .ok()?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.ok()??);
    }
    Some(out)
}

/// `messageHitsQuery`: the newest eligible messages holding every token, newest first.
pub fn message_hits(
    connection: &Connection,
    search: &MessageSearch,
    project_id: Option<&str>,
    excluded_thread_ids: &[String],
) -> Option<Vec<SearchRow>> {
    let substrings: Vec<Value> = search
        .substrings
        .iter()
        .map(|substring| {
            json!({ "token": substring.token, "accentInsensitive": substring.accent_insensitive })
        })
        .collect();
    let params = [
        project_id.map_or(Sql::Null, |id| Sql::Text(id.to_owned())),
        Sql::Text(json!(excluded_thread_ids).to_string()),
        search
            .r#match
            .as_ref()
            .map_or(Sql::Null, |text| Sql::Text(text.clone())),
        Sql::Text(Value::Array(substrings).to_string()),
        Sql::Text(json!(search.short_spellings).to_string()),
    ];
    // The scan form never names ?3; SQLite still counts it, so all five bind.
    let sql = message_hits_sql(search.r#match.is_some());
    collect(connection, &sql, &params, |row| {
        let Sql::Integer(message_rowid) = row.get::<_, Sql>(0)? else {
            return Ok(None);
        };
        let (Some(message_id), Some(thread_id), Some(project_id), Some(source), Some(text)) = (
            text_column(row, 1)?,
            text_column(row, 2)?,
            text_column(row, 3)?,
            text_column(row, 4)?,
            text_column(row, 5)?,
        ) else {
            return Ok(None);
        };
        if source != "user" && source != "assistant" {
            return Ok(None);
        }
        let Some(message_created_at) = nullable_text_column(row, 6)? else {
            return Ok(None);
        };
        Ok(Some(SearchRow {
            message_rowid,
            message_id,
            thread_id,
            project_id,
            source,
            text,
            message_created_at,
        }))
    })
}

/// A `ThreadOpensRow`: the raw `$.opens` JSON text and when the user last wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadOpensRow {
    pub thread_id: String,
    pub opens: Option<String>,
    pub latest_user_message_at: Option<String>,
}

/// `threadOpens`: open stats for the given threads, in SQLite's row order.
pub fn thread_opens(connection: &Connection, thread_ids: &[String]) -> Option<Vec<ThreadOpensRow>> {
    let sql = format!(
        "
      SELECT
        threads.thread_id AS \"threadId\",
        json_extract(threads.payload_json, '$.opens') AS opens,
        {LATEST_USER_MESSAGE_AT} AS \"latestUserMessageAt\"
      FROM orchestration_v2_projection_threads AS threads
      WHERE threads.thread_id IN (SELECT value FROM json_each(?1))
    "
    );
    collect(
        connection,
        &sql,
        &[Sql::Text(json!(thread_ids).to_string())],
        |row| {
            let Some(thread_id) = text_column(row, 0)? else {
                return Ok(None);
            };
            let (Some(opens), Some(latest_user_message_at)) =
                (nullable_text_column(row, 1)?, nullable_text_column(row, 2)?)
            else {
                return Ok(None);
            };
            Ok(Some(ThreadOpensRow {
                thread_id,
                opens,
                latest_user_message_at,
            }))
        },
    )
}

/// A `TitleCandidateRow`: the thread's payload JSON text, its project's title and when the user
/// last wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TitleCandidateRow {
    pub thread: String,
    pub project_title: String,
    pub latest_user_message_at: Option<String>,
}

/// `titleCandidates`: every listed thread, in `project_id` when given, in SQLite's row order.
pub fn title_candidates(
    connection: &Connection,
    project_id: Option<&str>,
) -> Option<Vec<TitleCandidateRow>> {
    let sql = format!(
        "
      SELECT
        threads.payload_json AS thread,
        projects.title AS \"projectTitle\",
        {LATEST_USER_MESSAGE_AT} AS \"latestUserMessageAt\"
      FROM orchestration_v2_projection_threads AS threads
      INNER JOIN projection_projects AS projects
        ON projects.project_id = threads.project_id
      WHERE threads.deleted_at IS NULL
        AND threads.archived_at IS NULL
        AND projects.deleted_at IS NULL
        AND json_extract(threads.payload_json, '$.lineage.relationshipToParent')
          IS NOT 'subagent'
        AND json_extract(threads.payload_json, '$.lineage.sideChat') IS NOT 1
        AND (?1 IS NULL OR threads.project_id = ?1)
    "
    );
    collect(
        connection,
        &sql,
        &[project_id.map_or(Sql::Null, |id| Sql::Text(id.to_owned()))],
        |row| {
            let (Some(thread), Some(project_title)) = (text_column(row, 0)?, text_column(row, 1)?)
            else {
                return Ok(None);
            };
            let Some(latest_user_message_at) = nullable_text_column(row, 2)? else {
                return Ok(None);
            };
            Ok(Some(TitleCandidateRow {
                thread,
                project_title,
                latest_user_message_at,
            }))
        },
    )
}

fn project_ids_param(project_ids: Option<&[String]>) -> Sql {
    project_ids.map_or(Sql::Null, |ids| Sql::Text(json!(ids).to_string()))
}

/// An `OlderSettledTitleRow` as SQLite returns it: the JSON columns are still text, for the
/// caller to decode with the schemas' rules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OlderSettledTitleRow {
    pub id: String,
    pub title: String,
    pub branch: Option<String>,
    pub pull_requests: Option<String>,
    pub linked_pull_request: Option<String>,
    pub branch_pull_request: Option<String>,
    pub opens: Option<String>,
    pub created_at: String,
    pub project_title: String,
    pub latest_user_message_at: Option<String>,
}

/// `olderSettledTitleCandidates`: the settled threads before `before` that title search ranks,
/// in SQLite's row order.
pub fn older_settled_title_candidates(
    connection: &Connection,
    before: &str,
    project_ids: Option<&[String]>,
) -> Option<Vec<OlderSettledTitleRow>> {
    let sql = format!(
        "
      SELECT
        threads.thread_id AS id,
        json_extract(threads.payload_json, '$.title') AS title,
        json_extract(threads.payload_json, '$.branch') AS branch,
        json_extract(threads.payload_json, '$.pullRequests') AS \"pullRequests\",
        json_extract(threads.payload_json, '$.linkedPullRequest') AS \"linkedPullRequest\",
        json_extract(threads.payload_json, '$.branchPullRequest') AS \"branchPullRequest\",
        json_extract(threads.payload_json, '$.opens') AS opens,
        json_extract(threads.payload_json, '$.createdAt') AS \"createdAt\",
        projects.title AS \"projectTitle\",
        {LATEST_USER_MESSAGE_AT} AS \"latestUserMessageAt\"
      FROM orchestration_v2_projection_threads AS threads
      INNER JOIN projection_projects AS projects
        ON projects.project_id = threads.project_id
      WHERE threads.deleted_at IS NULL
        AND threads.archived_at IS NULL
        AND projects.deleted_at IS NULL
        AND json_extract(threads.payload_json, '$.lineage.relationshipToParent')
          IS NOT 'subagent'
        AND json_extract(threads.payload_json, '$.lineage.sideChat') IS NOT 1
        AND json_extract(threads.payload_json, '$.settledOverride') = 'settled'
        AND json_extract(threads.payload_json, '$.settledAt') < ?1
        AND (?2 IS NULL
          OR threads.project_id IN (SELECT value FROM json_each(?2)))
    "
    );
    collect(
        connection,
        &sql,
        &[Sql::Text(before.to_owned()), project_ids_param(project_ids)],
        |row| {
            let (Some(id), Some(title), Some(created_at), Some(project_title)) = (
                text_column(row, 0)?,
                text_column(row, 1)?,
                text_column(row, 7)?,
                text_column(row, 8)?,
            ) else {
                return Ok(None);
            };
            let (
                Some(branch),
                Some(pull_requests),
                Some(linked_pull_request),
                Some(branch_pull_request),
                Some(opens),
                Some(latest_user_message_at),
            ) = (
                nullable_text_column(row, 2)?,
                nullable_text_column(row, 3)?,
                nullable_text_column(row, 4)?,
                nullable_text_column(row, 5)?,
                nullable_text_column(row, 6)?,
                nullable_text_column(row, 9)?,
            )
            else {
                return Ok(None);
            };
            Ok(Some(OlderSettledTitleRow {
                id,
                title,
                branch,
                pull_requests,
                linked_pull_request,
                branch_pull_request,
                opens,
                created_at,
                project_title,
                latest_user_message_at,
            }))
        },
    )
}

/// `olderSettledIds`: which of `thread_ids` were settled before `before`, in SQLite's row order.
pub fn older_settled_ids(
    connection: &Connection,
    before: &str,
    thread_ids: &[String],
    project_ids: Option<&[String]>,
) -> Option<Vec<String>> {
    let sql = "
      SELECT threads.thread_id AS id
      FROM orchestration_v2_projection_threads AS threads
      WHERE threads.thread_id IN (SELECT value FROM json_each(?1))
        AND threads.deleted_at IS NULL
        AND threads.archived_at IS NULL
        AND json_extract(threads.payload_json, '$.lineage.relationshipToParent')
          IS NOT 'subagent'
        AND json_extract(threads.payload_json, '$.lineage.sideChat') IS NOT 1
        AND json_extract(threads.payload_json, '$.settledOverride') = 'settled'
        AND json_extract(threads.payload_json, '$.settledAt') < ?2
        AND (?3 IS NULL
          OR threads.project_id IN (SELECT value FROM json_each(?3)))
    ";
    collect(
        connection,
        sql,
        &[
            Sql::Text(json!(thread_ids).to_string()),
            Sql::Text(before.to_owned()),
            project_ids_param(project_ids),
        ],
        |row| text_column(row, 0),
    )
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn thread_search_short_spellings_cover_case_and_accents() {
        assert_eq!(
            short_token_spellings("é"),
            vec![
                "é".to_owned(),
                "É".to_owned(),
                "e".to_owned(),
                "E".to_owned()
            ]
        );
        assert_eq!(
            short_token_spellings("ж"),
            vec!["ж".to_owned(), "Ж".to_owned()]
        );
    }

    #[test]
    fn thread_search_glob_folds_latin_letters() {
        let glob = accent_insensitive_glob("a*1");
        assert!(glob.starts_with("*[aAÀÁÂÃÄÅàáâãäå"));
        assert!(glob.ends_with("][*]1*"));
    }

    #[test]
    fn thread_search_request_uses_index_for_long_tokens() {
        let search = build_message_search("rust ab", true).expect("searchable");
        assert_eq!(search.r#match.as_deref(), Some("\"rust\""));
        assert_eq!(search.substrings.len(), 1);
        assert_eq!(search.substrings[0].token, "ab");
        let scan = build_message_search("rust ab", false).expect("searchable");
        assert_eq!(scan.r#match, None);
        assert_eq!(scan.substrings.len(), 2);
        assert_eq!(build_message_search("ab", true), None);
    }
}
