import { useEffect } from "react";
import * as Cause from "effect/Cause";
import { expect, it, vi } from "vite-plus/test";

import { render } from "../../../test/render";
import { queuedTasks } from "./taskQueue";
import { startupHoldScope, teamStartupHold } from "./teamStartupHold";
import type {
  AgentsWorkspaceState,
  WorkspaceAgent,
  WorkspaceGroup,
  WorkspaceGroupRequest,
  WorkspaceTask,
} from "./types";
import { useAgentsWorkspace } from "./useAgentsWorkspace";

const mock = vi.hoisted(() => ({
  getTeamWorkspace: vi.fn(),
  saveTeamWorkspace: vi.fn(),
  startTurn: vi.fn(),
  claimTeamWorkspaceRequest: vi.fn(),
  otherCommand: vi.fn(),
}));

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
vi.mock("~/state/threads", async (importOriginal) => ({
  ...(await importOriginal<typeof import("~/state/threads")>()),
  threadEnvironment: { startTurn: "startTurn" },
}));
vi.mock("~/state/vcs", async (importOriginal) => ({
  ...(await importOriginal<typeof import("~/state/vcs")>()),
  vcsEnvironment: {},
}));
vi.mock("~/state/use-atom-command", () => ({
  useAtomCommand: (command: string | { name: string } | undefined) =>
    mock[(typeof command === "string" ? command : command?.name) as keyof typeof mock] ??
    mock.otherCommand,
}));
vi.mock("~/state/use-orchestration-command", () => ({
  useOrchestrationCommand: (command: keyof typeof mock) => mock[command] ?? mock.otherCommand,
}));
vi.mock("../ui/toast", () => ({ toastManager: { add: vi.fn() } }));

const AT = "2026-01-01T10:00:00.000Z";

const agent = (id: string, name: string): WorkspaceAgent =>
  ({
    id,
    name,
    role: name,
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
    threadId: `thread-${id}`,
    tools: [],
    skills: [],
    memory: "session",
    executionMode: "supervised",
    collapsed: false,
  }) as unknown as WorkspaceAgent;
const group: WorkspaceGroup = {
  id: "team",
  name: "Team",
  color: "#5b8cff",
  leaderId: "lead",
  deputyId: "lead",
  ownerIsUser: true,
  collapsed: false,
  memberWorktrees: false,
};
/** A card waiting in To do for the manager to hand it out. */
const card = (number: number, title: string): WorkspaceTask => ({
  id: `card-${number}`,
  agentId: "lead",
  title,
  status: "queued",
  progress: 0,
  startedAt: AT,
  finishedAt: null,
  result: "",
  assignedBy: "lead",
  depth: 1,
  card: number,
  worktree: false,
  queue: { groupId: "team", key: `k${number}`, manual: true },
});
/** Work a member is on, handed out by the manager. */
const handed = (agentId: string, number: number, title: string): WorkspaceTask => ({
  id: `task-${agentId}`,
  agentId,
  title,
  status: "running",
  progress: 0,
  startedAt: AT,
  finishedAt: null,
  result: "",
  assignedBy: "lead",
  depth: 1,
  card: number,
  worktree: false,
});
const running = (
  agentId: string,
  extra: Partial<WorkspaceGroupRequest> = {},
): WorkspaceGroupRequest => ({
  id: `req-${agentId}`,
  groupId: "team",
  agentId,
  messageId: `req-${agentId}`,
  text: "work",
  status: "running",
  createdAt: AT,
  threadId: `thread-${agentId}`,
  turnMessageId: `turn-${agentId}`,
  ...extra,
});

function resetMocks() {
  for (const command of Object.values(mock)) {
    command.mockReset();
    command.mockResolvedValue({ _tag: "Success", value: {} });
  }
  mock.claimTeamWorkspaceRequest.mockResolvedValue({ _tag: "Success", value: { claimed: true } });
}

