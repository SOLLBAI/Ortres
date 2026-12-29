//! Reads a command line as effect/cli does (`internal/lexer.ts`, `internal/parser.ts` and
//! `CliError.ts` of effect), with its messages.

use std::collections::{BTreeMap, VecDeque};
use std::sync::LazyLock;
use std::time::Duration;

use ortres_shared::js_text::js_trim;
use regex::Regex;
use reqwest::Url;

use super::spec::{Check, Command, Flag, GLOBAL_FLAGS, Kind, ROOT, help};

/// `MAX_TTL_MS` of auth/cli_channel.rs, which refuses a longer one.
const MAX_DURATION_MS: f64 = 100.0 * 366.0 * 24.0 * 60.0 * 60.0 * 1000.0;

/// Every value in it fits its flag.
#[derive(Debug, PartialEq, Eq)]
pub struct Invocation {
    /// Without `t3`, so nothing for `t3` alone.
    pub path: Vec<&'static str>,
    pub flags: BTreeMap<&'static str, Vec<String>>,
    pub arguments: Vec<String>,
}

impl Invocation {
    pub fn flag(&self, name: &str) -> Option<&str> {
        self.flags.get(name)?.first().map(String::as_str)
    }

    pub fn all(&self, name: &str) -> &[String] {
        self.flags.get(name).map_or(&[], Vec::as_slice)
    }

    pub fn is_on(&self, name: &str) -> bool {
        self.flag(name).and_then(boolean) == Some(true)
    }

    pub fn duration(&self, name: &str) -> Option<Duration> {
        duration(self.flag(name)?)
    }

    pub fn port(&self, name: &str) -> Option<u16> {
        port(number(self.flag(name)?)?)
    }

