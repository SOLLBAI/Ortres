import { describe, expect, it } from "vite-plus/test";

import { idleManagerTurn, teamStandsIdle } from "./idleManager";
import { TEAM_CARD_RETURNED_REASON } from "./teamReturn";
import type {
  AgentsWorkspaceState,
  WorkspaceAgent,
  WorkspaceGroup,
  WorkspaceGroupRequest,
  WorkspaceMessage,
  WorkspaceTask,
} from "./types";

const at = (minute: number) => `2026-01-01T10:${String(minute).padStart(2, "0")}:00.000Z`;
const agent = (id: string, name: string, extra: Partial<WorkspaceAgent> = {}) =>
  ({
    id,
    name,
    groupId: "team",
    status: "idle",
    providerInstanceId: "kilo",
    model: "kilo",
    ...extra,
  }) as unknown as WorkspaceAgent;
const team: WorkspaceGroup = {
  id: "team",
  name: "Team",
  color: "#5b8cff",
  leaderId: "lead",
  deputyId: "lead",
  ownerIsUser: true,
  collapsed: false,
};
const task = (id: string, extra: Partial<WorkspaceTask>): WorkspaceTask => ({
  id,
  agentId: "lead",
  title: id,
  status: "queued",
  progress: 0,
  startedAt: at(0),
  finishedAt: null,
  result: "",
  assignedBy: "lead",
  ...extra,
});
const card = (number: number, queue: Partial<NonNullable<WorkspaceTask["queue"]>> = {}) =>
  task(`card-${number}`, {
    title: `Task ${number}\nwith details`,
    card: number,
    queue: { groupId: "team", key: `k${number}`, ...queue },
  });
const request = (
  id: string,
  agentId: string,
  extra: Partial<WorkspaceGroupRequest> = {},
): WorkspaceGroupRequest => ({
  id,
  groupId: "team",
  agentId,
  messageId: id,
  text: "work",
  status: "done",
  createdAt: at(1),
  ...extra,
});
const wrote = (minute: number, extra: Partial<WorkspaceMessage> = {}): WorkspaceMessage => ({
  id: `user-${minute}`,
  role: "user",
  text: "hello",
  at: at(minute),
  visibility: "group",
  ...extra,
});
/** The manager's turn is over and card #1 waits; "dev" and "qa" are free. */
const base = (change: Partial<AgentsWorkspaceState> = {}): AgentsWorkspaceState => ({
  version: 1,
  projectId: "p",
  agents: [agent("lead", "Manager"), agent("dev", "Dev"), agent("qa", "QA")],
  groups: [team],
  edges: [],
  tasks: [card(1)],
  messages: { team: [] },
  events: [],
  viewport: { x: 0, y: 0, zoom: 1 },
  groupRequests: [request("turn", "lead")],
  updatedAt: at(1),
  ...change,
});
const idle = (state: AgentsWorkspaceState, group = team, starting: ReadonlyArray<string> = []) =>
  teamStandsIdle(state, group, new Set(starting));

