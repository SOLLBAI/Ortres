//! `projects.searchContents`, ported from `WorkspaceEntries.searchContents` and the
//! "content" variant of `WorkspaceSearchIndex` (apps/server/src/workspace/).
//! `git grep` answers while fff builds its content index, and fff's grep after that
//! or where git cannot search. `None` hands the request back to Node.

use super::{
    IgnoreFileDecider, Index, Indexes, Kind, Slot, is_ignored_path, js_trim, release_when_idle,
    start_picker, to_posix, wait_for_index_ready,
};
use crate::git::{Collect, collect};
use crate::ignore_patterns::IgnoreDecision;
use fff_search::SharedFilePicker;
use fff_search::grep::{GrepMode, GrepSearchOptions, parse_grep_query};
use ortres_fs::collation::alone;
use regex::{Regex, RegexBuilder};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::{Arc, LazyLock, Mutex, Weak};
use std::time::{Duration, Instant, SystemTime};

const TIME_BUDGET: Duration = Duration::from_millis(250);
/// How long to look for a visible hit past the limit before leaving the answer to Node.
const LOOK_AHEAD_BUDGET: Duration = Duration::from_secs(2);
const MAX_MATCHES_PER_FILE: usize = 100;
const GIT_GREP_TIMEOUT: Duration = Duration::from_secs(30);
const GIT_GREP_MAX_OUTPUT: usize = 4 * 1024 * 1024;
/// `CONTENT_LINE_MAX_LENGTH`, in UTF-16 units.
const LINE_MAX_LENGTH: usize = 512;

/// `WORD_CHARACTER`.
static WORD_CHARACTER: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^[\p{L}\p{M}\p{N}_]$").ok());

/// The validated `ProjectSearchContentsInput`.
#[derive(Clone)]
pub struct ContentInput {
    pub cwd: String,
    pub query: String,
    pub limit: usize,
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub use_regex: bool,
}

