#![allow(dead_code)]

//! Port of `packages/shared/src/teamWorkflow.ts` lines 1–320 (part 1: shared types, Mermaid
//! parser and workflow planner).
//!
//! Lines 321–597 (`extractMermaidBlock`, `layoutWorkflowNodes`, `validateWorkflow`,
//! `delegationManagers`) live in part 2 (#2121) and are now in workflow_extract.rs.

pub mod workflow_extract;
pub use workflow_extract::{
    DEFAULT_WORKFLOW_LIMITS, WORKFLOW_MAX_ROWS_PER_COLUMN, WorkflowIssue, WorkflowIssueCode,
    WorkflowLimits, WorkflowLink as WorkflowExtractLink, delegation_managers,
    extract_mermaid_block, layout_workflow_nodes, validate_workflow,
};

use std::collections::{BTreeMap, HashSet};
use std::sync::OnceLock;

use icu_normalizer::DecomposingNormalizerBorrowed;
use icu_properties::CodePointMapData;
use icu_properties::props::GeneralCategory;
use regex::Regex;

/// `WorkflowEdgeKind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WorkflowEdgeKind {
    Delegation,
    Dependency,
    Communication,
    Result,
}

impl WorkflowEdgeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Delegation => "delegation",
            Self::Dependency => "dependency",
            Self::Communication => "communication",
            Self::Result => "result",
        }
    }
}

/// `WorkflowEdgeCondition`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WorkflowEdgeCondition {
    Always,
    Success,
    Failure,
    Approval,
}

impl WorkflowEdgeCondition {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Always => "always",
            Self::Success => "success",
            Self::Failure => "failure",
            Self::Approval => "approval",
        }
    }
}

/// `WorkflowNode`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowNode {
    pub id: String,
    pub label: String,
}

/// `WorkflowLink`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowLink {
    pub from: String,
    pub to: String,
    pub kind: WorkflowEdgeKind,
    pub condition: WorkflowEdgeCondition,
    /// `"max 3"` in the link label: the loop through this link repeats at most 3 times.
    pub max_loops: Option<i64>,
    /// The rest of the link label, in the writer's own words: "docs only".
    pub label: Option<String>,
}

/// `ParsedWorkflow`. TS `ReadonlyMap<string, string>` is an ordered `BTreeMap` here.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedWorkflow {
    pub nodes: Vec<WorkflowNode>,
    pub links: Vec<WorkflowLink>,
    /// Node id -> system prompt, from `"%% prompt Node: text"` lines (repeat a line to add more).
    pub prompts: BTreeMap<String, String>,
    pub errors: Vec<String>,
}

/// `WorkflowAgentExport`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowAgentExport {
    pub id: String,
    pub name: String,
    pub instructions: Option<String>,
}

/// `WorkflowEdgeExport`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowEdgeExport {
    pub source: String,
    pub target: String,
    pub kind: WorkflowEdgeKind,
    pub condition: WorkflowEdgeCondition,
    pub max_loops: Option<i64>,
    pub label: Option<String>,
}

/// `MermaidWorkflowPlan`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MermaidWorkflowPlan {
    /// Node id -> existing agent id.
    pub matched: BTreeMap<String, String>,
    /// Nodes with no matching agent; they become new team members.
    pub new_nodes: Vec<WorkflowNode>,
    pub links: Vec<WorkflowLink>,
    pub prompts: BTreeMap<String, String>,
    pub errors: Vec<String>,
}

/// JavaScript `\s` (WhiteSpace + LineTerminator) as a regex character class.
macro_rules! js_space {
    () => {
        r"[\t\n\x0B\x0C\r \x{A0}\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}]"
    };
}

/// `PROMPT_LINE`: `/^\s*%%\s*prompt\s+([A-Za-z0-9_][\w-]*)\s*:\s?(.*)$/i`.
const PROMPT_LINE_PATTERN: &str = concat!(
    r"(?i)^",
    js_space!(),
    r"*%%",
    js_space!(),
    r"*prompt",
    js_space!(),
    r"+([A-Za-z0-9_][A-Za-z0-9_-]*)",
    js_space!(),
    r"*:",
    js_space!(),
    r"?([^\n\r\x{2028}\x{2029}]*)$"
);
/// `CONDITIONS`.
const CONDITIONS: [WorkflowEdgeCondition; 4] = [
    WorkflowEdgeCondition::Always,
    WorkflowEdgeCondition::Success,
    WorkflowEdgeCondition::Failure,
    WorkflowEdgeCondition::Approval,
];
/// `HEADER`: `/^(flowchart|graph)\b/i`.
const HEADER_PATTERN: &str = r"(?i)^(flowchart|graph)(?-u:\b)";
/// `NODE`: id, optional shape with label: A, A[Label], A(Label), A{Label}, A([Label]), A[[Label]],
/// A((Label)). A quoted label may hold any character except a quote, including ()[]{}.
const NODE_PATTERN: &str = concat!(
    r#"^([A-Za-z0-9_][A-Za-z0-9_-]*)"#,
    js_space!(),
    r#"*(?:(?:\[\[|\(\(|\(\[|\[|\(|\{)"#,
    js_space!(),
    r#"*(?:"([^"]*)"|([^\]\)\}"]*?))"#,
    js_space!(),
    r#"*(?:\]\]|\)\)|\]\)|\]|\)|\}))?$"#,
);
/// `ARROW`: arrows, optionally with an inline label.
const ARROW_PATTERN: &str = concat!(
    js_space!(),
    r"*(?:(--|-\.|==)",
    js_space!(),
    r"+([^|>-][^>]*?)",
    js_space!(),
    r"+(-->|\.->|==>)|(<-->|-->|-\.->|==>|---)(?:",
    js_space!(),
    r"*\|([^|]*)\|)?)",
    js_space!(),
    r"*"
);
/// `RESULT_WORDS`.
const RESULT_WORDS_PATTERN: &str =
    r"(?i)\b(report|result|return|repl(y|ies)|answer|hands? back)|kết quả|báo";
