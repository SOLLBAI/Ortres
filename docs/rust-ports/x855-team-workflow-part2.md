# X855 (#2121): teamWorkflow.ts part 2

Source: `packages/shared/src/teamWorkflow.ts` lines 321-597 in the issue (current file
is 608 lines; see scope note).
Target: `rust/crates/ortres-shared/src/team_workflow/extract_mermaid_block.rs`, with
`mod extract_mermaid_block;` added to `rust/crates/ortres-shared/src/team_workflow/mod.rs`.

## Dependency check

- `#1976` (X854, teamWorkflow.ts lines 1-320) is closed/merged as PR #3262.
  `rust/crates/ortres-shared/src/team_workflow/mod.rs` provides the shared types and
  parser this part builds on:
  - `WorkflowEdgeKind`, `WorkflowEdgeCondition`, `WorkflowNode`, `WorkflowLink`,
    `ParsedWorkflow`
  - `parse_workflow_mermaid(&str) -> ParsedWorkflow` (sets `nodes`, `links`, `errors`, ...)
- No new dependency is needed beyond `regex` (already an `ortres-shared` dependency).

## Scope note / discrepancy

The issue says lines 321-597 and its declaration list covers:
`extractMermaidBlock`, `WORKFLOW_MAX_ROWS_PER_COLUMN`, `layoutWorkflowNodes`,
`WorkflowIssueCode`, `WorkflowIssue`, `WorkflowLimits`, `DEFAULT_WORKFLOW_LIMITS`,
`WorkflowValidationAgent`, `WorkflowValidationEdge`, Tarjan helper `loops`,
`validateWorkflow`.

The current TS file has `validateWorkflow` at lines 478-581 and an additional exported
`delegationManagers` at lines 587-608 (beyond the 597 line stated in the issue). Flag
this in the issue comment: port the declarations in scope, and ask whether
`delegationManagers` belongs here or in a follow-up issue. Do not silently drop or
invent an export.

## Types / constants mapping

- `WORKFLOW_MAX_ROWS_PER_COLUMN = 4`.
- `WorkflowIssueCode` enum with exact serde string values:
  `unbounded-loop`, `too-deep`, `too-many-reports`, `unreachable`, `isolated`,
  `missing-harness`.
- `WorkflowIssue { code: WorkflowIssueCode, agent_ids: Vec<String>, detail:
  Option<BTreeMap<String, i64>> }` (detail values are integer depth/reports/limit;
  omit field when None; serialize `agentIds` camelCase).
- `WorkflowLimits { max_depth: i64, max_reports: i64 }`;
  `DEFAULT_WORKFLOW_LIMITS = { maxDepth: 5, maxReports: 7 }`.
- `WorkflowValidationAgent { id, parent_id: Option<String>, provider_instance_id,
  harness }` (camelCase JSON names).
- `WorkflowValidationEdge { source, target, kind: Option<WorkflowEdgeKind>, max_loops:
  Option<i64> }` (reuse `WorkflowEdgeKind` from part 1; default kind when absent is
  treated as undefined -> not `"result"` in loop filtering).
- Layout return: `BTreeMap<String, WorkflowPosition { x: f64, y: f64 }>` (or ordered
  map; tests only call `.get`, preserve nodeIds if iteration order matters).

## Functions and algorithms

`extract_mermaid_block(text: &str) -> Option<String>` (325-335):

- Match all fenced blocks with case-insensitive `mermaid`:
  JS `/```mermaid\s*\n([\s\S]*?)```/gi` -> Rust regex
  `(?is)```mermaid\s*\n(.*?)````; block 1 is `match[1].trim()` (use JS whitespace
  trim semantics if available; `js_text::js_trim` exists in `ortres-shared`).
- No blocks -> `None`.
- `clean = blocks.iter().rev().find(|block| { let p = parse_workflow_mermaid(block);
  p.errors.is_empty() && !p.nodes.is_empty() })` (`findLast`).
- Return `clean.cloned().unwrap_or_else(|| blocks[0].clone())` (first block when none
  clean, so errors still surface). Do not re-parse in the return path.

`layout_workflow_nodes(node_ids: &[String], links: &[(String, String)], origin:
(Option<f64>, Option<f64>))` (345-390):

- `origin` defaults `{ x: 80, y: 80 }`; use `(f64, f64)` with default wrapper or explicit
  `origin_x`, `origin_y` args matching default semantics.
- `level` map initialized to 0 for all nodeIds; maps preserve key order in TS but only
  values are used. Longest-path passes: `for pass in 0..node_ids.len()`; for each link
  skip self-links and links whose endpoints are not both in level; `next = level[from]+1`;
  if `next > level[to] && next < node_ids.len()` update and changed = true; break if !changed.
- `per_level: BTreeMap<i64, i64>` counts nodes by `level` default 0.
- `level_start: BTreeMap<i64, i64>`: iterate keys ascending; set start = nextColumn;
  nextColumn += ceil(count / 4).
