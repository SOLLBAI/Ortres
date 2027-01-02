#![allow(dead_code)]
//! GitHub reference autolinks, ported from
//! `packages/source-control-github/src/shared/referenceAutolinks.ts`. The JS regex uses
//! lookarounds, so the matcher is a hand-written scanner with the same leftmost,
//! first-alternative-wins semantics (the `CANDIDATE` pre-check is subsumed by the scan).

/// `SHORT_SHA_LENGTH`.
pub const SHORT_SHA_LENGTH: usize = 7;

/// `ReferenceAutolink.kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReferenceAutolinkKind {
    Reference,
    Commit,
    Mention,
}

impl ReferenceAutolinkKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ReferenceAutolinkKind::Reference => "reference",
            ReferenceAutolinkKind::Commit => "commit",
            ReferenceAutolinkKind::Mention => "mention",
        }
    }
}

/// `ReferenceAutolink`, fields in contract order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReferenceAutolink {
    /// Where `text` starts in the string that was searched, in UTF-16 code units.
    pub index: usize,
    pub text: String,
    /// What to show for the link, which can be shorter than `text`, as for a commit SHA.
    pub label: String,
    pub url: String,
    pub kind: ReferenceAutolinkKind,
}

fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn is_qualified_char(c: char) -> bool {
    is_word(c) || c == '.' || c == '-'
}

fn is_hex(c: char) -> bool {
    c.is_ascii_hexdigit()
}

struct Scanner<'a> {
    chars: Vec<char>,
    /// UTF-16 offset of each char index, plus a trailing end offset.
    offsets: Vec<usize>,
    text: &'a str,
}

impl<'a> Scanner<'a> {
    fn new(text: &'a str) -> Self {
        let mut chars = Vec::new();
        let mut offsets = vec![0];
        let mut units = 0;
        for c in text.chars() {
            chars.push(c);
            units += c.len_utf16();
            offsets.push(units);
        }
        Scanner {
            chars,
            offsets,
            text,
        }
    }

    fn slice(&self, start: usize, end: usize) -> String {
        self.chars[start..end].iter().collect()
    }

    fn at(&self, index: usize) -> Option<char> {
        self.chars.get(index).copied()
    }

    fn run_end(&self, mut index: usize, accept: impl Fn(char) -> bool) -> usize {
        while index < self.chars.len() && accept(self.chars[index]) {
            index += 1;
        }
        index
    }

    /// The `(?<![\w./\\-])` lookbehind at `start`.
    fn preceded_ok(&self, start: usize) -> bool {
        start == 0 || {
            let prev = self.chars[start - 1];
            !(is_word(prev) || prev == '.' || prev == '/' || prev == '\\' || prev == '-')
        }
    }

    /// The trailing `(?![\w])` lookahead at `end`.
    fn followed_ok(&self, end: usize) -> bool {
        self.at(end).is_none_or(|c| !is_word(c))
    }

    /// Optional qualifier before `#` or `@`: `owner/repo` first, then a single segment.
    /// Returns `(qualifier range, index after the qualifier)`.
    fn qualifier(&self, start: usize) -> Vec<Option<(usize, usize)>> {
        let mut candidates = Vec::new();
        let owner_end = self.run_end(start, is_qualified_char);
        if owner_end > start && self.at(owner_end) == Some('/') {
            let repo_end = self.run_end(owner_end + 1, is_qualified_char);
            if repo_end > owner_end + 1 {
                candidates.push(Some((start, repo_end)));
            }
        }
        let single_end = self.run_end(start, |c| is_word(c) || c == '-');
        if single_end > start {
            candidates.push(Some((start, single_end)));
        }
        candidates.push(None);
        candidates
    }

    fn issue_match(&self, start: usize) -> Option<usize> {
        for qualifier in self.qualifier(start) {
            let hash = match qualifier {
                Some((_, end)) => end,
                None => start,
            };
            if self.at(hash) != Some('#') {
                continue;
            }
            let number_start = hash + 1;
            if !self
                .at(number_start)
                .is_some_and(|c| ('1'..='9').contains(&c))
            {
                continue;
            }
            let end = self.run_end(number_start, |c| c.is_ascii_digit());
            if self.followed_ok(end) {
                return Some(end);
            }
        }
        None
    }

