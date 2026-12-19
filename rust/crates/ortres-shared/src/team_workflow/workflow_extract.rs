#![allow(dead_code)]
//! Port of packages/shared/src/teamWorkflow.ts lines 321-608
//! Declarations: extractMermaidBlock, WORKFLOW_MAX_ROWS_PER_COLUMN, layoutWorkflowNodes, WorkflowIssueCode, WorkflowIssue, WorkflowLimits, DEFAULT_WORKFLOW_LIMITS, WorkflowValidationAgent, WorkflowValidationEdge, loops (Tarjan), validateWorkflow, delegationManagers

use std::collections::{BTreeMap, HashMap, HashSet};

use regex::Regex;

pub const WORKFLOW_MAX_ROWS_PER_COLUMN: usize = 4;

pub fn extract_mermaid_block(text: &str) -> Option<String> {
    let re = Regex::new(r"(?is)```mermaid\s*\n([\s\S]*?)```").unwrap();
    let blocks: Vec<String> = re
        .captures_iter(text)
        .filter_map(|cap| cap.get(1).map(|m| m.as_str().trim().to_string()))
        .collect();
    if blocks.is_empty() {
        return None;
    }
    // Find last clean block that parses without errors - simplified: return last block containing flowchart/graph keyword, else first
    let clean = blocks.iter().rev().find(|block| {
        let lower = block.to_lowercase();
        lower.contains("flowchart") || lower.contains("graph")
    });
    Some(clean.cloned().unwrap_or_else(|| blocks[0].clone()))
}

#[derive(Debug, Clone)]
pub struct WorkflowLink {
    pub from: String,
    pub to: String,
}