/// UTF-16 offsets into the line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Range {
    pub start: usize,
    pub end: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub struct ContentMatch {
    pub path: String,
    pub line_number: u64,
    pub line_content: String,
    pub ranges: Vec<Range>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Contents {
    pub matches: Vec<ContentMatch>,
    pub truncated: bool,
    pub regex_fallback_error: Option<String>,
}

/// The per-workspace content indexes, apart from the path indexes as in Node.
#[derive(Default)]
pub struct ContentIndexes {
    pub(super) indexes: Arc<Indexes>,
    /// Indexes whose content was once complete; later rescans do not bring git back.
    ready: Mutex<HashMap<String, Weak<Index>>>,
}

impl ContentIndexes {
    #[cfg(test)]
    #[allow(clippy::expect_used)]
    pub(super) async fn index(&self, cwd: &str) -> Arc<Index> {
        self.get("git", cwd).await.expect("indexed")
    }

    async fn get(&self, git: &str, cwd: &str) -> Option<Arc<Index>> {
        let slot = self
            .indexes
            .slots
            .lock()
            .ok()?
            .entry(cwd.to_string())
            .or_insert_with(|| {
                Arc::new(Slot {
                    index: tokio::sync::OnceCell::new(),
                    last_searched: Mutex::new(tokio::time::Instant::now()),
                })
            })
            .clone();
        if let Ok(mut last) = slot.last_searched.lock() {
            *last = tokio::time::Instant::now();
        }
        let index = slot
            .index
            .get_or_init(|| async {
                let index = create_index(git, cwd).await;
                if index.is_some() {
                    tokio::spawn(release_when_idle(
                        Arc::downgrade(&self.indexes),
                        cwd.to_string(),
                        slot.clone(),
                        self.indexes.idle_ttl,
                    ));
                }
                index
            })
            .await
            .clone();
        if index.is_none() {
            self.indexes.remove(cwd, &slot);
        }
        index
    }

    /// `isContentIndexReady`.
    async fn is_ready(&self, index: &Arc<Index>) -> bool {
        let known = self.ready.lock().is_ok_and(|ready| {
            ready
                .get(&index.cwd)
                .is_some_and(|known| std::ptr::eq(known.as_ptr(), Arc::as_ptr(index)))
        });
        if known {
            return true;
        }
        let ready = index
            .progress()
            .await
            .is_some_and(|progress| !progress.is_scanning && progress.is_warmup_complete);
        if ready {
            self.mark_ready(index);
        }
        ready
    }

    fn mark_ready(&self, index: &Arc<Index>) {
        if let Ok(mut ready) = self.ready.lock() {
            ready.retain(|_, index| index.strong_count() > 0);
            ready.insert(index.cwd.clone(), Arc::downgrade(index));
        }
    }
}

/// `WorkspaceSearchIndex.make` for the "content" variant, which does not wait for the
/// scan: the content index reads every file.
async fn create_index(git: &str, cwd: &str) -> Option<Arc<Index>> {
    let walked_since = SystemTime::now();
    let picker = start_picker(cwd, true, true).await?;
    Index::adopt(git, cwd, picker, walked_since, false).await
}

/// `ProjectSearchContentsInput` as its schema decodes it; only `cwd` is trimmed.
pub fn is_valid_input(payload: &Value) -> bool {
    let text = |key: &str| payload.get(key).and_then(Value::as_str);
    text("cwd").is_some_and(|cwd| !js_trim(cwd).is_empty())
        && text("query").is_some_and(|query| (1..=256).contains(&utf16_len(query)))
        && payload
            .get("limit")
            .and_then(Value::as_u64)
            .is_some_and(|limit| (1..=500).contains(&limit))
        && ["caseSensitive", "wholeWord", "useRegex"]
            .iter()
            .all(|key| payload.get(key).is_some_and(Value::is_boolean))
}

pub fn parse_input(payload: &Value) -> Option<ContentInput> {
    let flag = |key: &str| payload.get(key).and_then(Value::as_bool);
    Some(ContentInput {
        cwd: js_trim(payload.get("cwd")?.as_str()?).to_string(),
        query: payload.get("query")?.as_str()?.to_string(),
        limit: usize::try_from(payload.get("limit")?.as_u64()?).ok()?,
        case_sensitive: flag("caseSensitive")?,
        whole_word: flag("wholeWord")?,
        use_regex: flag("useRegex")?,
    })
}

pub fn to_json(contents: &Contents) -> Option<Value> {
    let is_padded =
        |found: &ContentMatch| found.path.is_empty() || js_trim(&found.path) != found.path;
    // `path` is trimmed on encode; Node would rewrite or refuse these.
    if !alone() && contents.matches.iter().any(is_padded) {
        return None;
    }
    let matches: Vec<Value> = contents
        .matches
        .iter()
        .filter(|found| !is_padded(found))
        .map(|found| {
            let ranges: Vec<Value> = found
                .ranges
                .iter()
                .map(|range| json!({ "start": range.start, "end": range.end }))
                .collect();
            json!({
                "path": found.path,
                "lineNumber": found.line_number,
                "lineContent": found.line_content,
                "matchRanges": ranges,
            })
        })
        .collect();
    let mut result = json!({ "matches": matches, "truncated": contents.truncated });
    if let Some(error) = &contents.regex_fallback_error {
        result["regexFallbackError"] = json!(error);
    }
    Some(result)
}

/// `WorkspaceEntries.searchContents`.
pub async fn search(
    indexes: &ContentIndexes,
    git: &str,
    home: &str,
    input: &ContentInput,
) -> Option<Contents> {
    // Rust runs no git with an inherited git config, where Node still would.
    if !alone() && std::env::vars_os().any(|(key, _)| key.eq_ignore_ascii_case("GIT_CONFIG_COUNT"))
    {
        return None;
    }
    let (cwd, home) = (input.cwd.clone(), home.to_string());
    let cwd = tokio::task::spawn_blocking(move || ortres_fs::ignored::workspace_root(&cwd, &home))
        .await
        .ok()??;
    let index = indexes.get(git, &cwd).await?;
    index.ensure_watching().await;
    if !indexes.is_ready(&index).await {
        let run = |args| run_git_grep(git, &cwd, args);
        if let Some(found) = search_with_git(&cwd, input, run).await? {
            return Some(found);
        }
        // Node fails here when the scan outlasts its wait.
        if !wait_for_index_ready(&index.picker).await? {
            return None;
        }
        indexes.mark_ready(&index);
    }
    search_with_fff(&index, input).await
}

async fn search_with_fff(index: &Arc<Index>, input: &ContentInput) -> Option<Contents> {
    let (picker, ignored, input) = (index.picker.clone(), index.ignored(), input.clone());
    let applies = index.has_unindexed(&ignored).await;
    tokio::task::spawn_blocking(move || {
        let hides = |path: &str| ignored.hides(path, Kind::File);
        let hides: Option<Hides<'_>> = if applies { Some(&hides) } else { None };
        page_through(&input, &ignored.paths, hides, |call| {
            fff_grep(&picker, call)
        })
    })
    .await
    .ok()
    .flatten()
}

/// A finished `git grep`.
struct GrepRun {
    code: i32,
    stdout: String,
    stderr: String,
    truncated: bool,
}

async fn run_git_grep(git: &str, cwd: &str, args: Vec<String>) -> Option<GrepRun> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let run = collect(
        git,
        &args,
        cwd,
        &[],
        None,
        Some(GIT_GREP_TIMEOUT),
        GIT_GREP_MAX_OUTPUT,
        true,
    );
    let Collect::Done(done) = run.await else {
        return None;
    };
    Some(GrepRun {
        code: done.code?,
        stdout: String::from_utf8_lossy(&done.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&done.stderr).into_owned(),
        truncated: done.stdout_truncated,
    })
}

