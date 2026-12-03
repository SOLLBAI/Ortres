import * as Cause from "effect/Cause";
import { AsyncResult } from "effect/reactivity";
import { describe, expect, it } from "vite-plus/test";

import { createAgent, parseWorkspaceState, seedWorkspace } from "./workspaceData";
import {
  addAgentToWorkspace,
  removeAgentsFromWorkspace,
  updateAgentInWorkspace,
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

describe("updateAgentInWorkspace", () => {
  it("updates the same agent and rewires its parent edge", () => {
    const seed = seedWorkspace("project", "/workspace");
    const standalone = createAgent({ name: "Solo" });
    const state = addAgentToWorkspace(seed, standalone);
    const parent = state.agents[0]!;
    const next = updateAgentInWorkspace(state, standalone.id, {
      name: "Renamed",
      parentId: parent.id,
    });
    expect(next.agents).toHaveLength(state.agents.length);
    expect(next.agents.find((agent) => agent.id === standalone.id)?.name).toBe("Renamed");
    expect(
      next.edges.some(
        (edge) =>
          edge.source === parent.id && edge.target === standalone.id && edge.kind === "delegation",
      ),
    ).toBe(true);
    const group = state.groups[0]!;
    expect(next.groups.find((candidate) => candidate.id === group.id)?.leaderId).toBe(
      group.leaderId,
    );

    const rooted = updateAgentInWorkspace(next, standalone.id, { parentId: null });
    expect(
      rooted.edges.some((edge) => edge.target === standalone.id && edge.kind === "delegation"),
    ).toBe(false);
  });

  it("drops a missing or self parent", () => {
    const seed = seedWorkspace("project", "/workspace");
    const standalone = createAgent({ name: "Solo" });
    const state = addAgentToWorkspace(seed, standalone);
    expect(
      updateAgentInWorkspace(state, standalone.id, { parentId: standalone.id }).agents.find(
        (agent) => agent.id === standalone.id,
      )?.parentId,
    ).toBeNull();
    expect(
      updateAgentInWorkspace(state, standalone.id, { parentId: "missing" }).agents.find(
        (agent) => agent.id === standalone.id,
      )?.parentId,
    ).toBeNull();
  });
});

describe("removeAgentsFromWorkspace", () => {
  it("removes a standalone agent, its edges, tasks, and child links", () => {
    const seed = seedWorkspace("project", "/workspace");
    const standalone = createAgent({ name: "Solo" });
    const withAgent = addAgentToWorkspace(seed, standalone);
    const child = createAgent({ name: "Child", parentId: standalone.id });
    const state = addAgentToWorkspace(withAgent, child);
    const withTask = {
      ...state,
      tasks: [
        ...state.tasks,
        {
          id: "task-1",
          agentId: standalone.id,
          title: "Move",
          status: "queued" as const,
          progress: 0,
          startedAt: "2026-01-01T00:00:00.000Z",
          finishedAt: null,
          result: "",
        },
      ],
    };

    const next = removeAgentsFromWorkspace(withTask, [standalone.id]);
    expect(next.agents.some((agent) => agent.id === standalone.id)).toBe(false);
    expect(next.agents.find((agent) => agent.id === child.id)?.parentId).toBeNull();
    expect(
      next.edges.some((edge) => edge.source === standalone.id || edge.target === standalone.id),
    ).toBe(false);
    expect(next.tasks.some((task) => task.agentId === standalone.id)).toBe(false);
  });

  it("leaves a team member and its manager in place", () => {
    const state = seedWorkspace("project", "/workspace");
    const member = state.agents.find((agent) => agent.groupId !== null)!;
    const group = state.groups[0]!;
    expect(removeAgentsFromWorkspace(state, [member.id])).toBe(state);
    expect(state.agents.some((agent) => agent.id === member.id)).toBe(true);
    expect(state.groups.find((candidate) => candidate.id === group.id)?.leaderId).toBe(
      group.leaderId,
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