describe("whether the whole team stands idle", () => {
  it("is so once the manager's turn is over and nobody works", () => {
    expect(idle(base())).toBe(true);
  });

  it("is not while a run goes, waits for Continue, or is about to start", () => {
    const going = request("run", "dev", { status: "running" });
    expect(idle(base({ groupRequests: [going] }))).toBe(false);
    const held = { ...going, interrupted: { status: "interrupted", workSoFar: "" } };
    expect(idle(base({ groupRequests: [held] }))).toBe(false);
    expect(idle(base(), team, ["dev"])).toBe(false);
    expect(idle(base(), team, ["someone-in-another-team"])).toBe(true);
  });

  it("is not while a member has a task whose run only another tab knows", () => {
    const tasks = (status: WorkspaceTask["status"]) => [
      card(1),
      task("own", { agentId: "dev", status }),
    ];
    expect(idle(base({ tasks: tasks("running") }))).toBe(false);
    expect(idle(base({ tasks: tasks("queued") }))).toBe(false);
    expect(idle(base({ tasks: tasks("failed") }))).toBe(true);
  });

  it("is not while a message or an approval of the user is due", () => {
    expect(
      idle(base({ messages: { team: [wrote(2, { pending: true, recipientId: "lead" })] } })),
    ).toBe(false);
    const proposals = [{ id: "plan", createdBy: "lead" }] as unknown as NonNullable<
      AgentsWorkspaceState["proposals"]
    >;
    expect(idle(base({ proposals }))).toBe(false);
  });

  it("is not when the manager is paused, failed, or at the hand-off limit", () => {
    const paused = [agent("lead", "Manager", { pausedByUser: true }), agent("dev", "Dev")];
    expect(idle(base({ agents: paused }))).toBe(false);
    expect(idle(base({ groupRequests: [request("turn", "lead", { status: "failed" })] }))).toBe(
      false,
    );
    const deep = base({ groupRequests: [request("turn", "lead", { depth: 2 })] });
    expect(idle(deep, { ...team, handoffLimit: 2 })).toBe(false);
    expect(idle(deep, { ...team, handoffLimit: 3 })).toBe(true);
    // The hand-off after the manager's turn went deeper than the turn itself.
    const deeper = base({
      groupRequests: [
        request("turn", "lead", { depth: 2 }),
        request("run", "dev", { depth: 3, status: "failed" }),
      ],
    });
    expect(idle(deeper, { ...team, handoffLimit: 3 })).toBe(false);
    expect(idle(deeper, { ...team, handoffLimit: 4 })).toBe(true);
  });

  it("is not after the user stopped a member or the manager, until the user writes", () => {
    for (const agentId of ["dev", "lead"]) {
      const stopped = (messages: ReadonlyArray<WorkspaceMessage>) =>
        base({
          tasks: [card(1), task("own", { agentId, status: "stopped", finishedAt: at(5) })],
          groupRequests: [
            request("run", agentId, {
              status: "stopped",
              stopRequested: true,
              handoffTaskId: "own",
            }),
          ],
          messages: { team: messages },
        });
      expect(idle(stopped([wrote(4)]))).toBe(false);
      expect(idle(stopped([wrote(4), wrote(6, { visibility: "session" })]))).toBe(false);
      expect(idle(stopped([wrote(4), wrote(6)]))).toBe(true);
    }
  });

  it("is so after a run the manager cancelled, not after the user took its card back", () => {
    const after = (reason: string) =>
      base({
        tasks: [
          task("own", { agentId: "dev", status: "stopped", returned: true, finishedAt: at(5) }),
          card(1),
        ],
        groupRequests: [
          request("run", "dev", {
            status: "stopped",
            stopRequested: true,
            handoffTaskId: "own",
            cancelledBy: { agentId: "lead", reason },
          }),
        ],
      });
    expect(idle(after(""))).toBe(true);
    expect(idle(after("wrong member"))).toBe(true);
    expect(idle(after(TEAM_CARD_RETURNED_REASON))).toBe(false);
  });
});

