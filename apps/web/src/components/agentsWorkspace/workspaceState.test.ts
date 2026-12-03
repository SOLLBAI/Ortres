import * as Cause from "effect/Cause";
import { AsyncResult } from "effect/reactivity";
import { describe, expect, it } from "vite-plus/test";

import { createAgent, parseWorkspaceState, seedWorkspace } from "./workspaceData";
import {
  addAgentToWorkspace,
  deleteGroupFromWorkspace,
  undoDeleteGroupInWorkspace,
  workspaceSaveResult,
} from "./workspaceState";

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

describe("deleteGroupFromWorkspace", () => {
  const deletedAt = "2026-01-01T00:00:00.000Z";

  it("marks the team without removing its agents, edges, tasks or messages", () => {
    const state = seedWorkspace("project", "/workspace");
    const group = state.groups[0]!;
    const next = deleteGroupFromWorkspace(state, group.id, deletedAt);
    expect(next.groups.find((candidate) => candidate.id === group.id)?.deletedAt).toBe(deletedAt);
    expect(next.agents).toHaveLength(state.agents.length);
    expect(
      next.agents.filter((agent) => agent.groupId === group.id).map((agent) => agent.id),
    ).toEqual(state.agents.filter((agent) => agent.groupId === group.id).map((agent) => agent.id));
    expect(next.edges).toBe(state.edges);
    expect(next.tasks).toBe(state.tasks);
    expect(next.messages).toBe(state.messages);
    expect(next.events).toBe(state.events);
    expect(deleteGroupFromWorkspace(next, group.id, "2026-01-02T00:00:00.000Z")).toBe(next);
  });

  it("restores inside the window and keeps the deletion after it expires", () => {
    const state = seedWorkspace("project", "/workspace");
    const group = state.groups[0]!;
    const deleted = deleteGroupFromWorkspace(state, group.id, deletedAt);
    const restored = undoDeleteGroupInWorkspace(deleted, group.id, Date.parse(deletedAt) + 1_000);
    expect(
      restored.groups.find((candidate) => candidate.id === group.id)?.deletedAt,
    ).toBeUndefined();
    expect(undoDeleteGroupInWorkspace(restored, group.id)).toBe(restored);
    expect(
      undoDeleteGroupInWorkspace(deleted, group.id, Date.parse(deletedAt) + 60 * 60 * 1000),
    ).toBe(deleted);
  });

  it("round-trips deletedAt through the saved document", () => {
    const state = seedWorkspace("project", "/workspace");
    const group = state.groups[0]!;
    const next = deleteGroupFromWorkspace(state, group.id, deletedAt);
    const reloaded = parseWorkspaceState(JSON.stringify(next), "project");
    expect(reloaded?.groups.find((candidate) => candidate.id === group.id)?.deletedAt).toBe(
      deletedAt,
    );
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