/// `DEPENDENCY_WORDS`.
const DEPENDENCY_WORDS_PATTERN: &str =
    r"(?i)\b(then|after|before|waits?|blocks|unblocks|depends)\b|sau đó|chờ";
/// `TALK_WORDS`.
const TALK_WORDS_PATTERN: &str = r"(?i)\b(talks?|chats?|discuss(es)?)\b|trao đổi";

static PROMPT_LINE_RE: OnceLock<Option<Regex>> = OnceLock::new();
static HEADER_RE: OnceLock<Option<Regex>> = OnceLock::new();
static KEYWORD_RE: OnceLock<Option<Regex>> = OnceLock::new();
static NODE_RE: OnceLock<Option<Regex>> = OnceLock::new();
static ARROW_RE: OnceLock<Option<Regex>> = OnceLock::new();
static RESULT_WORDS_RE: OnceLock<Option<Regex>> = OnceLock::new();
static DEPENDENCY_WORDS_RE: OnceLock<Option<Regex>> = OnceLock::new();
static TALK_WORDS_RE: OnceLock<Option<Regex>> = OnceLock::new();
static MAX_LOOPS_RE: OnceLock<Option<Regex>> = OnceLock::new();
static CAP_RE: OnceLock<Option<Regex>> = OnceLock::new();
static KIND_WORDS_RE: OnceLock<Option<Regex>> = OnceLock::new();
static FAIL_RE: OnceLock<Option<Regex>> = OnceLock::new();
static APPROVAL_RE: OnceLock<Option<Regex>> = OnceLock::new();
static SUCCESS_RE: OnceLock<Option<Regex>> = OnceLock::new();
static FENCE_RE: OnceLock<Option<Regex>> = OnceLock::new();
static COMMENT_RE: OnceLock<Option<Regex>> = OnceLock::new();
static WITHOUT_NOTE_RE: OnceLock<Option<Regex>> = OnceLock::new();