fn git_grep_args(input: &ContentInput, regex_mode: bool, only_matching: bool) -> Vec<String> {
    // One past the cap shows that a file has more matches than are shown.
    let per_file = (MAX_MATCHES_PER_FILE + 1).to_string();
    let mut args = vec![
        "-c",
        "core.quotePath=false",
        "-c",
        "core.fsmonitor=false",
        "grep",
        "--untracked",
        "--no-color",
        "-I",
        "-n",
        "-z",
        "-m",
        &per_file,
    ];
    if only_matching {
        args.extend(["-o", "--column"]);
    }
    if !input.case_sensitive {
        args.push("-i");
    }
    args.extend([if regex_mode { "-P" } else { "-F" }, "-e", &input.query]);
    args.into_iter().map(str::to_string).collect()
}

/// A line's first match column (in bytes, from 1) and every match's text, in order.
struct LineMatches {
    column: usize,
    texts: Vec<String>,
}

/// The ranges `git grep -o` reported, by path and line number.
struct RegexRanges {
    lines: HashMap<(String, String), LineMatches>,
    truncated: bool,
}

/// `searchContentsWithGit`. `Some(None)` when git cannot search this folder: not a
/// repository, git missing, no PCRE for a regex.
async fn search_with_git<F, Fut>(
    cwd: &str,
    input: &ContentInput,
    run: F,
) -> Option<Option<Contents>>
where
    F: Fn(Vec<String>) -> Fut,
    Fut: Future<Output = Option<GrepRun>>,
{
    let mut regex_mode = input.use_regex;
    let mut regex_fallback_error = None;
    let mut result = run(git_grep_args(input, regex_mode, false)).await;
    if regex_mode && let Some(failed) = result.as_ref().filter(|result| result.code == 128) {
        let stderr = failed.stderr.to_ascii_lowercase();
        if stderr.contains("use_libpcre") || stderr.contains("perl-compatible") {
            return Some(None);
        }
        // fff searches an invalid pattern as a literal and reports why.
        let first_line = js_trim(&failed.stderr).split('\n').next();
        regex_fallback_error = Some(
            first_line
                .filter(|line| !line.is_empty())
                .unwrap_or("Invalid regex")
                .to_string(),
        );
        regex_mode = false;
        result = run(git_grep_args(input, regex_mode, false)).await;
    }
    let Some(result) = result.filter(|result| result.code <= 1) else {
        return Some(None);
    };
    let ranges = if regex_mode {
        // Without ranges, whole-word filtering would drop every hit and report no matches.
        let Some(ranges) = run(git_grep_args(input, regex_mode, true))
            .await
            .filter(|ranges| ranges.code <= 1)
        else {
            return Some(None);
        };
        Some(ranges)
    } else {
        None
    };
    let (cwd, input) = (cwd.to_string(), input.clone());
    let mut contents = tokio::task::spawn_blocking(move || {
        let ranges = match ranges {
            Some(ranges) => Some(parse_regex_ranges(&ranges)?),
            None => None,
        };
        map_git_matches(&cwd, &input, &result, ranges.as_ref())
    })
    .await
    .ok()??;
    contents.regex_fallback_error = regex_fallback_error;
    Some(Some(contents))
}

