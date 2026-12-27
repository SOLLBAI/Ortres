import { useEffect } from "react";
import * as Cause from "effect/Cause";
import { expect, it, vi } from "vite-plus/test";

import { render } from "../../../test/render";
import { boardCards } from "./taskCards";
import { queuedTasks } from "./taskQueue";
import { startupHoldScope, teamStartupHold } from "./teamStartupHold";
import type {
  AgentsWorkspaceState,
  WorkspaceAgent,
  WorkspaceGroup,
  WorkspaceGroupRequest,
  WorkspaceMessage,
  WorkspaceTask,
} from "./types";
import { useAgentsWorkspace } from "./useAgentsWorkspace";

const mock = vi.hoisted(() => ({
  getTeamWorkspace: vi.fn(),
  saveTeamWorkspace: vi.fn(),
  startTurn: vi.fn(),
  claimTeamWorkspaceRequest: vi.fn(),
  releaseTeamWorkspaceRequest: vi.fn(),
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
/** Refuses the next `left` tries for a lease; a new request tries twice. */
function refuseClaims(left: number) {
  mock.claimTeamWorkspaceRequest.mockImplementation(async (call: { input: { ttlMs?: number } }) => {
    if (call.input.ttlMs !== undefined || left === 0) {
      return { _tag: "Success", value: { claimed: true } };
    }
    left -= 1;
    return refused("The server restarted");
  });
}
const refused = (reason: string) => ({
  _tag: "Failure",
  cause: Cause.fail(new Error(reason)),
});

/** The server copy: it keeps what was saved last and refuses a save made over an older one. */
function startServer(initial: string) {
  resetMocks();
  let stored = initial;
  let revision = 1;
  mock.getTeamWorkspace.mockImplementation(async () => ({
    _tag: "Success",
    value: { state: stored, revision, olderMessages: [] },
  }));
  mock.saveTeamWorkspace.mockImplementation(
    async (call: { input: { state: string; revision?: number } }) => {
      if (call.input.revision !== revision) return refused("The revision is out of date.");
      stored = call.input.state;
      revision += 1;
      return { _tag: "Success", value: { revision } };
    },
  );
}

/** Opens a team that was already let go this session, unless it is `held`. */
async function openTeam(input: {
  readonly projectId: string;
  readonly messages?: ReadonlyArray<WorkspaceMessage>;
  readonly tasks: ReadonlyArray<WorkspaceTask>;
  readonly requests: ReadonlyArray<WorkspaceGroupRequest>;
  readonly group?: Partial<WorkspaceGroup>;
  readonly held?: boolean;
  /** Another tab on the server copy the last opened one uses; its team is not set up again. */
  readonly sameServer?: boolean;
}) {
  const state = {
    version: 1,
    projectId: input.projectId,
    agents: [agent("lead", "Manager"), agent("dev", "Dev"), agent("qa", "QA")],
    edges: [],
    groups: [{ ...group, ...input.group }],
    tasks: input.tasks,
    messages: { team: input.messages ?? [] },
    events: [],
    viewport: { x: 0, y: 0, zoom: 1 },
    groupRequests: input.requests,
    updatedAt: AT,
  } as unknown as AgentsWorkspaceState;
  if (input.sameServer !== true) startServer(JSON.stringify(state));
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
  /** What the manager's MCP tools, or another tab, write into the server copy meanwhile. */
  const changeServerCopy = (change: (doc: AgentsWorkspaceState) => AgentsWorkspaceState) => {
    const read = mock.getTeamWorkspace.getMockImplementation()!;
    mock.getTeamWorkspace.mockImplementation(async () => {
      const result = (await read()) as { value: { state: string } };
      const doc = change(JSON.parse(result.value.state) as AgentsWorkspaceState);
      return { ...result, value: { ...result.value, state: JSON.stringify(doc) } };
    });
  };
  return { screen, api, answer, changeServerCopy };
}

const startedTurns = (agentId: string) =>
  mock.startTurn.mock.calls
    .map(
      (call) =>
        call[0] as { input: { threadId: string; message: { messageId: string; text: string } } },
    )
    .filter((call) => call.input.threadId === `thread-${agentId}`)
    .map((call) => call.input.message);
/** What each turn started so far was sent, for one agent's session. */
const turnsOf = (agentId: string) => startedTurns(agentId).map((message) => message.text);

const isWorking = (state: AgentsWorkspaceState, agentId: string) =>
  (state.groupRequests ?? []).some(
    (request) => request.agentId === agentId && request.status === "running",
  );
type Team = Awaited<ReturnType<typeof openTeam>>;
/** Waits until turn number `count` was sent to an agent and the rendered state shows it running. */
async function turnRuns(team: Team, agentId: string, count: number) {
  await vi.waitFor(() => expect(turnsOf(agentId)).toHaveLength(count));
  const { messageId } = startedTurns(agentId).at(-1)!;
  await vi.waitFor(() =>
    expect(
      team
        .api()
        .state.groupRequests!.some(
          (request) => request.turnMessageId === messageId && request.status === "running",
        ),
    ).toBe(true),
  );
}
const managerTurn = (team: Team, count: number) => turnRuns(team, "lead", count);
/**
 * Runs `end`, which must start no turn: a turn claims its request before anything else. A manager's
 * end reads the server copy first; saving waits behind that read.
 */
async function quietly(team: Team, end: () => void) {
  const before = newClaims().length;
  end();
  await team.api().saveNow();
  expect(newClaims()).toHaveLength(before);
}
/** The user pauses an agent, or presses Resume on it. */
const pause = (team: Team, agentId: string, pausedByUser = true) =>
  team.api().updateAgent(agentId, { pausedByUser });
const idleWakes = () =>
  turnsOf("lead").filter((text) => text.includes("[Nobody in the team is working"));

it("wakes the manager with the reason when a member's session cannot start", async () => {
  const team = await openTeam({
    projectId: "stall-start-refused",
    tasks: [card(1, "Fix login")],
    requests: [running("lead")],
  });
  await using _screen = team.screen;
  mock.startTurn.mockResolvedValueOnce(refused("spawn kilo ENOENT"));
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
  refuseClaims(2);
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
  team.api().flushGroupBatches("team");
  await managerTurn(team, 1);
  expect(idleWakes()[0]).toContain("#1 Fix login");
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
      : refused("spawn kilo ENOENT"),
  );
  // The team's limit is 6 hand-offs: three rounds of handing out and taking back.
  for (let round = 1; round <= 3; round += 1) {
    team.answer("lead", { sends: [handOut(1, "Dev")] });
    await managerTurn(team, round);
  }
  await quietly(team, () => team.answer("lead", { sends: [handOut(1, "Dev")] }));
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
  refuseClaims(2);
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
  await quietly(team, () => team.answer("dev", { text: "Login fixed on fix/login." }));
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
  await quietly(team, () =>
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
  await quietly(team, () => team.answer("lead", { text: "Nothing to hand out." }));
  // Another question about something else, with the same cards open, sets off nothing.
  team.api().queueGroupMessage({ groupId: "team", agentId: "lead", text: "And the date?" });
  await managerTurn(team, 4);
  await quietly(team, () => team.answer("lead", { text: "The first." }));
});

it("sends one wake when two tabs see the manager's turn end", async () => {
  const input = {
    projectId: "stall-two-tabs",
    tasks: [card(1, "Fix login")],
    requests: [running("lead")],
  };
  const first = await openTeam(input);
  await using _first = first.screen;
  const second = await openTeam({ ...input, sameServer: true });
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
  await quietly(team, () =>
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

it("stays quiet when the user takes a running card back, until the user writes", async () => {
  const team = await openTeam({
    projectId: "stall-user-return",
    tasks: [handed("dev", 1, "Fix login")],
    requests: [
      { ...running("lead"), status: "done" },
      running("dev", { handoffTaskId: "task-dev", depth: 1 }),
    ],
  });
  await using _screen = team.screen;
  team.api().returnTeamCard("task-dev");
  await quietly(team, () =>
    team.answer("dev", { succeeded: false, status: "interrupted", workSoFar: "half done" }),
  );
  await vi.waitFor(() =>
    expect(queuedTasks(team.api().state.tasks, "team").map((task) => task.card)).toEqual([1]),
  );
  team.api().queueGroupMessage({ groupId: "team", agentId: "lead", text: "Dev may go on." });
  await managerTurn(team, 1);
  team.answer("lead", { text: "OK." });
  await managerTurn(team, 2);
  expect(idleWakes()[0]).toContain("#1 Fix login");
});

/**
 * Plays the manager and Dev for up to 8 rounds: each wake hands the first card to Dev, who ends
 * with `dev`, and the manager, told so, ends with `manager`. Returns how many rounds it went.
 */
async function playRounds(
  team: Team,
  dev: Parameters<Team["answer"]>[1],
  manager: (round: number) => Parameters<Team["answer"]>[1],
): Promise<number> {
  team.answer("lead", { text: "One card is ready." });
  let turns = 1;
  for (let round = 1; round <= 8; round += 1) {
    await managerTurn(team, turns);
    const [next] = queuedTasks(team.api().state.tasks, "team");
    team.answer("lead", { sends: [handOut(next!.card!, "Dev")] });
    await turnRuns(team, "dev", round);
    team.answer("dev", dev);
    await managerTurn(team, turns + 1);
    turns += 2;
    const claims = newClaims().length;
    team.answer("lead", manager(round));
    await team.api().saveNow();
    if (newClaims().length === claims) return round;
  }
  return 8;
}

it.each([
  ["answers nothing", { text: "Dev finished without a written answer.", unanswered: true }],
  ["is blocked", { text: "No access.", mark: { status: "blocked" as const } }],
])(
  "ends the circle of a member that %s and a manager that takes the card back",
  async (name, outcome) => {
    const team = await openTeam({
      projectId: `stall-circle-${name}`,
      tasks: [card(1, "Fix login")],
      requests: [running("lead")],
    });
    await using _screen = team.screen;
    const rounds = await playRounds(team, outcome, () => ({
      text: "Taken back.",
      returns: [{ cards: [1], reason: "no answer" }],
    }));
    expect(rounds).toBe(1);
    expect(idleWakes()).toHaveLength(1);
  },
);

it("stops waking a manager that adds a card for every one that is done", async () => {
  const team = await openTeam({
    projectId: "stall-endless-cards",
    group: { handoffLimit: 3 },
    tasks: [card(1, "Check the login")],
    requests: [running("lead")],
  });
  await using _screen = team.screen;
  const rounds = await playRounds(team, { text: "Checked." }, (round) => ({
    text: "One more check.",
    queueOps: [{ kind: "add", key: `again-${round}`, task: `Check the login again ${round}` }],
  }));
  // The team's own limit on the rounds one user message may start.
  expect(rounds).toBe(3);
  expect(idleWakes()).toHaveLength(3);
});

it("does not wake the manager in a tab that sees a member at work for another tab", async () => {
  const tasks = [card(1, "Fix login"), card(2, "Write tests")];
  const first = await openTeam({
    projectId: "stall-other-tab",
    tasks,
    requests: [running("lead")],
  });
  await using _first = first.screen;
  const second = await openTeam({
    projectId: "stall-other-tab",
    sameServer: true,
    tasks,
    requests: [running("lead")],
  });
  await using _second = second.screen;
  first.answer("lead", { sends: [handOut(1, "Dev")] });
  await vi.waitFor(() => expect(isWorking(first.api().state, "dev")).toBe(true));
  await first.api().saveNow();
  second.api().queueGroupMessage({ groupId: "team", agentId: "lead", text: "What time is it?" });
  await managerTurn(second, 1);
  // The second tab's save meets a newer server copy: it takes in Dev's task, but not its run.
  await second.api().saveNow();
  await vi.waitFor(() =>
    expect(
      second.api().state.tasks.some((task) => task.agentId === "dev" && task.status === "running"),
    ).toBe(true),
  );
  expect(isWorking(second.api().state, "dev")).toBe(false);
  await quietly(second, () => second.answer("lead", { text: "Ten." }));
});

it("wakes the manager for the other cards when a hand-off got no lease and nobody takes over", async () => {
  const team = await openTeam({
    projectId: "stall-no-lease-no-takeover",
    group: { takeOverStopped: false },
    tasks: [card(1, "Fix login"), card(2, "Write tests")],
    requests: [running("lead")],
  });
  await using _screen = team.screen;
  refuseClaims(2);
  team.answer("lead", { sends: [handOut(1, "Dev")] });
  await managerTurn(team, 1);
  expect(idleWakes()[0]).toContain("#2 Write tests");
  expect(idleWakes()[0]).not.toContain("Fix login");
});

it("wakes the manager for the other cards when its take-over got no lease either", async () => {
  const team = await openTeam({
    projectId: "stall-no-lease-twice",
    tasks: [card(1, "Fix login"), card(2, "Write tests")],
    requests: [running("lead")],
  });
  await using _screen = team.screen;
  refuseClaims(4);
  team.answer("lead", { sends: [handOut(1, "Dev")] });
  await managerTurn(team, 1);
  expect(idleWakes()[0]).toContain("#2 Write tests");
  team.answer("lead", { text: "Noted." });
  await managerTurn(team, 2);
  expect(turnsOf("lead")[1]).toContain("did not get its task");
});

it("does not start over once a chain of refused hand-offs reached the limit", async () => {
  const team = await openTeam({
    projectId: "stall-limit-reached",
    group: { handoffLimit: 3 },
    tasks: [card(1, "Fix login"), card(2, "Write tests")],
    requests: [running("lead")],
  });
  await using _screen = team.screen;
  mock.startTurn.mockImplementation(async (call: { input: { threadId: string } }) =>
    call.input.threadId === "thread-lead"
      ? { _tag: "Success", value: {} }
      : refused("spawn kilo ENOENT"),
  );
  team.answer("lead", { sends: [handOut(1, "Dev")] });
  await managerTurn(team, 1);
  team.answer("lead", { sends: [handOut(1, "Dev")] });
  // Dev's second start is the third hand-off: nothing follows, though card #2 is open.
  const failedStarts = () =>
    team
      .api()
      .state.groupRequests!.filter(
        (request) => request.agentId === "dev" && request.status === "failed",
      );
  await vi.waitFor(() => expect(failedStarts()).toHaveLength(2));
  await quietly(team, () => undefined);
  expect(turnsOf("lead")).toHaveLength(1);
  expect(isWorking(team.api().state, "lead")).toBe(false);
});

it.each([
  [
    "failed",
    (team: Team) =>
      team.answer("dev", {
        succeeded: false,
        status: "failed",
        failure: { class: "provider_error", code: null, message: "The model was rejected" },
      }),
  ],
  ["was lost", (team: Team) => team.api().retireOrphanedGroupRequest("req-dev")],
])("tells a paused manager on Resume that a member's run %s", async (name, end) => {
  const team = await openTeam({
    projectId: `stall-paused-${name}`,
    group: { retryStopped: 0 },
    tasks: [handed("dev", 1, "Fix login"), card(2, "Write tests")],
    requests: [
      { ...running("lead"), status: "done" },
      running("dev", { handoffTaskId: "task-dev", depth: 1 }),
    ],
  });
  await using _screen = team.screen;
  const manager = () => team.api().state.agents.find((member) => member.id === "lead");
  pause(team, "lead");
  await quietly(team, () => end(team));
  await vi.waitFor(() => expect(isWorking(team.api().state, "dev")).toBe(false));
  expect(manager()?.pausedByUser).toBe(true);
  // What it has to be told lives in this runtime, which must not idle out meanwhile.
  await vi.waitFor(() => expect(team.api().pendingManagerWakes).toBe(1));

  pause(team, "lead", false);
  await managerTurn(team, 1);
  expect(team.api().pendingManagerWakes).toBe(0);
  await quietly(team, () => undefined);
  expect(turnsOf("lead")[0]).toContain("Its task:\nFix login");
  // The other card is a wake of its own, once that turn has ended.
  team.answer("lead", { text: "Dev's card waits for a new model." });
  await managerTurn(team, 2);
  expect(idleWakes()).toHaveLength(1);
  expect(idleWakes()[0]).toContain("#2 Write tests");
});

it("hands a lost run to the manager when the member that asked for it is paused", async () => {
  const team = await openTeam({
    projectId: "stall-paused-asker",
    tasks: [
      { ...handed("dev", 1, "Fix login"), status: "completed", finishedAt: AT },
      { ...handed("qa", 2, "Check the fix"), assignedBy: "dev", depth: 2 },
    ],
    requests: [
      { ...running("lead"), status: "done" },
      running("qa", { handoffTaskId: "task-qa", depth: 2 }),
    ],
  });
  await using _screen = team.screen;
  pause(team, "dev");
  team.api().retireOrphanedGroupRequest("req-qa");
  await managerTurn(team, 1);
  expect(turnsOf("lead")[0]).toContain("Check the fix");
  expect(turnsOf("dev")).toEqual([]);
});

it.each([["lead"], ["qa"]])(
  "wakes the manager for the cards in To do when the user resumes %s",
  async (agentId) => {
    const team = await openTeam({
      projectId: `stall-resume-${agentId}`,
      tasks: [card(1, "Fix login")],
      requests: [{ ...running("lead"), status: "done" }],
    });
    await using _screen = team.screen;
    pause(team, agentId);
    pause(team, agentId, false);
    await managerTurn(team, 1);
    expect(idleWakes()[0]).toContain("#1 Fix login");
    await quietly(team, () => undefined);
  },
);

it.each([
  ["at once", 0],
  ["after the reply delay", 60],
])("gives a held team one turn for a message that lets it go %s", async (name, delay) => {
  const team = await openTeam({
    projectId: `stall-held-message-${name}`,
    held: true,
    group: { replyDelaySeconds: delay },
    tasks: [card(1, "Fix login")],
    requests: [{ ...running("lead"), status: "done" }],
  });
  await using _screen = team.screen;
  const write = () =>
    team.api().queueGroupMessage({ groupId: "team", agentId: "lead", text: "Status?" });
  if (delay > 0) {
    await quietly(team, write);
    team.api().flushGroupBatches("team");
  } else {
    write();
  }
  await managerTurn(team, 1);
  await team.api().saveNow();
  expect(newClaims()).toHaveLength(1);
  expect(turnsOf("lead")[0]).toContain("Status?");
});

it("does not hand a paused manager work that the user had the member try again", async () => {
  const team = await openTeam({
    projectId: "stall-paused-retried",
    group: { retryStopped: 0 },
    tasks: [
      { ...handed("dev", 1, "Fix login"), status: "completed", finishedAt: AT },
      { ...handed("qa", 2, "Check the fix"), assignedBy: "dev", depth: 2 },
    ],
    requests: [
      { ...running("lead"), status: "done" },
      running("qa", { handoffTaskId: "task-qa", depth: 2 }),
    ],
  });
  await using _screen = team.screen;
  pause(team, "dev");
  pause(team, "lead");
  team.answer("qa", {
    succeeded: false,
    status: "failed",
    failure: { class: "provider_error", code: null, message: "The model was rejected" },
  });
  await vi.waitFor(() => expect(team.api().pendingManagerWakes).toBe(1));
  void team.api().retryFailedRequest("req-qa");
  await turnRuns(team, "qa", 1);
  expect(team.api().pendingManagerWakes).toBe(0);
  await quietly(team, () => pause(team, "lead", false));
});

it("keeps the pause the user put on a manager when its own run ends", async () => {
  const team = await openTeam({
    projectId: "stall-paused-while-running",
    group: { retryStopped: 0 },
    tasks: [handed("dev", 1, "Fix login")],
    requests: [running("lead"), running("dev", { handoffTaskId: "task-dev", depth: 1 })],
  });
  await using _screen = team.screen;
  pause(team, "lead");
  await quietly(team, () => team.api().retireOrphanedGroupRequest("req-dev"));
  await quietly(team, () => team.answer("lead", { text: "Dev is on it." }));
  pause(team, "lead", false);
  await managerTurn(team, 1);
  expect(turnsOf("lead")[0]).toContain("Its task:\nFix login");
});

it("puts the replies a held manager has not read into the user's own turn", async () => {
  const team = await openTeam({
    projectId: "stall-held-replies",
    held: true,
    tasks: [handed("dev", 1, "Fix login")],
    requests: [
      { ...running("lead"), status: "done" },
      running("dev", { handoffTaskId: "task-dev", depth: 1 }),
    ],
  });
  await using _screen = team.screen;
  await quietly(team, () => team.answer("dev", { text: "The login works again." }));
  team.api().queueGroupMessage({ groupId: "team", agentId: "lead", text: "Status?" });
  await managerTurn(team, 1);
  await team.api().saveNow();
  expect(newClaims()).toHaveLength(1);
  expect(turnsOf("lead")[0]).toContain("Status?");
  expect(turnsOf("lead")[0]).toContain("The login works again.");
});

it("does not get past the team's rounds by stopping the team and letting it go again", async () => {
  const team = await openTeam({
    projectId: "stall-let-go-again",
    group: { handoffLimit: 3 },
    tasks: [card(1, "Fix login")],
    requests: [running("lead")],
  });
  await using _screen = team.screen;
  team.answer("lead", { text: "One card is ready." });
  await managerTurn(team, 1);
  for (let round = 1; round <= 6; round += 1) {
    if (idleWakes().length === round) team.answer("lead", { text: "Not now." });
    await team.api().saveNow();
    team.api().stopTeam("team");
    team
      .api()
      .editTaskQueue("team", [{ kind: "add", key: `more-${round}`, task: `More ${round}` }]);
    team.api().flushGroupBatches("team");
    await vi.waitFor(() => expect(idleWakes()).toHaveLength(Math.min(round + 1, 3)));
    await vi.waitFor(() => expect(isWorking(team.api().state, "lead")).toBe(round + 1 <= 3));
  }
  expect(idleWakes()).toHaveLength(3);
});

it("keeps a card that another tab started when the manager's turn took it out of To do", async () => {
  const team = await openTeam({
    projectId: "stall-started-elsewhere",
    tasks: [card(1, "Fix login"), card(2, "Write tests")],
    requests: [running("lead")],
  });
  await using _screen = team.screen;
  team.changeServerCopy((doc) => ({
    ...doc,
    tasks: doc.tasks.map((task) =>
      task.id === "card-1" ? { ...task, agentId: "qa", status: "running" as const } : task,
    ),
  }));
  team.answer("lead", {
    text: "Dropped.",
    queueOps: [
      { kind: "remove", key: "k1" },
      { kind: "remove", key: "k2" },
    ],
  });
  await team.api().saveNow();
  await vi.waitFor(() =>
    expect(team.api().state.tasks.map((task) => [task.id, task.agentId, task.status])).toEqual([
      ["card-1", "qa", "running"],
    ]),
  );
});

it("takes a late answer of a start that was refused", async () => {
  const team = await openTeam({
    projectId: "stall-late-answer",
    tasks: [card(1, "Fix login")],
    requests: [running("lead")],
  });
  await using _screen = team.screen;
  const settled = new Set<string>();
  mock.releaseTeamWorkspaceRequest.mockImplementation(
    async (call: { input: { requestId: string; settled: boolean } }) => {
      if (call.input.settled) settled.add(call.input.requestId);
      return { _tag: "Success", value: { released: true } };
    },
  );
  mock.claimTeamWorkspaceRequest.mockImplementation(
    async (call: { input: { requestId: string } }) => ({
      _tag: "Success",
      value: { claimed: !settled.has(call.input.requestId) },
    }),
  );
  mock.startTurn.mockResolvedValueOnce(refused("socket closed"));
  team.answer("lead", { sends: [handOut(1, "Dev")] });
  await managerTurn(team, 1);
  expect(turnsOf("lead")[0]).toContain("socket closed");
  const dev = team.api().state.groupRequests!.find((request) => request.agentId === "dev")!;
  expect(dev.status).toBe("failed");
  // The start went through after all; the watcher takes the lease before it settles.
  expect(await team.api().claimGroupRequest(dev.id)).toBe(true);
  team.api().settleGroupSessionRequest(dev.id, {
    succeeded: true,
    text: "Login fixed.",
    ...(dev.turnMessageId === undefined ? {} : { turnMessageId: dev.turnMessageId }),
  });
  await vi.waitFor(() =>
    expect(team.api().state.messages.team!.map((message) => message.text)).toContain(
      "Login fixed.",
    ),
  );
  expect(team.api().state.groupRequests!.find((request) => request.id === dev.id)?.status).toBe(
    "done",
  );
  expect(settled.has(dev.id)).toBe(true);
});

it("wakes the manager again for new cards once the user lets the team go", async () => {
  const wake = (id: string) => ({
    ...running("lead", { id, messageId: id }),
    status: "done" as const,
  });
  const team = await openTeam({
    projectId: "stall-let-go",
    held: true,
    tasks: [card(1, "Fix login")],
    // It was woken before the restart, for other cards, and nothing has happened since.
    requests: [wake("idle-wake-before")],
  });
  await using _screen = team.screen;
  team.api().flushGroupBatches("team");
  await managerTurn(team, 1);
  expect(idleWakes()[0]).toContain("#1 Fix login");
  await quietly(team, () => team.answer("lead", { text: "Not yet." }));
});

it("has a member read the replies it got while its own run was lost", async () => {
  const team = await openTeam({
    projectId: "stall-lost-with-replies",
    tasks: [
      handed("dev", 1, "Fix login"),
      {
        ...handed("qa", 2, "Check the fix"),
        assignedBy: "dev",
        parentTaskId: "task-dev",
        depth: 2,
      },
    ],
    requests: [
      { ...running("lead"), status: "done" },
      running("dev", { handoffTaskId: "task-dev", depth: 1 }),
      running("qa", { handoffTaskId: "task-qa", depth: 2 }),
    ],
  });
  await using _screen = team.screen;
  await quietly(team, () => team.answer("qa", { text: "The fix holds." }));
  team.api().retireOrphanedGroupRequest("req-dev");
  await vi.waitFor(() => expect(turnsOf("dev")).toHaveLength(1));
  expect(turnsOf("dev")[0]).toContain("The fix holds.");
});

it("keeps the workflow a manager drew in the turn that also removed its last card", async () => {
  const team = await openTeam({
    projectId: "stall-workflow",
    tasks: [card(1, "Fix login")],
    requests: [running("lead")],
  });
  await using _screen = team.screen;
  const links = () => team.api().state.edges.map((edge) => [edge.source, edge.target]);
  team.answer("lead", {
    text: "```mermaid\nflowchart LR\n  Manager -->|delegates| Dev\n  Dev -->|reviews| QA\n```",
    queueOps: [{ kind: "remove", key: "k1" }],
  });
  await vi.waitFor(() => expect(links()).toHaveLength(2));
  // The server copy read after the turn still has the card and no links.
  await team.api().saveNow();
  await vi.waitFor(() => expect(team.api().state.tasks).toEqual([]));
  expect(links()).toEqual([
    ["lead", "dev"],
    ["dev", "qa"],
  ]);
});

it("does not wake a manager whose plan waits for the user's approval", async () => {
  const team = await openTeam({
    projectId: "stall-plan",
    tasks: [card(1, "Fix login")],
    requests: [running("lead")],
  });
  await using _screen = team.screen;
  // Its tool wrote the plan to the server copy; this tab reads it once the turn has ended.
  team.changeServerCopy((doc) => ({
    ...doc,
    proposals: [
      {
        id: "plan",
        kind: "tasks",
        createdBy: "lead",
        createdAt: AT,
        summary: "Plan",
        signature: "plan",
        tasks: [],
      },
    ],
  }));
  await quietly(team, () => team.answer("lead", { text: "Please approve the plan." }));
  await vi.waitFor(() => expect(team.api().state.proposals).toHaveLength(1));
});

/** What the watcher reports for a run that wrote, sent and did nothing. */
const SILENT = {
  text: "Dev finished without a written answer.",
  unanswered: true,
  noReport: true,
  silent: false,
};
const cardStates = (team: Team) =>
  team.api().state.tasks.map((task) => [task.card, task.agentId, task.status]);

it("fails a silent member's card after one Continue and gives the manager one turn", async () => {
  const team = await openTeam({
    projectId: "stall-silent-member",
    tasks: [handed("dev", 1, "Fix login"), card(2, "Write tests")],
    requests: [
      { ...running("lead"), status: "done" },
      running("dev", { handoffTaskId: "task-dev", depth: 1 }),
    ],
  });
  await using _screen = team.screen;
  team.answer("dev", SILENT);
  await turnRuns(team, "dev", 1);
  expect(turnsOf("lead")).toEqual([]);

  team.answer("dev", SILENT);
  await managerTurn(team, 1);
  expect(turnsOf("lead")[0]).toContain("it ended its turn without writing anything");
  expect(turnsOf("lead")[0]).not.toContain("did not start its task");
  expect(cardStates(team)).toContainEqual([1, "dev", "failed"]);
  await team.api().saveNow();
  expect(turnsOf("lead")).toHaveLength(1);
  expect(turnsOf("dev")).toHaveLength(1);

  // The reminder names the card in To do only, and not the member the queue holds back.
  team.answer("lead", { text: "Dev wrote nothing." });
  await managerTurn(team, 2);
  expect(idleWakes()).toHaveLength(1);
  const reminder = idleWakes()[0]!.split("[Nobody in the team is working")[1];
  expect(reminder).toContain("#2 Write tests");
  expect(reminder).not.toContain("Fix login");
  expect(reminder).toContain("Free now: @QA.");
  const cards = boardCards(team.api().state, "team");
  expect([1, 2].map((number) => cards.get(number)?.stage)).toEqual(["needs-you", "todo"]);
});

it.each([
  ["takes back", (team: Team) => team.api().returnTeamCard("task-dev"), [1]],
  ["removes", (team: Team) => team.api().editTaskQueue("team", REMOVE), []],
] as const)(
  "lets the manager's turn go on when the user %s the failed card it is told about",
  async (name, act, todo) => {
    const team = await openTeam({
      projectId: `stall-told-${name}`,
      group: { retryStopped: 0 },
      tasks: [handed("dev", 1, "Fix login")],
      requests: [
        { ...running("lead"), status: "done" },
        running("dev", { handoffTaskId: "task-dev", depth: 1 }),
      ],
    });
    await using _screen = team.screen;
    team.answer("dev", SILENT);
    await managerTurn(team, 1);
    act(team);
    await vi.waitFor(() =>
      expect(cardStates(team).filter(([, agentId]) => agentId === "dev")).toEqual(
        todo.map((number) => [number, "dev", "stopped"]),
      ),
    );
    const turn = team.api().state.groupRequests!.findLast((entry) => entry.agentId === "lead");
    expect(turn).toMatchObject({ status: "running" });
    expect(turn?.stopRequested).toBeUndefined();
    team.answer("lead", { text: "Noted: Dev wrote nothing." });
    await saveEdits(team);
    expect(queuedTasks(team.api().state.tasks, "team").map((task) => task.card)).toEqual(todo);
    expect(cardsSaved()).toEqual(todo);
  },
);

it("does not wake the manager when the user takes a silent member's card back", async () => {
  const team = await openTeam({
    projectId: "stall-silent-return",
    group: { retryStopped: 0 },
    tasks: [handed("dev", 1, "Fix login")],
    requests: [
      { ...running("lead"), status: "done" },
      running("dev", { handoffTaskId: "task-dev", depth: 1 }),
    ],
  });
  await using _screen = team.screen;
  team.answer("dev", SILENT);
  await managerTurn(team, 1);
  await quietly(team, () => team.answer("lead", { text: "Dev wrote nothing." }));
  await quietly(team, () => team.api().returnTeamCard("task-dev"));
  await vi.waitFor(() =>
    expect(queuedTasks(team.api().state.tasks, "team").map((task) => task.card)).toEqual([1]),
  );
});

it("puts a card the user took back in To do when its run ends silently before the stop", async () => {
  const team = await openTeam({
    projectId: "stall-silent-while-returning",
    tasks: [handed("dev", 1, "Fix login")],
    requests: [
      { ...running("lead"), status: "done" },
      running("dev", { handoffTaskId: "task-dev", depth: 1 }),
    ],
  });
  await using _screen = team.screen;
  team.api().returnTeamCard("task-dev");
  await quietly(team, () => team.answer("dev", SILENT));
  await vi.waitFor(() =>
    expect(queuedTasks(team.api().state.tasks, "team").map((task) => task.card)).toEqual([1]),
  );
});

it("reminds a manager that twice wrote nothing on work a member handed up", async () => {
  const team = await openTeam({
    projectId: "stall-silent-manager",
    group: { retryStopped: 0 },
    tasks: [{ ...handed("lead", 1, "Decide the copy"), assignedBy: "dev" }, card(2, "Write tests")],
    requests: [running("lead", { handoffTaskId: "task-lead", depth: 1 })],
  });
  await using _screen = team.screen;
  // Dev's turn about the reply gets a worktree of its own.
  const worktree = { path: "/repo-dev", refName: "dev" };
  mock.otherCommand.mockResolvedValue({ _tag: "Success", value: { worktree } });
  team.answer("lead", SILENT);
  await turnRuns(team, "dev", 1);
  team.answer("dev", { text: "Copy picked: Sign in." });
  await managerTurn(team, 1);
  expect(idleWakes()).toHaveLength(1);
});

it.each([
  ["a silent end", SILENT],
  ["the stop itself", { succeeded: false, status: "interrupted", workSoFar: "" }],
])("tells the manager on its next turn of a member the user stopped: %s", async (name, outcome) => {
  const team = await openTeam({
    projectId: `stall-user-stop-${name}`,
    tasks: [handed("dev", 1, "Fix login"), card(2, "Write tests")],
    requests: [
      { ...running("lead"), status: "done" },
      running("dev", { handoffTaskId: "task-dev", depth: 1, stopRequested: true }),
    ],
  });
  await using _screen = team.screen;
  await quietly(team, () => team.answer("dev", outcome));
  await vi.waitFor(() => expect(cardStates(team)).toContainEqual([1, "dev", "stopped"]));
  const [lead] = team.api().state.agents;
  expect(lead?.pendingReplies?.map((reply) => reply.text)).toEqual([
    expect.stringContaining("The user stopped this run before it finished"),
  ]);
});

it.each([
  ["takes back", (team: Team) => team.api().returnTeamCard("task-dev")],
  ["removes", (team: Team) => team.api().editTaskQueue("team", REMOVE)],
] as const)(
  "does not tell a manager on Resume about a failed card the user %s meanwhile",
  async (name, act) => {
    const team = await openTeam({
      projectId: `stall-held-${name}`,
      group: { retryStopped: 0 },
      tasks: [handed("dev", 1, "Fix login")],
      requests: [
        { ...running("lead"), status: "done" },
        running("dev", { handoffTaskId: "task-dev", depth: 1 }),
      ],
    });
    await using _screen = team.screen;
    pause(team, "lead");
    await quietly(team, () => team.answer("dev", SILENT));
    await quietly(team, () => act(team));
    const before = newClaims().length;
    pause(team, "lead", false);
    await team.api().saveNow();
    // A card back in To do may bring the reminder about To do, and nothing else.
    expect(
      newClaims()
        .slice(before)
        .filter((id) => !id.startsWith("idle-wake-")),
    ).toEqual([]);
  },
);

it("takes the messages of a member with no last message as its report", async () => {
  const team = await openTeam({
    projectId: "stall-sends-only",
    tasks: [handed("dev", 1, "Fix login")],
    requests: [
      { ...running("lead"), status: "done" },
      running("dev", { handoffTaskId: "task-dev", depth: 1 }),
    ],
  });
  await using _screen = team.screen;
  team.answer("dev", {
    text: "",
    silent: true,
    sends: [{ message: "Login fixed on fix/login." }],
  });
  await managerTurn(team, 1);
  expect(turnsOf("lead")[0]).toContain("Login fixed on fix/login.");
  expect(turnsOf("dev")).toEqual([]);
  expect(cardStates(team)).toContainEqual([1, "dev", "completed"]);
});

const ended = (number: number, status: "completed" | "failed"): WorkspaceTask => ({
  ...handed("dev", number, "Fix login"),
  status,
  finishedAt: AT,
});
const REMOVE = [{ kind: "remove" as const, key: "card #1" }];
/** The save that edits schedule, now; while a manager works it takes in the server copy first. */
async function saveEdits(team: Team) {
  window.dispatchEvent(new Event("pagehide"));
  await team.api().saveNow();
}
const devCards = (state: AgentsWorkspaceState) =>
  state.tasks.flatMap((task) => (task.agentId === "dev" ? [task.card] : []));
const cardsOnBoard = (team: Team) => devCards(team.api().state);
const cardsSaved = () => {
  const [call] = mock.saveTeamWorkspace.mock.calls.at(-1) as [{ input: { state: string } }];
  return devCards(JSON.parse(call.input.state) as AgentsWorkspaceState);
};

// In each case the server copy read afterwards still has the card.
it.each([
  ["a finished turn", { text: "Removed.", queueOps: REMOVE }, undefined],
  [
    "a turn that failed",
    { succeeded: false, status: "failed" as const, queueOps: REMOVE },
    { retryStopped: 0 },
  ],
  [
    "a turn told to continue",
    {
      succeeded: false,
      status: "failed" as const,
      failure: { class: "provider_error", message: "socket closed", code: null },
      queueOps: REMOVE,
    },
    undefined,
  ],
])("keeps an ended card off the board once %s removed it", async (name, outcome, settings) => {
  const team = await openTeam({
    projectId: `stall-removed-${name}`,
    tasks: [ended(1, "completed"), { ...ended(1, "failed"), id: "again" }],
    requests: [running("lead")],
    ...(settings === undefined ? {} : { group: settings }),
  });
  await using _screen = team.screen;
  team.answer("lead", outcome);
  await vi.waitFor(() => expect(cardsOnBoard(team)).toEqual([]));
  await saveEdits(team);
  expect(cardsSaved()).toEqual([]);
});

it("keeps the cards off the board that the user removed while the manager works", async () => {
  const team = await openTeam({
    projectId: "stall-removed-by-user",
    tasks: [ended(1, "completed"), { ...card(2, "Write tests"), agentId: "dev" }],
    requests: [running("lead")],
  });
  await using _screen = team.screen;
  team.api().editTaskQueue("team", [...REMOVE, { kind: "remove", key: "k2" }]);
  await vi.waitFor(() => expect(cardsOnBoard(team)).toEqual([]));
  await saveEdits(team);
  expect(cardsSaved()).toEqual([]);
  team.answer("lead", { text: "Noted: nothing to do." });
  await saveEdits(team);
  expect(cardsSaved()).toEqual([]);
});

/** The manager's running turn on a message of the user's that names card #1. */
const asked = (title: string): WorkspaceTask => {
  const { assignedBy: _nobody, ...turn } = handed("lead", 1, title);
  return turn;
};

it("lets the user remove a failed card while the manager answers about it", async () => {
  const team = await openTeam({
    projectId: "stall-asked-remove",
    tasks: [ended(1, "failed"), asked("@Manager why did card #1 fail?")],
    requests: [running("lead")],
  });
  await using _screen = team.screen;
  expect(team.api().editTaskQueue("team", REMOVE)).toEqual([]);
  await vi.waitFor(() => expect(cardsOnBoard(team)).toEqual([]));
  team.answer("lead", { text: "Its provider failed." });
  await saveEdits(team);
  expect(cardsSaved()).toEqual([]);
});

it("stops the member, not the manager, when the user has the manager take a card back", async () => {
  const team = await openTeam({
    projectId: "stall-asked-return",
    tasks: [handed("dev", 1, "Fix login"), asked("@Manager take card #1 back from Dev")],
    requests: [running("lead"), running("dev", { handoffTaskId: "task-dev", depth: 1 })],
  });
  await using _screen = team.screen;
  team.answer("lead", { text: "Done.", returns: [{ cards: [1], reason: "wrong member" }] });
  const request = (agentId: string) =>
    team.api().state.groupRequests!.find((entry) => entry.agentId === agentId);
  await vi.waitFor(() => expect(request("dev")?.stopRequested).toBe(true));
  expect(request("lead")?.stopRequested).toBeUndefined();
  team.answer("dev", { succeeded: false, status: "interrupted", workSoFar: "half" });
  await vi.waitFor(() =>
    expect(queuedTasks(team.api().state.tasks, "team").map((task) => task.card)).toEqual([1]),
  );
});

it("shows a removed card again when another tab had it tried again", async () => {
  const input = {
    projectId: "stall-removed-retried",
    tasks: [ended(1, "failed")],
    requests: [
      running("lead"),
      { ...running("dev", { handoffTaskId: "task-dev", depth: 1 }), status: "failed" as const },
    ],
  };
  const team = await openTeam(input);
  await using _screen = team.screen;
  const other = await openTeam({ ...input, sameServer: true });
  await using _otherScreen = other.screen;
  expect(await other.api().retryFailedRequest("req-dev")).toBe(true);
  await saveEdits(other);
  team.answer("lead", { text: "Removed.", queueOps: REMOVE });
  await vi.waitFor(() => expect(cardStates(team)).toEqual([[1, "dev", "running"]]));
});
