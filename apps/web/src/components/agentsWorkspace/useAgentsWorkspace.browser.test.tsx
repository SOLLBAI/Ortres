import { useEffect } from "react";
import * as Cause from "effect/Cause";
import { expect, it, vi } from "vite-plus/test";

import { render } from "../../../test/render";
import { startupHoldScope, teamStartupHold } from "./teamStartupHold";
import type { AgentsWorkspaceState, WorkspaceAgent, WorkspaceGroup, WorkspaceTask } from "./types";
import { useAgentsWorkspace } from "./useAgentsWorkspace";
import { seedWorkspace } from "./workspaceData";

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
    otherCommand: vi.fn(),
    claimTeamWorkspaceRequest: vi.fn(),
  };
});

vi.mock("~/state/server", async (importOriginal) => {
  const { Atom } = await import("effect/reactivity");
  const allowed = Atom.make(true);
  return {
    ...(await importOriginal<typeof import("~/state/server")>()),
    serverEnvironment: {
      getTeamWorkspace: "getTeamWorkspace",
      saveTeamWorkspace: { name: "saveTeamWorkspace", permissionAtom: () => allowed },
      claimTeamWorkspaceRequest: "claimTeamWorkspaceRequest",
      releaseTeamWorkspaceRequest: "releaseTeamWorkspaceRequest",
    },
  };
});
// The queue's own hand-out is switched off for now (see handOut.test.ts); these tests keep it working.
vi.mock("@ortres/shared/teamWork", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@ortres/shared/teamWork")>()),
  TEAM_AUTO_HANDOUT: true,
}));
vi.mock("~/state/threads", async (importOriginal) => ({
  ...(await importOriginal<typeof import("~/state/threads")>()),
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
vi.mock("~/state/vcs", async (importOriginal) => ({
  ...(await importOriginal<typeof import("~/state/vcs")>()),
  vcsEnvironment: {
    createWorktree: "createWorktree",
    removeWorktree: "removeWorktree",
  },
}));
vi.mock("~/state/use-atom-command", () => ({
  useAtomCommand: (command: string | { name: string } | undefined) =>
    mock[(typeof command === "string" ? command : command?.name) as keyof typeof mock] ??
    mock.otherCommand,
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
  memberWorktrees: true,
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

/**
 * A hand-off a closed app left with no session. The load fails it in the same step that used to
 * dispatch the queue, so once it is failed that step has run.
 */
const STRANDED: WorkspaceTask = {
  id: "stranded",
  agentId: "member",
  title: "Old hand-off",
  status: "queued",
  progress: 0,
  startedAt: AT,
  finishedAt: null,
  result: "",
  assignedBy: "manager",
  depth: 1,
};

function withStranded(state: AgentsWorkspaceState): AgentsWorkspaceState {
  return { ...state, tasks: [...state.tasks, STRANDED] };
}

/** Waits for the load's restore step, then checks it started nothing. */
async function expectNothingStarted(api: () => ReturnType<typeof useAgentsWorkspace> | null) {
  await vi.waitFor(() =>
    expect(api()?.state.tasks.find((task) => task.id === "stranded")?.status).toBe("failed"),
  );
  expect(api()?.state.tasks.find((task) => task.id === "task")?.status).toBe("queued");
  expect(mock.startTurn).not.toHaveBeenCalled();
  expect(api()?.heldTeamIds.has("team")).toBe(true);
}

/** The team was let go earlier in this app session, so a remounted runtime carries on its work. */
function releasedThisSession(projectId: string) {
  teamStartupHold.release(startupHoldScope("env", projectId), "team");
}

it("a reload starts nothing until Continue all, then dispatches the server copy's queued task", async () => {
  window.localStorage.setItem(STORAGE_KEY, JSON.stringify(workspace("Task from local", AT)));
  mock.getTeamWorkspace.mockReturnValue(mock.serverLoad);
  mock.saveTeamWorkspace.mockResolvedValue({ _tag: "Success", value: {} });
  mock.claimTeamWorkspaceRequest.mockResolvedValue({ _tag: "Success", value: { claimed: true } });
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
    "otherCommand",
  ] as const) {
    mock[name].mockResolvedValue({ _tag: "Success", value: {} });
  }

  const probe: { api: ReturnType<typeof useAgentsWorkspace> | null } = { api: null };
  function Probe({ gitStatusResolved }: { gitStatusResolved: boolean }) {
    const api = useAgentsWorkspace({
      environmentId: "env",
      projectId: "project",
      workspaceRoot: "/repo",
      isGitRepo: true,
      gitStatusResolved,
    });
    useEffect(() => {
      probe.api = api;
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
    value: {
      state: JSON.stringify(withStranded(workspace("Task from server", LATER))),
      olderMessages: [],
    },
  });

  // Loaded, with a free member and a queued task: the team still waits for the user.
  await expectNothingStarted(() => probe.api);
  expect(probe.api?.state.tasks[0]?.title).toBe("Task from server");

  probe.api?.flushGroupBatches("team");
  await vi.waitFor(() => expect(mock.startTurn).toHaveBeenCalledTimes(1));
  await vi.waitFor(() => expect(probe.api?.heldTeamIds.has("team")).toBe(false));
  const input = mock.startTurn.mock.calls[0]?.[0] as {
    input: {
      threadId: string;
      message: { text: string };
      bootstrap?: { prepareWorktree?: { requireWorktree?: boolean } };
    };
  };
  expect(input.input.message.text).toContain("Task from server");
  expect(input.input.message.text).not.toContain("Task from local");
  expect(input.input.bootstrap?.prepareWorktree?.requireWorktree).toBe(true);
  // The server lists team tools only for a thread the saved team names, so the save comes first.
  const savedFirst = mock.saveTeamWorkspace.mock.calls.findIndex((call) =>
    (call[0] as { input: { state: string } }).input.state.includes(input.input.threadId),
  );
  expect(savedFirst).toBeGreaterThanOrEqual(0);
  expect(mock.saveTeamWorkspace.mock.invocationCallOrder[savedFirst]).toBeLessThan(
    mock.startTurn.mock.invocationCallOrder[0]!,
  );
});

/** Loads a held team (queued task, free member) and returns the hook's latest value. */
async function heldTeam(projectId: string, teamGroup: Partial<WorkspaceGroup> = {}) {
  resetTeamMocks();
  mock.getTeamWorkspace.mockResolvedValue({
    _tag: "Success",
    value: {
      state: JSON.stringify({
        ...withStranded(workspace("Fix issue #1974", AT)),
        projectId,
        groups: [{ ...group, ...teamGroup }],
      }),
      olderMessages: [],
    },
  });
  const probe: { api: ReturnType<typeof useAgentsWorkspace> | null } = { api: null };
  function Probe() {
    const api = useAgentsWorkspace({
      environmentId: "env",
      projectId,
      workspaceRoot: "/repo",
      isGitRepo: true,
      gitStatusResolved: true,
    });
    useEffect(() => {
      probe.api = api;
    });
    return null;
  }
  const screen = await render(<Probe />);
  await expectNothingStarted(() => probe.api);
  return { screen, probe };
}

const startedTexts = () =>
  mock.startTurn.mock.calls.map(
    (call) => (call[0] as { input: { message: { text: string } } }).input.message.text,
  );

it("the user's own message to a held team lets its queued work go out", async () => {
  const { screen, probe } = await heldTeam("project-held-message", { replyDelaySeconds: 0 });
  await using _screen = screen;
  probe.api?.queueGroupMessage({ groupId: "team", agentId: "manager", text: "Status?" });
  await vi.waitFor(() => expect(mock.startTurn).toHaveBeenCalledTimes(2));
  expect(startedTexts().some((text) => text.includes("Status?"))).toBe(true);
  expect(startedTexts().some((text) => text.includes("Fix issue #1974"))).toBe(true);
});

it("sending a card now from the board lets a held team go", async () => {
  const { screen, probe } = await heldTeam("project-held-send");
  await using _screen = screen;
  const key = probe.api?.state.tasks.find((task) => task.id === "task")?.queue?.key ?? "";
  probe.api?.editTaskQueue("team", [{ kind: "send", key, to: "Member" }]);
  await vi.waitFor(() => expect(mock.startTurn).toHaveBeenCalledTimes(1));
  expect(startedTexts()[0]).toContain("Fix issue #1974");
});

it("resuming a member of a held team lets the team go", async () => {
  const { screen, probe } = await heldTeam("project-held-resume");
  await using _screen = screen;
  // Pausing is no release: the queued task stays put.
  const paused = probe.api?.updateAgent("member", { pausedByUser: true });
  expect(paused?.tasks.find((task) => task.id === "task")?.status).toBe("queued");
  probe.api?.updateAgent("member", { pausedByUser: false });
  await vi.waitFor(() => expect(mock.startTurn).toHaveBeenCalledTimes(1));
  expect(startedTexts()[0]).toContain("Fix issue #1974");
});

it("a member whose kept worktree was cleaned up starts its next task in a fresh one", async () => {
  for (const name of [
    "startTurn",
    "setTag",
    "interruptTurn",
    "deleteThread",
    "resumeThreadQueue",
    "cancelQueuedRun",
    "updateMetadata",
    "removeWorktree",
  ] as const) {
    mock[name].mockReset();
    mock[name].mockResolvedValue({ _tag: "Success", value: {} });
  }
  mock.saveTeamWorkspace.mockResolvedValue({ _tag: "Success", value: {} });
  mock.claimTeamWorkspaceRequest.mockResolvedValue({ _tag: "Success", value: { claimed: true } });
  mock.createWorktree.mockReset();
  mock.createWorktree.mockResolvedValue({
    _tag: "Success",
    value: { worktree: { path: "/worktrees/fresh", refName: "t3/fresh" } },
  });
  // Storage cleanup removed the worktree the member kept, so its status reads as no repository.
  mock.otherCommand.mockReset();
  mock.otherCommand.mockImplementation(async (request: { input?: { cwd?: string } }) =>
    request.input?.cwd === "/worktrees/kept"
      ? { _tag: "Success", value: { isRepo: false } }
      : { _tag: "Success", value: {} },
  );
  const base = workspace("Review the fix", AT);
  mock.getTeamWorkspace.mockReset();
  mock.getTeamWorkspace.mockResolvedValue({
    _tag: "Success",
    value: {
      state: JSON.stringify({
        ...base,
        projectId: "project-kept",
        agents: [
          manager,
          {
            ...member,
            threadId: "member-thread",
            keptWorktree: { path: "/worktrees/kept", finished: true },
          },
        ],
        tasks: [{ ...base.tasks[0]!, agentId: "member" }],
      }),
      olderMessages: [],
    },
  });

  releasedThisSession("project-kept");
  function Probe() {
    useAgentsWorkspace({
      environmentId: "env",
      projectId: "project-kept",
      workspaceRoot: "/repo",
      isGitRepo: true,
      gitStatusResolved: true,
    });
    return null;
  }

  await using _screen = await render(<Probe />);
  await vi.waitFor(() => expect(mock.startTurn).toHaveBeenCalledTimes(1));
  expect(mock.createWorktree).toHaveBeenCalledWith(
    expect.objectContaining({
      input: expect.objectContaining({ cwd: "/repo", refName: "HEAD", path: null }),
    }),
  );
  expect(mock.updateMetadata).toHaveBeenCalledWith(
    expect.objectContaining({
      input: { threadId: "member-thread", worktreePath: "/worktrees/fresh", branch: "t3/fresh" },
    }),
  );
  const turn = mock.startTurn.mock.calls[0]?.[0] as {
    input: { threadId: string; message: { text: string } };
  };
  expect(turn.input.threadId).toBe("member-thread");
  expect(turn.input.message.text).toContain("/worktrees/fresh");
});

function resetTeamMocks() {
  for (const name of [
    "startTurn",
    "setTag",
    "interruptTurn",
    "deleteThread",
    "resumeThreadQueue",
    "cancelQueuedRun",
    "updateMetadata",
    "removeWorktree",
    "createWorktree",
    "otherCommand",
    "getTeamWorkspace",
  ] as const) {
    mock[name].mockReset();
    mock[name].mockResolvedValue({ _tag: "Success", value: {} });
  }
  mock.saveTeamWorkspace.mockResolvedValue({ _tag: "Success", value: {} });
  mock.claimTeamWorkspaceRequest.mockResolvedValue({ _tag: "Success", value: { claimed: true } });
  mock.createWorktree.mockResolvedValue({
    _tag: "Success",
    value: { worktree: { path: "/worktrees/fresh", refName: "t3/fresh" } },
  });
}

/** Serves a team whose one queued task the member takes, then returns the turn it starts. */
async function memberTurnFor(input: {
  readonly projectId: string;
  readonly memberWorktrees: boolean;
  readonly task: Partial<WorkspaceTask>;
  readonly member?: Partial<WorkspaceAgent>;
}) {
  const base = workspace("Review PR #213", AT);
  mock.getTeamWorkspace.mockResolvedValue({
    _tag: "Success",
    value: {
      state: JSON.stringify({
        ...base,
        projectId: input.projectId,
        groups: [{ ...group, memberWorktrees: input.memberWorktrees }],
        agents: [manager, { ...member, ...input.member }],
        tasks: [{ ...base.tasks[0]!, ...input.task }],
      }),
      olderMessages: [],
    },
  });
  releasedThisSession(input.projectId);
  function Probe() {
    useAgentsWorkspace({
      environmentId: "env",
      projectId: input.projectId,
      workspaceRoot: "/repo",
      isGitRepo: true,
      gitStatusResolved: true,
    });
    return null;
  }
  const screen = await render(<Probe />);
  await vi.waitFor(() => expect(mock.startTurn).toHaveBeenCalledTimes(1));
  const turn = mock.startTurn.mock.calls[0]?.[0] as {
    input: {
      threadId: string;
      message: { text: string };
      bootstrap?: {
        createThread?: { worktreePath: string | null };
        prepareWorktree?: { requireWorktree?: boolean };
      };
    };
  };
  return { screen, turn: turn.input };
}

it("gives a member a worktree for a code task handed off with worktree unset, even in a sharing team", async () => {
  resetTeamMocks();
  const { screen, turn } = await memberTurnFor({
    projectId: "project-shared",
    memberWorktrees: false,
    task: {},
  });
  await using _screen = screen;
  expect(turn.bootstrap?.prepareWorktree?.requireWorktree).toBe(true);
  expect(turn.bootstrap?.createThread?.worktreePath).toBeNull();
  expect(turn.message.text).toContain("You work in your own git worktree");
  expect(turn.message.text).not.toContain("You work in the project folder");
});

it("a review the manager placed in the project folder gets no worktree, even when members get one", async () => {
  resetTeamMocks();
  const { screen, turn } = await memberTurnFor({
    projectId: "project-review",
    memberWorktrees: true,
    task: { worktree: false },
  });
  await using _screen = screen;
  expect(turn.bootstrap?.prepareWorktree).toBeUndefined();
  expect(turn.bootstrap?.createThread?.worktreePath).toBeNull();
  expect(mock.createWorktree).not.toHaveBeenCalled();
});

it("a member whose kept worktree was cleaned up moves to the project folder for a task that needs none", async () => {
  resetTeamMocks();
  mock.otherCommand.mockImplementation(async (request: { input?: { cwd?: string } }) =>
    request.input?.cwd === "/worktrees/kept"
      ? { _tag: "Success", value: { isRepo: false } }
      : { _tag: "Success", value: {} },
  );
  const { screen, turn } = await memberTurnFor({
    projectId: "project-moved",
    memberWorktrees: false,
    task: { agentId: "member", worktree: false },
    member: {
      threadId: "member-thread",
      keptWorktree: { path: "/worktrees/kept", finished: true },
    },
  });
  await using _screen = screen;
  expect(mock.createWorktree).not.toHaveBeenCalled();
  expect(mock.updateMetadata).toHaveBeenCalledWith(
    expect.objectContaining({
      input: { threadId: "member-thread", worktreePath: null, branch: null },
    }),
  );
  expect(turn.threadId).toBe("member-thread");
  expect(turn.message.text).toContain("You now work in the project folder at /repo");
});

it("a member in the shared project folder moves to a fresh worktree for a task that needs one", async () => {
  resetTeamMocks();
  const { screen, turn } = await memberTurnFor({
    projectId: "project-isolated",
    memberWorktrees: false,
    task: { agentId: "member", worktree: true },
    member: { threadId: "member-thread" },
  });
  await using _screen = screen;
  expect(mock.createWorktree).toHaveBeenCalledWith(
    expect.objectContaining({
      input: expect.objectContaining({ cwd: "/repo", refName: "HEAD", path: null }),
    }),
  );
  expect(mock.updateMetadata).toHaveBeenCalledWith(
    expect.objectContaining({
      input: { threadId: "member-thread", worktreePath: "/worktrees/fresh", branch: "t3/fresh" },
    }),
  );
  expect(turn.message.text).toContain("You now work in your own git worktree at /worktrees/fresh");
});

it("a reload with unsaved local edits restores them from the migrated browser copy", async () => {
  const key = "nexus.agents-workspace.v1:project-2";
  window.localStorage.setItem(key, JSON.stringify(workspace("Task from local", LATER)));
  window.localStorage.setItem(`${key}:pending`, "1");
  mock.startTurn.mockClear();
  mock.getTeamWorkspace.mockResolvedValue({
    _tag: "Success",
    value: { state: JSON.stringify(workspace("Task from server", AT)), olderMessages: [] },
  });

  releasedThisSession("project-2");
  function Probe() {
    useAgentsWorkspace({
      environmentId: "env",
      projectId: "project-2",
      workspaceRoot: "/repo",
      isGitRepo: true,
      gitStatusResolved: true,
    });
    return null;
  }

  await using _screen = await render(<Probe />);
  await vi.waitFor(() => expect(mock.startTurn).toHaveBeenCalledTimes(1));
  const input = mock.startTurn.mock.calls[0]?.[0] as { input: { message: { text: string } } };
  expect(input.input.message.text).toContain("Task from local");
  // The copy moved to IndexedDB, so localStorage keeps only the pending flag.
  expect(window.localStorage.getItem(key)).toBeNull();
});

it("a new install opens empty when the server still holds the seeded sample team", async () => {
  mock.saveTeamWorkspace.mockReset();
  mock.saveTeamWorkspace.mockResolvedValue({
    _tag: "Success",
    value: { revision: "rev-2", updatedAt: LATER },
  });
  mock.getTeamWorkspace.mockReset();
  mock.getTeamWorkspace.mockResolvedValue({
    _tag: "Success",
    value: {
      state: JSON.stringify(seedWorkspace("project-new-install-sample", "/repo")),
      revision: "rev-1",
      updatedAt: AT,
      olderMessages: [],
    },
  });
  const probe: { api: ReturnType<typeof useAgentsWorkspace> | null } = { api: null };
  function Probe({ onApi }: { onApi: (api: ReturnType<typeof useAgentsWorkspace>) => void }) {
    const api = useAgentsWorkspace({
      environmentId: "env",
      projectId: "project-new-install-sample",
      workspaceRoot: "/repo",
      isGitRepo: true,
      gitStatusResolved: true,
    });
    useEffect(() => onApi(api));
    return null;
  }

  await using _screen = await render(
    <Probe
      onApi={(api) => {
        probe.api = api;
      }}
    />,
  );
  await vi.waitFor(() => expect(mock.saveTeamWorkspace).toHaveBeenCalled());
  expect(probe.api?.state.groups).toEqual([]);
  const saved = mock.saveTeamWorkspace.mock.calls.at(-1)?.[0] as {
    input: { state: string };
  };
  expect(JSON.parse(saved.input.state).groups).toEqual([]);
});

it("a change is seen at once by the next action, before any render", async () => {
  mock.interruptTurn.mockClear();
  mock.getTeamWorkspace.mockResolvedValue({
    _tag: "Success",
    value: { state: JSON.stringify({ ...workspace("Task", AT), tasks: [] }), olderMessages: [] },
  });
  const probe: { api: ReturnType<typeof useAgentsWorkspace> | null } = { api: null };
  function Probe({ onApi }: { onApi: (api: ReturnType<typeof useAgentsWorkspace>) => void }) {
    const api = useAgentsWorkspace({
      environmentId: "env",
      projectId: "project-3",
      workspaceRoot: "/repo",
      isGitRepo: true,
      gitStatusResolved: true,
    });
    useEffect(() => onApi(api));
    return null;
  }

  await using _screen = await render(
    <Probe
      onApi={(api) => {
        probe.api = api;
      }}
    />,
  );
  await vi.waitFor(() => expect(probe.api?.state.agents.length).toBe(2));
  // A member's session starts and Stop all follows in the same tick: the stop must reach it.
  probe.api!.setState((current) => ({
    ...current,
    agents: current.agents.map((agent) =>
      agent.id === "member" ? { ...agent, threadId: "thread-member" } : agent,
    ),
  }));
  probe.api!.stopTeam("team");
  expect(mock.interruptTurn).toHaveBeenCalledWith({
    environmentId: "env",
    input: { threadId: "thread-member" },
  });
});

it("a change still waiting to be saved is saved when the runtime unmounts", async () => {
  mock.getTeamWorkspace.mockResolvedValue({
    _tag: "Success",
    value: { state: JSON.stringify({ ...workspace("Task", AT), tasks: [] }), olderMessages: [] },
  });
  mock.saveTeamWorkspace.mockReset();
  mock.saveTeamWorkspace.mockResolvedValue({ _tag: "Success", value: { updatedAt: LATER } });
  const probe: { api: ReturnType<typeof useAgentsWorkspace> | null } = { api: null };
  function Probe({ onApi }: { onApi: (api: ReturnType<typeof useAgentsWorkspace>) => void }) {
    const api = useAgentsWorkspace({
      environmentId: "env",
      projectId: "project-unmount-save",
      workspaceRoot: "/repo",
      isGitRepo: true,
      gitStatusResolved: true,
    });
    useEffect(() => onApi(api));
    return null;
  }

  const screen = await render(
    <Probe
      onApi={(api) => {
        probe.api = api;
      }}
    />,
  );
  // Let the save that follows the load finish first.
  await vi.waitFor(() => expect(mock.saveTeamWorkspace).toHaveBeenCalled(), { timeout: 5_000 });
  mock.saveTeamWorkspace.mockClear();
  probe.api!.setState((current) => ({
    ...current,
    groups: current.groups.map((candidate) => ({ ...candidate, name: "Renamed" })),
  }));
  await vi.waitFor(() => expect(probe.api?.state.groups[0]?.name).toBe("Renamed"));
  expect(mock.saveTeamWorkspace).not.toHaveBeenCalled();

  await screen.unmount();

  await vi.waitFor(() => expect(mock.saveTeamWorkspace).toHaveBeenCalledTimes(1));
  const saved = mock.saveTeamWorkspace.mock.calls[0]?.[0] as { input: { state: string } };
  expect(JSON.parse(saved.input.state).groups[0].name).toBe("Renamed");
});

/** The team with the member (and the manager, for Stop all) running a request each. */
async function withRunningTeam(
  projectId: string,
  tasks: ReadonlyArray<Partial<WorkspaceTask>> = [],
) {
  mock.interruptTurn.mockReset();
  mock.interruptTurn.mockResolvedValue({ _tag: "Success", value: undefined });
  const request = (agentId: string) => ({
    id: `req-${agentId}`,
    groupId: "team",
    agentId,
    messageId: `req-${agentId}`,
    text: "work",
    status: "running",
    createdAt: AT,
    threadId: `thread-${agentId}`,
    turnMessageId: `turn-${agentId}`,
  });
  const state = {
    ...workspace("Task", AT),
    tasks,
    agents: [
      { ...manager, threadId: "thread-manager" },
      { ...member, threadId: "thread-member" },
    ],
    groupRequests: [request("manager"), request("member")],
  };
  mock.getTeamWorkspace.mockResolvedValue({
    _tag: "Success",
    value: { state: JSON.stringify(state), olderMessages: [] },
  });
  const probe: { api: ReturnType<typeof useAgentsWorkspace> | null } = { api: null };
  function Probe({ onApi }: { onApi: (api: ReturnType<typeof useAgentsWorkspace>) => void }) {
    const api = useAgentsWorkspace({
      environmentId: "env",
      projectId,
      workspaceRoot: "/repo",
      isGitRepo: true,
      gitStatusResolved: true,
    });
    useEffect(() => onApi(api));
    return null;
  }
  const screen = await render(
    <Probe
      onApi={(api) => {
        probe.api = api;
      }}
    />,
  );
  await vi.waitFor(() => expect(probe.api?.state.groupRequests?.length).toBe(2));
  const api = () => probe.api!;
  const requestOf = (agentId: string) =>
    (api().state.groupRequests ?? []).find((candidate) => candidate.agentId === agentId);
  const repliesTo = (agentId: string) =>
    api().state.agents.find((agent) => agent.id === agentId)?.pendingReplies ?? [];
  const interrupted = (agentId: string) =>
    api().settleGroupSessionRequest(`req-${agentId}`, {
      succeeded: false,
      text: "",
      workSoFar: `${agentId} half done`,
      status: "interrupted",
      turnMessageId: `turn-${agentId}`,
    });
  return { screen, api, requestOf, repliesTo, interrupted };
}

it("continues a member by itself when the server died under its run, once the team was let go", async () => {
  resetTeamMocks();
  const team = await withRunningTeam("project-process-lost");
  await using _screen = team.screen;
  const lost = (turnMessageId: string) =>
    team.api().settleGroupSessionRequest("req-member", {
      succeeded: false,
      text: "",
      workSoFar: "member half done",
      status: "cancelled",
      processLost: true,
      turnMessageId,
    });
  // The app just opened: nothing starts until the user says so.
  lost("turn-member");
  await vi.waitFor(() => expect(team.requestOf("member")?.interrupted).toBeDefined());
  expect(mock.startTurn).not.toHaveBeenCalled();

  team.api().continueInterrupted(["req-member"]);
  await vi.waitFor(() => expect(mock.startTurn).toHaveBeenCalledTimes(1));
  // The server dies again while the app stays open.
  lost(team.requestOf("member")!.turnMessageId!);
  await vi.waitFor(() => expect(mock.startTurn).toHaveBeenCalledTimes(2));
  const turn = mock.startTurn.mock.calls[1]?.[0] as { input: { threadId: string } };
  expect(turn.input.threadId).toBe("thread-member");
  expect(team.requestOf("member")?.interrupted).toBeUndefined();
  expect(team.requestOf("member")?.status).toBe("running");
});

it("a member that stays silent about its task fails it instead of finishing it", async () => {
  resetTeamMocks();
  const team = await withRunningTeam("project-no-report", [
    { ...STRANDED, id: "handed", status: "running", card: 1 },
  ]);
  await using _screen = team.screen;
  const silent = () =>
    team.api().settleGroupSessionRequest("req-member", {
      succeeded: true,
      noReport: true,
      silent: false,
      text: "Member finished without a written answer.",
      turnMessageId: team.requestOf("member")!.turnMessageId!,
    });
  releasedThisSession("project-no-report");
  silent();
  // Told to continue first.
  await vi.waitFor(() => expect(mock.startTurn).toHaveBeenCalledTimes(1));
  expect(team.requestOf("member")?.status).toBe("running");
  await vi.waitFor(() => {
    silent();
    expect(team.requestOf("member")?.status).toBe("failed");
  });
  // The queue gives it nothing more until someone looks.
  expect(team.requestOf("member")?.failedOn).toBeDefined();
  const task = team.api().state.tasks.find((entry) => entry.agentId === "member");
  expect(task?.status).toBe("failed");
});

it("one member's Stop ends its run as stopped and tells the manager, with no Continue", async () => {
  const team = await withRunningTeam("project-stop-one");
  await using _screen = team.screen;
  await team.api().stopGroupRequest("req-member");
  team.interrupted("member");
  await vi.waitFor(() => expect(team.requestOf("member")?.status).not.toBe("running"));
  expect(team.requestOf("member")?.interrupted).toBeUndefined();
  const replies = team.repliesTo("manager");
  expect(replies).toHaveLength(1);
  expect(replies[0]?.text).toContain("The user stopped this run before it finished");
  expect(replies[0]?.text).toContain("member half done");
});

it("Stop pressed again ends a member whose first Stop never ended its run", async () => {
  mock.claimTeamWorkspaceRequest.mockResolvedValue({ _tag: "Success", value: { claimed: true } });
  mock.setTag.mockResolvedValue({ _tag: "Success", value: undefined });
  const team = await withRunningTeam("project-stop-again");
  await using _screen = team.screen;
  await team.api().stopGroupRequest("req-member");
  expect(team.requestOf("member")?.status).toBe("running");
  // The run ended while the app was closed, so no outcome arrives for it.
  await team.api().stopGroupRequest("req-member");
  await vi.waitFor(() => expect(team.requestOf("member")?.status).not.toBe("running"));
  expect(mock.interruptTurn).toHaveBeenCalledTimes(2);
});

it("Stop all holds runs for Continue, and the user's next message clears them", async () => {
  const team = await withRunningTeam("project-stop-all");
  await using _screen = team.screen;
  team.api().stopTeam("team");
  await vi.waitFor(() => expect(mock.interruptTurn).toHaveBeenCalledTimes(2));
  team.interrupted("member");
  team.interrupted("manager");
  await vi.waitFor(() => expect(team.requestOf("member")?.interrupted).toBeDefined());
  expect(team.requestOf("manager")?.interrupted).toBeDefined();
  // Stop all holds the team, not its members: nobody is left paused once it is let go.
  expect(team.api().heldTeamIds.has("team")).toBe(true);
  expect(team.api().state.agents.some((agent) => agent.pausedByUser === true)).toBe(false);
  // The manager hears of the stop at once, so it does not count on the member.
  expect(team.repliesTo("manager").map((reply) => reply.text.split("\n")[0])).toEqual([
    "[The user stopped this run; it waits for the user to press Continue or Dismiss. Do not restart it or hand its task to anyone else unless the user asks]",
  ]);

  mock.startTurn.mockReset();
  mock.startTurn.mockResolvedValue({ _tag: "Success", value: undefined });
  team.api().queueGroupMessage({ groupId: "team", agentId: "manager", text: "go on" });
  await vi.waitFor(() => expect(team.requestOf("member")?.status).not.toBe("running"));
  // Told once, in the manager's next turn: the unread held notice became the stopped reply.
  await vi.waitFor(() => expect(mock.startTurn).toHaveBeenCalled());
  const turn = mock.startTurn.mock.calls[0]?.[0] as { input: { message: { text: string } } };
  const text = turn.input.message.text;
  expect(text).toContain("go on");
  expect(text.split("The user stopped this run before it finished")).toHaveLength(2);
  expect(text).toContain("member half done");
  expect(text).not.toContain("waits for the user to press Continue or Dismiss");
  expect(team.api().heldTeamIds.has("team")).toBe(false);
});

it("retries a failed member's request in the same session and puts its task back to running", async () => {
  resetTeamMocks();
  const base = workspace("Fix the failed turn", AT);
  const failedRequest = {
    id: "req-failed",
    groupId: "team",
    agentId: "member",
    messageId: "req-failed",
    text: "Fix the failed turn",
    status: "failed" as const,
    createdAt: AT,
    threadId: "thread-member",
    turnMessageId: "turn-failed",
    handoffTaskId: "handoff-1",
  };
  mock.getTeamWorkspace.mockResolvedValue({
    _tag: "Success",
    value: {
      state: JSON.stringify({
        ...base,
        groups: [{ ...group, memberWorktrees: false }],
        agents: [manager, { ...member, threadId: "thread-member", status: "failed" }],
        tasks: [
          {
            ...base.tasks[0]!,
            id: "handoff-1",
            agentId: "member",
            title: "Fix the failed turn",
            status: "failed",
            assignedBy: "manager",
            depth: 1,
            queue: undefined,
          },
        ],
        groupRequests: [failedRequest],
      }),
      olderMessages: [],
    },
  });
  const probe: { api: ReturnType<typeof useAgentsWorkspace> | null } = { api: null };
  function Probe({ onApi }: { onApi: (api: ReturnType<typeof useAgentsWorkspace>) => void }) {
    const api = useAgentsWorkspace({
      environmentId: "env",
      projectId: "project-retry-failed",
      workspaceRoot: "/repo",
      isGitRepo: true,
      gitStatusResolved: true,
    });
    useEffect(() => onApi(api));
    return null;
  }
  await using _screen = await render(
    <Probe
      onApi={(api) => {
        probe.api = api;
      }}
    />,
  );
  await vi.waitFor(() => expect(probe.api?.state.groupRequests?.length).toBe(1));

  await expect(probe.api!.retryFailedRequest("req-failed")).resolves.toBe(true);

  await vi.waitFor(() => expect(mock.startTurn).toHaveBeenCalledTimes(1));
  const turn = mock.startTurn.mock.calls[0]?.[0] as {
    input: { threadId: string; message: { text: string } };
  };
  expect(turn.input.threadId).toBe("thread-member");
  expect(turn.input.message.text).toContain("Fix the failed turn");
  await vi.waitFor(() =>
    expect(probe.api!.state.groupRequests?.some((request) => request.status === "running")).toBe(
      true,
    ),
  );
  const running = (probe.api!.state.groupRequests ?? []).find(
    (request) => request.status === "running",
  );
  expect(running?.text).toBe("Fix the failed turn");
  expect(probe.api!.state.tasks.find((task) => task.id === "handoff-1")?.status).toBe("running");
  expect(probe.api!.state.agents.find((agent) => agent.id === "member")?.status).toBe("running");
});

it("a stale save refetches, merges both writers and retries with the newer revision", async () => {
  window.localStorage.removeItem("nexus.agents-workspace.v1:project-revisions");
  mock.claimTeamWorkspaceRequest.mockResolvedValue({
    _tag: "Success",
    value: { claimed: false },
  });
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
    "otherCommand",
  ] as const) {
    mock[name].mockResolvedValue({ _tag: "Success", value: {} });
  }
  mock.getTeamWorkspace.mockReset();
  mock.saveTeamWorkspace.mockReset();
  mock.getTeamWorkspace.mockResolvedValueOnce({
    _tag: "Success",
    value: {
      state: JSON.stringify(workspace("Task", AT)),
      revision: "rev-1",
      updatedAt: AT,
      olderMessages: [],
    },
  });
  mock.getTeamWorkspace.mockResolvedValue({
    _tag: "Success",
    value: {
      state: JSON.stringify({
        ...workspace("Task", LATER),
        tasks: [
          ...workspace("Task", LATER).tasks,
          { ...workspace("Task", LATER).tasks[0], id: "remote-task", title: "Remote task" },
        ],
      }),
      revision: "rev-2",
      updatedAt: LATER,
      olderMessages: [],
    },
  });
  mock.saveTeamWorkspace
    .mockResolvedValueOnce({
      _tag: "Failure",
      cause: Cause.fail(
        new Error(
          "The team workspace changed since this revision was read; refetch and retry. (revision)",
        ),
      ),
    })
    .mockResolvedValue({ _tag: "Success", value: { updatedAt: LATER, revision: "rev-2" } });

  const probe: { api: ReturnType<typeof useAgentsWorkspace> | null } = { api: null };
  function Probe({ onApi }: { onApi: (api: ReturnType<typeof useAgentsWorkspace>) => void }) {
    const api = useAgentsWorkspace({
      environmentId: "env",
      projectId: "project-revisions",
      workspaceRoot: "/repo",
      isGitRepo: true,
      gitStatusResolved: true,
    });
    useEffect(() => onApi(api));
    return null;
  }

  await using _screen = await render(
    <Probe
      onApi={(api) => {
        probe.api = api;
      }}
    />,
  );
  await vi.waitFor(() => expect(mock.getTeamWorkspace).toHaveBeenCalled());
  probe.api!.setState((current) => {
    const existing = current.tasks[0];
    if (existing === undefined) throw new Error("expected a task");
    return {
      ...current,
      tasks: [...current.tasks, { ...existing, id: "local-task", title: "Local task" }],
    };
  });

  await probe.api!.saveNow();

  expect(mock.saveTeamWorkspace).toHaveBeenCalledTimes(2);
  const first = mock.saveTeamWorkspace.mock.calls[0]?.[0] as {
    input: { revision?: string; state: string };
  };
  const second = mock.saveTeamWorkspace.mock.calls[1]?.[0] as {
    input: { revision?: string; state: string };
  };
  expect(first.input.revision).toBe("rev-1");
  expect(second.input.revision).toBe("rev-2");
  const saved = JSON.parse(second.input.state) as { tasks: ReadonlyArray<{ id: string }> };
  expect(saved.tasks.map((task) => task.id)).toEqual(
    expect.arrayContaining(["task", "local-task", "remote-task"]),
  );
});

/** The member's card from the queue ended as `status`; another card waits in To do. */
async function withEndedCard(
  projectId: string,
  status: "failed" | "stopped",
  request: Record<string, unknown>,
) {
  resetTeamMocks();
  const base = workspace("Next card", AT);
  mock.getTeamWorkspace.mockResolvedValue({
    _tag: "Success",
    value: {
      state: JSON.stringify({
        ...base,
        groups: [{ ...group, memberWorktrees: false, cardCount: 2 }],
        agents: [manager, { ...member, threadId: "thread-member", model: "new-model" }],
        tasks: [
          {
            ...base.tasks[0]!,
            id: "own",
            agentId: "member",
            title: "Own card",
            status,
            finishedAt: AT,
            card: 1,
            queue: { groupId: "team", key: "own" },
          },
          { ...base.tasks[0]!, card: 2 },
        ],
        groupRequests: [
          {
            id: "req-own",
            groupId: "team",
            agentId: "member",
            messageId: "req-own",
            text: "Own card",
            status,
            createdAt: AT,
            threadId: "thread-member",
            turnMessageId: "turn-own",
            handoffTaskId: "own",
            ...request,
          },
        ],
      }),
      olderMessages: [],
    },
  });
  const probe: { api: ReturnType<typeof useAgentsWorkspace> | null } = { api: null };
  function Probe({ onApi }: { onApi: (api: ReturnType<typeof useAgentsWorkspace>) => void }) {
    const api = useAgentsWorkspace({
      environmentId: "env",
      projectId,
      workspaceRoot: "/repo",
      isGitRepo: true,
      gitStatusResolved: true,
    });
    useEffect(() => onApi(api));
    return null;
  }
  const screen = await render(
    <Probe
      onApi={(api) => {
        probe.api = api;
      }}
    />,
  );
  await vi.waitFor(() => expect(probe.api?.state.groupRequests?.length).toBe(1));
  const statusOf = (id: string) => probe.api!.state.tasks.find((task) => task.id === id)?.status;
  const turnsFor = (text: string) =>
    mock.startTurn.mock.calls.filter((call) =>
      (call[0] as { input: { message: { text: string } } }).input.message.text.includes(text),
    ).length;
  return { screen, api: () => probe.api!, statusOf, turnsFor };
}

it("letting the team go puts a member with a new model back on its failed card, not on a second one", async () => {
  const team = await withEndedCard("project-own-card", "failed", { failedOn: "kilo\u0000kilo" });
  await using _screen = team.screen;
  team.api().queueGroupMessage({ groupId: "team", agentId: "manager", text: "go on" });
  await vi.waitFor(() => expect(team.turnsFor("Own card")).toBe(1));
  await vi.waitFor(() => expect(team.turnsFor("go on")).toBe(1));
  await vi.waitFor(() => expect(team.statusOf("own")).toBe("running"));
  expect(team.statusOf("task")).toBe("queued");
  expect(team.turnsFor("Next card")).toBe(0);
});

it("Retry runs the failed card once and hands the member no second card", async () => {
  const team = await withEndedCard("project-retry-own", "failed", { failedOn: "kilo\u0000kilo" });
  await using _screen = team.screen;
  await expect(team.api().retryFailedRequest("req-own")).resolves.toBe(true);
  await vi.waitFor(() => expect(team.turnsFor("Own card")).toBe(1));
  await vi.waitFor(() => expect(team.statusOf("own")).toBe("running"));
  expect(team.statusOf("task")).toBe("queued");
  expect(mock.startTurn).toHaveBeenCalledTimes(1);
});

it("a member the user stopped gets no second card when the team goes on", async () => {
  const team = await withEndedCard("project-stopped-own", "stopped", { stopRequested: true });
  await using _screen = team.screen;
  team.api().queueGroupMessage({ groupId: "team", agentId: "manager", text: "go on" });
  await vi.waitFor(() => expect(team.turnsFor("go on")).toBe(1));
  expect(team.statusOf("own")).toBe("stopped");
  expect(team.statusOf("task")).toBe("queued");
  // Writing to the member itself carries on with its own card.
  team.api().queueGroupMessage({ groupId: "team", agentId: "member", text: "continue" });
  await vi.waitFor(() => expect(team.statusOf("own")).toBe("running"));
  expect(team.statusOf("task")).toBe("queued");
});

it("a run waiting for a busy provider counts as being sent, so it is not retired as lost", async () => {
  resetTeamMocks();
  const team = await withRunningTeam("project-capacity-wait");
  await using _screen = team.screen;
  teamStartupHold.release(startupHoldScope("env", "project-capacity-wait"), "team");
  expect(team.api().isDeliveringRequest("req-member")).toBe(false);
  team.api().settleGroupSessionRequest("req-member", {
    succeeded: false,
    text: "",
    status: "failed",
    failure: {
      class: "provider_error",
      code: "-32603",
      message: "This model is undergoing maintenance. Please try again later.",
    },
    turnMessageId: "turn-member",
  });
  await vi.waitFor(() => expect(team.api().isDeliveringRequest("req-member")).toBe(true));
  expect(team.requestOf("member")?.status).toBe("running");
  expect(mock.startTurn).not.toHaveBeenCalled();
});

it("members starting together save one after another, so none is refused by the tab's own saves", async () => {
  resetTeamMocks();
  const projectId = "project-save-lane";
  let stored = JSON.stringify({ ...workspace("Queued", AT), projectId });
  let revision = 1;
  // Two tool writes land between a read and the save that follows it.
  let toolWrites = 0;
  const later = () => Promise.resolve();
  mock.getTeamWorkspace.mockImplementation(async () => {
    const value = { state: stored, revision: `rev-${revision}`, updatedAt: AT, olderMessages: [] };
    await later();
    return { _tag: "Success", value };
  });
  let refused = 0;
  mock.saveTeamWorkspace.mockImplementation(
    async (call: { input: { state: string; revision?: string } }) => {
      await later();
      if (toolWrites > 0) {
        toolWrites -= 1;
        revision += 1;
      }
      if (call.input.revision !== `rev-${revision}`) {
        refused += 1;
        return {
          _tag: "Failure",
          cause: Cause.fail(
            new Error(
              "The team workspace changed since this revision was read; refetch and retry. (revision)",
            ),
          ),
        };
      }
      revision += 1;
      stored = call.input.state;
      return { _tag: "Success", value: { updatedAt: AT, revision: `rev-${revision}` } };
    },
  );

  const probe: { api: ReturnType<typeof useAgentsWorkspace> | null } = { api: null };
  function Probe() {
    const api = useAgentsWorkspace({
      environmentId: "env",
      projectId,
      workspaceRoot: "/repo",
      isGitRepo: true,
      gitStatusResolved: true,
    });
    useEffect(() => {
      probe.api = api;
    });
    return null;
  }
  await using _screen = await render(<Probe />);
  await vi.waitFor(() => expect(probe.api?.state.tasks[0]?.title).toBe("Queued"));

  const together = await Promise.all(Array.from({ length: 11 }, () => probe.api!.saveNow()));
  expect(together.filter((result) => !result.ok)).toEqual([]);
  expect(refused).toBe(0);

  toolWrites = 2;
  expect((await probe.api!.saveNow()).ok).toBe(true);
  expect(refused).toBe(2);

  // A save that does fail shows the banner; the next background save that works clears it.
  toolWrites = 100;
  expect((await probe.api!.saveNow()).ok).toBe(false);
  await vi.waitFor(() => expect(probe.api?.saveError).not.toBeNull());
  toolWrites = 0;
  probe.api!.updateAgent("member", { specialization: "Tests" });
  await vi.waitFor(() => expect(probe.api?.saveError).toBeNull(), { timeout: 8_000 });
  expect(stored).toContain('"specialization":"Tests"');
});
