//! What a shell command did to change requests, read from its text and its output.

use std::collections::HashSet;
use std::sync::Arc;

use ortres_shared::js_text::is_js_space;
use ortres_store::thread_pull_requests::{
    ThreadPullRequestKeySource, normalize_thread_pull_request_key,
};
use regex::Regex;
use serde_json::{Map, Value, json};

use super::inputs::SourceControlDefinitions;
use super::support::link_key_of;

/// JavaScript's `\s`, and what is left of its other classes.
const S: &str = r"[\s\u{FEFF}--\u{85}]";
const NOT_S: &str = r"[^[\s\u{FEFF}--\u{85}]]";
const W: &str = "[0-9A-Za-z_]";
const B: &str = r"(?-u:\b)";

/// A host's create command where it runs, and anywhere in a text.
struct CreateCommand {
    kind: String,
    command: Regex,
    run: Regex,
}

/// The patterns of `PullRequestSyncReactor.ts`, for the hosts of one server.
pub struct ShellCommands {
    source_control: Arc<dyn SourceControlDefinitions>,
    create_commands: Vec<CreateCommand>,
    push_command: Regex,
    shell_wrapper: Regex,
    shell_word_piece: Regex,
    escaped_in_double_quotes: Regex,
    heredoc_opener: Regex,
    quoted_or_comment: Regex,
    command_separator: Regex,
    lists_change_requests: Regex,
    account_lookup: Regex,
    bare_account_lookup: Regex,
}

/// Where a shell starts a command, past `NAME=value` assignments and wrappers like `timeout 60`,
/// `env -u NAME`, and commands run by their full path.
/// A create command anywhere else, as in `echo "gh pr create"`, is text, not a command that runs.
fn command_start() -> String {
    const H: &str = r"[^\S\n]";
    const FOLDER: &str = r#"(?:[^\s=;&|(){}`'"<>]*/)?"#;
    format!(
        r#"(?:\A|[;&|({{`\n]|{B}(?:do|then|else){S}){H}*(?:(?:{W}+=(?:\$\([^()\n]*\){NOT_S}*|{NOT_S}*)|{FOLDER}(?:env(?:[ \t]+(?:-u[ \t]*|--unset(?:=|[ \t]+))[^\s\\=;&|(){{}}`'"<>]+)*|time|nohup|timeout{S}+{NOT_S}+)){S}+)*{FOLDER}"#
    )
}

/// `command` where a shell runs it. Its last word must end there: `gh pr create#x` runs another
/// one. The group `end` marks what TypeScript's lookahead leaves for the next match.
fn run_pattern(command: &str) -> String {
    let start = command_start();
    format!(r"{start}(?:{command})(?P<end>)(?:\z|[{S};&|)])")
}

