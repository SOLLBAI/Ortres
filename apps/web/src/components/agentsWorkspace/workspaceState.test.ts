import * as Cause from "effect/Cause";
import { AsyncResult } from "effect/reactivity";
import { describe, expect, it } from "vite-plus/test";

import { createAgent, parseWorkspaceState, seedWorkspace } from "./workspaceData";
import { addAgentToWorkspace, workspaceSaveResult } from "./workspaceState";

describe("addAgentToWorkspace", () => {
  it("adds exactly one agent and ignores a repeated save", () => {
    const state = seedWorkspace("project", "/workspace");
    const agent = createAgent({ name: "Reviewer" });
    const next = addAgentToWorkspace(state, agent);
    expect(next.agents.filter((candidate) => candidate.id === agent.id)).toHaveLength(1);
    expect(addAgentToWorkspace(next, agent)).toBe(next);
  });

  it("preserves a live parent as a delegation edge and leaves team state alone", () => {
    const state = seedWorkspace("project", "/workspace");
    const parent = state.agents[0]!;
    const child = createAgent({ name: "Child", parentId: parent.id });
    const next = addAgentToWorkspace(state, child);
    expect(next.agents.find((candidate) => candidate.id === child.id)?.parentId).toBe(parent.id);
    expect(
      next.edges.some(
        (edge) =>
          edge.source === parent.id && edge.target === child.id && edge.kind === "delegation",
      ),
    ).toBe(true);
    const group = state.groups[0]!;
    expect(next.groups.find((candidate) => candidate.id === group.id)?.leaderId).toBe(
      group.leaderId,
    );
  });

  it("drops a parent that no longer exists", () => {
    const state = seedWorkspace("project", "/workspace");
    const child = createAgent({ name: "Child", parentId: "missing-parent" });
    const next = addAgentToWorkspace(state, child);
    expect(next.agents.find((candidate) => candidate.id === child.id)?.parentId).toBeNull();
    expect(next.edges).toHaveLength(state.edges.length);
  });

  it("round-trips a new child through the persisted workspace document", () => {
    const state = seedWorkspace("project", "/workspace");
    const parent = state.agents[0]!;
    const child = createAgent({ name: "Child", parentId: parent.id });
    const next = addAgentToWorkspace(state, child);
    const reloaded = parseWorkspaceState(JSON.stringify(next), "project");
    expect(reloaded).not.toBeNull();
    expect(reloaded!.agents.find((candidate) => candidate.id === child.id)?.parentId).toBe(
      parent.id,
    );
    expect(
      reloaded!.edges.some((edge) => edge.source === parent.id && edge.target === child.id),
    ).toBe(true);
  });
});

describe("workspaceSaveResult", () => {
  it("reports success", () => {
    expect(workspaceSaveResult(AsyncResult.success(undefined))).toEqual({ ok: true });
  });

  it("keeps the server error for the form", () => {
    expect(workspaceSaveResult(AsyncResult.failure(Cause.fail(new Error("save failed"))))).toEqual({
      ok: false,
      message: "save failed",
    });
  });

  it("falls back to the form's generic message for a non-error cause", () => {
    const result = workspaceSaveResult(AsyncResult.failure(Cause.fail("no message")));
    expect(result).toEqual({ ok: false, message: "no message" });
  });
});
