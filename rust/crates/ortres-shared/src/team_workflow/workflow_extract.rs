//! Port of `packages/shared/src/teamWorkflow.ts` from `extractMermaidBlock` to the end.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::OnceLock;

use regex::Regex;

use super::{cached, js_trim, parse_workflow_mermaid};

/// Most cards in one visual column before a fan-out wraps into the next column.
pub const WORKFLOW_MAX_ROWS_PER_COLUMN: usize = 4;

/// `/```mermaid\s*\n([\s\S]*?)```/gi`, with JavaScript's `\s`.
static MERMAID_BLOCK_RE: OnceLock<Option<Regex>> = OnceLock::new();
const MERMAID_BLOCK_PATTERN: &str = r"(?is)```mermaid[\t\n\x0B\x0C\r \x{A0}\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}]*\n(.*?)```";

/// `extractMermaidBlock`. Pulls the workflow out of a chat message: its last ```mermaid block that
/// reads cleanly, or its first block when none does (so the errors still show). A reply may sketch a
/// draft before the real diagram; the draft's "..." lines must not stand in for the workflow it ends
/// with.
pub fn extract_mermaid_block(text: &str) -> Option<String> {
    let blocks: Vec<&str> = cached(&MERMAID_BLOCK_RE, MERMAID_BLOCK_PATTERN)?
        .captures_iter(text)
        .filter_map(|captures| captures.get(1))
        .map(|block| js_trim(block.as_str()))
        .collect();
    let clean = blocks.iter().rev().find(|block| {
        let parsed = parse_workflow_mermaid(block);
        parsed.errors.is_empty() && !parsed.nodes.is_empty()
    });
    clean.or(blocks.first()).map(|block| (*block).to_owned())
}

#[derive(Debug, Clone)]
pub struct WorkflowLink {
    pub from: String,
    pub to: String,
}

/// `layoutWorkflowNodes`. Left-to-right layered positions, like Mermaid: each node sits after the
/// furthest node linking into it (cycles broken by visiting order). Levels wider than
/// `WORKFLOW_MAX_ROWS_PER_COLUMN` wrap into extra visual columns, so fit-to-view stays readable for
/// wide fan-outs.
pub fn layout_workflow_nodes(
    node_ids: &[String],
    links: &[WorkflowLink],
    origin: Option<(i32, i32)>,
) -> HashMap<String, (i32, i32)> {
    layout_workflow_nodes_with_rows(node_ids, links, origin, WORKFLOW_MAX_ROWS_PER_COLUMN)
}

