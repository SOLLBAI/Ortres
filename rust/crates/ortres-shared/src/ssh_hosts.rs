//! Port of `packages/ssh/src/config.ts`: the computers that the user's SSH settings name.
//!
//! A file that is missing or cannot be read names none; it is no failure.

use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};

use crate::js_text::locale_compare;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SshHostSource {
    Config,
    KnownHosts,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshHost {
    /// What `ssh` is called with.
    pub alias: String,
    pub hostname: String,
    pub port: Option<u16>,
    pub source: SshHostSource,
}

const BLANKS: [char; 3] = [' ', '\t', '\r'];

struct Line {
    directive: String,
    /// `None` for invalid quoting, which leaves what the line says uncertain.
    arguments: Option<Vec<String>>,
}

/// As OpenSSH's readconf: a keyword, one optional `=`, then arguments split like `argv_split`.
fn parse_line(line: &str) -> Option<Line> {
    let line = line
        .trim_end_matches([' ', '\t', '\r', '\u{c}'])
        .trim_start_matches(BLANKS);
    let end = line.find([' ', '\t', '\r', '=']).unwrap_or(line.len());
    let (directive, rest) = line.split_at(end);
    if directive.is_empty() {
        return None;
    }
    let rest = rest.trim_start_matches(BLANKS);
    let rest = rest.strip_prefix('=').unwrap_or(rest);
    Some(Line {
        directive: directive.to_lowercase(),
        arguments: split_arguments(rest.trim_start_matches(BLANKS)),
    })
}

fn split_arguments(text: &str) -> Option<Vec<String>> {
    let mut arguments = Vec::new();
    let mut token: Option<String> = None;
    let mut quote = None;
    let mut characters = text.chars().peekable();
    while let Some(character) = characters.next() {
        let escaped = characters.peek().copied().filter(|next| {
            character == '\\'
                && (matches!(next, '"' | '\'' | '\\') || (quote.is_none() && *next == ' '))
        });
        if let Some(escaped) = escaped {
            characters.next();
            token.get_or_insert_default().push(escaped);
        } else if quote == Some(character) {
            quote = None;
        } else if quote.is_some() {
            token.get_or_insert_default().push(character);
        } else if matches!(character, '"' | '\'') {
            quote = Some(character);
            token.get_or_insert_default();
        } else if matches!(character, ' ' | '\t') {
            arguments.extend(token.take());
        } else if character == '#' && token.is_none() {
            break;
        } else {
            token.get_or_insert_default().push(character);
        }
    }
    arguments.extend(token);
    quote.is_none().then_some(arguments)
}

fn has_wildcard(text: &str) -> bool {
    text.contains(['*', '?'])
}

fn is_pattern(host: &str) -> bool {
    has_wildcard(host) || host.starts_with('!')
}

/// OpenSSH matches bytes, so `?` takes one byte of a longer character.
fn matches_glob(pattern: &[u8], text: &[u8]) -> bool {
    let (mut at_pattern, mut at_text) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while at_text < text.len() {
        match pattern.get(at_pattern) {
            Some(b'*') => {
                star = Some((at_pattern, at_text));
                at_pattern += 1;
            }
            Some(byte) if *byte == b'?' || *byte == text[at_text] => {
                at_pattern += 1;
                at_text += 1;
            }
            _ => {
                let Some((from, taken)) = star else {
                    return false;
                };
                star = Some((from, taken + 1));
                at_pattern = from + 1;
                at_text = taken + 1;
            }
        }
    }
    pattern[at_pattern..].iter().all(|byte| *byte == b'*')
}

fn expand_glob(pattern: &Path) -> Vec<PathBuf> {
    if !has_wildcard(&pattern.to_string_lossy()) {
        return if pattern.exists() {
            vec![pattern.to_owned()]
        } else {
            Vec::new()
        };
    }
    let (Some(folder), Some(name)) = (pattern.parent(), pattern.file_name()) else {
        return Vec::new();
    };
    let name = name.to_string_lossy();
    let mut found = Vec::new();
    for folder in expand_glob(folder) {
        let Ok(entries) = std::fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten() {
            let entry_name = entry.file_name();
            let entry_name = entry_name.to_string_lossy();
            let is_hidden = entry_name.starts_with('.') && !name.starts_with('.');
            if !is_hidden && matches_glob(name.as_bytes(), entry_name.as_bytes()) {
                found.push(entry.path());
            }
        }
    }
    found.sort_by(|left, right| {
        let (left, right) = (left.to_string_lossy(), right.to_string_lossy());
        left.as_bytes().cmp(right.as_bytes())
    });
    found
}

/// The patterns of a `Host` line; `None` for a condition that only ssh itself can judge.
type Condition = Option<Vec<String>>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Setting {
    HostName,
    Port,
    /// A file that was not read may set anything.
    Any,
}

struct Rule {
    conditions: Vec<Condition>,
    setting: Setting,
    value: Option<String>,
}

fn matches_patterns(alias: &str, patterns: &[String]) -> bool {
    let mut is_matched = false;
    for pattern in patterns {
        let (is_negated, pattern) = match pattern.strip_prefix('!') {
            Some(pattern) => (true, pattern),
            None => (false, pattern.as_str()),
        };
        if matches_glob(pattern.as_bytes(), alias.as_bytes()) {
            if is_negated {
                return false;
            }
            is_matched = true;
        }
    }
    is_matched
}

enum Value<'a> {
    Unset,
    Uncertain,
    Known(&'a str),
}

#[derive(Default)]
struct Config {
    aliases: Vec<String>,
    rules: Vec<Rule>,
    visited: HashSet<PathBuf>,
}

impl Config {
    fn read(&mut self, path: &Path, home: &Path, inherited: &[Condition]) {
        let path = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
        if self.visited.contains(&path) {
            // Its rules would hold under other conditions this time.
            self.push(inherited, Setting::Any, None);
            return;
        }
        let Ok(bytes) = std::fs::read(&path) else {
            return;
        };
        self.visited.insert(path);
        let everywhere = || Some(vec!["*".to_owned()]);
        let mut conditions = inherited.to_vec();
        conditions.push(everywhere());
        for line in String::from_utf8_lossy(&bytes).split('\n') {
            let Some(Line {
                directive,
                arguments,
            }) = parse_line(line)
            else {
                continue;
            };
            let only = || match arguments.as_deref() {
                Some([only]) => Some(only.clone()),
                _ => None,
            };
            match directive.as_str() {
                "host" => {
                    for alias in arguments.iter().flatten() {
                        let is_name = !alias.is_empty() && !is_pattern(alias);
                        if is_name && !self.aliases.contains(alias) {
                            self.aliases.push(alias.clone());
                        }
                    }
                    conditions.truncate(inherited.len());
                    conditions.push(arguments);
                }
                "match" => {
                    conditions.truncate(inherited.len());
                    conditions.push(None);
                }
                "hostname" => self.push(&conditions, Setting::HostName, only()),
                "port" => {
                    let port = only().and_then(|port| port.parse::<u16>().ok());
                    let port = port.filter(|port| *port > 0).map(|port| port.to_string());
                    self.push(&conditions, Setting::Port, port);
                }
                "include" => match &arguments {
                    None => self.push(&conditions, Setting::Any, None),
                    Some(patterns) => {
                        for pattern in patterns {
                            self.include(pattern, home, &conditions);
                        }
                    }
                },
                _ => {}
            }
        }
    }

    fn include(&mut self, pattern: &str, home: &Path, conditions: &[Condition]) {
        let in_home = pattern
            .strip_prefix('~')
            .filter(|rest| rest.is_empty() || rest.starts_with(['/', '\\']));
        let is_unknown = pattern.contains(['%', '['])
            || pattern.contains("${")
            || (pattern.starts_with('~') && in_home.is_none());
        if is_unknown {
            self.push(conditions, Setting::Any, None);
            return;
        }
        let pattern = match in_home {
            Some(rest) => home.join(rest.trim_start_matches(['/', '\\'])),
            // An absolute pattern replaces the folder.
            None => home.join(".ssh").join(pattern),
        };
        for path in expand_glob(&pattern) {
            self.read(&path, home, conditions);
        }
    }

    fn push(&mut self, conditions: &[Condition], setting: Setting, value: Option<String>) {
        self.rules.push(Rule {
            conditions: conditions.to_vec(),
            setting,
            value,
        });
    }

    /// The first value counts, and one that is uncertain hides those after it.
    fn value(&self, alias: &str, setting: Setting) -> Value<'_> {
        for rule in &self.rules {
            let mut known = rule.conditions.iter().flatten();
            if (rule.setting != Setting::Any && rule.setting != setting)
                || !known.all(|patterns| matches_patterns(alias, patterns))
            {
                continue;
            }
            return match &rule.value {
                Some(value) if rule.conditions.iter().all(Option::is_some) => Value::Known(value),
                _ => Value::Uncertain,
            };
        }
        Value::Unset
    }

    fn hostname(&self, alias: &str) -> Option<String> {
        let Value::Known(name) = self.value(alias, Setting::HostName) else {
            return None;
        };
        let has_other_token = name.replace("%h", "").contains(['%', '$']);
        (!has_other_token).then(|| name.replace("%h", alias))
    }

    /// `None` is any port.
    fn port(&self, alias: &str) -> Option<u16> {
        match self.value(alias, Setting::Port) {
            Value::Unset => Some(22),
            Value::Uncertain => None,
            Value::Known(port) => port.parse().ok(),
        }
    }
}