describe("the wake for cards left in To do", () => {
  const turn = (state: AgentsWorkspaceState, letGo = false) => idleManagerTurn(state, team, letGo);

  it("names the open cards and who is free, and allows waiting for the user", () => {
    const wake = turn(base({ tasks: [card(1), card(2, { pool: ["qa"] })] }))!;
    expect(wake).toMatchObject({ groupId: "team", agentId: "lead", depth: 0 });
    expect(wake.text.split("\n").slice(0, 4)).toEqual([
      "[Nobody in the team is working, and these cards wait in To do]",
      "#1 Task 1",
      "#2 Task 2 (for @QA)",
      "Free now: @Dev, @QA.",
    ]);
    expect(wake.text).toContain("Do not go on without an answer you asked the user for");
  });

  it("leaves out cards nobody can take now", () => {
    const failed = task("failed", { agentId: "dev", status: "failed", card: 3 });
    expect(turn(base({ tasks: [failed] }))).toBeNull();
    expect(turn(base({ tasks: [failed, card(1, { after: ["k9"] })] }))).toBeNull();
    // The user already picked who gets it.
    expect(turn(base({ tasks: [card(1, { sentByUser: true })] }))).toBeNull();
    expect(turn(base({ tasks: [card(1, { exclude: ["dev", "qa"] })] }))).toBeNull();
    const agents = [
      agent("lead", "Manager"),
      agent("dev", "Dev"),
      agent("qa", "QA", { pausedByUser: true }),
    ];
    expect(turn(base({ agents, tasks: [card(1, { pool: ["qa"] })] }))).toBeNull();
    // Dev's last run failed on the model it still has.
    const failedOn = [request("run", "dev", { status: "failed", failedOn: "kilo\u0000kilo" })];
    expect(turn(base({ tasks: [card(1, { pool: ["dev"] })], groupRequests: failedOn }))).toBeNull();
  });

  it("has one id per set of cards, whatever their order or who is free", () => {
    const id = turn(base({ tasks: [card(1), card(2)] }))!.requestId;
    expect(turn(base({ tasks: [card(2), card(1)] }))!.requestId).toBe(id);
    const agents = [agent("lead", "Manager"), agent("dev", "Dev")];
    expect(turn(base({ agents, tasks: [card(1), card(2)] }))!.requestId).toBe(id);
    expect(turn(base({ tasks: [card(1), card(3)] }))!.requestId).not.toBe(id);
    expect(
      turn(base({ tasks: [card(1), card(2)], groupRequests: [request(id, "lead")] }), true),
    ).toBeNull();
  });

  const wakeAt = (minute: number) =>
    request(`idle-wake-${minute}`, "lead", { createdAt: at(minute) });
  const done = (minute: number, extra: Partial<WorkspaceTask> = {}) =>
    task(`done-${minute}`, {
      agentId: "dev",
      status: "completed",
      finishedAt: at(minute),
      ...extra,
    });

  it("does not follow a wake until the user wrote or a member completed a card", () => {
    const after = (
      tasks: ReadonlyArray<WorkspaceTask>,
      messages: ReadonlyArray<WorkspaceMessage> = [],
    ) =>
      base({
        tasks: [...tasks, card(1)],
        groupRequests: [
          wakeAt(10),
          // Every run that ended normally is "done", whatever became of its card.
          request("run", "dev", { createdAt: at(11), handoffTaskId: "done-12" }),
        ],
        messages: { team: messages },
      });
    expect(turn(after([]))).toBeNull();
    expect(turn(after([done(9)], [wrote(9)]))).toBeNull();
    expect(
      turn(after([done(12, { status: "stopped", unfinished: { kind: "unanswered" } })])),
    ).toBeNull();
    expect(turn(after([done(12, { status: "stopped", returned: true })]))).toBeNull();
    expect(turn(after([done(12, { status: "failed" })]))).toBeNull();
    // The manager's own turn, a member's take-over and an answer to a message are no finished card.
    expect(turn(after([done(12, { agentId: "lead" })]))).toBeNull();
    expect(turn(after([done(12, { takeover: true })]))).toBeNull();
    const { assignedBy: _nobody, ...answered } = done(12);
    expect(turn(after([answered]))).toBeNull();
    expect(turn(after([done(12)]))).not.toBeNull();
    expect(turn(after([], [wrote(11)]))).not.toBeNull();
    expect(turn(after([]), true)).not.toBeNull();
  });

  it("wakes no more often per user message than the team's rounds, however many cards get done", () => {
    const limited = { ...team, handoffLimit: 3 };
    const after = (
      minutes: ReadonlyArray<number>,
      messages: ReadonlyArray<WorkspaceMessage> = [],
      letGo = false,
    ) =>
      idleManagerTurn(
        base({
          tasks: [...minutes.map((minute) => done(minute + 1)), card(1)],
          groupRequests: minutes.map(wakeAt),
          messages: { team: messages },
        }),
        limited,
        letGo,
      );
    expect(after([10, 20])).not.toBeNull();
    expect(after([10, 20, 30])).toBeNull();
    expect(after([10, 20, 30, 40])).toBeNull();
    expect(after([10, 20, 30], [wrote(15)])).not.toBeNull();
    expect(after([10, 20], [], true)).not.toBeNull();
    expect(after([10, 20, 30], [], true)).toBeNull();
  });
});