- rows map; iterate `node_ids` in order; `column = level[id]`; `index = rows[column]`
  (default 0); increment; `visualColumn = levelStart[column] + floor(index / 4)`;
  position = `(origin.x + visualColumn*300, origin.y + (index % 4)*170)`.
- Note `f64` arithmetic: all values integers here; JS calls them numbers; use f64 for
  drop-in and exact `80.0`/`380.0`/`250.0` expectations.

`loops(ids, edges)` (432-472), Tarjan SCC:

- adjacency preserves ids order and edge insertion; edges with source not in ids are
  ignored (TS `next.get(source)?.push`).
- `index`, `low` maps, counter, stack, onStack set, groups vec.
- recursive visit: assign index/low=counter, counter+=1, push, onStack insert; for each
  target in adjacency: if not indexed visit and low[id]=min(low[id],low[target]); else
  if onStack low[id]=min(low[id],index[target]); when low==index pop group until id;
  selfLoop = group.len()==1 && adjacency[id].contains(id); push group if len>1 or selfLoop.
- Outer loop visits ids in order only if not indexed. Output group ordering matches TS.

`validate_workflow(agents, edges, deputy_id: Option<&str>, limits)` (478-581):

- `ids`, `in_team` set; `team_edges` filters both endpoints in team.
- Loop checks: `loop_edges = team_edges.filter(kind != Result)` (`result` edges excluded);
  `uncapped = loop_edges.filter(max_loops.unwrap_or(0) <= 0)`; for each group in
  `loops(ids, uncapped)` push `unbounded-loop { agentIds: group }`.
- Management tree: `parent_of` map from agents; `reports` map preserving agent order
  (use `Vec`/`IndexMap`-like order); for each agent with parentId Some and in team append
  agent.id to reports[parent]. `depthOf(id)`: loop `current != deputyId`, count depth
  starting 0; parent = parentOf[current] (None if absent); if parent null or not in team
  or already seen -> return depth; mark seen; current = parent; when reaches deputyId
  return depth. `deep = agents.filter(depthOf(id) > max_depth)`; if non-empty push
  `too-deep { agentIds, detail: { depth: max(depthOf), limit: max_depth } }` (recompute
  max as TS does; preserve detail key names "depth", "limit").
- For each `(managerId, team)` in reports insertion order where `team.len() > max_reports`
  push `too-many-reports { agentIds: [managerId], detail: { reports: team.len(), limit:
  max_reports } }`.
- Reachability only when `deputyId` Some and in team:
  - neighbours map ids -> []; add team edge source->target; for reports add
    manager->each report;
  - BFS from deputy; reached set;
  - `linked` set of all team edge endpoints;
  - `isolated = agents.filter(id != deputy && !linked.contains(id) &&
    !reports.has_key(id) && !(parentId Some && parent in team))`;
    push `isolated { agentIds }` if non-empty;
  - `unreachable = agents.filter(!reached.contains(id) && !isolatedIds.contains(id))`;
    push `unreachable { agentIds }` if non-empty.
- `noHarness = agents.filter(providerInstanceId.trim().is_empty() &&
  harness.trim().is_empty())` (Rust `trim` matches JS trim for normal whitespace; use
  JS trim helper if exact); push `missing-harness { agentIds }` if non-empty.
- Return issues in exact push order.

`delegationManagers` (587-608): include only if issue owner confirms scope; algorithm:
managers map; for each link where kind == Delegation and target not already managed:
skip if source == target or `reportsTo(source, target)` (walk managers chain up to
1000 steps guard); else `managers[target] = source`; return map.

## Tests to port (`packages/shared/src/teamWorkflow.test.ts`, 3 cases)

The file only has `describe("layoutWorkflowNodes")` with three tests:

1. wraps wide fan-out (manager + 11 members) into several columns, max 4 per visual
   column, x spread >1 column, height <= 3*170, manager at (80,80), members x > 80.
2. keeps small teams one-column-per-level: manager (80,80), first (380,80), second
   (380,250).
3. next level starts after wrapped columns: 5 members wrap 4+1 -> lead x = 80 + 3*300.

After wiring the module, run `cargo fmt --check`, `cargo clippy --workspace -- -D warnings`,
`cargo test -p ortres-shared`. If validateWorkflow is implemented, add focused branch
tests in the Rust module (they are not in the TS test file; list any extra cases clearly
in the issue report).

## Questions / risks

- Scope boundary for `delegationManagers` beyond the issue's stated 597 lines.
- `BTreeMap` vs insertion order: layout tests do not iterate the returned map; keep
  deterministic order if future callers depend on TS Map order.
- `WorkflowIssue.detail` numeric map: confirm integer-only values (depth/report count/
  limit) are sufficient; use i64 or serde_json::Number if arbitrary values ever appear.