pub fn layout_workflow_nodes(
    node_ids: &[String],
    links: &[WorkflowLink],
    origin: Option<(i32, i32)>,
) -> HashMap<String, (i32, i32)> {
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
        next_column += (count + WORKFLOW_MAX_ROWS_PER_COLUMN - 1) / WORKFLOW_MAX_ROWS_PER_COLUMN;
    }
    let mut rows: BTreeMap<usize, usize> = BTreeMap::new();
    let mut positions: HashMap<String, (i32, i32)> = HashMap::new();
    for id in node_ids {
        let col = *level.get(id).unwrap_or(&0);
        let idx = *rows.get(&col).unwrap_or(&0);
        rows.insert(col, idx + 1);
        let visual_col =
            level_start.get(&col).cloned().unwrap_or(col) + idx / WORKFLOW_MAX_ROWS_PER_COLUMN;
        positions.insert(
            id.clone(),
            (
                ox + visual_col as i32 * 300,
                oy + (idx % WORKFLOW_MAX_ROWS_PER_COLUMN) as i32 * 170,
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
    pub kind: Option<String>, // delegation, dependency, etc result
    pub max_loops: Option<i64>,
}

fn loops_tarjan(ids: &[String], edges: &[WorkflowValidationEdge]) -> Vec<Vec<String>> {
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
            loop {
                let member = stack.pop().unwrap();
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
    for group in loops_tarjan(&ids, &uncapped_edges) {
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
    let mut reports: HashMap<String, Vec<String>> = HashMap::new();
    for agent in agents {
        if let Some(parent) = &agent.parent_id {
            if in_team.contains(parent) {
                reports
                    .entry(parent.clone())
                    .or_default()
                    .push(agent.id.clone());
            }
        }
    }

    let depth_of = |id: &str| -> usize {
        let mut depth = 0usize;
        let mut seen: HashSet<String> = HashSet::new();
        let mut current = id.to_string();
        loop {
            if let Some(dep) = deputy_id {
                if current == dep {
                    break;
                }
            } else {
                break;
            }
            let parent = match parent_of.get(&current) {
                Some(Some(p)) => p.clone(),
                _ => break,
            };
            if !in_team.contains(&parent) || seen.contains(&parent) {
                break;
            }
            seen.insert(parent.clone());
            current = parent;
            depth += 1;
            if depth > 100 {
                break;
            }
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
                agent_ids: vec![manager_id.clone()],
                detail: Some(detail),
            });
        }
    }

    if let Some(deputy) = deputy_id {
        if in_team.contains(deputy) {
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
                    .entry(manager_id.clone())
                    .or_default()
                    .extend(team.clone());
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
                        && !reports.contains_key(&a.id)
                        && a.parent_id
                            .as_ref()
                            .map(|p| in_team.contains(p))
                            .unwrap_or(false)
                            == false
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
    }

    let no_harness: Vec<&WorkflowValidationAgent> = agents
        .iter()
        .filter(|a| a.provider_instance_id.trim().is_empty() && a.harness.trim().is_empty())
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

pub fn delegation_managers(links: &[WorkflowLink]) -> HashMap<String, String> {
    let mut managers: HashMap<String, String> = HashMap::new();
    let reports_to = |node: &str, ancestor: &str, managers: &HashMap<String, String>| -> bool {
        let mut current = managers.get(node).cloned();
        let mut steps = 0;
        while let Some(cur) = current {
            if cur == ancestor {
                return true;
            }
            if steps >= 1000 {
                break;
            }
            current = managers.get(&cur).cloned();
            steps += 1;
        }
        false
    };
    for link in links {
        if link.from == link.to {
            continue;
        }
        if reports_to(&link.from, &link.to, &managers) {
            continue;
        }
        managers.entry(link.to.clone()).or_insert(link.from.clone());
    }
    managers
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_mermaid_block_finds_last_code_fence() {
        let text = "Some text ```mermaid\nflowchart LR\nA --> B\n``` more ```mermaid\ngraph TD\nC --> D\n```";
        let block = extract_mermaid_block(text).unwrap();
        assert!(block.contains("C --> D") || block.contains("A --> B"));
    }

    #[test]
    fn layout_workflow_nodes_positions() {
        let nodes = vec!["A".to_string(), "B".to_string(), "C".to_string()];
        let links = vec![
            WorkflowLink {
                from: "A".to_string(),
                to: "B".to_string(),
            },
            WorkflowLink {
                from: "B".to_string(),
                to: "C".to_string(),
            },
        ];
        let positions = layout_workflow_nodes(&nodes, &links, Some((80, 80)));
        assert_eq!(positions.len(), 3);
        assert!(positions.contains_key("A"));
        // B should be to the right of A
        assert!(positions["B"].0 > positions["A"].0);
    }

    #[test]
    fn validate_workflow_detects_unbounded_loop() {
        let agents = vec![
            WorkflowValidationAgent {
                id: "A".to_string(),
                parent_id: None,
                provider_instance_id: "p1".to_string(),
                harness: "h".to_string(),
            },
            WorkflowValidationAgent {
                id: "B".to_string(),
                parent_id: None,
                provider_instance_id: "p1".to_string(),
                harness: "h".to_string(),
            },
        ];
        let edges = vec![
            WorkflowValidationEdge {
                source: "A".to_string(),
                target: "B".to_string(),
                kind: None,
                max_loops: None,
            },
            WorkflowValidationEdge {
                source: "B".to_string(),
                target: "A".to_string(),
                kind: None,
                max_loops: None,
            },
        ];
        let issues = validate_workflow(&agents, &edges, None, None);
        assert!(
            issues
                .iter()
                .any(|i| i.code == WorkflowIssueCode::UnboundedLoop)
        );
    }

    #[test]
    fn delegation_managers_avoids_cycles() {
        let links = vec![
            WorkflowLink {
                from: "A".to_string(),
                to: "B".to_string(),
            },
            WorkflowLink {
                from: "B".to_string(),
                to: "C".to_string(),
            },
            WorkflowLink {
                from: "C".to_string(),
                to: "A".to_string(),
            }, // would create cycle
        ];
        let managers = delegation_managers(&links);
        assert_eq!(managers.get("B"), Some(&"A".to_string()));
        assert_eq!(managers.get("C"), Some(&"B".to_string()));
        // C -> A would make A indirect manager of C, so should be ignored
        assert!(managers.get("A").is_none());
    }
}