/// The names in a `known_hosts` file, with the port where it is not the usual one.
fn known_hosts(text: &str) -> Vec<(String, Option<u16>)> {
    let mut hosts = BTreeSet::new();
    for line in text.lines().map(str::trim) {
        let mut words = line.split_whitespace();
        let mut names = words.next().unwrap_or_default();
        if names == "@cert-authority" {
            names = words.next().unwrap_or_default();
        }
        if names.is_empty() || names.starts_with(['#', '|', '@']) {
            continue;
        }
        for name in names.split(',') {
            let bracketed = name
                .strip_prefix('[')
                .and_then(|rest| rest.split_once("]:"));
            let (name, port) = match bracketed {
                Some((name, port)) => match port.parse::<u16>() {
                    Ok(port) if port > 0 => (name, Some(port)),
                    _ => continue,
                },
                None => match name.split_once(':') {
                    // More than one colon is an IPv6 address.
                    Some((host, rest)) if !rest.contains(':') => (host, None),
                    _ => (name, None),
                },
            };
            if !name.is_empty() && !is_pattern(name) {
                hosts.insert((name.to_owned(), port));
            }
        }
    }
    hosts.into_iter().collect()
}

/// Every computer of `~/.ssh/config`, and those of `known_hosts` that it does not name.
pub fn discover_ssh_hosts(home: &Path) -> Vec<SshHost> {
    if home.as_os_str().is_empty() {
        return Vec::new();
    }
    let mut config = Config::default();
    config.read(&home.join(".ssh").join("config"), home, &[]);
    let mut configured: Vec<(String, Option<u16>)> = Vec::new();
    let mut hosts = Vec::new();
    for alias in &config.aliases {
        let (hostname, port) = (config.hostname(alias), config.port(alias));
        for name in [Some(alias), hostname.as_ref()].into_iter().flatten() {
            configured.push((name.to_lowercase(), port));
        }
        hosts.push(SshHost {
            alias: alias.clone(),
            hostname: hostname.unwrap_or_else(|| alias.clone()),
            port: None,
            source: SshHostSource::Config,
        });
    }
    let known = std::fs::read(home.join(".ssh").join("known_hosts")).unwrap_or_default();
    for (hostname, port) in known_hosts(&String::from_utf8_lossy(&known)) {
        let name = hostname.to_lowercase();
        // An entry without a port is reached as `ssh <host>`, where the config's own port counts.
        let is_configured = configured.iter().any(|(configured, at)| {
            *configured == name && (port.is_none() || at.is_none() || *at == port)
        });
        if !is_configured {
            hosts.push(SshHost {
                alias: hostname.clone(),
                hostname,
                port,
                source: SshHostSource::KnownHosts,
            });
        }
    }
    hosts.sort_by(|left, right| locale_compare(&left.alias, &right.alias));
    hosts
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    struct Home(PathBuf);

    impl Home {
        fn new(name: &str, files: &[(&str, &str)]) -> Self {
            let folder = format!("ortres ssh hosts {name} {}", std::process::id());
            let home = Self(std::env::temp_dir().join(folder));
            for (path, text) in files {
                let path = home.0.join(path);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, text).unwrap();
            }
            home
        }

        fn hosts(&self) -> Vec<(String, String, Option<u16>)> {
            let hosts = discover_ssh_hosts(&self.0);
            hosts
                .into_iter()
                .map(|host| (host.alias, host.hostname, host.port))
                .collect()
        }
    }

    impl Drop for Home {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn row(alias: &str, hostname: &str, port: Option<u16>) -> (String, String, Option<u16>) {
        (alias.to_owned(), hostname.to_owned(), port)
    }

    #[test]
    fn revoked_and_unknown_marker_hosts_are_skipped_but_cert_authority_hosts_remain() {
        let home = Home::new(
            "markers",
            &[(
                ".ssh/known_hosts",
                "ok.example.com ssh-ed25519 AAAA\n@cert-authority ca.example.com ssh-ed25519 AAAA\n@cert-authority @cert-authority double.example.com ssh-ed25519 AAAA\n@revoked revoked.example.com ssh-ed25519 AAAA\n@bogus bogus.example.com ssh-ed25519 AAAA\n",
            )],
        );
        assert_eq!(
            home.hosts(),
            [
                SshHost {
                    alias: "ca.example.com".to_owned(),
                    hostname: "ca.example.com".to_owned(),
                    port: None,
                    source: SshHostSource::KnownHosts,
                },
                SshHost {
                    alias: "ok.example.com".to_owned(),
                    hostname: "ok.example.com".to_owned(),
                    port: None,
                    source: SshHostSource::KnownHosts,
                },
            ]
        );
    }

    #[test]
    fn a_computer_without_ssh_settings_names_no_hosts() {
        assert_eq!(Home::new("none", &[]).hosts(), []);
        // A folder in the place of the file cannot be read.
        let odd = Home::new("odd", &[(".ssh/config/x", ""), (".ssh/known_hosts/x", "")]);
        assert_eq!(odd.hosts(), []);
    }

    #[test]
    fn hosts_come_from_the_config_its_includes_and_known_hosts() {
        let home = Home::new(
            "files",
            &[
                (
                    ".ssh/config",
                    "Host devbox devbox-admin\n  HostName 'devbox.example.com'\nHost=equalsbox\nHost *\nInclude=config.d/*.conf\nInclude teams/*/*.conf\nInclude ~/other.conf\n",
                ),
                (
                    ".ssh/config.d/team.conf",
                    "Host staging\r\n  HostName %h.example.com\r\nHost *\r\n",
                ),
                (".ssh/config.d/.old.conf", "Host gone\n"),
                (".ssh/teams/one/hosts.conf", "Host fixture\n"),
                ("other.conf", "Host \"two words\" # note\n"),
                (
                    ".ssh/known_hosts",
                    "devbox.example.com ssh-ed25519 AAAA\nSTAGING.example.com ssh-ed25519 AAAA\nknown.example.com,10.0.0.9 ssh-ed25519 AAAA\n|1|hashed|entry ssh-ed25519 AAAA\n[bastion.example.com]:2222 ssh-ed25519 AAAA\n@cert-authority *.example.com ssh-ed25519 AAAA\n",
                ),
            ],
        );
        assert_eq!(
            home.hosts(),
            [
                row("10.0.0.9", "10.0.0.9", None),
                row("bastion.example.com", "bastion.example.com", Some(2222)),
                row("devbox", "devbox.example.com", None),
                row("devbox-admin", "devbox.example.com", None),
                row("equalsbox", "equalsbox", None),
                row("fixture", "fixture", None),
                row("known.example.com", "known.example.com", None),
                row("staging", "staging.example.com", None),
                row("two words", "two words", None),
            ]
        );
    }

    #[test]
    fn a_hostname_that_only_ssh_can_tell_is_left_out() {
        let home = Home::new(
            "uncertain",
            &[(
                ".ssh/config",
                "Host WORK*\n  HostName upper.example.com\nHost work !prod p*\nHost prod\n  HostName $NAME\nMatch originalhost matched\n  HostName first.example.com\nHost matched\n  HostName second.example.com\nHost odd\n  Include [ab].conf\n  HostName later.example.com\n",
            )],
        );
        let names = ["matched", "odd", "prod", "work"];
        assert_eq!(home.hosts(), names.map(|name| row(name, name, None)));
    }

    #[test]
    fn the_port_of_an_alias_decides_which_known_host_it_is() {
        let home = Home::new(
            "ports",
            &[
                (
                    ".ssh/config",
                    "Host box\n  HostName box.example.com\n  Port 2200\n",
                ),
                (
                    ".ssh/known_hosts",
                    "[box.example.com]:2200 k\n[box.example.com]:2300 k\nbox.example.com k\n",
                ),
            ],
        );
        assert_eq!(
            home.hosts(),
            [
                row("box", "box.example.com", None),
                row("box.example.com", "box.example.com", Some(2300)),
            ]
        );
    }

    #[test]
    fn files_that_include_each_other_are_read_once() {
        let home = Home::new(
            "loop",
            &[
                (".ssh/config", "Host one\nInclude more\n"),
                (".ssh/more", "Host two\nInclude config\n"),
            ],
        );
        assert_eq!(
            home.hosts(),
            [row("one", "one", None), row("two", "two", None)]
        );
    }

    #[test]
    fn a_question_mark_takes_one_byte() {
        for (pattern, text, matches) in [
            ("svc?x", "svc1x", true),
            ("svc?x", "svc\u{f8}x", false),
            ("svc??x", "svc\u{f8}x", true),
            ("*a*b", "xxaxxb", true),
            ("*a*b", "xxaxxbc", false),
            ("", "a", false),
        ] {
            let found = matches_glob(pattern.as_bytes(), text.as_bytes());
            assert_eq!(found, matches, "{pattern} {text}");
        }
    }

    #[test]
    fn quotes_and_escapes_are_read_as_ssh_reads_them() {
        let read = |line: &str| parse_line(line).map(|line| (line.directive, line.arguments));
        let words = |words: &[&str]| Some(words.iter().map(|it| (*it).to_owned()).collect());
        assert_eq!(
            read("  HostName = a\\ b 'c d'\"e\" # f"),
            Some(("hostname".to_owned(), words(&["a b", "c de"])))
        );
        assert_eq!(
            read("Host a#b \"\""),
            Some(("host".to_owned(), words(&["a#b", ""])))
        );
        assert_eq!(read("Host \"a"), Some(("host".to_owned(), None)));
        assert_eq!(read("   "), None);
    }
}