fn cached(cell: &'static OnceLock<Option<Regex>>, pattern: &str) -> Option<&'static Regex> {
    cell.get_or_init(|| Regex::new(pattern).ok()).as_ref()
}

fn is_js_space(ch: char) -> bool {
    matches!(
        ch,
        '\u{9}'..='\u{d}'
            | '\u{20}'
            | '\u{a0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
            | '\u{feff}'
    )
}

fn js_trim(value: &str) -> &str {
    value.trim_matches(is_js_space)
}

fn js_trim_end(value: &str) -> &str {
    value.trim_end_matches(is_js_space)
}

/// JS `split(/\r?\n/)`.
fn split_lines(text: &str) -> Vec<&str> {
    text.split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect()
}

/// `kindOfArrow`.
fn kind_of_arrow(arrow: &str, label: Option<&str>) -> WorkflowEdgeKind {
    if arrow.contains('.') {
        return WorkflowEdgeKind::Dependency;
    }
    if arrow.contains('=') {
        return WorkflowEdgeKind::Result;
    }
    if arrow == "---" || arrow == "<-->" {
        return WorkflowEdgeKind::Communication;
    }
    let words = label.unwrap_or("");
    if cached(&RESULT_WORDS_RE, RESULT_WORDS_PATTERN).is_some_and(|regex| regex.is_match(words)) {
        return WorkflowEdgeKind::Result;
    }
    if cached(&DEPENDENCY_WORDS_RE, DEPENDENCY_WORDS_PATTERN)
        .is_some_and(|regex| regex.is_match(words))
    {
        return WorkflowEdgeKind::Dependency;
    }
    if cached(&TALK_WORDS_RE, TALK_WORDS_PATTERN).is_some_and(|regex| regex.is_match(words)) {
        return WorkflowEdgeKind::Communication;
    }
    WorkflowEdgeKind::Delegation
}

/// `maxLoopsOf`: `/\bmax\s*(\d{1,3})\b/i`.
fn max_loops_of(label: Option<&str>) -> Option<i64> {
    let pattern = concat!(r"(?i)\bmax", js_space!(), r"*([0-9]{1,3})(?-u:\b)");
    let regex = cached(&MAX_LOOPS_RE, pattern)?;
    let captures = regex.captures(label.unwrap_or(""))?;
    captures.get(1)?.as_str().parse::<i64>().ok()
}

/// What a link label says besides its kind, its condition and its cap.
fn own_words_of(label: Option<&str>) -> Option<String> {
    let caps = concat!(r"(?i)\bmax", js_space!(), r"*[0-9]{1,3}(?-u:\b)");
    let words = r"(?i)^(?:(?:delegates|reports)(?: to)?|then|talks(?: to| with)?)(?-u:\b)|^(?:success|failure|approval|always)$|(?-u:\b)on (?:success|failure|approval)(?-u:\b)";
    let text = js_trim(label?);
    let text = cached(&CAP_RE, caps)?.replace_all(text, "");
    let text = cached(&KIND_WORDS_RE, words)?.replace_all(js_trim(&text), "");
    let text = text.trim_matches(|c: char| c.is_whitespace() || matches!(c, ',' | ':' | ';' | '"'));
    (!text.is_empty()).then(|| text.to_owned())
}

/// `conditionOf`.
fn condition_of(label: Option<&str>) -> WorkflowEdgeCondition {
    let value = label.unwrap_or("").to_lowercase();
    if cached(&FAIL_RE, r"(?i)\bfail(ure|s|ed)?\b").is_some_and(|regex| regex.is_match(&value)) {
        return WorkflowEdgeCondition::Failure;
    }
    if cached(&APPROVAL_RE, r"(?i)\bapprov(al|ed|es)\b").is_some_and(|regex| regex.is_match(&value))
    {
        return WorkflowEdgeCondition::Approval;
    }
    if cached(&SUCCESS_RE, r"(?i)\bsucce(ss|eds)\b").is_some_and(|regex| regex.is_match(&value)) {
        return WorkflowEdgeCondition::Success;
    }
    let trimmed = js_trim(&value);
    CONDITIONS
        .iter()
        .find(|condition| trimmed == condition.as_str())
        .copied()
        .unwrap_or(WorkflowEdgeCondition::Always)
}

/// `parseNode`: registers or relabels a node in insertion order and returns its id.
fn parse_node(raw: &str, nodes: &mut Vec<WorkflowNode>) -> Option<String> {
    let regex = cached(&NODE_RE, NODE_PATTERN)?;
    let captures = regex.captures(js_trim(raw))?;
    let id = captures.get(1)?.as_str().to_string();
    let label = captures
        .get(2)
        .or_else(|| captures.get(3))
        .map(|matched| js_trim(matched.as_str()).to_string());
    let existing = nodes.iter().position(|node| node.id == id);
    let should_set = match existing {
        None => true,
        Some(index) => label
            .as_deref()
            .is_some_and(|label| !label.is_empty() && nodes[index].label == nodes[index].id),
    };
    if should_set {
        let new_label = label
            .as_deref()
            .filter(|label| !label.is_empty())
            .map(str::to_string)
            .or_else(|| {
                existing
                    .map(|index| nodes[index].label.clone())
                    .filter(|label| !label.is_empty())
            })
            .unwrap_or_else(|| id.clone());
        match existing {
            Some(index) => nodes[index].label = new_label,
            None => nodes.push(WorkflowNode {
                id: id.clone(),
                label: new_label,
            }),
        }
    }
    Some(id)
}

/// `parseWorkflowMermaid`: reads a Mermaid flowchart. A link's label says what it means, "on
/// failure"/"on success"/"on approval" and "max N" set its condition and loop cap; unreadable
/// lines are reported, not fatal.
pub fn parse_workflow_mermaid(source: &str) -> ParsedWorkflow {
    let text = cached(
        &FENCE_RE,
        concat!(
            r"(?im)^```(?:mermaid)?",
            js_space!(),
            r"*|```",
            js_space!(),
            r"*$"
        ),
    )
    .map(|regex| regex.replace_all(source, "").into_owned())
    .unwrap_or_else(|| source.to_string());
    let mut nodes: Vec<WorkflowNode> = Vec::new();
    let mut links: Vec<WorkflowLink> = Vec::new();
    let mut errors: Vec<String> = Vec::new();
    let mut prompts: BTreeMap<String, String> = BTreeMap::new();
    for line in split_lines(&text) {
        let Some(regex) = cached(&PROMPT_LINE_RE, PROMPT_LINE_PATTERN) else {
            continue;
        };
        let Some(captures) = regex.captures(line) else {
            continue;
        };
        let Some(id) = captures.get(1) else {
            continue;
        };
        let Some(value) = captures.get(2) else {
            continue;
        };
        let id = id.as_str().to_string();
        let value = js_trim_end(value.as_str()).to_string();
        match prompts.get(&id) {
            Some(existing) => {
                let combined = format!("{existing}\n{value}");
                prompts.insert(id, combined);
            }
            None => {
                prompts.insert(id, value);
            }
        }
    }
    let comment_regex = cached(&COMMENT_RE, r"%%[^\n\r\x{2028}\x{2029}]*$");
    let statements: Vec<String> = split_lines(&text)
        .into_iter()
        .flat_map(|line| {
            let without_comment = match comment_regex {
                Some(regex) => regex.replace(line, "").into_owned(),
                None => line.to_string(),
            };
            without_comment
                .split(';')
                .map(|statement| js_trim(statement).to_string())
                .collect::<Vec<_>>()
        })
        .filter(|statement| !statement.is_empty())
        .collect();
    let keyword_pattern =
        r"(?i)^(classDef|class|style|linkStyle|subgraph|end|direction|click)(?-u:\b)";
    for statement in statements {
        if cached(&HEADER_RE, HEADER_PATTERN).is_some_and(|regex| regex.is_match(&statement)) {
            continue;
        }
        if cached(&KEYWORD_RE, keyword_pattern).is_some_and(|regex| regex.is_match(&statement)) {
            continue;
        }
        let mut parts: Vec<String> = Vec::new();
        struct ArrowSpec {
            kind: WorkflowEdgeKind,
            condition: WorkflowEdgeCondition,
            max_loops: Option<i64>,
            label: Option<String>,
        }
        let mut arrows: Vec<ArrowSpec> = Vec::new();
        let mut rest = statement.as_str();
        loop {
            let Some(regex) = cached(&ARROW_RE, ARROW_PATTERN) else {
                parts.push(rest.to_string());
                break;
            };
            let Some(captures) = regex.captures(rest) else {
                parts.push(rest.to_string());
                break;
            };
            let Some(whole) = captures.get(0) else {
                parts.push(rest.to_string());
                break;
            };
            parts.push(rest[..whole.start()].to_string());
            let arrow = captures
                .get(3)
                .or_else(|| captures.get(4))
                .map_or("-->", |matched| matched.as_str());
            let label = captures
                .get(2)
                .or_else(|| captures.get(5))
                .map(|matched| matched.as_str());
            let max_loops = max_loops_of(label);
            arrows.push(ArrowSpec {
                kind: kind_of_arrow(arrow, label),
                condition: condition_of(label),
                max_loops,
                label: own_words_of(label),
            });
            rest = &rest[whole.end()..];
        }
        let ids: Vec<Option<String>> = parts
            .iter()
            .map(|part| parse_node(part, &mut nodes))
            .collect();
        if ids.iter().any(Option::is_none) {
            errors.push(statement);
            continue;
        }
        let ids: Vec<String> = ids.into_iter().flatten().collect();
        for (index, arrow) in arrows.into_iter().enumerate() {
            links.push(WorkflowLink {
                from: ids[index].clone(),
                to: ids[index + 1].clone(),
                kind: arrow.kind,
                condition: arrow.condition,
                max_loops: arrow.max_loops,
                label: arrow.label,
            });
        }
    }
    // A prompt can introduce a node the arrows never mention.
    for id in prompts.keys() {
        if !nodes.iter().any(|node| node.id == *id) {
            nodes.push(WorkflowNode {
                id: id.clone(),
                label: id.clone(),
            });
        }
    }
    ParsedWorkflow {
        nodes,
        links,
        prompts,
        errors,
    }
}

fn is_mark(ch: char) -> bool {
    matches!(
        CodePointMapData::<GeneralCategory>::new().get(ch),
        GeneralCategory::NonspacingMark
            | GeneralCategory::SpacingMark
            | GeneralCategory::EnclosingMark
    )
}

/// `mermaidId`: a readable node id from the agent's name ("Kilo Code 3" -> kilo_code_3).
fn mermaid_id(agent: &WorkflowAgentExport, used: &mut HashSet<String>) -> String {
    let decomposed = DecomposingNormalizerBorrowed::new_nfd().normalize(&agent.name);
    let without_marks: String = decomposed.chars().filter(|ch| !is_mark(*ch)).collect();
    let lowered = without_marks.replace(['đ', 'Đ'], "d").to_lowercase();
    let mut slug = String::new();
    for ch in lowered.chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() {
            slug.push(ch);
        } else if !slug.ends_with('_') {
            slug.push('_');
        }
    }
    let slug = slug.trim_matches('_').to_string();
    let base = if slug.is_empty() {
        "member".to_string()
    } else if slug.as_bytes().first().is_some_and(u8::is_ascii_lowercase) {
        slug.clone()
    } else {
        format!("member_{slug}")
    };
    let mut id = base.clone();
    let mut suffix = 2;
    while used.contains(&id) {
        id = format!("{base}_{suffix}");
        suffix += 1;
    }
    used.insert(id.clone());
    id
}