    pub fn argument(&self, index: usize) -> &str {
        self.arguments.get(index).map_or("", String::as_str)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Parsed {
    Run(Invocation),
    Help(String),
    Version,
    Refused { help: String, errors: Vec<String> },
}

#[derive(Debug, Clone)]
enum Token {
    Value(String),
    Option(OptionToken),
}

#[derive(Debug, Clone)]
struct OptionToken {
    name: String,
    raw: String,
    value: Option<String>,
    is_long: bool,
}

static NEGATIVE_NUMBER: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^-(?:[0-9]+\.?[0-9]*|\.[0-9]+)(?:[eE][+-]?[0-9]+)?$").ok());

fn is_negative_number(text: &str) -> bool {
    NEGATIVE_NUMBER
        .as_ref()
        .is_some_and(|pattern| pattern.is_match(text))
}

fn lex(args: &[String]) -> VecDeque<Token> {
    let mut tokens = VecDeque::new();
    for arg in args {
        if !arg.starts_with('-') || arg == "-" || is_negative_number(arg) {
            tokens.push_back(Token::Value(arg.clone()));
        } else if let Some(long) = arg.strip_prefix("--") {
            let (name, value) = match long.split_once('=') {
                Some((name, value)) => (name, Some(value.to_owned())),
                None => (long, None),
            };
            tokens.push_back(if name.is_empty() {
                Token::Value(arg.clone())
            } else {
                Token::Option(OptionToken {
                    name: name.to_owned(),
                    raw: arg.clone(),
                    value,
                    is_long: true,
                })
            });
        } else {
            let (letters, value) = match arg[1..].split_once('=') {
                Some((letters, value)) => (letters, Some(value.to_owned())),
                None => (&arg[1..], None),
            };
            let last = letters.chars().count().saturating_sub(1);
            for (index, letter) in letters.chars().enumerate() {
                tokens.push_back(Token::Option(OptionToken {
                    name: letter.to_string(),
                    raw: format!("-{letter}"),
                    value: value.clone().filter(|_| index == last),
                    is_long: false,
                }));
            }
        }
    }
    tokens
}

/// The flag that a token names, and whether it is its `--no-` form.
fn resolve(token: &OptionToken, flags: &'static [Flag]) -> Option<(&'static Flag, bool)> {
    let name = token.name.as_str();
    if let Some(flag) = flags.iter().find(|flag| flag.name == name) {
        return Some((flag, false));
    }
    let negated = name.strip_prefix("no-").filter(|_| token.is_long);
    if let Some(flag) = negated.and_then(|name| {
        let mut flags = flags.iter();
        flags.find(|flag| flag.name == name && flag.kind == Kind::Boolean)
    }) {
        return Some((flag, true));
    }
    let flag = flags.iter().find(|flag| flag.alias == Some(name))?;
    Some((flag, false))
}

fn next_value(tokens: &mut VecDeque<Token>, is_wanted: impl Fn(&str) -> bool) -> Option<String> {
    let next = tokens.pop_front_if(|token| matches!(token, Token::Value(text) if is_wanted(text)));
    match next? {
        Token::Value(text) => Some(text),
        Token::Option(_) => None,
    }
}

fn invalid_flag(name: &str, value: &str, expected: &str) -> String {
    let expected = expectation(expected);
    if value.is_empty() {
        format!("Missing value for flag --{name}. {expected}")
    } else {
        format!("Invalid value for flag --{name}: \"{value}\". {expected}")
    }
}

fn expectation(expected: &str) -> String {
    if expected.starts_with("Expected ") {
        expected.to_owned()
    } else {
        format!("Expected: {expected}")
    }
}

/// The value of a flag, from its token or the ones after it.
fn consume(
    token: &OptionToken,
    flag: &Flag,
    is_negated: bool,
    rest: &mut VecDeque<Token>,
) -> Result<String, String> {
    let literal = |text: &str| boolean(text).is_some();
    if is_negated {
        return match token.value.clone().or_else(|| next_value(rest, literal)) {
            None => Ok("false".to_owned()),
            Some(value) => Err(invalid_flag(
                flag.name,
                &value,
                &format!(
                    "omit the value and use {} by itself to set --{} to false",
                    token.raw, flag.name
                ),
            )),
        };
    }
    if let Some(value) = &token.value {
        return Ok(value.clone());
    }
    let missing = |expected: &str| invalid_flag(flag.name, "", expected);
    match flag.kind {
        Kind::Boolean => Ok(next_value(rest, literal).unwrap_or_else(|| "true".to_owned())),
        Kind::Integer => next_value(rest, |_| true).ok_or_else(|| missing("integer")),
        Kind::Text => next_value(rest, |_| true).ok_or_else(|| missing("string")),
        Kind::Choice(choices) => {
            next_value(rest, |_| true).ok_or_else(|| missing(&choices.join(" | ")))
        }
    }
}

type Values = BTreeMap<&'static str, Vec<String>>;

/// Takes the global flags out of `tokens`, wherever they are.
fn take_global_flags(mut tokens: VecDeque<Token>) -> (VecDeque<Token>, Values, Vec<String>) {
    let mut command = &ROOT;
    let mut awaits_command = true;
    let (mut rest, mut values, mut errors) = (VecDeque::new(), Values::new(), Vec::new());
    while let Some(token) = tokens.pop_front() {
        match &token {
            Token::Value(word) => {
                match command.subcommand(word).filter(|_| awaits_command) {
                    Some(subcommand) => command = subcommand,
                    None => awaits_command = false,
                }
                rest.push_back(token);
            }
            Token::Option(option) => {
                if let Some((flag, is_negated)) = resolve(option, command.flags) {
                    let before = tokens.front().cloned();
                    let left = tokens.len();
                    let _ = consume(option, flag, is_negated, &mut tokens);
                    rest.push_back(token);
                    rest.extend(before.filter(|_| tokens.len() < left));
                } else if let Some((flag, is_negated)) = resolve(option, &GLOBAL_FLAGS) {
                    match consume(option, flag, is_negated, &mut tokens) {
                        Ok(value) => values.entry(flag.name).or_default().push(value),
                        Err(error) => errors.push(error),
                    }
                } else {
                    rest.push_back(token);
                }
            }
        }
    }
    (rest, values, errors)
}

fn distance(left: &str, right: &str) -> usize {
    let right: Vec<char> = right.chars().collect();
    let mut row: Vec<usize> = (0..=right.len()).collect();
    for (index, from) in left.chars().enumerate() {
        let mut diagonal = row[0];
        row[0] = index + 1;
        for (column, to) in right.iter().enumerate() {
            let above = row[column + 1];
            row[column + 1] = (above + 1)
                .min(row[column] + 1)
                .min(diagonal + usize::from(from != *to));
            diagonal = above;
        }
    }
    row[right.len()]
}

fn suggestions(input: &str, candidates: Vec<String>, dash: bool) -> String {
    let near = candidates
        .into_iter()
        .map(|candidate| (distance(input, &candidate), candidate))
        .filter(|(distance, _)| *distance <= 2);
    let near: Vec<_> = near.collect();
    let Some(nearest) = near.iter().map(|(distance, _)| *distance).min() else {
        return String::new();
    };
    let lines = near
        .iter()
        .filter(|(distance, _)| *distance == nearest)
        .map(|(_, name)| match (dash, name.chars().count()) {
            (false, _) => name.clone(),
            (true, 1) => format!("-{name}"),
            (true, _) => format!("--{name}"),
        });
    let lines: Vec<_> = lines.collect();
    format!("\n\n  Did you mean this?\n    {}", lines.join("\n    "))
}

fn unrecognized(token: &OptionToken, command: &Command, path: &[&str]) -> String {
    let mut names = Vec::new();
    for flag in command.flags {
        names.push(flag.name.to_owned());
        if flag.kind == Kind::Boolean {
            names.push(format!("no-{}", flag.name));
        }
        names.extend(flag.alias.map(str::to_owned));
    }
    let dashes = if token.is_long { "--" } else { "-" };
    format!(
        "Unrecognized flag: {dashes}{} in command {}{}",
        token.name,
        path.join(" "),
        suggestions(&token.name, names, true)
    )
}

pub fn parse(args: &[String]) -> Parsed {
    let end = args.iter().position(|arg| arg == "--");
    let (options, operands) = match end {
        Some(end) => (&args[..end], &args[end + 1..]),
        None => (args, &[][..]),
    };
    let (mut tokens, global, mut errors) = take_global_flags(lex(options));

    let mut command = &ROOT;
    let mut path = vec![ROOT.name];
    let mut awaits_command = true;
    let mut flags = Values::new();
    let mut arguments = Vec::new();
    let mut found = Vec::new();
    while let Some(token) = tokens.pop_front() {
        match token {
            Token::Value(word) => {
                if awaits_command {
                    if let Some(subcommand) = command.subcommand(&word) {
                        command = subcommand;
                        path.push(subcommand.name);
                        flags.clear();
                        continue;
                    }
                    awaits_command = false;
                    if !command.subcommands.is_empty() && command.arguments.is_empty() {
                        let names = command.subcommands.iter();
                        let names = names.filter(|command| command.is_listed);
                        let names = names.map(|command| command.name.to_owned()).collect();
                        found.push(format!(
                            "Unknown subcommand \"{word}\" for \"{}\"{}",
                            path.join(" "),
                            suggestions(&word, names, false)
                        ));
                    }
                }
                arguments.push(word);
            }
            Token::Option(option) => match resolve(&option, command.flags) {
                None => found.push(unrecognized(&option, command, &path)),
                Some((flag, is_negated)) => match consume(&option, flag, is_negated, &mut tokens) {
                    Ok(value) => flags.entry(flag.name).or_default().push(value),
                    Err(error) => found.push(error),
                },
            },
        }
    }
    arguments.extend_from_slice(operands);

    let refused = |errors| Parsed::Refused {
        help: help(command, &path),
        errors,
    };
    if !errors.is_empty() {
        errors.extend(found);
        return refused(errors);
    }
    if global.contains_key("help") {
        return Parsed::Help(help(command, &path));
    }
    if global.contains_key("version") {
        return Parsed::Version;
    }
    if !found.is_empty() {
        return refused(found);
    }
    if !command.subcommands.is_empty() && !command.runs_alone && arguments.is_empty() {
        return Parsed::Help(help(command, &path));
    }
    let checked =
        check(command, &flags, &arguments).and_then(|()| check_flags(&GLOBAL_FLAGS, &global));
    if let Err(error) = checked {
        return refused(vec![error]);
    }
    flags.extend(global);
    Parsed::Run(Invocation {
        path: path.split_off(1),
        flags,
        arguments,
    })
}

fn check(command: &Command, flags: &Values, arguments: &[String]) -> Result<(), String> {
    check_flags(command.flags, flags)?;
    for (index, argument) in command.arguments.iter().enumerate() {
        match arguments.get(index) {
            None if argument.required => {
                return Err(format!("Missing required argument: {}", argument.name));
            }
            None => {}
            Some(value) => check_value(argument.check, value).map_err(|expected| {
                format!(
                    "Invalid value for argument <{}>: \"{value}\". {}",
                    argument.name,
                    expectation(&expected)
                )
            })?,
        }
    }
    let extra = arguments.get(command.arguments.len()..).unwrap_or_default();
    if extra.is_empty() {
        return Ok(());
    }
    let quoted: Vec<_> = extra
        .iter()
        .map(|value| serde_json::Value::from(value.as_str()).to_string())
        .collect();
    let noun = if extra.len() == 1 {
        "argument"
    } else {
        "arguments"
    };
    Err(format!(
        "Unexpected positional {noun}: {}",
        quoted.join(", ")
    ))
}

fn check_flags(flags: &[Flag], values: &Values) -> Result<(), String> {
    for flag in flags {
        let values = values.get(flag.name).map_or(&[][..], Vec::as_slice);
        if values.len() > 1 && !flag.repeats {
            let given = format!("{} occurrences", values.len());
            return Err(invalid_flag(flag.name, &given, "at most 1 value"));
        }
        for value in values {
            check_kind(flag.kind, value)
                .and_then(|()| check_value(flag.check, value))
                .map_err(|expected| invalid_flag(flag.name, value, &expected))?;
        }
    }
    Ok(())
}

fn check_kind(kind: Kind, value: &str) -> Result<(), String> {
    let quoted = |choices: &[&str]| {
        let quoted: Vec<_> = choices
            .iter()
            .map(|choice| format!("\"{choice}\""))
            .collect();
        quoted.join(" | ")
    };
    match kind {
        Kind::Text => Ok(()),
        Kind::Boolean if boolean(value).is_some() => Ok(()),
        Kind::Boolean => Err(format!("Expected {}", quoted(&BOOLEANS))),
        Kind::Integer => match number(value) {
            None => Err("Expected a string representing a finite number".to_owned()),
            Some(number) if number.fract() != 0.0 => Err("Expected an integer".to_owned()),
            Some(_) => Ok(()),
        },
        Kind::Choice(choices) if choices.contains(&value) => Ok(()),
        Kind::Choice(choices) => Err(quoted(choices)),
    }
}

fn check_value(check: Check, value: &str) -> Result<(), String> {
    let (is_valid, problem) = match check {
        Check::Any => (true, ""),
        Check::Port => (
            number(value).and_then(port).is_some(),
            "Expected a value between 1 and 65535",
        ),
        Check::Url => (Url::parse(value).is_ok(), "Expected a valid URL string"),
        Check::HttpUrl => match Url::parse(value) {
            Err(_) => (false, "Expected a valid URL string"),
            Ok(url) => (
                matches!(url.scheme(), "http" | "https"),
                "Expected an http:// or https:// URL",
            ),
        },
        Check::Duration => (
            duration(value).is_some(),
            "Invalid duration. Use values like 5m, 1h, 30d, or 15 minutes.",
        ),
        Check::NonBlank => (!js_trim(value).is_empty(), "Expected a non-blank string"),
    };
    if is_valid {
        Ok(())
    } else {
        Err(format!("Schema validation failed: {problem}"))
    }
}

const BOOLEANS: [&str; 10] = [
    "true", "yes", "on", "1", "y", "false", "no", "off", "0", "n",
];

pub fn boolean(text: &str) -> Option<bool> {
    let index = BOOLEANS.iter().position(|literal| *literal == text)?;
    Some(index < 5)
}

/// Rust reads words such as `inf` as numbers too.
fn number(text: &str) -> Option<f64> {
    let is_plain = text
        .bytes()
        .all(|byte| byte.is_ascii_digit() || b"+-.eE".contains(&byte));
    let number: f64 = text.parse().ok().filter(|_| is_plain)?;
    number.is_finite().then_some(number)
}

fn port(number: f64) -> Option<u16> {
    (number.fract() == 0.0 && (1.0..=65535.0).contains(&number)).then_some(number as u16)
}

/// `DurationFromString` of cli/config.ts, up to what a server takes.
fn duration(text: &str) -> Option<Duration> {
    static SHORT: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r"^(?i)([0-9]+)(ms|s|m|h|d|w)$").ok());
    static LONG: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(
            r"^([0-9]+(?:\.[0-9]+)?)\s+(nanos?|micros?|millis?|seconds?|minutes?|hours?|days?|weeks?)$",
        )
        .ok()
    });
    let text = js_trim(text);
    let short = SHORT.as_ref()?.captures(text);
    let found = short.or_else(|| LONG.as_ref()?.captures(text))?;
    let unit = found[2].to_ascii_lowercase();
    let milliseconds = match unit.as_str() {
        "nano" | "nanos" => 0.000_001,
        "micro" | "micros" => 0.001,
        "ms" | "milli" | "millis" => 1.0,
        "s" | "second" | "seconds" => 1000.0,
        "m" | "minute" | "minutes" => 60_000.0,
        "h" | "hour" | "hours" => 3_600_000.0,
        "d" | "day" | "days" => 86_400_000.0,
        _ => 604_800_000.0,
    };
    let total = (found[1].parse::<f64>().ok()? * milliseconds).round();
    (total <= MAX_DURATION_MS).then(|| Duration::from_millis(total as u64))
}
