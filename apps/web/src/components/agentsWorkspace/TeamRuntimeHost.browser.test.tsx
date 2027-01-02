import { expect, it, vi } from "vite-plus/test";

import { render } from "../../../test/render";
import { TeamRuntimeHost } from "./TeamRuntimeHost";
import { teamRuntimeRegistry } from "./teamRuntimeRegistry";
import { workspaceLocalStore } from "./workspaceLocalStore";

const mock = vi.hoisted(() => ({
  settle: vi.fn(),
  onSettle: null as
    | null
    | ((requestId: string, outcome: { succeeded: boolean; text: string }) => void),
  runtimeMounts: 0,
}));

const PROJECT = { environmentId: "env", id: "project", title: "Project", workspaceRoot: "/repo" };
const KEY = "env:project";

vi.mock("~/state/entities", () => ({ useProjects: () => [PROJECT] }));
vi.mock("~/state/environments", () => ({ useEnvironmentProviders: () => new Map() }));
vi.mock("~/hooks/useSettings", () => ({ useEnvironmentSettings: () => ({}) }));
vi.mock("~/state/query", () => ({
  useEnvironmentQuery: () => ({ data: null, failure: null }),
}));
vi.mock("~/state/vcs", () => ({ vcsEnvironment: { status: () => "status" } }));
vi.mock("~/providerInstances", () => ({
  providerInstanceEntriesFor: () => [],
  isProviderInstancePickerVisible: () => true,
}));
vi.mock("~/modelSelection", () => ({ getAppModelOptionsForInstance: () => [] }));
vi.mock("./GroupSessionWatchers", async () => {
  const { useEffect } = await import("react");
  return {
    GroupSessionWatchers: (props: { onSettle: NonNullable<typeof mock.onSettle> }) => {
      mock.onSettle = props.onSettle;
      useEffect(() => {
        mock.runtimeMounts += 1;
        return () => {
          mock.runtimeMounts -= 1;
        };
      }, []);
      return null;
    },
  };
});
vi.mock("./useAgentsWorkspace", () => ({
  useAgentsWorkspace: () => ({
    localReady: true,
    state: {
      version: 1,
      projectId: "project",
      agents: [],
      edges: [],
      groups: [],
      tasks: [],
      messages: {},
      events: [],
      viewport: { x: 0, y: 0, zoom: 1 },
      updatedAt: "2026-12-09T10:00:00.000Z",
      groupRequests: [
        {
          id: "request",
          groupId: "team",
          agentId: "member",
          messageId: "message",
          text: "Fix the bug",
          status: "running",
          createdAt: "2026-12-09T10:00:00.000Z",
          threadId: "thread",
          turnMessageId: "turn",
        },
      ],
    },
    settleGroupSessionRequest: mock.settle,
    claimGroupRequest: vi.fn(),
    claimEndedRequest: vi.fn(),
    startQueuedTurn: vi.fn(),
    cancelQueuedTurn: vi.fn(),
    heldTeamIds: new Set(),
    heldFollowUpCounts: new Map(),
  }),
}));

it("a reload with a running request settles it with no Agents page", async () => {
  const load = vi.spyOn(workspaceLocalStore, "load").mockResolvedValue({
    state: {
      version: 1,
      projectId: "project",
      agents: [],
      edges: [],
      groups: [],
      tasks: [
        {
          id: "task",
          agentId: "member",
          title: "Fix the bug",
          status: "queued",
          progress: 0,
          startedAt: "2026-12-09T10:00:00.000Z",
          finishedAt: null,
          result: "",
        },
      ],
      messages: {},
      events: [],
      viewport: { x: 0, y: 0, zoom: 1 },
      updatedAt: "2026-12-09T10:00:00.000Z",
      groupRequests: [],
    },
    localCopy: true,
    pendingLocalEdits: false,
  });
  try {
    await using _screen = await render(<TeamRuntimeHost />);
    // No Agents page retain: the saved team work wakes the runtime by itself.
    await vi.waitFor(() => expect(teamRuntimeRegistry.workspace(KEY)).not.toBeNull());
    expect(mock.runtimeMounts).toBe(1);

    // The member's session finishes: its watcher settles the request with no page open.
    mock.onSettle?.("request", { succeeded: true, text: "Fixed." });
    expect(mock.settle).toHaveBeenCalledWith("request", { succeeded: true, text: "Fixed." }, null);
  } finally {
    load.mockRestore();
  }
});

it("opening the Agents page adds no second runtime, and leaving it keeps the request settling", async () => {
  mock.settle.mockClear();
  teamRuntimeRegistry.wake(KEY);
  await using _screen = await render(<TeamRuntimeHost />);
  await vi.waitFor(() => expect(mock.runtimeMounts).toBe(1));

  const leave = teamRuntimeRegistry.retain(KEY);
  expect(teamRuntimeRegistry.mountedKeys()).toEqual([KEY]);
  expect(mock.runtimeMounts).toBe(1);

  leave();
  expect(mock.runtimeMounts).toBe(1);
  mock.onSettle?.("request", { succeeded: true, text: "Fixed." });
  expect(mock.settle).toHaveBeenCalledWith("request", { succeeded: true, text: "Fixed." }, null);
});