const handOut = (number: number, to: string) => ({
  message: "Go",
  worktree: false,
  tasks: [{ card: number, to }],
});
/** The leases asked for new requests; a running one renews its own with a time to live. */
const newClaims = () =>
  mock.claimTeamWorkspaceRequest.mock.calls
    .map((call) => (call[0] as { input: { requestId: string; ttlMs?: number } }).input)
    .filter((input) => input.ttlMs === undefined)
    .map((input) => input.requestId);
/** Refuses the next new request its lease, on both tries. */
function refuseNextClaim() {
  let left = 2;
  mock.claimTeamWorkspaceRequest.mockImplementation(async (call: { input: { ttlMs?: number } }) => {
    if (call.input.ttlMs !== undefined || left === 0) {
      return { _tag: "Success", value: { claimed: true } };
    }
    left -= 1;
    return refusedStart("The server restarted");
  });
}
const refusedStart = (reason: string) => ({
  _tag: "Failure",
  cause: Cause.fail(new Error(reason)),
});

/** Opens a team that was already let go this session, unless it is `held`. */
async function openTeam(input: {
  readonly projectId: string;
  readonly tasks: ReadonlyArray<WorkspaceTask>;
  readonly requests: ReadonlyArray<WorkspaceGroupRequest>;
  readonly group?: Partial<WorkspaceGroup>;
  readonly held?: boolean;
}) {
  resetMocks();
  const state = {
    version: 1,
    projectId: input.projectId,
    agents: [agent("lead", "Manager"), agent("dev", "Dev"), agent("qa", "QA")],
    edges: [],
    groups: [{ ...group, ...input.group }],
    tasks: input.tasks,
    messages: { team: [] },
    events: [],
    viewport: { x: 0, y: 0, zoom: 1 },
    groupRequests: input.requests,
    updatedAt: AT,
  } as unknown as AgentsWorkspaceState;
  // The server keeps what was saved last, as the real one does.
  let stored = JSON.stringify(state);
  mock.getTeamWorkspace.mockImplementation(async () => ({
    _tag: "Success",
    value: { state: stored, olderMessages: [] },
  }));
  mock.saveTeamWorkspace.mockImplementation(async (call: { input: { state: string } }) => {
    stored = call.input.state;
    return { _tag: "Success", value: {} };
  });
  if (input.held !== true) {
    teamStartupHold.release(startupHoldScope("env", input.projectId), "team");
  }
  const probe: { api: ReturnType<typeof useAgentsWorkspace> | null } = { api: null };
  function Probe({ onApi }: { onApi: (api: ReturnType<typeof useAgentsWorkspace>) => void }) {
    const api = useAgentsWorkspace({
      environmentId: "env",
      projectId: input.projectId,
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
  await vi.waitFor(() =>
    expect(probe.api?.state.groupRequests?.length).toBe(input.requests.length),
  );
  const api = () => probe.api!;
  /** The member's or manager's current run ends with an answer. */
  const answer = (
    agentId: string,
    outcome: Partial<
      Parameters<ReturnType<typeof useAgentsWorkspace>["settleGroupSessionRequest"]>[1]
    >,
  ) => {
    const request = api()
      .state.groupRequests!.filter(
        (candidate) => candidate.agentId === agentId && candidate.status === "running",
      )
      .at(-1)!;
    api().settleGroupSessionRequest(request.id, {
      succeeded: true,
      text: "",
      ...outcome,
      ...(request.turnMessageId === undefined ? {} : { turnMessageId: request.turnMessageId }),
    });
  };
  return { screen, api, answer };
}

/** What each turn started so far was sent, for one agent's session. */
const turnsOf = (agentId: string) =>
  mock.startTurn.mock.calls
    .map((call) => call[0] as { input: { threadId: string; message: { text: string } } })
    .filter((call) => call.input.threadId === `thread-${agentId}`)
    .map((call) => call.input.message.text);

const isWorking = (state: AgentsWorkspaceState, agentId: string) =>
  (state.groupRequests ?? []).some(
    (request) => request.agentId === agentId && request.status === "running",
  );
type Team = Awaited<ReturnType<typeof openTeam>>;
/** Waits until the manager's turn number `count` was sent and runs. */
async function managerTurn(team: Team, count: number) {
  await vi.waitFor(() => expect(turnsOf("lead")).toHaveLength(count));
  await vi.waitFor(() => expect(isWorking(team.api().state, "lead")).toBe(true));
}
/** Runs `end`, which must start no turn: a turn claims its request before anything else. */
function quietly(end: () => void) {
  const before = newClaims().length;
  end();
  expect(newClaims()).toHaveLength(before);
}

it("wakes the manager with the reason when a member's session cannot start", async () => {
  const team = await openTeam({
    projectId: "stall-start-refused",
    tasks: [card(1, "Fix login")],
    requests: [running("lead")],
  });
  await using _screen = team.screen;
  mock.startTurn.mockResolvedValueOnce(refusedStart("spawn kilo ENOENT"));
  team.answer("lead", { sends: [handOut(1, "Dev")] });
  await vi.waitFor(() => expect(turnsOf("lead")).toHaveLength(1));
  expect(turnsOf("lead")[0]).toContain("@Dev");
  expect(turnsOf("lead")[0]).toContain("spawn kilo ENOENT");
  expect(turnsOf("lead")[0]).toContain("Fix login");
});

it("wakes the manager when a hand-off never got its lease", async () => {
  const team = await openTeam({
    projectId: "stall-claim-failed",
    tasks: [card(1, "Fix login")],
    requests: [running("lead")],
  });
  await using _screen = team.screen;
  refuseNextClaim();
  team.answer("lead", { sends: [handOut(1, "Dev")] });
  await vi.waitFor(() => expect(turnsOf("lead")).toHaveLength(1));
  expect(turnsOf("lead")[0]).toContain("Fix login");
  expect(mock.startTurn).toHaveBeenCalledTimes(1);
});

it("wakes the manager when a member's run was lost", async () => {
  const team = await openTeam({
    projectId: "stall-run-lost",
    tasks: [handed("dev", 1, "Fix login")],
    requests: [running("dev", { handoffTaskId: "task-dev", depth: 1 })],
  });
  await using _screen = team.screen;
  team.api().retireOrphanedGroupRequest("req-dev");
  await vi.waitFor(() => expect(turnsOf("lead")).toHaveLength(1));
  expect(turnsOf("lead")[0]).toContain("Fix login");
});

it("wakes the manager once when its turn ends with cards in To do and nobody working", async () => {
  const team = await openTeam({
    projectId: "stall-manager-forgot",
    tasks: [card(1, "Fix login"), card(2, "Write tests")],
    requests: [running("lead")],
  });
  await using _screen = team.screen;
  team.answer("lead", { text: "Two cards are ready." });
  await vi.waitFor(() => expect(turnsOf("lead")).toHaveLength(1));
  expect(turnsOf("lead")[0]).toContain("#1 Fix login");
  expect(turnsOf("lead")[0]).toContain("#2 Write tests");
  expect(turnsOf("lead")[0]).toContain("@Dev, @QA");
});

it("wakes the manager when the last run it cancelled has ended and its card is back in To do", async () => {
  const team = await openTeam({
    projectId: "stall-card-returned",
    tasks: [handed("dev", 1, "Fix login")],
    requests: [
      running("lead"),
      running("dev", { handoffTaskId: "task-dev", depth: 1, createdAt: AT }),
    ],
  });
  await using _screen = team.screen;
  team.answer("lead", { text: "Taken back.", returns: [{ cards: [1], reason: "wrong member" }] });
  await vi.waitFor(() =>
    expect(
      team.api().state.groupRequests!.find((request) => request.id === "req-dev")?.stopRequested,
    ).toBe(true),
  );
  expect(turnsOf("lead")).toEqual([]);
  team.answer("dev", { succeeded: false, status: "interrupted", workSoFar: "half done" });
  await vi.waitFor(() => expect(turnsOf("lead")).toHaveLength(1));
  expect(turnsOf("lead")[0]).toContain("#1 Fix login");
});

it("wakes the manager when the user lets a held team go and nothing else starts", async () => {
  const team = await openTeam({
    projectId: "stall-held",
    held: true,
    tasks: [card(1, "Fix login")],
    requests: [running("lead")],
  });
  await using _screen = team.screen;
  team.answer("lead", { text: "One card is ready." });
  await vi.waitFor(() => expect(team.api().state.groupRequests![0]!.status).toBe("done"));
  expect(mock.startTurn).not.toHaveBeenCalled();
  team.api().continueTeam("team");
  await vi.waitFor(() => expect(turnsOf("lead")).toHaveLength(1));
  expect(turnsOf("lead")[0]).toContain("#1 Fix login");
});

it("stops at the hand-off limit when a member can never start", async () => {
  const team = await openTeam({
    projectId: "stall-never-starts",
    tasks: [card(1, "Fix login"), card(2, "Write tests")],
    requests: [running("lead")],
  });
  await using _screen = team.screen;
  mock.startTurn.mockImplementation(async (call: { input: { threadId: string } }) =>
    call.input.threadId === "thread-lead"
      ? { _tag: "Success", value: {} }
      : refusedStart("spawn kilo ENOENT"),
  );
  // The team's limit is 6 hand-offs: three rounds of handing out and taking back.
  for (let round = 1; round <= 3; round += 1) {
    team.answer("lead", { sends: [handOut(1, "Dev")] });
    await managerTurn(team, round);
  }
  quietly(() => team.answer("lead", { sends: [handOut(1, "Dev")] }));
});

it("keeps a take-over that could not be sent for the manager's next turn", async () => {
  const team = await openTeam({
    projectId: "stall-takeover-dropped",
    tasks: [handed("dev", 1, "Fix login")],
    requests: [
      { ...running("lead"), status: "done" },
      running("dev", { handoffTaskId: "task-dev", depth: 1 }),
    ],
  });
  await using _screen = team.screen;
  refuseNextClaim();
  team.api().retireOrphanedGroupRequest("req-dev");
  await vi.waitFor(() => expect(newClaims()).toHaveLength(2));
  team.api().queueGroupMessage({ groupId: "team", agentId: "lead", text: "Status?" });
  await managerTurn(team, 1);
  expect(turnsOf("lead")[0]).toContain("Status?");
  team.answer("lead", { text: "All quiet." });
  await vi.waitFor(() => expect(turnsOf("lead")).toHaveLength(2));
  expect(turnsOf("lead")[1]).toContain("its run was lost");
});

it("reads replies nobody woke the manager for once the last run is lost", async () => {
  const sent = (agentId: string, number: number, title: string): WorkspaceTask => ({
    ...handed(agentId, number, title),
    queue: { groupId: "team", key: `k${number}`, sentByUser: true },
  });
  const team = await openTeam({
    projectId: "stall-unread",
    group: { managerInvolvement: "low", takeOverStopped: false },
    tasks: [sent("dev", 1, "Fix login"), sent("qa", 2, "Write tests")],
    requests: [
      running("dev", { handoffTaskId: "task-dev", depth: 1 }),
      running("qa", { handoffTaskId: "task-qa", depth: 1 }),
    ],
  });
  await using _screen = team.screen;
  quietly(() => team.answer("dev", { text: "Login fixed on fix/login." }));
  team.api().retireOrphanedGroupRequest("req-qa");
  await vi.waitFor(() => expect(turnsOf("lead")).toHaveLength(1));
  expect(turnsOf("lead")[0]).toContain("Login fixed on fix/login.");
});

it("wakes a manager that adds a card in every wake only once", async () => {
  const team = await openTeam({
    projectId: "stall-adds-cards",
    tasks: [card(1, "Fix login")],
    requests: [running("lead")],
  });
  await using _screen = team.screen;
  team.answer("lead", { text: "One card is ready." });
  await managerTurn(team, 1);
  quietly(() =>
    team.answer("lead", {
      text: "Added one more.",
      queueOps: [{ kind: "add", key: "extra", task: "Write docs" }],
    }),
  );
  expect(turnsOf("lead")).toHaveLength(1);

  // The user writing is news from outside, and the cards are not the ones it was woken for.
  team.api().queueGroupMessage({ groupId: "team", agentId: "lead", text: "What time is it?" });
  await managerTurn(team, 2);
  team.answer("lead", { text: "Ten o'clock." });
  await managerTurn(team, 3);
  expect(turnsOf("lead")[2]).toContain("Write docs");
  quietly(() => team.answer("lead", { text: "Nothing to hand out." }));
  // Another question about something else, with the same cards open, sets off nothing.
  team.api().queueGroupMessage({ groupId: "team", agentId: "lead", text: "And the date?" });
  await managerTurn(team, 4);
  quietly(() => team.answer("lead", { text: "The first." }));
});

it("sends one wake when two tabs see the manager's turn end", async () => {
  const input = {
    projectId: "stall-two-tabs",
    tasks: [card(1, "Fix login")],
    requests: [running("lead")],
  };
  const first = await openTeam(input);
  await using _first = first.screen;
  const second = await openTeam(input);
  await using _second = second.screen;
  // One lease per request, as the server gives them out.
  const owners = new Map<string, string>();
  mock.claimTeamWorkspaceRequest.mockImplementation(
    async (call: { input: { requestId: string; clientId: string } }) => {
      const { requestId, clientId } = call.input;
      if (!owners.has(requestId)) owners.set(requestId, clientId);
      return { _tag: "Success", value: { claimed: owners.get(requestId) === clientId } };
    },
  );
  first.answer("lead", { text: "One card is ready." });
  second.answer("lead", { text: "One card is ready." });
  // The tab that is refused asks twice.
  await vi.waitFor(() => expect(newClaims()).toHaveLength(3));
  expect(new Set(newClaims()).size).toBe(1);
  await managerTurn(first, 1);
  expect(isWorking(second.api().state, "lead")).toBe(false);
});

it("stays quiet when the user stopped a member, until the user writes again", async () => {
  const team = await openTeam({
    projectId: "stall-user-stop",
    tasks: [handed("dev", 1, "Fix login"), card(2, "Write tests")],
    requests: [
      { ...running("lead"), status: "done" },
      running("dev", { handoffTaskId: "task-dev", depth: 1 }),
    ],
  });
  await using _screen = team.screen;
  await team.api().stopGroupRequest("req-dev");
  quietly(() =>
    team.answer("dev", { succeeded: false, status: "interrupted", workSoFar: "half done" }),
  );
  team.api().queueGroupMessage({ groupId: "team", agentId: "lead", text: "Go on without Dev." });
  await managerTurn(team, 1);
  team.answer("lead", { text: "OK." });
  await managerTurn(team, 2);
  expect(turnsOf("lead")[1]).toContain("#2 Write tests");
  expect(turnsOf("lead")[1]).toContain("Free now: @QA.");
});

it("wakes the manager again for the cards left after a member it put to work is done", async () => {
  const team = await openTeam({
    projectId: "stall-next-round",
    tasks: [card(1, "Fix login"), card(2, "Write tests")],
    requests: [running("lead")],
  });
  await using _screen = team.screen;
  team.answer("lead", { text: "Two cards are ready." });
  await managerTurn(team, 1);
  team.answer("lead", { sends: [handOut(1, "Dev")] });
  await vi.waitFor(() => expect(isWorking(team.api().state, "dev")).toBe(true));
  // The server copy still had the card in To do when the manager's turn ended.
  expect(queuedTasks(team.api().state.tasks, "team").map((task) => task.card)).toEqual([2]);
  team.answer("dev", { text: "Login fixed." });
  await managerTurn(team, 2);
  expect(turnsOf("lead")[1]).toContain("Login fixed.");
  team.answer("lead", { text: "Dev fixed the login." });
  await managerTurn(team, 3);
  expect(turnsOf("lead")[2]).toContain("#2 Write tests");
  expect(turnsOf("lead")[2]).not.toContain("Fix login");
});