impl ShellCommands {
    pub fn new(source_control: Arc<dyn SourceControlDefinitions>) -> Result<Self, regex::Error> {
        let mut create_commands = Vec::new();
        for create in source_control.change_request_create_commands() {
            create_commands.push(CreateCommand {
                command: Regex::new(&create.pattern)?,
                run: Regex::new(&run_pattern(&create.pattern))?,
                kind: create.kind,
            });
        }
        let push = format!(
            r"git(?:{S}+-[cC]{S}+{NOT_S}+)*{S}+push|gh{S}+stack{S}+(?:push|submit)|cafe{S}+stack{S}+submit|jj{S}+git{S}+push"
        );
        Ok(Self {
            source_control,
            create_commands,
            push_command: Regex::new(&run_pattern(&push))?,
            shell_wrapper: Regex::new(&format!(
                r#"\A{S}*(?:{NOT_S}*/)?(?:ba|z|da|k)?sh{S}+-l?c{S}+(["'](?s:.)*)\z"#
            ))?,
            shell_word_piece: Regex::new(&format!(
                r#""((?:\\(?s:.)|[^"\\])*)"|'([^']*)'|\\((?s:.))|({NOT_S})"#
            ))?,
            escaped_in_double_quotes: Regex::new(r#"\\(["\\$`])"#)?,
            heredoc_opener: Regex::new(&format!(
                r#"<<-?[ \t]*(?:'({W}+)'|"({W}+)"|({W}+))[^\n]*\n"#
            ))?,
            quoted_or_comment: Regex::new(r#"'[^']*'|"(?:\\(?s:.)|[^"\\])*"|#[^\n]*"#)?,
            command_separator: Regex::new(r"&&|\|\||[;|\n]")?,
            lists_change_requests: Regex::new(&format!(
                r"{B}(?:gh{S}+(?:pr{S}+(?:list|status)|search{S}+prs|api)|glab{S}+(?:mr{S}+list|api)){B}"
            ))?,
            // Reads of the signed-in account that cannot print a URL on a line of its own.
            account_lookup: Regex::new(&format!(
                r#"{B}(?:[^\s=;&|(){{}}`'"<>]*/)?gh[ \t]+api[ \t]+/?user[ \t]+(?:-q|--jq)(?:[ \t]+|=)(?:\.login|["']\.login["'])(?:[ \t]+2>(?:&1|/dev/null))?[ \t]*(?P<end>&&|\|\||[\n;&|)])"#
            ))?,
            bare_account_lookup: Regex::new(
                r#"(?m)^[ \t]*(?:[^\s=;&|(){}`'"<>]*/)?gh[ \t]+api[ \t]+/?user(?:[ \t]+2>(?:&1|/dev/null))?[ \t]*(?P<end>&&|\|\||[\n;&|])"#,
            )?,
        })
    }

    fn without_account_lookups(&self, script: &str) -> String {
        let account = self
            .account_lookup
            .replace_all(script, |captures: &regex::Captures| {
                captures["end"].to_owned()
            });
        self.bare_account_lookup
            .replace_all(&account, |captures: &regex::Captures| {
                let found = captures.get_match();
                // A captured answer can be printed in part by a later command.
                if account[..found.start()].trim_end().ends_with('(') {
                    return found.as_str().to_owned();
                }
                captures["end"].to_owned()
            })
            .into_owned()
    }

    /// `createCommandCount`.
    fn create_command_count(&self, code: &str) -> usize {
        let counts = self.create_commands.iter();
        counts.map(|create| run_count(&create.run, code)).sum()
    }

    /// The script a shell input runs, unwrapped from Codex's `sh -lc <script>`, which quotes the
    /// script in pieces such as `"a "'`b`'" c"`.
    fn shell_script(&self, input: &str) -> String {
        let wrapped = self.shell_wrapper.captures(input);
        let Some(wrapped) = wrapped.as_ref().and_then(|captures| captures.get(1)) else {
            return input.to_owned();
        };
        let mut script = String::new();
        for piece in self.shell_word_piece.captures_iter(wrapped.as_str()) {
            if let Some(double) = piece.get(1) {
                let unescaped = self
                    .escaped_in_double_quotes
                    .replace_all(double.as_str(), "$1");
                script.push_str(&unescaped);
            } else if let Some(other) = (2..=4).find_map(|group| piece.get(group)) {
                script.push_str(other.as_str());
            }
        }
        script
    }

    /// The commands a script runs. Heredoc bodies, quoted strings and comments are text a command
    /// carries, not commands it runs.
    fn shell_code(&self, script: &str) -> String {
        self.without_quotes_and_comments(&self.without_heredoc_bodies(script))
    }

    /// `replace(HEREDOC_BODY, "<<")`.
    fn without_heredoc_bodies(&self, script: &str) -> String {
        let mut code = String::new();
        let mut at = 0;
        while let Some(opener) = self.heredoc_opener.captures_at(script, at) {
            let word = (1..=3).find_map(|group| opener.get(group));
            let (Some(whole), Some(word)) = (opener.get(0), word) else {
                break;
            };
            code.push_str(&script[at..whole.start()]);
            code.push_str("<<");
            at = whole.end() + heredoc_body_length(&script[whole.end()..], word.as_str());
        }
        code.push_str(&script[at..]);
        code
    }

    /// `replace(QUOTED_OR_COMMENT, "''")`.
    fn without_quotes_and_comments(&self, script: &str) -> String {
        let mut code = String::new();
        let mut kept = 0;
        let mut at = 0;
        while let Some(found) = self.quoted_or_comment.find_at(script, at) {
            let starts_word = script[..found.start()]
                .chars()
                .next_back()
                .is_none_or(|before| is_js_space(before) || ";&|(".contains(before));
            if found.as_str().starts_with('#') && !starts_word {
                at = found.start() + 1;
                continue;
            }
            code.push_str(&script[kept..found.start()]);
            code.push_str("''");
            at = found.end();
            kept = at;
        }
        code.push_str(&script[kept..]);
        code
    }

    /// `isPushCommand`: a push, directly or through a stack tool, that can start checks on a linked
    /// pull request.
    pub fn is_push_command(&self, input: &str) -> bool {
        self.push_command
            .is_match(&self.shell_code(&self.shell_script(input)))
    }

    /// `changeRequestsCreatedBy`: the change requests a shell command opened, each a
    /// `ThreadPullRequestKey` with its `url`. They are URLs on lines of their own in the output of a
    /// command that runs a host's create command. One the command also names, as `gh pr view 12`
    /// does, existed before it ran. More URLs than create commands means something else printed
    /// some, such as `gh pr list`, so none are taken.
    pub fn change_requests_created_by(&self, input: &str, output: &str) -> Vec<Value> {
        let creates_anywhere = |create: &CreateCommand| create.command.is_match(input);
        if !self.create_commands.iter().any(creates_anywhere) {
            return Vec::new();
        }
        let script = self.shell_script(input);
        let code = self.shell_code(&script);
        let creates = self.create_command_count(&code);
        if creates == 0 {
            return Vec::new();
        }
        // Lookups go before quoted text does, which would hide what they filter by.
        let without_lookups = self.shell_code(&self.without_account_lookups(&script));
        let other_commands: Vec<&str> = self
            .command_separator
            .split(&without_lookups)
            .filter(|part| self.create_command_count(part) == 0)
            .collect();
        // They print other change requests' URLs, so output beside them proves nothing.
        if self
            .lists_change_requests
            .is_match(&other_commands.join("\n"))
        {
            return Vec::new();
        }
        let other_script: Vec<String> = shell_segments(&script)
            .into_iter()
            .filter(|segment| self.create_command_count(&self.shell_code(segment)) == 0)
            .collect();
        let other_script = other_script.join("\n");
        let creators: HashSet<&str> = self
            .create_commands
            .iter()
            .filter(|create| create.run.is_match(&code))
            .map(|create| create.kind.as_str())
            .collect();
        let hosts = &*self.source_control;
        // By `threadPullRequestKeyOf`, in the order of the output.
        let mut created: Map<String, Value> = Map::new();
        for url in url_lines(output) {
            let Some(parsed) = hosts.parse_change_request(url) else {
                continue;
            };
            // Only the host whose create command ran can have printed a new change request.
            // Quoted text in the other commands counts, as in `printf '.../pull/12'`.
            if !creators.contains(parsed.kind.as_str()) || names(&other_script, parsed.link.number)
            {
                continue;
            }
            let key = normalize_thread_pull_request_key(
                hosts,
                &ThreadPullRequestKeySource {
                    host: parsed.link.host,
                    repository: parsed.link.repository,
                    number: parsed.link.number,
                    authority: parsed.link.authority,
                    url: None,
                },
            );
            let key = json!({
                "host": key.host,
                "repository": key.repository,
                "number": key.number,
            });
            let text = link_key_of(hosts, &key);
            let mut change_request = key;
            change_request["url"] = json!(url);
            created.insert(text, change_request);
        }
        if created.len() > creates {
            return Vec::new();
        }
        created.into_values().collect()
    }
}

/// `[...code.matchAll(run)].length`.
fn run_count(run: &Regex, code: &str) -> usize {
    let mut count = 0;
    let mut at = 0;
    while let Some(end) = run
        .captures_at(code, at)
        .and_then(|captures| captures.name("end"))
    {
        count += 1;
        at = end.end();
    }
    count
}

/// How much of `rest`, which follows a heredoc's first line, the heredoc takes: up to the end of
/// its last line, or all of it when it does not end. TypeScript's pattern looks at the lines after
/// the first one before it looks at that one.
fn heredoc_body_length(rest: &str, word: &str) -> usize {
    let mut first_line_ends_it = None;
    let mut start = 0;
    for line in rest.split('\n') {
        let end = start + line.len();
        if line.trim_matches([' ', '\t']) == word {
            if start > 0 {
                return end;
            }
            first_line_ends_it = Some(end);
        }
        start = end + 1;
    }
    first_line_ends_it.unwrap_or(rest.len())
}

/// `shellSegments`: a script split at command separators that sit outside quotes.
fn shell_segments(script: &str) -> Vec<String> {
    let mut segments = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut chars = script.chars().peekable();
    while let Some(char) = chars.next() {
        if let Some(open) = quote {
            current.push(char);
            if char == '\\' && open == '"' {
                current.extend(chars.next());
            } else if char == open {
                quote = None;
            }
            continue;
        }
        if matches!(char, '\'' | '"') {
            quote = Some(char);
        }
        if char == '\\' {
            current.push(char);
            current.extend(chars.next());
            continue;
        }
        let is_pair = matches!(char, '&' | '|') && chars.peek() == Some(&char);
        if is_pair || matches!(char, ';' | '|' | '\n') {
            segments.push(std::mem::take(&mut current));
            if is_pair {
                chars.next();
            }
            continue;
        }
        current.push(char);
    }
    segments.push(current);
    segments
}

/// `output.matchAll(URL_LINE)`: the URLs on lines of their own.
fn url_lines(output: &str) -> impl Iterator<Item = &str> {
    output
        .split(['\n', '\r', '\u{2028}', '\u{2029}'])
        .map(|line| line.trim_matches([' ', '\t']))
        .filter(|line| {
            let rest = line
                .strip_prefix("https://")
                .or_else(|| line.strip_prefix("http://"));
            rest.is_some_and(|rest| !rest.is_empty() && !rest.contains(is_js_space))
        })
}

/// Whether `script` has `number` as a word of its own, or as the end of a URL or an option.
fn names(script: &str, number: u64) -> bool {
    let number = number.to_string();
    script.match_indices(&number).any(|(start, _)| {
        let before = script[..start].chars().next_back();
        let after = script[start + number.len()..].chars().next();
        before.is_none_or(|before| is_js_space(before) || "#/=(\"'".contains(before))
            && after.is_none_or(|after| is_js_space(after) || ");&|/\"'".contains(after))
    })
}
