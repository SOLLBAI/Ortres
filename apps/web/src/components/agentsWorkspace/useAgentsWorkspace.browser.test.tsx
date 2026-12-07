import { expect, it, vi } from "vite-plus/test";

import { render } from "../../../test/render";
import type { AgentsWorkspaceState, WorkspaceAgent, WorkspaceGroup } from "./types";
import { useAgentsWorkspace } from "./useAgentsWorkspace";

const mock = vi.hoisted(() => {
  let resolveServerLoad!: (value: unknown) => void;
  const serverLoad = new Promise<unknown>((resolve) => {
    resolveServerLoad = resolve;
  });
  return {
    serverLoad,
    resolveServerLoad,
    getTeamWorkspace: vi.fn(),
    saveTeamWorkspace: vi.fn(),
    startTurn: vi.fn(),
    setTag: vi.fn(),
    interruptTurn: vi.fn(),
    deleteThread: vi.fn(),
    resumeThreadQueue: vi.fn(),
    cancelQueuedRun: vi.fn(),
    updateMetadata: vi.fn(),
    createWorktree: vi.fn(),
    removeWorktree: vi.fn(),
  };
});

vi.mock("~/state/server", () => ({
  serverEnvironment: {
    getTeamWorkspace: "getTeamWorkspace",
    saveTeamWorkspace: "saveTeamWorkspace",
  },
}));
vi.mock("~/state/threads", () => ({
  threadEnvironment: {
    startTurn: "startTurn",
    setTag: "setTag",
    interruptTurn: "interruptTurn",
    delete: "deleteThread",
    resumeThreadQueue: "resumeThreadQueue",
    cancelQueuedRun: "cancelQueuedRun",
    updateMetadata: "updateMetadata",
  },
}));
vi.mock("~/state/vcs", () => ({
  vcsEnvironment: {
    createWorktree: "createWorktree",
    removeWorktree: "removeWorktree",
  },
}));
vi.mock("~/state/use-atom-command", () => ({
  useAtomCommand: (command: keyof typeof mock) => mock[command],
}));
vi.mock("~/state/use-orchestration-command", () => ({
  useOrchestrationCommand: (command: keyof typeof mock) => mock[command],
}));
vi.mock("../ui/toast", () => ({ toastManager: { add: vi.fn() } }));

const AT = "2026-01-01T10:00:00.000Z";
const LATER = "2026-01-01T12:00:00.000Z";
const STORAGE_KEY = "nexus.agents-workspace.v1:project";

const manager = {
  id: "manager",
  name: "Manager",
  role: "Manager",
  specialization: "",
  instructions: "",
  groupId: "team",
  status: "idle",
  progress: 0,
  currentTask: "",
  providerInstanceId: "kilo",
  providerLabel: "Kilo Code",
  model: "kilo",
  harness: "Kilo Code",
  tools: [],
  skills: [],
  memory: "session",
  executionMode: "supervised",
  collapsed: false,
} as unknown as WorkspaceAgent;
const member = {
  id: "member",
  name: "Member",
  role: "Member",
  specialization: "",
  instructions: "",
  groupId: "team",
  status: "idle",
  progress: 0,
  currentTask: "",
  providerInstanceId: "kilo",
  providerLabel: "Kilo Code",
  model: "kilo",
  harness: "Kilo Code",
  tools: [],
  skills: [],
  memory: "session",
  executionMode: "supervised",
  collapsed: false,
} as unknown as WorkspaceAgent;
const group = {
  id: "team",
  name: "Team",
  color: "#5b8cff",
  leaderId: "manager",
  deputyId: "manager",
  ownerIsUser: true,
  collapsed: false,
} as WorkspaceGroup;

function workspace(taskTitle: string, updatedAt: string): AgentsWorkspaceState {
  return {
    version: 1,
    projectId: "project",
    agents: [manager, member],
    edges: [],
    groups: [group],
    tasks: [
      {
        id: "task",
        agentId: "manager",
        title: taskTitle,
        status: "queued",
        progress: 0,
        startedAt: AT,
        finishedAt: null,
        result: "",
        assignedBy: "manager",
        depth: 1,
        queue: { groupId: "team", key: "fix" },
      },
    ],
    messages: { team: [] },
    events: [],
    viewport: { x: 0, y: 0, zoom: 1 },
    updatedAt,
  };
}

it("a reload dispatches a queued task after the server copy and Git status load", async () => {
  window.localStorage.setItem(STORAGE_KEY, JSON.stringify(workspace("Task from local", AT)));
  mock.getTeamWorkspace.mockReturnValue(mock.serverLoad);
  mock.saveTeamWorkspace.mockResolvedValue({ _tag: "Success", value: {} });
  for (const name of [
    "startTurn",
    "setTag",
    "interruptTurn",
    "deleteThread",
    "resumeThreadQueue",
    "cancelQueuedRun",
    "updateMetadata",
    "createWorktree",
    "removeWorktree",
  ] as const) {
    mock[name].mockResolvedValue({ _tag: "Success", value: {} });
  }

  function Probe({ gitStatusResolved }: { gitStatusResolved: boolean }) {
    useAgentsWorkspace({
      environmentId: "env",
      projectId: "project",
      workspaceRoot: "/repo",
      isGitRepo: true,
      gitStatusResolved,
    });
    return null;
  }

  const screen = await render(<Probe gitStatusResolved={false} />);
  // Neither the server copy nor the Git status is known yet, so nothing may start.
  expect(mock.startTurn).not.toHaveBeenCalled();

  await screen.rerender(<Probe gitStatusResolved={true} />);
  expect(mock.startTurn).not.toHaveBeenCalled();

  // The server's copy is newer and holds a different task; that is the one that must run.
  mock.resolveServerLoad({
    _tag: "Success",
    value: { state: JSON.stringify(workspace("Task from server", LATER)), olderMessages: [] },
  });

  await vi.waitFor(() => expect(mock.startTurn).toHaveBeenCalledTimes(1));
  const input = mock.startTurn.mock.calls[0]?.[0] as {
    input: {
      message: { text: string };
      bootstrap?: { prepareWorktree?: { requireWorktree?: boolean } };
    };
  };
  expect(input.input.message.text).toContain("Task from server");
  expect(input.input.message.text).not.toContain("Task from local");
  expect(input.input.bootstrap?.prepareWorktree?.requireWorktree).toBe(true);
});
