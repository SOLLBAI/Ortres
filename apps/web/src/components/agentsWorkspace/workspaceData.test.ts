import { describe, expect, it } from "vite-plus/test";

import {
  createAgent,
  draftAgentFromDescription,
  normalizeWorkspaceState,
  parseWorkspaceState,
  seedWorkspace,
} from "./workspaceData";
import { retainWorkspaceState } from "./workspaceRetention";

describe("agent workspace data", () => {
  it("drafts a specialist from a description", () => {
    const draft = draftAgentFromDescription(
      "Own the API layer, design endpoints, and add integration tests for the server.",
    );
    expect(draft.role).toBe("Backend Agent");
    expect(draft.tools).toContain("run-tests");
  });

  it("creates a seed team with a dependency edge", () => {
    const state = seedWorkspace("project", "/workspace");
    expect(state.agents).toHaveLength(5);
    expect(state.edges.some((edge) => edge.kind === "dependency")).toBe(true);
  });

  it("defaults new agents to idle and root when none is given", () => {
    const agent = createAgent({ name: "Reviewer" });
    expect(agent.status).toBe("idle");
    expect(agent.parentId).toBeNull();
    expect(agent.maxDelegationDepth).toBe(2);
  });

  it("keeps a chosen avatar on the agent so it persists with the workspace", () => {
    const agent = createAgent({ name: "Reviewer", avatar: "🦊" });
    expect(agent.avatar).toBe("🦊");
    expect(createAgent({ name: "Reviewer" }).avatar).toBeUndefined();
  });

  it("parses an old-format server document without falling back to the seed", () => {
    const parsed = parseWorkspaceState(
      JSON.stringify({ projectId: "project", agents: [{ id: "a" }], edges: [] }),
      "project",
    );
    expect(parsed).not.toBeNull();
    expect(parsed?.agents).toHaveLength(1);
    expect(parsed?.groups).toEqual([]);
    expect(parsed?.messages).toEqual({});
  });
});

describe("a workspace saved by a crashed app", () => {
  it("drops a conversation stored as null instead of crashing the team page", () => {
    const seeded = seedWorkspace("project", "/workspace");
    const loaded = normalizeWorkspaceState(
      {
        ...seeded,
        messages: { team: null, member: [null, { id: "m1", text: "hi" }], other: "x" },
      },
      "project",
    )!;
    expect(Object.keys(loaded.messages)).toEqual(["member"]);
    expect(loaded.messages.member).toHaveLength(1);
    expect(() => retainWorkspaceState(loaded)).not.toThrow();
  });
});
