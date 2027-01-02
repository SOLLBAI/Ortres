#![allow(dead_code)]
//! Port of `packages/source-control-gitlab/src/shared/referenceAutolinks.ts`.

const SHORT_SHA_LENGTH: usize = 7;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReferenceAutolink {
    pub index: usize,
    pub text: String,
    pub label: String,
    pub url: String,
    pub kind: &'static str,
}

fn is_word(character: char) -> bool {
    character.is_ascii_alphanumeric() || character == '_'
}

fn is_project_char(character: char) -> bool {
    is_word(character) || character == '.' || character == '-'
}

fn is_hex(character: char) -> bool {
    character.is_ascii_hexdigit()
}

fn char_at(text: &str, byte_index: usize) -> Option<char> {
    text.get(byte_index..)?.chars().next()
}

fn previous_char(text: &str, byte_index: usize) -> Option<char> {
    text.get(..byte_index)?.chars().next_back()
}

fn boundary_before(text: &str, byte_index: usize) -> bool {
    match previous_char(text, byte_index) {
        None => true,
        Some(character) => !(is_word(character) || matches!(character, '.' | '/' | '\\' | '-')),
    }
}

fn boundary_after_is_not_word(text: &str, byte_index: usize) -> bool {
    match char_at(text, byte_index) {
        None => true,
        Some(character) => !is_word(character),
    }
}

fn scan_project(text: &str, start: usize) -> Option<usize> {
    let mut end = start;
    let mut any = false;
    loop {
        let segment_start = end;
        while let Some(character) = char_at(text, end) {
            if is_project_char(character) {
                end += character.len_utf8();
                any = true;
            } else {
                break;
            }
        }
        if end == segment_start && !any {
            return None;
        }
        if char_at(text, end) == Some('/') {
            let slash_end = end + 1;
            match char_at(text, slash_end) {
                Some(character) if is_project_char(character) => {
                    end = slash_end;
                    continue;
                }
                _ => return Some(end),
            }
        }
        return Some(end);
    }
}

fn scan_number(text: &str, start: usize) -> Option<usize> {
    let first = char_at(text, start)?;
    if !matches!(first, '1'..='9') {
        return None;
    }
    let mut end = start + 1;
    while char_at(text, end).is_some_and(|character| character.is_ascii_digit()) {
        end += 1;
    }
    Some(end)
}

fn sha_followed_ok(text: &str, byte_index: usize) -> bool {
    let Some(next) = char_at(text, byte_index) else {
        return true;
    };
    if is_word(next) || matches!(next, '/' | '\\' | '@' | '-') {
        return false;
    }
    if next == '.' {
        let mut dots = 0;
        let mut cursor = byte_index;
        while dots < 3 && char_at(text, cursor) == Some('.') {
            dots += 1;
            cursor += 1;
        }
        if char_at(text, cursor).is_some_and(is_word) {
            return false;
        }
    }
    true
}

fn scan_sha(text: &str, start: usize) -> Option<usize> {
    let mut end = start;
    while char_at(text, end).is_some_and(is_hex) {
        end += char_at(text, end).map_or(0, char::len_utf8);
    }
    let length = end - start;
    if (7..=40).contains(&length) && sha_followed_ok(text, end) {
        Some(end)
    } else {
        None
    }
}

fn scan_mention(text: &str, start: usize) -> Option<usize> {
    if char_at(text, start) != Some('@') {
        return None;
    }
    let mut end = start + 1;
    let first = char_at(text, end)?;
    if !is_word(first) {
        return None;
    }
    loop {
        let segment_start = end;
        end += first.len_utf8();
        let mut last_word_end = end;
        while let Some(character) = char_at(text, end) {
            if is_project_char(character) {
                end += character.len_utf8();
                if is_word(character) {
                    last_word_end = end;
                }
            } else {
                break;
            }
        }
        end = last_word_end;
        if end == segment_start {
            return None;
        }
        if char_at(text, end) == Some('/') {
            match char_at(text, end + 1) {
                Some(character) if is_word(character) => {
                    end += 1;
                    continue;
                }
                _ => break,
            }
        }
        break;
    }
    if boundary_after_is_not_word(text, end) {
        Some(end)
    } else {
        None
    }
}

struct Repository {
    origin: String,
    namespace: String,
    full: String,
}

fn parse_repository(repository_url: &str) -> Option<Repository> {
    let (scheme, rest) = repository_url.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    if authority.is_empty() {
        return None;
    }
    let after_authority = &rest[authority_end..];
    let path_end = after_authority
        .find(['?', '#'])
        .unwrap_or(after_authority.len());
    let path = &after_authority[..path_end];
    let segments: Vec<&str> = path
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();
    if segments.len() < 2 {
        return None;
    }
    let namespace = segments[..segments.len() - 1].join("/");
    Some(Repository {
        origin: format!("{scheme}://{}", authority.to_ascii_lowercase()),
        namespace,
        full: segments.join("/"),
    })
}