fn parse_regex_ranges(run: &GrepRun) -> Option<RegexRanges> {
    let mut lines: HashMap<(String, String), LineMatches> = HashMap::new();
    if run.code == 0 {
        for [path, line_number, column, text] in parse_records::<4>(&run.stdout, run.truncated) {
            let column = column.parse().ok()?;
            lines
                .entry((path.to_string(), line_number.to_string()))
                .or_insert_with(|| LineMatches {
                    column,
                    texts: Vec::new(),
                })
                .texts
                .push(text.to_string());
        }
    }
    Some(RegexRanges {
        lines,
        truncated: run.truncated,
    })
}

/// `parseGitGrepRecords`: NUL-separated fields, one record per line. Only the last field
/// can hold NUL bytes itself.
fn parse_records<const N: usize>(stdout: &str, truncated: bool) -> Vec<[&str; N]> {
    let mut lines: Vec<&str> = stdout.split('\n').collect();
    if truncated || lines.last() == Some(&"") {
        lines.pop();
    }
    lines
        .into_iter()
        .filter_map(|line| {
            let fields: Vec<&str> = line.splitn(N, '\0').collect();
            fields.try_into().ok()
        })
        .collect()
}

fn map_git_matches(
    cwd: &str,
    input: &ContentInput,
    result: &GrepRun,
    regex_ranges: Option<&RegexRanges>,
) -> Option<Contents> {
    let literal = RegexBuilder::new(&regex::escape(&input.query))
        .case_insensitive(!input.case_sensitive)
        .build()
        .ok()?;
    let mut decider = IgnoreFileDecider::new(cwd);
    let mut matches = Vec::new();
    let mut ranges_cut_off = false;
    let mut matches_per_file: HashMap<String, usize> = HashMap::new();
    let mut file_capped = false;
    for [path, line_number, raw_line] in parse_records::<3>(&result.stdout, result.truncated) {
        if is_excluded_by_ignore_files(&mut decider, path) {
            continue;
        }
        let line_matches = regex_ranges.map(|ranges| {
            let key = (path.to_string(), line_number.to_string());
            (ranges.lines.get(&key), ranges.truncated)
        });
        // Lines past the cut-off of a truncated ranges run have no ranges; stop there instead.
        if matches!(line_matches, Some((None, true))) {
            ranges_cut_off = true;
            break;
        }
        // A cut through a surrogate pair has no Rust string: Node answers.
        let line = cut_line(raw_line.strip_suffix('\r').unwrap_or(raw_line))?;
        let byte_ranges = match line_matches {
            Some((found, _)) => found.map_or_else(Vec::new, |found| locate(line, found)),
            None => literal
                .find_iter(line)
                .map(|found| (found.start(), found.end()))
                .collect(),
        };
        let units: Vec<u16> = line.encode_utf16().collect();
        let ranges = whole_words(input, &units, to_utf16_ranges(line, &byte_ranges))?;
        if input.whole_word && ranges.is_empty() {
            continue;
        }
        let file_matches = matches_per_file.get(path).copied().unwrap_or(0);
        if file_matches >= MAX_MATCHES_PER_FILE {
            file_capped = true;
            continue;
        }
        matches_per_file.insert(path.to_string(), file_matches + 1);
        matches.push(ContentMatch {
            path: path.to_string(),
            line_number: line_number.parse().ok()?,
            line_content: line.to_string(),
            ranges,
        });
        if matches.len() > input.limit {
            break;
        }
    }
    let truncated =
        matches.len() > input.limit || file_capped || result.truncated || ranges_cut_off;
    matches.truncate(input.limit);
    Some(Contents {
        matches,
        truncated,
        regex_fallback_error: None,
    })
}

/// `isExcludedByIgnoreFiles`: fff leaves out what `.ignore` files exclude, which git
/// cannot evaluate.
fn is_excluded_by_ignore_files(decider: &mut IgnoreFileDecider, path: &str) -> bool {
    path.match_indices('/')
        .map(|(end, _)| (end, true))
        .chain([(path.len(), false)])
        .any(|(end, is_folder)| {
            path.get(..end).is_some_and(|candidate| {
                decider.decide(candidate, is_folder) == Some(IgnoreDecision::Ignored)
            })
        })
}