/// `escapeLabel`: Mermaid syntax that the parser reads back, not UI copy.
fn escape_label(label: &str) -> String {
    let replaced: String = label
        .chars()
        .map(|ch| {
            if matches!(ch, '"' | '[' | ']' | '{' | '}' | '(' | ')' | '|') {
                ' '
            } else {
                ch
            }
        })
        .collect();
    let trimmed = js_trim(&replaced);
    if trimmed.is_empty() {
        "agent".to_string()
    } else {
        trimmed.to_string()
    }
}

/// `LINKS`: `(arrow, words)` per kind.
fn link_style(kind: WorkflowEdgeKind) -> (&'static str, &'static [&'static str]) {
    match kind {
        WorkflowEdgeKind::Delegation => ("-->", &["delegates"]),
        WorkflowEdgeKind::Dependency => ("-->", &["then"]),
        WorkflowEdgeKind::Result => ("-->", &["reports", "to"]),
        WorkflowEdgeKind::Communication => ("<-->", &["talks"]),
    }
}

/// `workflowNodeIdMap`: member id -> the Mermaid node id `workflowToMermaid` draws for it.
pub fn workflow_node_id_map(agents: &[WorkflowAgentExport]) -> BTreeMap<String, String> {
    let mut used: HashSet<String> = HashSet::new();
    let mut ids: BTreeMap<String, String> = BTreeMap::new();
    for agent in agents {
        ids.insert(agent.id.clone(), mermaid_id(agent, &mut used));
    }
    ids
}

/// `workflowToMermaid`: writes the agents and links as a Mermaid flowchart (left to right).
pub fn workflow_to_mermaid(agents: &[WorkflowAgentExport], edges: &[WorkflowEdgeExport]) -> String {
    let ids = workflow_node_id_map(agents);
    let mut lines: Vec<String> = vec!["flowchart LR".to_string()];
    for agent in agents {
        let node_id = ids.get(&agent.id).map_or("", String::as_str);
        lines.push(format!("  {node_id}[\"{}\"]", escape_label(&agent.name)));
    }
    for edge in edges {
        let (Some(from), Some(to)) = (ids.get(&edge.source), ids.get(&edge.target)) else {
            continue;
        };
        let (arrow, words) = link_style(edge.kind);
        let mut label_parts: Vec<String> = words.iter().map(|word| (*word).to_string()).collect();
        if edge.condition != WorkflowEdgeCondition::Always {
            label_parts.push(format!("on {}", edge.condition.as_str()));
        }
        let mut label = label_parts.join(" ");
        if let Some(words) = &edge.label {
            label.push_str(&format!(": {}", escape_label(words)));
        }
        let loops = match edge.max_loops {
            Some(max_loops) => format!(", max {max_loops}"),
            None => String::new(),
        };
        lines.push(format!("  {from} {arrow}|{label}{loops}| {to}"));
    }
    for agent in agents {
        let instructions = agent.instructions.as_deref().map(js_trim).unwrap_or("");
        if instructions.is_empty() {
            continue;
        }
        let node_id = ids.get(&agent.id).map_or("", String::as_str);
        for line in split_lines(instructions) {
            lines.push(format!("  %% prompt {node_id}: {line}"));
        }
    }
    lines.join("\n")
}

/// `withoutNote`: `"kilo code 4 (deputy)"` -> `"kilo code 4"`.
fn without_note(label: &str) -> String {
    let pattern = concat!(js_space!(), r"*\([^)]*\)", js_space!(), r"*$");
    match cached(&WITHOUT_NOTE_RE, pattern) {
        Some(regex) => js_trim(&regex.replace(label, "")).to_string(),
        None => js_trim(label).to_string(),
    }
}

/// `USER_NAMES`.
const USER_NAMES: [&str; 5] = ["user", "the user", "team leader", "leader", "người dùng"];

fn is_user_node(node: &WorkflowNode) -> bool {
    let label = without_note(&node.label.trim().to_lowercase());
    USER_NAMES.contains(&label.as_str())
        || USER_NAMES.contains(&node.id.trim().to_lowercase().replace('_', " ").as_str())
}

/// `planMermaidWorkflow`: matches parsed nodes to the team's agents by exported id first, then
/// by a unique name.
pub fn plan_mermaid_workflow(source: &str, agents: &[WorkflowAgentExport]) -> MermaidWorkflowPlan {
    let parsed = parse_workflow_mermaid(source);
    let mut by_name: BTreeMap<String, String> = BTreeMap::new();
    let mut duplicate_names: HashSet<String> = HashSet::new();
    for agent in agents {
        let key = js_trim(&agent.name).to_lowercase();
        match by_name.entry(key.clone()) {
            std::collections::btree_map::Entry::Occupied(_) => {
                duplicate_names.insert(key);
            }
            std::collections::btree_map::Entry::Vacant(slot) => {
                slot.insert(agent.id.clone());
            }
        }
    }
    let unique_by_name = |name: &str| -> Option<String> {
        if duplicate_names.contains(name) {
            None
        } else {
            by_name.get(name).cloned()
        }
    };
    let by_id: HashSet<&str> = agents.iter().map(|agent| agent.id.as_str()).collect();
    let mut used: HashSet<String> = HashSet::new();
    let mut export_ids: BTreeMap<String, String> = BTreeMap::new();
    for agent in agents {
        export_ids.insert(mermaid_id(agent, &mut used), agent.id.clone());
    }
    let mut matched: BTreeMap<String, String> = BTreeMap::new();
    let mut new_nodes: Vec<WorkflowNode> = Vec::new();
    let mut user_nodes: HashSet<String> = HashSet::new();
    for node in &parsed.nodes {
        let label = js_trim(&node.label).to_lowercase();
        let agent_id = export_ids.get(&node.id).cloned().or_else(|| {
            if by_id.contains(node.id.as_str()) {
                Some(node.id.clone())
            } else {
                unique_by_name(&label)
                    .or_else(|| unique_by_name(&without_note(&label)))
                    .or_else(|| unique_by_name(&js_trim(&node.id).to_lowercase()))
            }
        });
        if let Some(agent_id) = agent_id {
            matched.insert(node.id.clone(), agent_id);
        } else if is_user_node(node) {
            user_nodes.insert(node.id.clone());
        } else {
            new_nodes.push(node.clone());
        }
    }
    MermaidWorkflowPlan {
        matched,
        new_nodes,
        links: parsed
            .links
            .into_iter()
            .filter(|link| !user_nodes.contains(&link.from) && !user_nodes.contains(&link.to))
            .collect(),
        prompts: parsed.prompts,
        errors: parsed.errors,
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn node(id: &str, label: &str) -> WorkflowNode {
        WorkflowNode {
            id: id.to_string(),
            label: label.to_string(),
        }
    }

    fn agent(id: &str, name: &str) -> WorkflowAgentExport {
        WorkflowAgentExport {
            id: id.to_string(),
            name: name.to_string(),
            instructions: None,
        }
    }

    fn edge(
        source: &str,
        target: &str,
        kind: WorkflowEdgeKind,
        condition: WorkflowEdgeCondition,
        max_loops: Option<i64>,
    ) -> WorkflowEdgeExport {
        WorkflowEdgeExport {
            source: source.to_string(),
            target: target.to_string(),
            kind,
            condition,
            max_loops,
            label: None,
        }
    }

    #[test]
    fn a_links_own_words_are_kept_and_read_back() {
        let code = "flowchart LR\n a -->|\"code changed\"| b\n b -->|delegates on failure: tests fail, max 3| a\n b -->|then| c\n a -->|reports to| m";
        let words: Vec<Option<String>> = parse_workflow_mermaid(code)
            .links
            .into_iter()
            .map(|link| link.label)
            .collect();
        let own = |words: &str| Some(words.to_owned());
        assert_eq!(words, [own("code changed"), own("tests fail"), None, None]);
        let agents = ["a", "b"].map(|id| WorkflowAgentExport {
            id: id.into(),
            name: id.into(),
            instructions: None,
        });
        let mut link = edge(
            "a",
            "b",
            WorkflowEdgeKind::Delegation,
            WorkflowEdgeCondition::Always,
            Some(2),
        );
        link.label = own("docs only");
        let drawn = workflow_to_mermaid(&agents, std::slice::from_ref(&link));
        assert!(
            drawn.contains("a -->|delegates: docs only, max 2| b"),
            "{drawn}"
        );
        let read = &parse_workflow_mermaid(&drawn).links[0];
        assert_eq!((&read.label, read.max_loops), (&link.label, Some(2)));
    }

    #[test]
    fn parses_prompt_lines_trim_trailing_space_and_append_repeated_lines() {
        let parsed = parse_workflow_mermaid(
            "%% prompt Backend: Own the API layer.   \n%% PROMPT Backend: Second line\nBackend --> Frontend\n",
        );
        assert_eq!(
            parsed.prompts.get("Backend").map(String::as_str),
            Some("Own the API layer.\nSecond line")
        );
        assert_eq!(
            parsed.nodes,
            vec![node("Backend", "Backend"), node("Frontend", "Frontend")]
        );
        assert_eq!(
            parsed.links,
            vec![WorkflowLink {
                from: "Backend".to_string(),
                to: "Frontend".to_string(),
                kind: WorkflowEdgeKind::Delegation,
                condition: WorkflowEdgeCondition::Always,
                max_loops: None,
                label: None,
            }]
        );
        assert!(parsed.errors.is_empty());
    }

    #[test]
    fn strips_mermaid_code_fences_headers_and_styling_keywords() {
        let parsed = parse_workflow_mermaid(
            "```mermaid\nflowchart LR\nA --> B\nclassDef a fill:#fff\nclass a b\nstyle a x\nlinkStyle 0 y\nsubgraph work\nend\ndirection LR\nclick a href\n```\n",
        );
        assert_eq!(parsed.nodes, vec![node("A", "A"), node("B", "B")]);
        assert_eq!(parsed.links.len(), 1);
        assert!(parsed.errors.is_empty());
        assert!(parsed.prompts.is_empty());

        let without_language = parse_workflow_mermaid("```\ngraph TD\nA --> B\n```");
        assert_eq!(without_language.links.len(), 1);
    }

    #[test]
    fn classifies_arrow_styles_dependency_result_communication_and_delegation() {
        let parsed = parse_workflow_mermaid("A --> B -.-> C ==> D --- E <--> F");
        assert_eq!(
            parsed
                .links
                .iter()
                .map(|link| (link.from.as_str(), link.to.as_str(), link.kind))
                .collect::<Vec<_>>(),
            vec![
                ("A", "B", WorkflowEdgeKind::Delegation),
                ("B", "C", WorkflowEdgeKind::Dependency),
                ("C", "D", WorkflowEdgeKind::Result),
                ("D", "E", WorkflowEdgeKind::Communication),
                ("E", "F", WorkflowEdgeKind::Communication),
            ]
        );
    }

    #[test]
    fn classifies_links_by_their_label_words_including_vietnamese() {
        let parsed = parse_workflow_mermaid(
            "A -->|reports to| B\nB -->|then| C\nC <-->|talks| D\nD -->|delegates| E\nE -->|kết quả| F\nF -->|sau đó| G\nG -->|trao đổi| H\nH -->|báo| I\nI -->|chờ| J\nJ -->|hands back| K\nK -->|blocks| L\nL -->|chats| M",
        );
        let kinds: Vec<WorkflowEdgeKind> = parsed.links.iter().map(|link| link.kind).collect();
        assert_eq!(
            kinds,
            vec![
                WorkflowEdgeKind::Result,
                WorkflowEdgeKind::Dependency,
                WorkflowEdgeKind::Communication,
                WorkflowEdgeKind::Delegation,
                WorkflowEdgeKind::Result,
                WorkflowEdgeKind::Dependency,
                WorkflowEdgeKind::Communication,
                WorkflowEdgeKind::Result,
                WorkflowEdgeKind::Dependency,
                WorkflowEdgeKind::Result,
                WorkflowEdgeKind::Dependency,
                WorkflowEdgeKind::Communication,
            ]
        );
    }

    #[test]
    fn reads_older_arrow_styles_with_labels_between_dashes() {
        let parsed =
            parse_workflow_mermaid("A -- waits --> B\nB -. reports --> C\nC == talks ==> D");
        assert_eq!(
            parsed
                .links
                .iter()
                .map(|link| (link.from.as_str(), link.to.as_str(), link.kind))
                .collect::<Vec<_>>(),
            vec![
                ("A", "B", WorkflowEdgeKind::Dependency),
                ("B", "C", WorkflowEdgeKind::Result),
                ("C", "D", WorkflowEdgeKind::Result),
            ]
        );
    }

    #[test]
    fn reads_conditions_and_loop_caps_from_labels() {
        let parsed = parse_workflow_mermaid(
            "A -->|reports to on failure, max 3| B\nB -->|on success| C\nC -->|if approved| D\nD -->|failure| E\nE -->|approval| F\nF -->|success| G\nG -->|always| H\nH -->|succeeds| I\nI -->|max 12| J\nJ -->|max 1000| K\nK -->|delegates| L\nL -->|max3| M\nM -->|max 0| N",
        );
        let summary: Vec<(WorkflowEdgeCondition, Option<i64>)> = parsed
            .links
            .iter()
            .map(|link| (link.condition, link.max_loops))
            .collect();
        assert_eq!(
            summary,
            vec![
                (WorkflowEdgeCondition::Failure, Some(3)),
                (WorkflowEdgeCondition::Success, None),
                (WorkflowEdgeCondition::Approval, None),
                (WorkflowEdgeCondition::Failure, None),
                (WorkflowEdgeCondition::Approval, None),
                (WorkflowEdgeCondition::Success, None),
                (WorkflowEdgeCondition::Always, None),
                (WorkflowEdgeCondition::Success, None),
                (WorkflowEdgeCondition::Always, Some(12)),
                (WorkflowEdgeCondition::Always, None),
                (WorkflowEdgeCondition::Always, None),
                (WorkflowEdgeCondition::Always, Some(3)),
                (WorkflowEdgeCondition::Always, Some(0)),
            ]
        );
    }

    #[test]
    fn unrecognized_node_names_note_vietnamese_conditions_and_max_loops_non_matching() {
        // "báo cáo" contains RESULT_WORDS' "báo"; "chờ" is a dependency; "trao đổi" talks.
        assert_eq!(
            kind_of_arrow("-->", Some("báo cáo")),
            WorkflowEdgeKind::Result
        );
        assert_eq!(
            kind_of_arrow("-->", Some("chờ")),
            WorkflowEdgeKind::Dependency
        );
        assert_eq!(
            kind_of_arrow("-->", Some("trao đổi")),
            WorkflowEdgeKind::Communication
        );
        assert_eq!(kind_of_arrow("-->", None), WorkflowEdgeKind::Delegation);
        assert_eq!(max_loops_of(Some("max 999")), Some(999));
        assert_eq!(max_loops_of(Some("max 1000")), None);
        assert_eq!(max_loops_of(Some("xmax 3")), None);
        assert_eq!(max_loops_of(None), None);
        assert_eq!(
            condition_of(Some("THE SUCCESS")),
            WorkflowEdgeCondition::Success
        );
        assert_eq!(condition_of(Some("always")), WorkflowEdgeCondition::Always);
        assert_eq!(
            condition_of(Some("  approval  ")),
            WorkflowEdgeCondition::Approval
        );
        assert_eq!(
            condition_of(Some("unrelated")),
            WorkflowEdgeCondition::Always
        );
        assert_eq!(condition_of(None), WorkflowEdgeCondition::Always);
    }

    #[test]
    fn parses_every_node_shape_and_quoted_label() {
        let parsed = parse_workflow_mermaid(
            "A[\"Quoted (label) {x}\"] --> B(Unquoted label) --> C{Decision} --> D([Stadium]) --> E[[Subroutine]] --> F((Circle)) --> G[Plain] --> H",
        );
        assert_eq!(
            parsed.nodes,
            vec![
                node("A", "Quoted (label) {x}"),
                node("B", "Unquoted label"),
                node("C", "Decision"),
                node("D", "Stadium"),
                node("E", "Subroutine"),
                node("F", "Circle"),
                node("G", "Plain"),
                node("H", "H"),
            ]
        );
        assert_eq!(parsed.links.len(), 7);
        assert!(parsed.errors.is_empty());
    }

    #[test]
    fn node_labels_update_only_while_the_existing_label_is_still_the_id() {
        let parsed =
            parse_workflow_mermaid("A\nA[Real Label]\nA[Later Label]\nB[First]\nB[Second]\nB\n");
        // Each line is an error because a lone node is a statement without arrows? No: a lone
        // node parses as a node and produces no links.
        assert_eq!(
            parsed.nodes,
            vec![node("A", "Real Label"), node("B", "First")]
        );
        assert!(parsed.errors.is_empty());
    }

    #[test]
    fn unreadable_statements_are_reported_and_do_not_drop_later_lines() {
        let parsed = parse_workflow_mermaid(
            "flowchart LR\nA -->\nnot a node\n[bad] --> C\nA --> B\nB --- C\n",
        );
        assert_eq!(
            parsed.errors,
            vec![
                "A -->".to_string(),
                "not a node".to_string(),
                "[bad] --> C".to_string(),
            ]
        );
        assert_eq!(
            parsed.nodes,
            vec![node("A", "A"), node("C", "C"), node("B", "B")]
        );
        assert_eq!(
            parsed
                .links
                .iter()
                .map(|link| (link.from.as_str(), link.to.as_str()))
                .collect::<Vec<_>>(),
            vec![("A", "B"), ("B", "C")]
        );
    }

    #[test]
    fn splits_statements_on_semicolons_and_strips_comments_but_not_prompt_prose() {
        let parsed = parse_workflow_mermaid(
            "%% prompt A: say hi; then wait\n%% a hidden; comment\nA --> B; B --> C\n",
        );
        assert_eq!(
            parsed.prompts.get("A").map(String::as_str),
            Some("say hi; then wait")
        );
        assert_eq!(
            parsed
                .links
                .iter()
                .map(|link| (link.from.as_str(), link.to.as_str()))
                .collect::<Vec<_>>(),
            vec![("A", "B"), ("B", "C")]
        );
        assert!(parsed.errors.is_empty());
    }

    #[test]
    fn handles_crlf_and_lone_cr_lines_and_ignores_blank_lines() {
        let parsed = parse_workflow_mermaid(
            "flowchart LR\r\n\r\nA --> B\r\nB --> C\r\n%% prompt B: Step one\r\n",
        );
        assert_eq!(parsed.links.len(), 2);
        assert_eq!(
            parsed.prompts.get("B").map(String::as_str),
            Some("Step one")
        );
        assert_eq!(parsed.nodes.len(), 3);
        assert!(parsed.errors.is_empty());
    }

    #[test]
    fn prompt_lines_for_unmentioned_nodes_create_them_in_prompt_order() {
        let parsed = parse_workflow_mermaid(
            "%% prompt Backend: Own the API layer.\n%% prompt QA: Test it.\n",
        );
        // The first prompt line starts with "%%" and is still a prompt (not a comment statement).
        assert_eq!(
            parsed.nodes,
            vec![node("Backend", "Backend"), node("QA", "QA")]
        );
        assert_eq!(
            parsed.prompts.get("QA").map(String::as_str),
            Some("Test it.")
        );
    }

    #[test]
    fn mermaid_ids_slugify_names_dedupe_and_prefix_non_letter_slugs() {
        let agents = vec![
            agent("a", "Kilo Code 3"),
            agent("b", "Quản lý"),
            agent("c", "Kilo Code 3"),
            agent("d", "3D"),
            agent("e", "!!!"),
            agent("f", "Đội ngũ"),
            agent("g", "Café"),
        ];
        let ids = workflow_node_id_map(&agents);
        assert_eq!(
            ids,
            BTreeMap::from([
                ("a".to_string(), "kilo_code_3".to_string()),
                ("b".to_string(), "quan_ly".to_string()),
                ("c".to_string(), "kilo_code_3_2".to_string()),
                ("d".to_string(), "member_3d".to_string()),
                ("e".to_string(), "member".to_string()),
                ("f".to_string(), "doi_ngu".to_string()),
                ("g".to_string(), "cafe".to_string()),
            ])
        );
    }

    #[test]
    fn escape_label_replaces_mermaid_punctuation_and_falls_back_to_agent() {
        assert_eq!(escape_label("Kilo Code 3"), "Kilo Code 3");
        assert_eq!(escape_label("A [B] {c} (d) | \"e\""), "A  B   c   d     e");
        assert_eq!(escape_label("[]{}()|\""), "agent");
        assert_eq!(escape_label("   "), "agent");
    }

    #[test]
    fn workflow_to_mermaid_renders_links_conditions_loops_and_prompts() {
        let agents = vec![
            WorkflowAgentExport {
                instructions: Some("Line one\n\nLine two".to_string()),
                ..agent("agent_kilo", "Kilo Code 3")
            },
            WorkflowAgentExport {
                instructions: Some("   ".to_string()),
                ..agent("agent_quan", "Quản lý [lead]")
            },
        ];
        let edges = vec![
            edge(
                "agent_kilo",
                "agent_quan",
                WorkflowEdgeKind::Delegation,
                WorkflowEdgeCondition::Always,
                None,
            ),
            edge(
                "agent_quan",
                "agent_kilo",
                WorkflowEdgeKind::Dependency,
                WorkflowEdgeCondition::Failure,
                Some(3),
            ),
            edge(
                "agent_kilo",
                "agent_quan",
                WorkflowEdgeKind::Communication,
                WorkflowEdgeCondition::Always,
                None,
            ),
            edge(
                "agent_quan",
                "agent_kilo",
                WorkflowEdgeKind::Result,
                WorkflowEdgeCondition::Approval,
                None,
            ),
            edge(
                "missing",
                "agent_kilo",
                WorkflowEdgeKind::Delegation,
                WorkflowEdgeCondition::Always,
                None,
            ),
        ];
        let mermaid = workflow_to_mermaid(&agents, &edges);
        assert_eq!(
            mermaid,
            "flowchart LR\n  kilo_code_3[\"Kilo Code 3\"]\n  quan_ly_lead[\"Quản lý  lead\"]\n  kilo_code_3 -->|delegates| quan_ly_lead\n  quan_ly_lead -->|then on failure, max 3| kilo_code_3\n  kilo_code_3 <-->|talks| quan_ly_lead\n  quan_ly_lead -->|reports to on approval| kilo_code_3\n  %% prompt kilo_code_3: Line one\n  %% prompt kilo_code_3: \n  %% prompt kilo_code_3: Line two"
        );

        let parsed = parse_workflow_mermaid(&mermaid);
        assert!(parsed.errors.is_empty(), "errors: {:?}", parsed.errors);
        assert_eq!(
            parsed
                .links
                .iter()
                .map(|link| (link.kind, link.condition, link.max_loops))
                .collect::<Vec<_>>(),
            vec![
                (
                    WorkflowEdgeKind::Delegation,
                    WorkflowEdgeCondition::Always,
                    None
                ),
                (
                    WorkflowEdgeKind::Dependency,
                    WorkflowEdgeCondition::Failure,
                    Some(3)
                ),
                (
                    WorkflowEdgeKind::Communication,
                    WorkflowEdgeCondition::Always,
                    None
                ),
                (
                    WorkflowEdgeKind::Result,
                    WorkflowEdgeCondition::Approval,
                    None
                ),
            ]
        );
        assert_eq!(
            parsed.prompts.get("kilo_code_3").map(String::as_str),
            Some("Line one\n\nLine two")
        );
    }

    #[test]
    fn plan_mermaid_workflow_matches_agents_by_exported_id_raw_id_and_unique_name() {
        let agents = vec![
            agent("kilo_code_3", "Kilo Code 3"),
            agent("agent_quan", "Quản lý"),
            agent("dup1", "Dup"),
            agent("dup2", "Dup"),
            agent("lead", "Lead"),
        ];
        let plan = plan_mermaid_workflow(
            "flowchart LR\nkilo_code_3 --> quan_ly\nagent_quan --> Dup\nDup --> dup1\nTheLead[Lead] --> Deputy[\"Kilo Code 3 (deputy)\"]\nUser --> NewNode\n%% prompt NewNode: Do it\n",
            &agents,
        );
        assert_eq!(
            plan.matched,
            BTreeMap::from([
                ("kilo_code_3".to_string(), "kilo_code_3".to_string()),
                ("quan_ly".to_string(), "agent_quan".to_string()),
                ("agent_quan".to_string(), "agent_quan".to_string()),
                ("dup1".to_string(), "dup1".to_string()),
                ("TheLead".to_string(), "lead".to_string()),
                ("Deputy".to_string(), "kilo_code_3".to_string()),
            ])
        );
        assert_eq!(
            plan.new_nodes,
            vec![node("Dup", "Dup"), node("NewNode", "NewNode")]
        );
        assert_eq!(
            plan.links
                .iter()
                .map(|link| (link.from.as_str(), link.to.as_str()))
                .collect::<Vec<_>>(),
            vec![
                ("kilo_code_3", "quan_ly"),
                ("agent_quan", "Dup"),
                ("Dup", "dup1"),
                ("TheLead", "Deputy"),
            ]
        );
        assert_eq!(
            plan.prompts.get("NewNode").map(String::as_str),
            Some("Do it")
        );
        assert_eq!(plan.errors, Vec::<String>::new());
    }

    #[test]
    fn plan_mermaid_workflow_detects_user_nodes_by_name_or_underscored_id() {
        let plan = plan_mermaid_workflow(
            "%% prompt NewNode: Do it\nflowchart LR\nUser --> team_leader\nteam_leader --> Worker\nLeader[\"The User (chat)\"] --> Worker\n",
            &[agent("worker", "Worker"), agent("lead", "Lead")],
        );
        assert_eq!(
            plan.matched,
            BTreeMap::from([("Worker".to_string(), "worker".to_string())])
        );
        // "Leader" is the user by label, so it matches no agent and its links are dropped;
        // the prompt line introduces NewNode as a node.
        assert_eq!(plan.new_nodes, vec![node("NewNode", "NewNode")]);
        assert!(plan.links.is_empty());
    }

    #[test]
    fn plan_mermaid_workflow_keeps_errors_and_prompts_and_handles_empty_input() {
        let plan = plan_mermaid_workflow("not a node\n%% prompt A: Prompt", &[]);
        assert_eq!(plan.errors, vec!["not a node".to_string()]);
        assert_eq!(plan.new_nodes, vec![node("A", "A")]);
        assert_eq!(plan.prompts.get("A").map(String::as_str), Some("Prompt"));

        let empty = plan_mermaid_workflow("", &[]);
        assert_eq!(empty, MermaidWorkflowPlan::default());
    }
}