/// Uses the same layered layout with a caller-selected fan-out per column.
pub fn layout_workflow_nodes_with_rows(
    node_ids: &[String],
    links: &[WorkflowLink],
    origin: Option<(i32, i32)>,
    rows_per_column: usize,
) -> HashMap<String, (i32, i32)> {
    let rows_per_column = rows_per_column.max(1);
    let (ox, oy) = origin.unwrap_or((80, 80));
    let mut level: HashMap<String, usize> = node_ids.iter().map(|id| (id.clone(), 0)).collect();
    for _ in 0..node_ids.len() {
        let mut changed = false;
        for link in links {
            if link.from == link.to {
                continue;
            }
            if !level.contains_key(&link.from) || !level.contains_key(&link.to) {
                continue;
            }
            let next = level[&link.from] + 1;
            if next > level[&link.to] && next < node_ids.len() {
                level.insert(link.to.clone(), next);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    let mut per_level: BTreeMap<usize, usize> = BTreeMap::new();
    for id in node_ids {
        let col = *level.get(id).unwrap_or(&0);
        *per_level.entry(col).or_insert(0) += 1;
    }
    let mut level_start: BTreeMap<usize, usize> = BTreeMap::new();
    let mut next_column = 0usize;
    let mut sorted_cols: Vec<usize> = per_level.keys().cloned().collect();
    sorted_cols.sort();
    for col in sorted_cols {
        level_start.insert(col, next_column);
        let count = per_level[&col];
        next_column += count.div_ceil(rows_per_column);
    }
    let mut rows: BTreeMap<usize, usize> = BTreeMap::new();
    let mut positions: HashMap<String, (i32, i32)> = HashMap::new();
    for id in node_ids {
        let col = *level.get(id).unwrap_or(&0);
        let idx = *rows.get(&col).unwrap_or(&0);
        rows.insert(col, idx + 1);
        let visual_col = level_start.get(&col).cloned().unwrap_or(col) + idx / rows_per_column;
        positions.insert(
            id.clone(),
            (
                ox + visual_col as i32 * 300,
                oy + (idx % rows_per_column) as i32 * 170,
            ),
        );
    }
    positions
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkflowIssueCode {
    UnboundedLoop,
    TooDeep,
    TooManyReports,
    Unreachable,
    Isolated,
    MissingHarness,
}

#[derive(Debug, Clone)]
pub struct WorkflowIssue {
    pub code: WorkflowIssueCode,
    pub agent_ids: Vec<String>,
    pub detail: Option<HashMap<String, usize>>,
}

#[derive(Debug, Clone)]
pub struct WorkflowLimits {
    pub max_depth: usize,
    pub max_reports: usize,
}

pub const DEFAULT_WORKFLOW_LIMITS: WorkflowLimits = WorkflowLimits {
    max_depth: 5,
    max_reports: 7,
};

#[derive(Debug, Clone)]
pub struct WorkflowValidationAgent {
    pub id: String,
    pub parent_id: Option<String>,
    pub provider_instance_id: String,
    pub harness: String,
}

#[derive(Debug, Clone)]
pub struct WorkflowValidationEdge {
    pub source: String,
    pub target: String,
    /// A `WorkflowEdgeKind`.
    pub kind: Option<String>,
    pub max_loops: Option<i64>,
}

/// `loops`. Strongly connected groups of agents (Tarjan); each group with a cycle is a loop.
fn loops(ids: &[String], edges: &[WorkflowValidationEdge]) -> Vec<Vec<String>> {
    let mut next: HashMap<String, Vec<String>> =
        ids.iter().map(|id| (id.clone(), vec![])).collect();
    for edge in edges {
        if let Some(list) = next.get_mut(&edge.source) {
            list.push(edge.target.clone());
        }
    }
    let mut index_counter = 0usize;
    let mut index: HashMap<String, usize> = HashMap::new();
    let mut low: HashMap<String, usize> = HashMap::new();
    let mut stack: Vec<String> = Vec::new();
    let mut on_stack: HashSet<String> = HashSet::new();
    let mut groups: Vec<Vec<String>> = Vec::new();

    #[allow(clippy::too_many_arguments)]
    fn strong_connect(
        id: &str,
        next: &HashMap<String, Vec<String>>,
        index_counter: &mut usize,
        index: &mut HashMap<String, usize>,
        low: &mut HashMap<String, usize>,
        stack: &mut Vec<String>,
        on_stack: &mut HashSet<String>,
        groups: &mut Vec<Vec<String>>,
    ) {
        index.insert(id.to_string(), *index_counter);
        low.insert(id.to_string(), *index_counter);
        *index_counter += 1;
        stack.push(id.to_string());
        on_stack.insert(id.to_string());
        if let Some(targets) = next.get(id) {
            for target in targets {
                if !index.contains_key(target) {
                    strong_connect(
                        target,
                        next,
                        index_counter,
                        index,
                        low,
                        stack,
                        on_stack,
                        groups,
                    );
                    let low_target = *low.get(target).unwrap_or(&0);
                    let low_id = *low.get(id).unwrap_or(&0);
                    low.insert(id.to_string(), low_id.min(low_target));
                } else if on_stack.contains(target) {
                    let idx_target = *index.get(target).unwrap_or(&0);
                    let low_id = *low.get(id).unwrap_or(&0);
                    low.insert(id.to_string(), low_id.min(idx_target));
                }
            }
        }
        if low.get(id) == index.get(id) {
            let mut group: Vec<String> = Vec::new();
            while let Some(member) = stack.pop() {
                on_stack.remove(&member);
                let is_id = member == id;
                group.push(member);
                if is_id {
                    break;
                }
            }
            let self_loop = group.len() == 1
                && next
                    .get(id)
                    .map(|v| v.contains(&id.to_string()))
                    .unwrap_or(false);
            if group.len() > 1 || self_loop {
                groups.push(group);
            }
        }
    }

    for id in ids {
        if !index.contains_key(id) {
            strong_connect(
                id,
                &next,
                &mut index_counter,
                &mut index,
                &mut low,
                &mut stack,
                &mut on_stack,
                &mut groups,
            );
        }
    }
    groups
}

/// `validateWorkflow`. Design-time checks for a team's workflow. They catch the cases a free-form
/// designer makes easy: loops with no way out, very deep chains, overloaded managers and agents
/// nothing can reach.
pub fn validate_workflow(
    agents: &[WorkflowValidationAgent],
    edges: &[WorkflowValidationEdge],
    deputy_id: Option<&str>,
    limits: Option<WorkflowLimits>,
) -> Vec<WorkflowIssue> {
    let limits = limits.unwrap_or(DEFAULT_WORKFLOW_LIMITS);
    let ids: Vec<String> = agents.iter().map(|a| a.id.clone()).collect();
    let in_team: HashSet<String> = ids.iter().cloned().collect();
    let team_edges: Vec<WorkflowValidationEdge> = edges
        .iter()
        .filter(|e| in_team.contains(&e.source) && in_team.contains(&e.target))
        .cloned()
        .collect();
    let mut issues: Vec<WorkflowIssue> = Vec::new();

    // A loop (rework, back-and-forth) is fine only when each of its cycles has a link that caps
    // the repeats. Result edges ("reports to", "==>") close the common delegate-and-report-back
    // pattern, which is not a loop. Removing every capped edge leaves a graph whose cycles are
    // exactly the unbounded ones, so one capped link cannot hide another uncapped cycle.
    let loop_edges: Vec<WorkflowValidationEdge> = team_edges
        .iter()
        .filter(|e| e.kind.as_deref() != Some("result"))
        .cloned()
        .collect();
    let uncapped_edges: Vec<WorkflowValidationEdge> = loop_edges
        .iter()
        .filter(|e| e.max_loops.unwrap_or(0) <= 0)
        .cloned()
        .collect();
    for group in loops(&ids, &uncapped_edges) {
        issues.push(WorkflowIssue {
            code: WorkflowIssueCode::UnboundedLoop,
            agent_ids: group,
            detail: None,
        });
    }

    let parent_of: HashMap<String, Option<String>> = agents
        .iter()
        .map(|a| (a.id.clone(), a.parent_id.clone()))
        .collect();
    // In the order of each manager's first report, which is the order of the issues below.
    let mut reports: Vec<(&str, Vec<&str>)> = Vec::new();
    for agent in agents {
        let Some(parent) = agent
            .parent_id
            .as_deref()
            .filter(|id| in_team.contains(*id))
        else {
            continue;
        };
        match reports.iter_mut().find(|(manager, _)| *manager == parent) {
            Some((_, team)) => team.push(&agent.id),
            None => reports.push((parent, vec![&agent.id])),
        }
    }

    let depth_of = |id: &str| -> usize {
        let mut depth = 0;
        let mut seen: HashSet<&str> = HashSet::new();
        let mut current = id;
        while Some(current) != deputy_id {
            let Some(Some(parent)) = parent_of.get(current) else {
                return depth;
            };
            if !in_team.contains(parent) || !seen.insert(parent) {
                return depth;
            }
            current = parent;
            depth += 1;
        }
        depth
    };

    let deep: Vec<&WorkflowValidationAgent> = agents
        .iter()
        .filter(|a| depth_of(&a.id) > limits.max_depth)
        .collect();
    if !deep.is_empty() {
        let max_depth = deep.iter().map(|a| depth_of(&a.id)).max().unwrap_or(0);
        let mut detail = HashMap::new();
        detail.insert("depth".to_string(), max_depth);
        detail.insert("limit".to_string(), limits.max_depth);
        issues.push(WorkflowIssue {
            code: WorkflowIssueCode::TooDeep,
            agent_ids: deep.iter().map(|a| a.id.clone()).collect(),
            detail: Some(detail),
        });
    }

    for (manager_id, team) in &reports {
        if team.len() > limits.max_reports {
            let mut detail = HashMap::new();
            detail.insert("reports".to_string(), team.len());
            detail.insert("limit".to_string(), limits.max_reports);
            issues.push(WorkflowIssue {
                code: WorkflowIssueCode::TooManyReports,
                agent_ids: vec![(*manager_id).to_owned()],
                detail: Some(detail),
            });
        }
    }

    if let Some(deputy) = deputy_id
        && in_team.contains(deputy)
    {
        let mut neighbours: HashMap<String, Vec<String>> =
            ids.iter().map(|id| (id.clone(), vec![])).collect();
        for edge in &team_edges {
            neighbours
                .entry(edge.source.clone())
                .or_default()
                .push(edge.target.clone());
        }
        for (manager_id, team) in &reports {
            neighbours
                .entry((*manager_id).to_owned())
                .or_default()
                .extend(team.iter().map(|id| (*id).to_owned()));
        }
        let mut reached: HashSet<String> = HashSet::new();
        let mut queue: Vec<String> = vec![deputy.to_string()];
        reached.insert(deputy.to_string());
        while let Some(current) = queue.pop() {
            if let Some(nbrs) = neighbours.get(&current) {
                for target in nbrs {
                    if !reached.contains(target) {
                        reached.insert(target.clone());
                        queue.push(target.clone());
                    }
                }
            }
        }
        let linked: HashSet<String> = team_edges
            .iter()
            .flat_map(|e| vec![e.source.clone(), e.target.clone()])
            .collect();
        let isolated: Vec<&WorkflowValidationAgent> = agents
            .iter()
            .filter(|a| {
                a.id != deputy
                    && !linked.contains(&a.id)
                    && !reports.iter().any(|(manager, _)| *manager == a.id)
                    && !a
                        .parent_id
                        .as_ref()
                        .map(|p| in_team.contains(p))
                        .unwrap_or(false)
            })
            .collect();
        if !isolated.is_empty() {
            issues.push(WorkflowIssue {
                code: WorkflowIssueCode::Isolated,
                agent_ids: isolated.iter().map(|a| a.id.clone()).collect(),
                detail: None,
            });
        }
        let isolated_ids: HashSet<String> = isolated.iter().map(|a| a.id.clone()).collect();
        let unreachable: Vec<&WorkflowValidationAgent> = agents
            .iter()
            .filter(|a| !reached.contains(&a.id) && !isolated_ids.contains(&a.id))
            .collect();
        if !unreachable.is_empty() {
            issues.push(WorkflowIssue {
                code: WorkflowIssueCode::Unreachable,
                agent_ids: unreachable.iter().map(|a| a.id.clone()).collect(),
                detail: None,
            });
        }
    }

    let no_harness: Vec<&WorkflowValidationAgent> = agents
        .iter()
        .filter(|a| js_trim(&a.provider_instance_id).is_empty() && js_trim(&a.harness).is_empty())
        .collect();
    if !no_harness.is_empty() {
        issues.push(WorkflowIssue {
            code: WorkflowIssueCode::MissingHarness,
            agent_ids: no_harness.iter().map(|a| a.id.clone()).collect(),
            detail: None,
        });
    }

    issues
}

/// `delegationManagers`. Each node's manager: the first node that delegates to it. A delegation that
/// would make a node its own (indirect) manager is ignored, so the hierarchy stays a tree.
///
/// `WorkflowLink` has no kind, so the caller passes only its delegation links.
pub fn delegation_managers(links: &[WorkflowLink]) -> HashMap<String, String> {
    let mut managers: HashMap<String, String> = HashMap::new();
    for link in links {
        if managers.contains_key(&link.to) || link.from == link.to {
            continue;
        }
        let chain = std::iter::successors(managers.get(&link.from), |node| managers.get(*node));
        if chain.take(1_000).any(|manager| *manager == link.to) {
            continue;
        }
        managers.insert(link.to.clone(), link.from.clone());
    }
    managers
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn link(from: &str, to: &str) -> WorkflowLink {
        WorkflowLink {
            from: from.to_owned(),
            to: to.to_owned(),
        }
    }

    fn ids(ids: &[&str]) -> Vec<String> {
        ids.iter().map(|id| (*id).to_owned()).collect()
    }

    // teamWorkflow.test.ts

    #[test]
    fn wraps_a_wide_fan_out_into_several_columns_so_fit_to_view_stays_readable() {
        let members: Vec<String> = (0..11).map(|index| format!("member-{index}")).collect();
        let mut nodes = ids(&["manager"]);
        nodes.extend(members.clone());
        let links: Vec<WorkflowLink> = members.iter().map(|to| link("manager", to)).collect();
        let positions = layout_workflow_nodes(&nodes, &links, None);

        let placed: Vec<(i32, i32)> = members.iter().map(|id| positions[id]).collect();
        let mut rows_per_column: HashMap<i32, usize> = HashMap::new();
        for (x, _) in &placed {
            *rows_per_column.entry(*x).or_default() += 1;
        }
        assert!(rows_per_column.values().all(|count| *count <= 4));
        assert!(rows_per_column.len() > 1);
        let rows = || placed.iter().map(|(_, y)| *y);
        assert!(rows().max().unwrap() - rows().min().unwrap() <= 3 * 170);
        assert_eq!(positions["manager"], (80, 80));
        assert!(placed.iter().all(|(x, _)| *x > 80));
    }

    #[test]
    fn keeps_small_teams_on_the_familiar_one_column_per_level_layout() {
        let positions = layout_workflow_nodes(
            &ids(&["manager", "first", "second"]),
            &[link("manager", "first"), link("manager", "second")],
            None,
        );
        assert_eq!(positions["manager"], (80, 80));
        assert_eq!(positions["first"], (380, 80));
        assert_eq!(positions["second"], (380, 250));
    }

    #[test]
    fn starts_the_next_level_after_every_wrapped_column_of_the_level_before_it() {
        let members: Vec<String> = (0..5).map(|index| format!("member-{index}")).collect();
        let mut nodes = ids(&["manager"]);
        nodes.extend(members.clone());
        nodes.push("lead".to_owned());
        let mut links: Vec<WorkflowLink> = members.iter().map(|to| link("manager", to)).collect();
        links.push(link("member-0", "lead"));
        // Five members wrap to two visual columns (4 + 1), so the next level starts past both.
        let positions = layout_workflow_nodes(&nodes, &links, None);
        assert_eq!(positions["lead"].0, 80 + 3 * 300);
    }

    // apps/web/src/components/agentsWorkspace/workflowMermaid.test.ts, "extractMermaidBlock"

    #[test]
    fn finds_a_fenced_mermaid_block_in_a_chat_message() {
        assert_eq!(
            extract_mermaid_block("Plan:\n```mermaid\nflowchart LR\nA --> B\n```\nDone").as_deref(),
            Some("flowchart LR\nA --> B")
        );
        assert_eq!(extract_mermaid_block("no diagram"), None);
    }

    #[test]
    fn takes_the_diagram_a_reply_ends_with_not_a_draft_sketched_before_it() {
        let draft = "```mermaid\nflowchart LR\n  a[\"A\"]\n  ...\n  %% prompt a: ...\n```";
        let real = "```mermaid\nflowchart LR\n  a[\"A\"] --> b[\"B\"]\n  %% prompt b: Fix it.\n```";
        let expected = "flowchart LR\n  a[\"A\"] --> b[\"B\"]\n  %% prompt b: Fix it.";
        let text = format!("Thinking:\n{draft}\nNow the real one:\n{real}\nDone");
        assert_eq!(extract_mermaid_block(&text).as_deref(), Some(expected));
        // A draft after the real one does not win either, though it names a flowchart too.
        let text = format!("{real}\nor maybe\n{draft}");
        assert_eq!(extract_mermaid_block(&text).as_deref(), Some(expected));
        // With no clean block, the first one still comes back so its errors can show.
        assert!(extract_mermaid_block(draft).unwrap().contains("..."));
    }

    // apps/web/src/components/agentsWorkspace/workflowValidation.test.ts, "validateWorkflow"

    fn agent(id: &str, parent_id: Option<&str>) -> WorkflowValidationAgent {
        WorkflowValidationAgent {
            id: id.to_owned(),
            parent_id: parent_id.map(str::to_owned),
            provider_instance_id: "codex".to_owned(),
            harness: "Codex".to_owned(),
        }
    }

    fn edge(
        source: &str,
        target: &str,
        kind: &str,
        max_loops: Option<i64>,
    ) -> WorkflowValidationEdge {
        WorkflowValidationEdge {
            source: source.to_owned(),
            target: target.to_owned(),
            kind: Some(kind.to_owned()),
            max_loops,
        }
    }

    fn delegates(source: &str, target: &str) -> WorkflowValidationEdge {
        edge(source, target, "delegation", None)
    }

    fn codes(issues: &[WorkflowIssue]) -> Vec<WorkflowIssueCode> {
        issues.iter().map(|issue| issue.code.clone()).collect()
    }

    fn limits(max_depth: usize, max_reports: usize) -> Option<WorkflowLimits> {
        Some(WorkflowLimits {
            max_depth,
            max_reports,
        })
    }

    #[test]
    fn accepts_a_simple_team() {
        let agents = [
            agent("d", None),
            agent("b", Some("d")),
            agent("q", Some("d")),
        ];
        let edges = [delegates("d", "b"), delegates("d", "q")];
        assert_eq!(
            codes(&validate_workflow(&agents, &edges, Some("d"), None)),
            []
        );
    }

    #[test]
    fn flags_a_rework_loop_only_when_nothing_caps_it() {
        let agents = [
            agent("d", None),
            agent("dev", Some("d")),
            agent("qa", Some("d")),
        ];
        let mut edges = [
            delegates("d", "dev"),
            edge("dev", "qa", "dependency", None),
            delegates("qa", "dev"),
        ];
        assert_eq!(
            codes(&validate_workflow(&agents, &edges, Some("d"), None)),
            [WorkflowIssueCode::UnboundedLoop]
        );
        edges[2].max_loops = Some(3);
        assert_eq!(
            codes(&validate_workflow(&agents, &edges, Some("d"), None)),
            []
        );
    }

    #[test]
    fn does_not_treat_a_reports_to_result_edge_as_a_loop() {
        let agents = [agent("m", None), agent("w", Some("m"))];
        let edges = [delegates("m", "w"), edge("w", "m", "result", None)];
        assert_eq!(
            codes(&validate_workflow(&agents, &edges, Some("m"), None)),
            []
        );
    }

    #[test]
    fn requires_every_cycle_to_be_capped_not_just_any_cycle_in_the_group() {
        let agents = [
            agent("a", None),
            agent("b", Some("a")),
            agent("c", Some("b")),
        ];
        let edges = [
            edge("a", "b", "delegation", Some(3)),
            delegates("b", "a"),
            delegates("b", "c"),
            delegates("c", "b"),
        ];
        let mut issues = validate_workflow(&agents, &edges, Some("a"), None);
        assert_eq!(codes(&issues), [WorkflowIssueCode::UnboundedLoop]);
        issues[0].agent_ids.sort();
        assert_eq!(issues[0].agent_ids, ["b", "c"]);
    }

    #[test]
    fn flags_very_deep_chains_and_overloaded_managers() {
        let chain = [
            agent("d", None),
            agent("1", Some("d")),
            agent("2", Some("1")),
            agent("3", Some("2")),
        ];
        for deputy in [Some("d"), None] {
            let deep = validate_workflow(&chain, &[], deputy, limits(2, 7));
            assert_eq!(deep[0].code, WorkflowIssueCode::TooDeep);
            assert_eq!(deep[0].agent_ids, ["3"]);
            assert_eq!(deep[0].detail.as_ref().unwrap()["depth"], 3);
        }
        let wide = [
            agent("m", None),
            agent("a", Some("m")),
            agent("b", Some("m")),
            agent("c", Some("m")),
        ];
        assert_eq!(
            codes(&validate_workflow(&wide, &[], Some("m"), limits(5, 2))),
            [WorkflowIssueCode::TooManyReports]
        );
    }

    #[test]
    fn flags_agents_that_are_not_connected_to_the_team() {
        let agents = ["d", "lost", "x", "y"].map(|id| agent(id, None));
        let issues = validate_workflow(&agents, &[delegates("x", "y")], Some("d"), None);
        let ids_of = |code: WorkflowIssueCode| {
            let issue = issues.iter().find(|issue| issue.code == code);
            issue.unwrap().agent_ids.clone()
        };
        assert_eq!(ids_of(WorkflowIssueCode::Isolated), ["lost"]);
        assert_eq!(ids_of(WorkflowIssueCode::Unreachable), ["x", "y"]);
    }

    #[test]
    fn lists_overloaded_managers_in_team_order() {
        let mut agents = Vec::new();
        for manager in ["m3", "m1", "m4", "m2"] {
            agents.push(agent(manager, None));
            agents.push(agent(&format!("{manager}-a"), Some(manager)));
            agents.push(agent(&format!("{manager}-b"), Some(manager)));
        }
        let issues = validate_workflow(&agents, &[], None, limits(5, 1));
        let managers: Vec<&str> = issues.iter().map(|issue| &*issue.agent_ids[0]).collect();
        assert_eq!(managers, ["m3", "m1", "m4", "m2"]);
    }

    #[test]
    fn flags_agents_without_a_harness() {
        let mut bare = agent("a", None);
        bare.provider_instance_id = "\u{feff} ".to_owned();
        bare.harness = String::new();
        let issues = validate_workflow(&[bare], &[], None, None);
        assert_eq!(codes(&issues), [WorkflowIssueCode::MissingHarness]);
    }

    #[test]
    fn a_manager_is_the_first_to_delegate_and_never_a_report_of_its_own() {
        let managers = delegation_managers(&[
            link("a", "b"),
            link("x", "b"),
            link("b", "c"),
            link("c", "a"),
            link("c", "c"),
        ]);
        let expected =
            [("b", "a"), ("c", "b")].map(|(node, manager)| (node.to_owned(), manager.to_owned()));
        assert_eq!(managers, HashMap::from(expected));
    }
}