fn qualified_project(qualifier: Option<&str>, repository: &Repository) -> String {
    match qualifier {
        Some(qualifier) if qualifier.contains('/') => qualifier.to_owned(),
        Some(qualifier) => format!("{}/{}", repository.namespace, qualifier),
        None => repository.full.clone(),
    }
}

fn valid_project_path(value: &str) -> bool {
    !value.is_empty()
        && value
            .split('/')
            .all(|segment| !segment.is_empty() && segment.chars().all(is_project_char))
}

fn scan_bracket_issue(text: &str, start: usize) -> Option<(usize, Option<&str>, &str)> {
    let prefix = text.get(start..start + 7)?;
    if !prefix.eq_ignore_ascii_case("[issue:") {
        return None;
    }
    let inner_start = start + 7;
    let close = text.get(inner_start..)?.find(']')? + inner_start;
    let inner = &text[inner_start..close];
    let (project, number) = match inner.rsplit_once('/') {
        Some((project, number)) if valid_project_path(project) => (Some(project), number),
        _ => (None, inner),
    };
    if !matches!(number.chars().next(), Some('1'..='9'))
        || !number.chars().all(|character| character.is_ascii_digit())
    {
        return None;
    }
    let end = close + 1;
    if boundary_after_is_not_word(text, end) {
        Some((end, project, number))
    } else {
        None
    }
}

#[allow(clippy::type_complexity)]
fn scan_at(
    text: &str,
    start: usize,
    repository: &Repository,
) -> Option<(usize, Option<(String, String, &'static str)>)> {
    if !boundary_before(text, start) {
        return None;
    }
    // Issue or merge request: optional project + #/! + number.
    if matches!(char_at(text, start), Some('#' | '!')) {
        if let Some(number_end) = scan_number(text, start + 1)
            && boundary_after_is_not_word(text, number_end)
        {
            let sigil = char_at(text, start)?;
            let number = &text[start + 1..number_end];
            let matched = &text[start..number_end];
            let route = if sigil == '#' {
                "issues"
            } else {
                "merge_requests"
            };
            let url = format!(
                "{}/{}/-/{route}/{number}",
                repository.origin,
                qualified_project(None, repository)
            );
            return Some((number_end, Some((matched.to_owned(), url, "reference"))));
        }
    } else if let Some(project_end) = scan_project(text, start) {
        let qualifier = &text[start..project_end];
        if matches!(char_at(text, project_end), Some('#' | '!'))
            && let Some(number_end) = scan_number(text, project_end + 1)
            && boundary_after_is_not_word(text, number_end)
        {
            let sigil = char_at(text, project_end)?;
            let number = &text[project_end + 1..number_end];
            let matched = &text[start..number_end];
            let route = if sigil == '#' {
                "issues"
            } else {
                "merge_requests"
            };
            let url = format!(
                "{}/{}/-/{route}/{number}",
                repository.origin,
                qualified_project(Some(qualifier), repository)
            );
            return Some((number_end, Some((matched.to_owned(), url, "reference"))));
        }
        // Commit with project qualifier: project@sha.
        if char_at(text, project_end) == Some('@')
            && let Some(sha_end) = scan_sha(text, project_end + 1)
        {
            let sha = &text[project_end + 1..sha_end];
            if sha
                .chars()
                .any(|character| matches!(character, 'a'..='f' | 'A'..='F'))
            {
                let short = &sha[..SHORT_SHA_LENGTH];
                let label = format!("{qualifier}@{short}");
                let url = format!(
                    "{}/{}/-/commit/{sha}",
                    repository.origin,
                    qualified_project(Some(qualifier), repository)
                );
                return Some((sha_end, Some((label, url, "commit"))));
            }
        }
    }
    // Bare commit SHA.
    if previous_char(text, start) != Some('#')
        && let Some(sha_end) = scan_sha(text, start)
    {
        let sha = &text[start..sha_end];
        if sha
            .chars()
            .any(|character| matches!(character, 'a'..='f' | 'A'..='F'))
        {
            let short = &sha[..SHORT_SHA_LENGTH];
            let url = format!(
                "{}/{}/-/commit/{sha}",
                repository.origin,
                qualified_project(None, repository)
            );
            return Some((sha_end, Some((short.to_owned(), url, "commit"))));
        }
        // A numeric run matches the regex but is not linked.
        return Some((sha_end, None));
    }
    // Mention.
    if let Some(mention_end) = scan_mention(text, start) {
        let mention = &text[start + 1..mention_end];
        let matched = &text[start..mention_end];
        if mention.eq_ignore_ascii_case("all") {
            return Some((mention_end, None));
        }
        // Bot emails like `renovate[bot]@users.noreply.github.com` are not mentions.
        if text
            .get(start.saturating_sub(5)..start)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("[bot]"))
        {
            return Some((mention_end, None));
        }
        // `@sveltejs/kit@3.7.0` is a package with its version, not a group.
        if mention.contains('/') && char_at(text, mention_end) == Some('@') {
            return Some((mention_end, None));
        }
        let url = format!("{}/{mention}", repository.origin);
        return Some((mention_end, Some((matched.to_owned(), url, "mention"))));
    }
    // GL-<number> (matched case-insensitively, but only uppercase GL- is linked).
    if let Some(candidate) = text.get(start..start + 3)
        && candidate.eq_ignore_ascii_case("GL-")
        && let Some(number_end) = scan_number(text, start + 3)
        && boundary_after_is_not_word(text, number_end)
    {
        let matched = &text[start..number_end];
        if matched.starts_with("GL-") {
            let number = &text[start + 3..number_end];
            let url = format!(
                "{}/{}/-/issues/{number}",
                repository.origin,
                qualified_project(None, repository)
            );
            return Some((number_end, Some((matched.to_owned(), url, "reference"))));
        }
        return Some((number_end, None));
    }
    // [issue:12] and [issue:project/12].
    if let Some((end, project, number)) = scan_bracket_issue(text, start) {
        let matched = &text[start..end];
        let url = format!(
            "{}/{}/-/issues/{number}",
            repository.origin,
            qualified_project(project, repository)
        );
        return Some((end, Some((matched.to_owned(), url, "reference"))));
    }
    None
}

