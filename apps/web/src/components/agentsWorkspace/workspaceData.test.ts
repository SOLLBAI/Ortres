import { describe, expect, it } from "vite-plus/test";

import {
  createAgent,
  draftAgentFromDescription,
  isStarterTeamWorkspace,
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

  it("recognises the untouched sample so a new install can ignore it", () => {
    expect(isStarterTeamWorkspace(seedWorkspace("project", "/workspace"))).toBe(true);
  });

  it("keeps a sample the user has edited as their own team", () => {
    const renamed = seedWorkspace("project", "/workspace");
    const edited = {
      ...renamed,
      groups: renamed.groups.map((group) => ({ ...group, name: "My delivery team" })),
    };
    expect(isStarterTeamWorkspace(edited)).toBe(false);

    const withTask = seedWorkspace("project", "/workspace");
    const task = {
      ...withTask,
      tasks: [
        {
          id: "task-1",
          agentId: withTask.agents[0]!.id,
          title: "Ship it",
          status: "queued" as const,
          progress: 0,
          startedAt: withTask.updatedAt,
          finishedAt: null,
          result: "",
        },
      ],
    };
    expect(isStarterTeamWorkspace(task)).toBe(false);

    const withChat = seedWorkspace("project", "/workspace");
    const conversationId = withChat.groups[0]!.id;
    const chatted = {
      ...withChat,
      messages: {
        ...withChat.messages,
        [conversationId]: [
          ...withChat.messages[conversationId]!,
          { id: "m-extra", role: "user" as const, text: "Hello team", at: withChat.updatedAt },
        ],
      },
    };
    expect(isStarterTeamWorkspace(chatted)).toBe(false);

    const withModel = seedWorkspace("project", "/workspace");
    const ownModel = {
      ...withModel,
      agents: withModel.agents.map((agent, index) =>
        index === 1 ? { ...agent, providerInstanceId: "codex", model: "gpt-5" } : agent,
      ),
    };
    expect(isStarterTeamWorkspace(ownModel)).toBe(false);

    const withSession = seedWorkspace("project", "/workspace");
    const openedSession = {
      ...withSession,
      agents: withSession.agents.map((agent, index) =>
        index === 2 ? { ...agent, threadId: "thread-1" } : agent,
      ),
    };
    expect(isStarterTeamWorkspace(openedSession)).toBe(false);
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

describe("pauses left by an older Stop all", () => {
  const member = (id: string, groupId: string, pausedByUser: boolean) => ({
    id,
    name: id,
    groupId,
    pausedByUser,
  });
  const saved = (stopAllPausesCleared?: boolean) => ({
    agents: [
      member("manager", "stopped", false),
      member("a", "stopped", true),
      member("b", "stopped", true),
      member("c", "picked", true),
      member("d", "picked", false),
    ],
    edges: [],
    groups: [
      { id: "stopped", deputyId: "manager" },
      { id: "picked", deputyId: null },
    ],
    ...(stopAllPausesCleared === undefined ? {} : { stopAllPausesCleared }),
  });
  const paused = (loaded: ReturnType<typeof normalizeWorkspaceState>) =>
    loaded?.agents.filter((agent) => agent.pausedByUser === true).map((agent) => agent.id);

  it("unpauses a team whose members are all paused, once, and keeps a pause the user picked", () => {
    const loaded = normalizeWorkspaceState(saved(), "project");
    expect(paused(loaded)).toEqual(["c"]);
    expect(loaded?.stopAllPausesCleared).toBe(true);
  });

  it("leaves pauses alone once the workspace was cleared", () => {
    expect(paused(normalizeWorkspaceState(saved(true), "project"))).toEqual(["a", "b", "c"]);
  });
});
