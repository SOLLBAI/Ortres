import { describe, expect, it } from "vite-plus/test";

import { workflowProposalChanges } from "./proposalDiff";
import type { WorkspaceEdge, WorkspaceProposal } from "./types";
import { createAgent } from "./workspaceData";

const manager = { ...createAgent({ name: "Manager", groupId: "team-1" }), instructions: "Lead" };
const worker = { ...createAgent({ name: "Worker", groupId: "team-1" }), instructions: "Old rules" };

const edge = (
  source: string,
  target: string,
  kind: WorkspaceEdge["kind"] = "delegation",
): WorkspaceEdge => ({
  id: `${source}-${target}-${kind}`,
  source,
  target,
  kind,
  condition: "always",
});

const proposal = (overrides: Partial<Extract<WorkspaceProposal, { kind: "workflow" }>> = {}) =>
  ({
    id: "p1",
    kind: "workflow",
    createdBy: manager.id,
    createdAt: "2026-12-05T00:00:00.000Z",
    summary: "Workflow",
    mermaid: "flowchart LR",
    signature: "sig",
    edges: [edge(manager.id, worker.id)],
    agents: [
      { id: manager.id, parentId: null, x: 0, y: 0 },
      {
        id: worker.id,
        parentId: manager.id,
        x: 10,
        y: 10,
        instructions: "New rules",
      },
    ],
    ...overrides,
  }) satisfies WorkspaceProposal;

describe("workflowProposalChanges", () => {
  it("shows a member prompt diff and link changes against the team", () => {
    const changes = workflowProposalChanges(
      proposal(),
      [manager, worker],
      [edge(manager.id, worker.id)],
    );
    expect(changes?.prompts).toEqual([
      { agentId: worker.id, name: "Worker", before: "Old rules", after: "New rules" },
    ]);
    expect(changes?.links).toEqual([]);
  });

  it("names links the workflow adds and removes", () => {
    const other = createAgent({ name: "Other", groupId: "team-1" });
    const changes = workflowProposalChanges(
      proposal({
        edges: [edge(manager.id, other.id)],
        agents: [
          { id: manager.id, parentId: null, x: 0, y: 0 },
          { id: worker.id, parentId: manager.id, x: 10, y: 10 },
          { id: other.id, parentId: manager.id, x: 20, y: 20 },
        ],
      }),
      [manager, worker, other],
      [edge(manager.id, worker.id)],
    );
    expect(changes?.links).toEqual([
      {
        change: "removed",
        sourceName: "Manager",
        targetName: "Worker",
        kind: "delegation",
        condition: "always",
      },
      {
        change: "added",
        sourceName: "Manager",
        targetName: "Other",
        kind: "delegation",
        condition: "always",
      },
    ]);
  });

  it("has nothing to show for a task plan", () => {
    expect(
      workflowProposalChanges(
        {
          id: "p2",
          kind: "tasks",
          createdBy: manager.id,
          createdAt: "2026-12-05T00:00:00.000Z",
          summary: "Plan",
          signature: "sig",
          tasks: [],
        },
        [manager, worker],
        [],
      ),
    ).toBeNull();
  });
});