    /// The trailing lookahead after a SHA: no word, path, `@`, `-`, or dot then identifier.
    fn sha_followed_ok(&self, end: usize) -> bool {
        let Some(next) = self.at(end) else {
            return true;
        };
        if is_word(next) || matches!(next, '/' | '\\' | '@' | '-') {
            return false;
        }
        if next == '.' {
            let mut dots = 0;
            while dots < 3 && self.at(end + dots) == Some('.') {
                dots += 1;
            }
            if self.at(end + dots).is_some_and(is_word) {
                return false;
            }
        }
        true
    }

    /// The checks the mention alternative makes after its `(?![\w])`.
    fn mention_end_ok(&self, end: usize, includes_slash: bool) -> bool {
        if !self.followed_ok(end) {
            return false;
        }
        match self.at(end) {
            Some('/' | '-') => return false,
            Some('@') if includes_slash => return false,
            Some('.') if self.at(end + 1).is_some_and(is_word) => return false,
            _ => {}
        }
        if !includes_slash
            && "[bot]"
                .chars()
                .enumerate()
                .all(|(offset, character)| self.at(end + offset) == Some(character))
        {
            return false;
        }
        true
    }

    fn gh_issue_match(&self, start: usize) -> Option<usize> {
        if !matches!(self.at(start), Some('G' | 'g'))
            || !matches!(self.at(start + 1), Some('H' | 'h'))
            || self.at(start + 2) != Some('-')
        {
            return None;
        }
        let number_start = start + 3;
        if !self
            .at(number_start)
            .is_some_and(|c| ('1'..='9').contains(&c))
        {
            return None;
        }
        let end = self.run_end(number_start, |c| c.is_ascii_digit());
        self.followed_ok(end).then_some(end)
    }

    fn sha_match(&self, start: usize) -> Option<(usize, usize)> {
        // (hex start, match end)
        for qualified in self.qualifier(start) {
            let hex_start = match qualified {
                Some((_, end)) => {
                    if self.at(end) != Some('@') {
                        continue;
                    }
                    end + 1
                }
                None => {
                    if start > 0 && self.chars[start - 1] == '#' {
                        continue;
                    }
                    start
                }
            };
            let hex_end = self.run_end(hex_start, is_hex);
            let length = hex_end - hex_start;
            if (7..=40).contains(&length) && self.sha_followed_ok(hex_end) {
                return Some((hex_start, hex_end));
            }
        }
        None
    }

    fn mention_match(&self, start: usize) -> Option<usize> {
        if self.at(start) != Some('@') {
            return None;
        }
        let name_start = start + 1;
        if !self
            .at(name_start)
            .is_some_and(|c| c.is_ascii_alphanumeric())
        {
            return None;
        }
        let run_end = self.run_end(name_start, |c| c.is_ascii_alphanumeric() || c == '-');
        // The name segment ends either alone (1 char) or on an alphanumeric char.
        let mut segment_ends: Vec<usize> = (name_start + 1..=run_end)
            .filter(|&end| end == name_start + 1 || self.chars[end - 1].is_ascii_alphanumeric())
            .collect();
        segment_ends.reverse();
        for segment_end in segment_ends {
            // Optional `/team`, tried before the bare name (greedy).
            if self.at(segment_end) == Some('/') {
                let team_start = segment_end + 1;
                if self
                    .at(team_start)
                    .is_some_and(|c| c.is_ascii_alphanumeric())
                {
                    let team_run_end =
                        self.run_end(team_start, |c| c.is_ascii_alphanumeric() || c == '-');
                    let mut team_end = team_run_end;
                    while team_end > team_start {
                        if self.mention_end_ok(team_end, true) {
                            return Some(team_end);
                        }
                        team_end -= 1;
                    }
                }
            }
            if self.mention_end_ok(segment_end, false) {
                return Some(segment_end);
            }
        }
        None
    }
}

struct Repository {
    origin: String,
    owner: String,
    repo: String,
}