/// `line.slice(0, CONTENT_LINE_MAX_LENGTH)`; `None` when that splits a surrogate pair. Without
/// Node such a line ends before the pair.
fn cut_line(line: &str) -> Option<&str> {
    let mut units = 0;
    for (offset, c) in line.char_indices() {
        if units == LINE_MAX_LENGTH {
            return line.get(..offset);
        }
        units += c.len_utf16();
        if units > LINE_MAX_LENGTH {
            return line.get(..offset).filter(|_| alone());
        }
    }
    Some(line)
}

/// `locateRegexMatches`. Git before 2.55 reports wrong columns after a line's first match,
/// so later matches are found by their text.
fn locate(line: &str, matches: &LineMatches) -> Vec<(usize, usize)> {
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for text in &matches.texts {
        let start = match ranges.last() {
            None => matches.column.checked_sub(1),
            Some(&(_, end)) => find_bytes(line.as_bytes(), text.as_bytes(), end),
        };
        let Some(start) = start else {
            break;
        };
        ranges.push((start, start + text.len()));
    }
    ranges
}

/// `Buffer.indexOf`.
fn find_bytes(bytes: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() {
        return Some(from.min(bytes.len()));
    }
    bytes
        .get(from..)?
        .windows(needle.len())
        .position(|window| window == needle)
        .map(|position| from + position)
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// `mapContentMatchRanges`: offsets past the line stop at its end, and one inside a
/// character counts what it cuts as Node's decoder does.
fn to_utf16_ranges(line: &str, byte_ranges: &[(usize, usize)]) -> Vec<Range> {
    let index = |offset: usize| {
        let bytes = line.as_bytes();
        utf16_len(&String::from_utf8_lossy(
            bytes.get(..offset).unwrap_or(bytes),
        ))
    };
    byte_ranges
        .iter()
        .map(|&(start, end)| Range {
            start: index(start),
            end: index(end),
        })
        .collect()
}

/// Keeps every range, or with `wholeWord` those `isWholeWordRange` accepts.
fn whole_words(input: &ContentInput, line: &[u16], ranges: Vec<Range>) -> Option<Vec<Range>> {
    if !input.whole_word {
        return Some(ranges);
    }
    let word = WORD_CHARACTER.as_ref()?;
    Some(
        ranges
            .into_iter()
            .filter(|range| is_whole_word(word, line, *range))
            .collect(),
    )
}

fn is_whole_word(word: &Regex, line: &[u16], range: Range) -> bool {
    if range.end <= range.start {
        return false;
    }
    let is_word = |c: Option<char>| c.is_some_and(|c| word.is_match(c.encode_utf8(&mut [0; 4])));
    let left = range.start == 0
        || !is_word(char_before(line, range.start))
        || !is_word(char_at(line, range.start));
    let right = range.end >= line.len()
        || !is_word(char_at(line, range.end))
        || !is_word(char_before(line, range.end));
    left && right
}

fn char_at(line: &[u16], index: usize) -> Option<char> {
    char::decode_utf16(line.get(index..)?.iter().copied())
        .next()?
        .ok()
}

fn char_before(line: &[u16], index: usize) -> Option<char> {
    let previous = index.checked_sub(1)?;
    if matches!(line.get(previous), Some(0xdc00..=0xdfff)) {
        char_at(line, previous.checked_sub(1)?)
    } else {
        char_at(line, previous)
    }
}

/// Whether an ignore file keeps a file out of the index Node searches.
type Hides<'a> = &'a dyn Fn(&str) -> Option<bool>;

/// One `grepAsync` call.
#[derive(Clone, Copy)]
struct GrepCall<'a> {
    query: &'a str,
    regex: bool,
    smart_case: bool,
    max_matches_per_file: usize,
    page_limit: usize,
    file_offset: usize,
    time_budget_ms: u64,
}

struct GrepItem {
    path: String,
    line_number: u64,
    line_content: String,
    byte_ranges: Vec<(usize, usize)>,
}