fn has_candidate(text: &str) -> bool {
    if text
        .chars()
        .any(|character| matches!(character, '#' | '!' | '@' | '['))
        || text.contains("GL-")
        || text.contains("gl-")
        || text.contains("Gl-")
        || text.contains("gL-")
    {
        return true;
    }
    let mut hex_run = 0usize;
    for character in text.chars() {
        if character.is_ascii_hexdigit() {
            hex_run += 1;
            if hex_run >= 7 {
                return true;
            }
        } else {
            hex_run = 0;
        }
    }
    false
}

pub fn git_lab_reference_autolinks(text: &str, repository_url: &str) -> Vec<ReferenceAutolink> {
    if !has_candidate(text) {
        return Vec::new();
    }
    let Some(repository) = parse_repository(repository_url) else {
        return Vec::new();
    };
    let mut links = Vec::new();
    let mut position = 0usize;
    let mut utf16_position = 0usize;
    while position < text.len() {
        if let Some((end, found)) = scan_at(text, position, &repository) {
            let advanced = &text[position..end];
            if let Some((label, url, kind)) = found {
                let index = utf16_position;
                links.push(ReferenceAutolink {
                    index,
                    text: text[position..end].to_owned(),
                    label,
                    url,
                    kind,
                });
            }
            utf16_position += advanced.encode_utf16().count();
            position = end;
            if end == 0 {
                break;
            }
            continue;
        }
        let Some(character) = char_at(text, position) else {
            break;
        };
        utf16_position += character.len_utf16();
        position += character.len_utf8();
    }
    links
}

#[cfg(test)]
mod tests {
    use super::*;

    const REPOSITORY_URL: &str = "https://gitlab.com/team/apps/web";

    fn linked(text: &str) -> Vec<(String, String, &'static str)> {
        git_lab_reference_autolinks(text, REPOSITORY_URL)
            .into_iter()
            .map(|link| (link.label, link.url, link.kind))
            .collect()
    }

    fn row(label: &str, url: &str, kind: &'static str) -> (String, String, &'static str) {
        (label.to_owned(), url.to_owned(), kind)
    }