impl Repository {
    fn parse(repository_url: &str) -> Option<Self> {
        let (scheme, rest) = repository_url.split_once(':')?;
        if scheme.is_empty()
            || !scheme.starts_with(|c: char| c.is_ascii_alphabetic())
            || !scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
        {
            return None;
        }
        let scheme = scheme.to_ascii_lowercase();
        if scheme != "http" && scheme != "https" {
            return None;
        }
        let rest = rest.strip_prefix("//")?;
        let (authority, path) = match rest.find(['/', '?', '#']) {
            Some(pos) if rest.as_bytes()[pos] == b'/' => (&rest[..pos], &rest[pos..]),
            Some(pos) => (&rest[..pos], ""),
            None => (rest, ""),
        };
        let host_port = authority.rsplit('@').next().unwrap_or(authority);
        let (host, port) = split_host_port(host_port)?;
        if host.is_empty() {
            return None;
        }
        let pathname = path.split(['?', '#']).next().unwrap_or("");
        let mut segments = pathname.split('/').filter(|segment| !segment.is_empty());
        let owner = segments.next()?.to_string();
        let repo = segments.next()?.to_string();
        let default_port = if scheme == "http" { "80" } else { "443" };
        let origin = match port {
            Some(port) if port != default_port => format!("{scheme}://{host}:{port}"),
            _ => format!("{scheme}://{host}"),
        };
        Some(Repository {
            origin,
            owner,
            repo,
        })
    }

    fn repository_for(&self, qualifier: Option<String>) -> String {
        match qualifier {
            Some(qualifier) if qualifier.contains('/') => qualifier,
            Some(qualifier) => format!("{qualifier}/{}", self.repo),
            None => format!("{}/{}", self.owner, self.repo),
        }
    }
}

fn split_host_port(host_port: &str) -> Option<(String, Option<String>)> {
    if let Some(rest) = host_port.strip_prefix('[') {
        // IPv6 literal: host keeps its brackets, an optional :port may follow.
        let (host, tail) = rest.split_once(']')?;
        let host = format!("[{}]", host.to_ascii_lowercase());
        return match tail.strip_prefix(':') {
            Some(port) => Some((host, Some(port.to_string()))),
            None if tail.is_empty() => Some((host, None)),
            _ => None,
        };
    }
    match host_port.rsplit_once(':') {
        Some((host, port)) if !port.is_empty() && port.chars().all(|c| c.is_ascii_digit()) => {
            Some((host.to_ascii_lowercase(), Some(port.to_string())))
        }
        _ => Some((host_port.to_ascii_lowercase(), None)),
    }
}

