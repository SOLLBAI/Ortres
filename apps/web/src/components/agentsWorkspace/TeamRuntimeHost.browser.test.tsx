import { expect, it, vi } from "vite-plus/test";

import { render } from "../../../test/render";
import { TeamRuntimeHost } from "./TeamRuntimeHost";
import { teamRuntimeRegistry } from "./teamRuntimeRegistry";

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
    dispatchEarlyHandoffs: vi.fn(),
    startQueuedTurn: vi.fn(),
    cancelQueuedTurn: vi.fn(),
  }),
}));

it("a request settles while the Agents page is not mounted", async () => {
  await using _screen = await render(<TeamRuntimeHost />);
  expect(mock.runtimeMounts).toBe(0);

  // Opening the Agents page asks for the project's runtime.
  const leavePage = teamRuntimeRegistry.retain(KEY);
  await vi.waitFor(() => expect(teamRuntimeRegistry.workspace(KEY)).not.toBeNull());
  expect(mock.runtimeMounts).toBe(1);

  // The user goes to Chat. The member is still working, so the runtime stays.
  leavePage();
  expect(teamRuntimeRegistry.mountedKeys()).toEqual([KEY]);
  expect(mock.runtimeMounts).toBe(1);

  // The member's session finishes: its watcher settles the request with no page open.
  mock.onSettle?.("request", { succeeded: true, text: "Fixed." });
  expect(mock.settle).toHaveBeenCalledWith("request", { succeeded: true, text: "Fixed." }, null);
});