    #[test]
    fn links_issues_merge_requests_cross_project_commits_and_mentions() {
        let result = linked(
            "Closes #123 and !45, see api!9, other/group/lib#2; @julius.dev @team/mobile abc1234 api@abcdef1 deadbeef@cafebabe GL-7 [issue:8] [issue:api/9] [issue:other/lib/3]",
        );
        assert_eq!(
            result,
            vec![
                row(
                    "#123",
                    "https://gitlab.com/team/apps/web/-/issues/123",
                    "reference"
                ),
                row(
                    "!45",
                    "https://gitlab.com/team/apps/web/-/merge_requests/45",
                    "reference"
                ),
                row(
                    "api!9",
                    "https://gitlab.com/team/apps/api/-/merge_requests/9",
                    "reference"
                ),
                row(
                    "other/group/lib#2",
                    "https://gitlab.com/other/group/lib/-/issues/2",
                    "reference"
                ),
                row("@julius.dev", "https://gitlab.com/julius.dev", "mention"),
                row("@team/mobile", "https://gitlab.com/team/mobile", "mention"),
                row(
                    "abc1234",
                    "https://gitlab.com/team/apps/web/-/commit/abc1234",
                    "commit"
                ),
                row(
                    "api@abcdef1",
                    "https://gitlab.com/team/apps/api/-/commit/abcdef1",
                    "commit"
                ),
                row(
                    "deadbeef@cafebab",
                    "https://gitlab.com/team/apps/deadbeef/-/commit/cafebabe",
                    "commit"
                ),
                row(
                    "GL-7",
                    "https://gitlab.com/team/apps/web/-/issues/7",
                    "reference"
                ),
                row(
                    "[issue:8]",
                    "https://gitlab.com/team/apps/web/-/issues/8",
                    "reference"
                ),
                row(
                    "[issue:api/9]",
                    "https://gitlab.com/team/apps/api/-/issues/9",
                    "reference"
                ),
                row(
                    "[issue:other/lib/3]",
                    "https://gitlab.com/other/lib/-/issues/3",
                    "reference"
                ),
            ]
        );
    }

    #[test]
    fn shows_a_full_sha_by_its_first_seven_characters() {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        assert_eq!(
            linked(&format!("Reverts {sha}.")),
            vec![row(
                "0123456",
                &format!("https://gitlab.com/team/apps/web/-/commit/{sha}"),
                "commit"
            )]
        );
    }

    #[test]
    fn leaves_urls_escapes_emails_packages_words_numbers_colours_and_ids_alone() {
        assert_eq!(
            linked(
                r"https://gitlab.com/a/b/-/issues/1#note_2 user@example.com deadbeef@example.com renovate[bot]@users.noreply.github.com @sveltejs/kit@3.7.0 \!12 1234567 issue#x a!1b @all gl-4 XGL-5 #1a2b3c4d #000000cc #ff00aa80 #deadbeef 550e8400-e29b-41d4-a716-446655440000 deadbeef.png deadbeef.1 abcdef01/index.ts abcdef01\index.ts deadbeef-rc1 api@deadbeef.png api@deadbeef-rc1 deadbeef@deadbeef-rc1 deadbeef..cafebabe deadbeef...cafebabe deadbeef..HEAD"
            ),
            Vec::new()
        );
    }

    #[test]
    fn links_commits_followed_by_sentence_punctuation() {
        assert_eq!(
            linked("Fixed in abcdef1. (see abcdef2). Fixed in abcdef3... api@abcdef7."),
            vec![
                row(
                    "abcdef1",
                    "https://gitlab.com/team/apps/web/-/commit/abcdef1",
                    "commit"
                ),
                row(
                    "abcdef2",
                    "https://gitlab.com/team/apps/web/-/commit/abcdef2",
                    "commit"
                ),
                row(
                    "abcdef3",
                    "https://gitlab.com/team/apps/web/-/commit/abcdef3",
                    "commit"
                ),
                row(
                    "api@abcdef7",
                    "https://gitlab.com/team/apps/api/-/commit/abcdef7",
                    "commit"
                ),
            ]
        );
    }

    #[test]
    fn scans_long_runs_of_periods_dashes_and_slashes_in_linear_time() {
        let text = format!("{} {} !1", ".".repeat(50_000), ".-/".repeat(25_000));
        assert_eq!(
            linked(&text),
            vec![row(
                "!1",
                "https://gitlab.com/team/apps/web/-/merge_requests/1",
                "reference"
            )]
        );
    }

    #[test]
    fn links_references_after_punctuation_and_trailing_mention_period() {
        assert_eq!(
            linked("(!5), thanks @julius."),
            vec![
                row(
                    "!5",
                    "https://gitlab.com/team/apps/web/-/merge_requests/5",
                    "reference"
                ),
                row("@julius", "https://gitlab.com/julius", "mention"),
            ]
        );
    }

    #[test]
    fn links_against_the_repositorys_own_host() {
        let urls: Vec<String> =
            git_lab_reference_autolinks("See !5", "https://git.example.com/acme/web")
                .into_iter()
                .map(|link| link.url)
                .collect();
        assert_eq!(
            urls,
            vec!["https://git.example.com/acme/web/-/merge_requests/5".to_owned()]
        );
    }
}