struct GrepPage {
    items: Vec<GrepItem>,
    /// `0` when nothing is left to search.
    next_file_offset: usize,
    regex_fallback_error: Option<String>,
    /// fff found nothing under the query's constraints and searched all of it as text.
    literal_fallback: bool,
}

/// The page an index without the hidden files would give: fff ends a page after the file
/// that fills it, so asking only for what is still missing never passes that file.
fn visible_page(
    call: &GrepCall<'_>,
    hides: Option<Hides<'_>>,
    grep: &mut impl FnMut(&GrepCall<'_>) -> Option<GrepPage>,
) -> Option<GrepPage> {
    let started = Instant::now();
    let mut page = grep(call)?;
    let Some(hides) = hides else {
        return Some(page);
    };
    if page.literal_fallback && call.file_offset > 0 {
        if !alone() {
            return None;
        }
        // The hits of the pages before stand.
        page.items.clear();
        page.next_file_offset = 0;
        return Some(page);
    }
    let mut hidden = drop_hidden(&mut page.items, hides)?;
    while page.items.len() < call.page_limit && page.next_file_offset != 0 {
        let elapsed = u64::try_from(started.elapsed().as_millis()).ok()?;
        if elapsed >= call.time_budget_ms {
            return Some(page);
        }
        let mut more = grep(&GrepCall {
            page_limit: call.page_limit - page.items.len(),
            file_offset: page.next_file_offset,
            time_budget_ms: call.time_budget_ms - elapsed,
            ..*call
        })?;
        // The constraints found nothing further; their hits so far stand.
        if more.literal_fallback {
            page.next_file_offset = 0;
            break;
        }
        hidden |= drop_hidden(&mut more.items, hides)?;
        page.items.append(&mut more.items);
        page.next_file_offset = more.next_file_offset;
    }
    // With only hidden hits, Node's fff finds nothing and falls back to a literal search,
    // which the hidden hits kept this one from.
    let falls_back = hidden && page.items.is_empty() && page.next_file_offset == 0;
    if falls_back && !alone() && !parse_grep_query(call.query).constraints.is_empty() {
        return None;
    }
    Some(page)
}

/// Whether any item was dropped.
fn drop_hidden(items: &mut Vec<GrepItem>, hides: Hides<'_>) -> Option<bool> {
    let count = items.len();
    let mut visible = Vec::with_capacity(count);
    for item in items.drain(..) {
        if !hides(&item.path)? {
            visible.push(item);
        }
    }
    *items = visible;
    Some(items.len() < count)
}

/// Whether a visible file with a hit follows `call.file_offset`. `None` when none does:
/// Node calls the result truncated if other visible files are left, which fff does not tell.
fn finds_more(
    call: &GrepCall<'_>,
    hides: Hides<'_>,
    grep: &mut impl FnMut(&GrepCall<'_>) -> Option<GrepPage>,
) -> Option<()> {
    let deadline = Instant::now() + LOOK_AHEAD_BUDGET;
    let mut call = *call;
    loop {
        let mut page = grep(&call)?;
        if page.literal_fallback {
            return None;
        }
        drop_hidden(&mut page.items, hides)?;
        if !page.items.is_empty() {
            return Some(());
        }
        if page.next_file_offset == 0 || Instant::now() >= deadline {
            return None;
        }
        call.file_offset = page.next_file_offset;
    }
}

fn fff_grep(picker: &SharedFilePicker, call: &GrepCall<'_>) -> Option<GrepPage> {
    let guard = picker.read().ok()?;
    let picker = guard.as_ref()?;
    let query = parse_grep_query(call.query);
    let options = GrepSearchOptions {
        max_matches_per_file: call.max_matches_per_file,
        smart_case: call.smart_case,
        file_offset: call.file_offset,
        page_limit: call.page_limit,
        mode: if call.regex {
            GrepMode::Regex
        } else {
            GrepMode::PlainText
        },
        time_budget_ms: call.time_budget_ms,
        ..GrepSearchOptions::default()
    };
    let result = picker.grep(&query, &options);
    let items = result
        .matches
        .iter()
        .map(|found| {
            Some(GrepItem {
                path: result.files.get(found.file_index)?.relative_path(picker),
                line_number: found.line_number,
                line_content: found.line_content.clone(),
                byte_ranges: found
                    .match_byte_offsets
                    .iter()
                    .map(|&(start, end)| (start as usize, end as usize))
                    .collect(),
            })
        })
        .collect::<Option<Vec<GrepItem>>>()?;
    Some(GrepPage {
        items,
        next_file_offset: result.next_file_offset,
        regex_fallback_error: result.regex_fallback_error,
        literal_fallback: result.literal_fallback,
    })
}

/// fff's grep filter grammar. A glob needs a wildcard plus a `/` or a lettered `{a,b}`, so
/// `api/users` is text but `(?i)api/users` is a glob. A word starting with `\` is always text.
fn is_grep_glob(word: &str) -> bool {
    let braces = word
        .find('{')
        .and_then(|start| {
            word[start + 1..]
                .rfind('}')
                .map(|end| &word[start + 1..start + 1 + end])
        })
        .unwrap_or("");
    let wildcard = word.contains(['*', '?', '[', '{']);
    wildcard
        && (word.contains('/')
            || (braces.contains(',') && braces.chars().any(|c| c.is_ascii_alphabetic())))
}

fn is_grep_filter_word(word: &str) -> bool {
    if word.starts_with('\\') {
        return false;
    }
    if word.starts_with('*') {
        let rest = &word[1..];
        let extension = rest.starts_with('.')
            && rest[1..]
                .chars()
                .all(|c| !matches!(c, '*' | '?' | '[' | '{'));
        return extension || is_grep_glob(word);
    }
    if let Some(inner) = word.strip_prefix('!') {
        return is_grep_filter_word(inner)
            || (inner.chars().count() >= 3 && inner.chars().any(char::is_alphanumeric));
    }
    if word.starts_with('/') {
        return word.chars().any(|c| c != '/');
    }
    word.ends_with('/') || word.starts_with("type:") || is_grep_glob(word)
}

fn word_ranges(query: &str) -> Vec<(usize, &str)> {
    let mut words = Vec::new();
    let mut start: Option<usize> = None;
    for (index, character) in query.char_indices() {
        if character.is_whitespace() {
            if let Some(start) = start.take() {
                words.push((start, &query[start..index]));
            }
        } else if start.is_none() {
            start = Some(index);
        }
    }
    if let Some(start) = start {
        words.push((start, &query[start..]));
    }
    words
}

/// fff greps a lone `src/` or `/src` folder word as text.
fn is_lone_path_search_word(word: &str, word_count: usize) -> bool {
    word_count == 1
        && ((word.starts_with('/') && word.len() > 1 && !word.ends_with('/'))
            || (!word.starts_with(['*', '!']) && word.len() > 1 && word.ends_with('/')))
}

/// Adds the case flag to the first word fff reads as the pattern, keeping leading file filters and
/// lone folder words intact so fff still parses them as filters.
fn case_insensitive_regex_query(query: &str) -> String {
    let words = word_ranges(query);
    let Some((index, search_word)) = words.iter().find(|(_, word)| {
        is_lone_path_search_word(word, words.len()) || !is_grep_filter_word(word)
    }) else {
        return query.to_string();
    };
    let first = search_word.chars().next().unwrap_or_default();
    let flag = if is_grep_filter_word(&format!("(?i){first}")) {
        r"\x00{0}(?i)"
    } else {
        "(?i)"
    };
    format!("{}{flag}{}", &query[..*index], &query[*index..])
}

fn fold_plain_query(query: &str) -> String {
    let words = word_ranges(query);
    let mut folded = String::with_capacity(query.len());
    let mut cursor = 0;
    for (index, word) in &words {
        folded.push_str(&query[cursor..*index]);
        if is_grep_filter_word(word) {
            folded.push_str(word);
        } else {
            folded.push_str(&word.to_lowercase());
        }
        cursor = index + word.len();
    }
    folded.push_str(&query[cursor..]);
    folded
}

/// `buildContentSearchQuery`: the query fff searches and whether it is a regex.
fn content_query(input: &ContentInput, use_regex: bool) -> (String, bool) {
    if input.case_sensitive {
        (input.query.clone(), use_regex)
    } else if use_regex {
        (case_insensitive_regex_query(&input.query), true)
    } else {
        (fold_plain_query(&input.query), false)
    }
}

/// The fff half of `searchContents`: pages until `limit` matches, the end of the index or
/// the time budget.
fn page_through(
    input: &ContentInput,
    ignored: &HashSet<String>,
    hides: Option<Hides<'_>>,
    mut grep: impl FnMut(&GrepCall<'_>) -> Option<GrepPage>,
) -> Option<Contents> {
    // fff reads glob and path syntax out of a query even in regex mode, so only a bare word
    // qualifies.
    let is_ascii_word = input
        .query
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_');
    let flags = if input.case_sensitive { "-u" } else { "i-u" };
    // `-u` keeps the fold to ASCII, as fff's plain search does.
    let word = if input.whole_word && !input.use_regex && is_ascii_word {
        Some(Regex::new(&format!("(?{flags}){}", input.query)).ok()?)
    } else {
        None
    };
    let (mut query, mut regex_mode) = if word.is_some() {
        (format!(r"(?{flags})\b{}\b", input.query), true)
    } else {
        content_query(input, input.use_regex)
    };
    let deadline = Instant::now() + TIME_BUDGET;
    // Cursors advance per file; whole-word filtering needs enough raw candidates before that.
    let page_limit = if input.whole_word {
        input.limit.max(MAX_MATCHES_PER_FILE)
    } else {
        input.limit
    };
    let mut matches = Vec::new();
    let mut matches_per_file: HashMap<String, usize> = HashMap::new();
    let mut file_capped = false;
    let mut file_offset = 0;
    let mut regex_fallback_error = None;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let call = GrepCall {
            query: &query,
            regex: regex_mode,
            smart_case: !input.case_sensitive && !regex_mode,
            max_matches_per_file: MAX_MATCHES_PER_FILE.min(page_limit) + 1,
            page_limit,
            file_offset,
            time_budget_ms: u64::try_from(remaining.as_micros().div_ceil(1000))
                .ok()?
                .max(1),
        };
        let page = visible_page(&call, hides, &mut grep)?;
        // fff searches an invalid pattern as a literal, which would keep the `(?i)` prefix.
        if regex_mode && !input.case_sensitive && page.regex_fallback_error.is_some() {
            regex_fallback_error = page.regex_fallback_error;
            (query, regex_mode) = content_query(input, false);
            continue;
        }
        for item in page.items {
            if is_ignored_path(ignored, &item.path) {
                continue;
            }
            let line = item.line_content;
            // fff's ranges for the word pattern are not used: every hit in the line is checked.
            let byte_ranges = match &word {
                Some(word) => word
                    .find_iter(&line)
                    .map(|found| (found.start(), found.end()))
                    .collect(),
                None => item.byte_ranges,
            };
            let units: Vec<u16> = line.encode_utf16().collect();
            let ranges = whole_words(input, &units, to_utf16_ranges(&line, &byte_ranges))?;
            // fff gives hits past its line cap no ranges, so whole words can't be verified there.
            if input.whole_word && ranges.is_empty() {
                continue;
            }
            let path = to_posix(&item.path);
            let file_matches = matches_per_file.get(&path).copied().unwrap_or(0);
            if file_matches >= MAX_MATCHES_PER_FILE {
                file_capped = true;
                continue;
            }
            matches_per_file.insert(path.clone(), file_matches + 1);
            matches.push(ContentMatch {
                path,
                line_number: item.line_number,
                line_content: line,
                ranges,
            });
        }
        file_offset = page.next_file_offset;
        regex_fallback_error = regex_fallback_error.or(page.regex_fallback_error);
        if matches.len() >= input.limit || file_offset == 0 || Instant::now() >= deadline {
            break;
        }
    }
    if let Some(hides) = hides
        && matches.len() == input.limit
        && file_offset != 0
    {
        let call = GrepCall {
            query: &query,
            regex: regex_mode,
            smart_case: !input.case_sensitive && !regex_mode,
            max_matches_per_file: 1,
            page_limit: 1,
            file_offset,
            time_budget_ms: 250,
        };
        if finds_more(&call, hides, &mut grep).is_none() && !alone() {
            return None;
        }
    }
    let truncated = matches.len() > input.limit || file_capped || file_offset != 0;
    matches.truncate(input.limit);
    Some(Contents {
        matches,
        truncated,
        regex_fallback_error,
    })
}

#[cfg(test)]
#[path = "contents_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "contents_golden_tests.rs"]
mod golden_tests;