/// `gitHubReferenceAutolinks`.
pub fn git_hub_reference_autolinks(text: &str, repository_url: &str) -> Vec<ReferenceAutolink> {
    let Some(repository) = Repository::parse(repository_url) else {
        return Vec::new();
    };
    let scanner = Scanner::new(text);
    let mut links = Vec::new();
    let mut index = 0;
    while index < scanner.chars.len() {
        if scanner.at(index) == Some('`') {
            let fence_end = scanner.run_end(index, |c| c == '`');
            let fence = fence_end - index;
            let mut close = fence_end;
            let mut found = None;
            while close < scanner.chars.len() {
                if scanner.at(close) == Some('`') {
                    let run_end = scanner.run_end(close, |c| c == '`');
                    if run_end - close == fence {
                        found = Some(run_end);
                        break;
                    }
                    close = run_end;
                } else {
                    close += 1;
                }
            }
            index = found.unwrap_or(fence_end);
            continue;
        }
        if !scanner.preceded_ok(index) {
            index += 1;
            continue;
        }
        if let Some(end) = scanner.issue_match(index) {
            let matched = scanner.slice(index, end);
            let qualifier = if matched.contains('#') && !matched.starts_with('#') {
                let hash = scanner.chars[index..end]
                    .iter()
                    .position(|c| *c == '#')
                    .map(|pos| index + pos)
                    .unwrap_or(end);
                (hash > index).then(|| scanner.slice(index, hash))
            } else {
                None
            };
            let number = matched.rsplit('#').next().unwrap_or("").to_string();
            links.push(ReferenceAutolink {
                index: scanner.offsets[index],
                url: format!(
                    "{}/{}/issues/{}",
                    repository.origin,
                    repository.repository_for(qualifier),
                    number
                ),
                text: matched.clone(),
                label: matched,
                kind: ReferenceAutolinkKind::Reference,
            });
            index = end;
            continue;
        }
        if let Some(end) = scanner.gh_issue_match(index) {
            let matched = scanner.slice(index, end);
            let number = &matched[3..];
            links.push(ReferenceAutolink {
                index: scanner.offsets[index],
                url: format!(
                    "{}/{}/issues/{}",
                    repository.origin,
                    repository.repository_for(None),
                    number
                ),
                text: matched.clone(),
                label: matched,
                kind: ReferenceAutolinkKind::Reference,
            });
            index = end;
            continue;
        }
        if let Some((hex_start, hex_end)) = scanner.sha_match(index) {
            let start = index;
            let matched = scanner.slice(start, hex_end);
            let sha = scanner.slice(hex_start, hex_end);
            index = hex_end;
            // A run of digits is a number far more often than a SHA.
            if !sha.chars().any(|c| c.is_ascii_alphabetic()) {
                continue;
            }
            let qualifier = if hex_start > start + 1 {
                Some(scanner.slice(start, hex_start - 1))
            } else {
                None
            };
            let label = format!(
                "{}{}",
                qualifier
                    .as_deref()
                    .map_or(String::new(), |q| format!("{q}@")),
                &sha[..SHORT_SHA_LENGTH.min(sha.len())]
            );
            links.push(ReferenceAutolink {
                index: scanner.offsets[start],
                text: matched,
                label,
                url: format!(
                    "{}/{}/commit/{}",
                    repository.origin,
                    repository.repository_for(qualifier),
                    sha
                ),
                kind: ReferenceAutolinkKind::Commit,
            });
            continue;
        }
        if let Some(end) = scanner.mention_match(index) {
            let matched = scanner.slice(index, end);
            let mention = &matched[1..];
            let url = match mention.split_once('/') {
                Some((organization, team)) => {
                    format!("{}/orgs/{organization}/teams/{team}", repository.origin)
                }
                None => format!("{}/{}", repository.origin, mention),
            };
            links.push(ReferenceAutolink {
                index: scanner.offsets[index],
                text: matched.clone(),
                label: matched,
                url,
                kind: ReferenceAutolinkKind::Mention,
            });
            index = end;
            continue;
        }
        index += 1;
    }
    links
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    const REPOSITORY_URL: &str = "https://github.com/team/repo";

    fn linked(text: &str) -> Vec<(String, String, String)> {
        git_hub_reference_autolinks(text, REPOSITORY_URL)
            .iter()
            .map(|link| {
                (
                    link.label.clone(),
                    link.url.clone(),
                    link.kind.as_str().to_string(),
                )
            })
            .collect()
    }

    fn expect_links(text: &str, expected: &[(&str, &str, &str)]) {
        assert_eq!(
            linked(text),
            expected
                .iter()
                .map(|(label, url, kind)| (label.to_string(), url.to_string(), kind.to_string()))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn links_references_commits_and_mentions() {
        expect_links(
            "Closes #123, fixes other/project#9; other#4 @julius @team/mobile abc1234 other/project@abcdef1 deadbeef@cafebabe GH-26 gh-27",
            &[
                (
                    "#123",
                    "https://github.com/team/repo/issues/123",
                    "reference",
                ),
                (
                    "other/project#9",
                    "https://github.com/other/project/issues/9",
                    "reference",
                ),
                (
                    "other#4",
                    "https://github.com/other/repo/issues/4",
                    "reference",
                ),
                ("@julius", "https://github.com/julius", "mention"),
                (
                    "@team/mobile",
                    "https://github.com/orgs/team/teams/mobile",
                    "mention",
                ),
                (
                    "abc1234",
                    "https://github.com/team/repo/commit/abc1234",
                    "commit",
                ),
                (
                    "other/project@abcdef1",
                    "https://github.com/other/project/commit/abcdef1",
                    "commit",
                ),
                (
                    "deadbeef@cafebab",
                    "https://github.com/deadbeef/repo/commit/cafebabe",
                    "commit",
                ),
                (
                    "GH-26",
                    "https://github.com/team/repo/issues/26",
                    "reference",
                ),
                (
                    "gh-27",
                    "https://github.com/team/repo/issues/27",
                    "reference",
                ),
            ],
        );
    }

    #[test]
    fn links_commits_followed_by_sentence_punctuation() {
        expect_links(
            "Fixed in abcdef1. (see abcdef2). Fixed in abcdef3... other/project@abcdef7.",
            &[
                (
                    "abcdef1",
                    "https://github.com/team/repo/commit/abcdef1",
                    "commit",
                ),
                (
                    "abcdef2",
                    "https://github.com/team/repo/commit/abcdef2",
                    "commit",
                ),
                (
                    "abcdef3",
                    "https://github.com/team/repo/commit/abcdef3",
                    "commit",
                ),
                (
                    "other/project@abcdef7",
                    "https://github.com/other/project/commit/abcdef7",
                    "commit",
                ),
            ],
        );
    }

    #[test]
    fn links_gh_references_case_insensitively() {
        expect_links(
            "Fixes GH-26 and gh-27",
            &[
                (
                    "GH-26",
                    "https://github.com/team/repo/issues/26",
                    "reference",
                ),
                (
                    "gh-27",
                    "https://github.com/team/repo/issues/27",
                    "reference",
                ),
            ],
        );
    }

    #[test]
    fn leaves_gh_lookalikes_in_urls_code_and_words_alone() {
        assert!(linked("xGH-26 GH-26a GH-0 https://example.com/GH-26 `GH-26` HIGH-5").is_empty());
    }

    #[test]
    fn shows_a_full_sha_by_its_first_seven_characters() {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let url = format!("https://github.com/team/repo/commit/{sha}");
        expect_links(&format!("Reverts {sha}."), &[("0123456", &url, "commit")]);
    }

    #[test]
    fn leaves_urls_escapes_emails_decorators_packages_words_colours_and_ids_alone() {
        assert!(
            linked(
                r"https://example.com/#123 user@example.com renovate[bot]@users.noreply.github.com @mona-cat_octo @pytest.mark.skip @angular/* @testing-library/jest-dom/vitest @sveltejs/kit@3.7.0 deadbeef@example.com \#123 1234567 issue#x a#1b #1a2b3c4d #000000cc #ff00aa80 #deadbeef 550e8400-e29b-41d4-a716-446655440000 deadbeef.png deadbeef.1 abcdef01/index.ts abcdef01\index.ts deadbeef-rc1 other@deadbeef.png other@deadbeef-rc1 other/project@deadbeef.png deadbeef@deadbeef-rc1 deadbeef..cafebabe deadbeef...cafebabe deadbeef..HEAD HIGH-5 gh-pages GH-0 GH-26x xGH-31"
            )
            .is_empty()
        );
    }

    #[test]
    fn scans_long_runs_of_periods_and_dashes() {
        let text = format!("{} {} #1", ".".repeat(50_000), ".-".repeat(25_000));
        expect_links(
            &text,
            &[("#1", "https://github.com/team/repo/issues/1", "reference")],
        );
    }

    #[test]
    fn links_references_that_follow_punctuation() {
        expect_links(
            "(#5), owner.name/repo-x#3",
            &[
                ("#5", "https://github.com/team/repo/issues/5", "reference"),
                (
                    "owner.name/repo-x#3",
                    "https://github.com/owner.name/repo-x/issues/3",
                    "reference",
                ),
            ],
        );
    }

    #[test]
    fn links_against_the_repositorys_own_host() {
        let urls: Vec<String> =
            git_hub_reference_autolinks("See #5", "https://ghe.example.com/acme/web")
                .into_iter()
                .map(|link| link.url)
                .collect();
        assert_eq!(urls, ["https://ghe.example.com/acme/web/issues/5"]);
    }
}
