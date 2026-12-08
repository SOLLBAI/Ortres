import { describe, expect, it } from "vite-plus/test";

import {
  restoreWorkflow,
  unlinkWorkflowSelection,
  workflowChanged,
  workflowSnapshot,
} from "./workflowDraft";
import type { AgentsWorkspaceState, WorkspaceAgent, WorkspaceEdge } from "./types";

const agent = (id: string, groupId: string, x = 0) =>
  ({
    id,
    name: id,
    role: "",
    groupId,
    parentId: null,
    x,
    y: 0,
    status: "idle",
  }) as unknown as WorkspaceAgent;
const edge = (id: string, source: string, target: string) =>
  ({ id, source, target, kind: "delegation", condition: "always" }) as unknown as WorkspaceEdge;

function state(): AgentsWorkspaceState {
  return {
    agents: [agent("a", "team"), agent("b", "team"), agent("z", "other")],
    edges: [edge("ab", "a", "b"), edge("zz", "z", "z")],
  } as unknown as AgentsWorkspaceState;
}

describe("workflowDraft", () => {
  it("sees the team's changes and puts them back without touching other teams", () => {
    const before = state();
    const snapshot = workflowSnapshot(before, "team");
    expect(workflowChanged(snapshot, before)).toBe(false);

    const edited: AgentsWorkspaceState = {
      ...before,
      agents: [
        { ...agent("a", "team", 240), status: "running", threadId: "t-1" } as WorkspaceAgent,
        agent("b", "team"),
        agent("z", "other", 99),
        agent("new", "team"),
      ],
      edges: [edge("ba", "b", "a"), edge("zz2", "z", "z")],
    };
    expect(workflowChanged(snapshot, edited)).toBe(true);

    const restored = restoreWorkflow(edited, snapshot);
    expect(workflowChanged(snapshot, restored)).toBe(false);
    expect(restored.agents.map((candidate) => candidate.id)).toEqual(["a", "b", "z"]);
    // The member keeps its session and status; only its place goes back.
    expect(restored.agents[0]).toMatchObject({ x: 0, status: "running", threadId: "t-1" });
    // The other team's change stays.
    expect(restored.agents[2]?.x).toBe(99);
    expect(restored.edges.map((candidate) => candidate.id).toSorted()).toEqual(["ab", "zz2"]);
  });

  it("Ctrl+A + Delete + Cancel only touches the open team's links", () => {
    const before = {
      ...state(),
      agents: [agent("a", "team"), agent("b", "team"), agent("z", "other"), agent("y", "other")],
      edges: [
        edge("ab", "a", "b"),
        edge("zy", "z", "y"),
        // A link that crosses teams belongs to the other team as well.
        edge("az", "a", "z"),
      ],
    } as unknown as AgentsWorkspaceState;
    const snapshot = workflowSnapshot(before, "team");
    expect(snapshot.edges.map((candidate) => candidate.id)).toEqual(["ab"]);

    // Ctrl+A is limited to the team's members, so Delete unlinks only the team's own edge.
    const selected = new Set(
      before.agents
        .filter((candidate) => candidate.groupId === "team")
        .map((candidate) => candidate.id),
    );
    const deleted = unlinkWorkflowSelection(before, "team", selected);
    expect(deleted.edges.map((candidate) => candidate.id).toSorted()).toEqual(["az", "zy"]);

    const restored = restoreWorkflow(deleted, snapshot);
    expect(restored.edges.map((candidate) => candidate.id).toSorted()).toEqual(["ab", "az", "zy"]);
  });
});
