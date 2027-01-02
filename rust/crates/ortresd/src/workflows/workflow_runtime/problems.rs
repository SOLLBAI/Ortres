//! The naming of definition files, what a load error says, and what is wrong between files.

use std::sync::LazyLock;

use regex::Regex;

use super::super::workflow::ask_kinds::engine_tag;
use super::super::workflows::UnfinishedRun;
use super::{Definition, WorkflowDefinitionProblem, WorkflowDefinitionsLoadError};

/// `new Map`: keys keep the place they were first set at, which messages and the choice between two
/// new files go by.
#[derive(Clone)]
pub(super) struct OrderedMap<V>(Vec<(String, V)>);

impl<V> Default for OrderedMap<V> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<V> OrderedMap<V> {
    pub(super) fn get(&self, key: &str) -> Option<&V> {
        (self.0.iter())
            .find(|(known, _)| known == key)
            .map(|(_, value)| value)
    }

    pub(super) fn has(&self, key: &str) -> bool {
        self.get(key).is_some()
    }

    pub(super) fn set(&mut self, key: &str, value: V) {
        match self.0.iter_mut().find(|(known, _)| known == key) {
            Some(entry) => entry.1 = value,
            None => self.0.push((key.to_owned(), value)),
        }
    }

    pub(super) fn delete(&mut self, key: &str) {
        self.0.retain(|(known, _)| known != key);
    }

    pub(super) fn clear(&mut self) {
        self.0.clear();
    }

    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = (&String, &V)> {
        self.0.iter().map(|(key, value)| (key, value))
    }

    pub(super) fn keys(&self) -> impl Iterator<Item = &String> {
        self.0.iter().map(|(key, _)| key)
    }

    pub(super) fn values(&self) -> impl Iterator<Item = &V> {
        self.0.iter().map(|(_, value)| value)
    }
}

/// `DEFINITION_FILE`: a leading dot is how a file is kept out. One name in the folder, never a
/// path: the name is also the key a save and a removal go by.
pub(super) fn is_definition_file(name: &str) -> bool {
    static PATTERN: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_][0-9A-Za-z_.-]*\.(ts|mts|js|mjs)$").ok());
    PATTERN
        .as_ref()
        .is_some_and(|pattern| pattern.is_match(name))
}

/// A code file that the naming leaves out, though no leading dot says to.
pub(super) fn is_code_file(name: &str) -> bool {
    static PATTERN: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r"^[^.].*\.(ts|mts|js|mjs)$").ok());
    PATTERN
        .as_ref()
        .is_some_and(|pattern| pattern.is_match(name))
}

/// `loadProblem`: with the line of `file` the error points at, when it names one.
pub(super) fn load_problem(
    error: &WorkflowDefinitionsLoadError,
    loaded_from: &str,
    file: &str,
) -> WorkflowDefinitionProblem {
    let name = (loaded_from.split(['\\', '/']).next_back()).unwrap_or(loaded_from);
    // Node names the place as `…/name.ts:12` or `…/name.ts:12:5`, with a `?n` when reloaded.
    let line = (error.stack.split(name)).find_map(line_after);
    WorkflowDefinitionProblem {
        message: error.cause.clone(),
        file: Some(file.to_owned()),
        line,
    }
}

/// `^(?:\?\d+)?:(\d+)`
fn line_after(rest: &str) -> Option<u64> {
    let digits = |text: &str| text.bytes().take_while(u8::is_ascii_digit).count();
    let rest = match rest.strip_prefix('?') {
        Some(query) if digits(query) > 0 => &query[digits(query)..],
        _ => rest,
    };
    let number = rest.strip_prefix(':')?;
    number[..digits(number)].parse().ok()
}

pub(super) struct Problem {
    pub(super) problem: WorkflowDefinitionProblem,
    /// The files that could each be the cause.
    pub(super) files: Vec<String>,
    pub(super) clash: bool,
}

fn tag_of(definition: &impl Definition) -> String {
    engine_tag(definition.name(), definition.version())
}

/// `definitionProblems`: what is wrong between files that each loaded, given the runs that have
/// not ended.
pub(super) fn definition_problems<D: Definition>(
    files: &[(String, Vec<D>)],
    unfinished: &[UnfinishedRun],
    before: &OrderedMap<Vec<D>>,
) -> Vec<Problem> {
    let mut at: OrderedMap<Vec<String>> = OrderedMap::default();
    for (name, definitions) in files {
        for definition in definitions {
            let tag = tag_of(definition);
            let mut names = at.get(&tag).cloned().unwrap_or_default();
            names.push(name.clone());
            at.set(&tag, names);
        }
    }
    let mut waiting: OrderedMap<usize> = OrderedMap::default();
    for run in unfinished {
        let tag = engine_tag(&run.workflow, run.version);
        if !at.has(&tag) {
            let runs = waiting.get(&tag).copied().unwrap_or_default();
            waiting.set(&tag, runs + 1);
        }
    }
    let twice = (at.iter())
        .filter(|(_, names)| names.len() > 1)
        .map(|(tag, names)| {
            let mut distinct: Vec<String> = Vec::new();
            for name in names {
                if !distinct.contains(name) {
                    distinct.push(name.clone());
                }
            }
            Problem {
                problem: WorkflowDefinitionProblem::new(format!(
                    "{tag} is defined twice, in {}. A workflow's name and version name one body.",
                    distinct.join(" and ")
                )),
                files: distinct,
                clash: true,
            }
        });
    let dropped = waiting.iter().map(|(tag, runs)| Problem {
        problem: WorkflowDefinitionProblem::new(format!(
            "{tag} is no longer defined, and {runs} of its runs {} not ended. Keep that version until they end, or cancel them first.",
            if *runs == 1 { "has" } else { "have" }
        )),
        files: (before.iter())
            .filter(|(_, definitions)| definitions.iter().any(|d| tag_of(d) == *tag))
            .map(|(name, _)| name.clone())
            .collect(),
        clash: false,
    });
    twice.chain(dropped).collect()
}
