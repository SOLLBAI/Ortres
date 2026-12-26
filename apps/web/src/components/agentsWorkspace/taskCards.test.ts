import { describe, expect, it } from "vite-plus/test";

import { settleGroupRequest, startGroupRequest } from "./groupChat";
import { boardCards, withTaskCards } from "./taskCards";
import { boardTasks } from "./teamTaskBoard";
import type { AgentsWorkspaceState, WorkspaceAgent, WorkspaceTask } from "./types";

const AT = "2026-01-01T10:00:00.000Z";
const member = (id: string, groupId = "team") =>
  ({ id, name: id, groupId, status: "idle" }) as unknown as WorkspaceAgent;
const task = (id: string, agentId: string, extra: Partial<WorkspaceTask> = {}): WorkspaceTask => ({
  id,
  agentId,
  title: id,
  status: "queued",
  progress: 0,
  startedAt: AT,
  finishedAt: null,
  result: "",
  ...extra,
});
const board = (tasks: ReadonlyArray<WorkspaceTask>, cardCount?: number) =>
  ({
    agents: [member("lead"), member("a"), member("b"), member("x", "other")],
    groups: [
      {
        id: "team",
        name: "Team",
        color: "",
        deputyId: "lead",
        ...(cardCount ? { cardCount } : {}),
      },
      { id: "other", name: "Other", color: "" },
    ],
    tasks,
  }) as unknown as AgentsWorkspaceState;
const cardsOf = (state: { readonly tasks: ReadonlyArray<WorkspaceTask> }) =>
  Object.fromEntries(state.tasks.map((t) => [t.id, [t.card, t.cardParent]]));

describe("team board cards", () => {
  it("numbers tasks per team in order, and leaves a numbered state alone", () => {
    const numbered = withTaskCards(board([task("t1", "a"), task("t2", "x"), task("t3", "b")]));
    expect(cardsOf(numbered)).toEqual({
      t1: [1, undefined],
      t2: [1, undefined],
      t3: [2, undefined],
    });
    expect(numbered.groups.map((group) => group.cardCount)).toEqual([2, 1]);
    expect(withTaskCards(numbered)).toBe(numbered);
  });

  it("never reuses a number, even when the highest card is gone", () => {
    const state = withTaskCards(board([task("t9", "a")], 7));
    expect(state.tasks[0]!.card).toBe(8);
  });

  it("keeps a retried or taken-over task on the card it takes over", () => {
    const state = withTaskCards(
      board([task("t1", "a", { status: "failed" }), task("t2", "b", { supersedes: "t1" })]),
    );
    expect(cardsOf(state)).toEqual({ t1: [1, undefined], t2: [1, undefined] });
  });

  it("puts work that names a card of its team on that card, and ignores a card that is not there", () => {
    const state = withTaskCards(
      board([
        task("t1", "a"),
        task("t2", "b", { title: "Review card #1: the login fix" }),
        task("t3", "b", { title: "card #9 does not exist" }),
      ]),
    );
    expect(cardsOf(state)).toEqual({ t1: [1, undefined], t2: [1, undefined], t3: [2, undefined] });
  });

  it("makes work handed on a child card, and a shared hand-out a parent card", () => {
    const batch = { key: "req:0", title: "Build five UI variants" };
    const state = withTaskCards(
      board([
        task("t1", "a"),
        task("t2", "b", { parentTaskId: "t1" }),
        task("v1", "a", { cardBatch: batch }),
        task("v2", "b", { cardBatch: batch }),
      ]),
    );
    expect(cardsOf(state)).toEqual({
      t1: [1, undefined],
      t2: [2, 1],
      v1: [4, 3],
      v2: [5, 3],
    });
    expect(state.cards).toEqual([
      { number: 3, groupId: "team", title: "Build five UI variants", key: "req:0" },
    ]);
  });

  it("gives tasks handed out together with team_send a shared parent card", () => {
    const running = startGroupRequest(
      {
        version: 1,
        projectId: "p",
        agents: [member("lead"), member("a"), member("b")],
        groups: [{ id: "team", name: "Team", color: "", leaderId: "lead", deputyId: "lead" }],
        edges: [],
        tasks: [],
        messages: { team: [] },
        events: [],
        viewport: { x: 0, y: 0, zoom: 1 },
        updatedAt: AT,
      } as unknown as AgentsWorkspaceState,
      { groupId: "team", agentId: "lead", text: "go", requestId: "req", at: AT, threadId: "t" },
    );
    let id = 0;
    const settled = withTaskCards(
      settleGroupRequest(running, {
        requestId: "req",
        succeeded: true,
        text: "",
        sends: [{ message: "Each builds one landing page variant.\n@a: dark\n@b: light" }],
        at: AT,
        newId: () => `id-${(id += 1)}`,
      }),
    );
    const handed = settled.tasks.filter((t) => t.assignedBy === "lead");
    expect(handed.map((t) => [t.agentId, t.card, t.cardParent])).toEqual([
      ["a", 3, 2],
      ["b", 4, 2],
    ]);
    // The user's request to the manager is card #1; the brief is #2.
    expect(settled.tasks.find((t) => t.agentId === "lead")?.card).toBe(1);
    expect(settled.cards?.[0]?.title).toBe("Each builds one landing page variant.");
  });
});

describe("the board follows the team chat", () => {
  const stages = (tasks: ReadonlyArray<WorkspaceTask>) =>
    [...boardCards(withTaskCards(board(tasks)), "team").values()].map((card) => [
      card.number,
      card.stage,
      card.reviewerId,
    ]);

  it("moves a card to Checking when its finished work goes to a reviewer, and back", () => {
    const fix = task("fix", "a", { status: "completed", assignedBy: "lead" });
    const review = task("review", "b", {
      title: "Review card #1",
      status: "running",
      assignedBy: "a",
    });
    expect(stages([fix, review])).toEqual([[1, "checking", "b"]]);
    // Approved: the review ends without handing it back.
    expect(stages([fix, { ...review, status: "completed" }])).toEqual([[1, "done", undefined]]);
    // Sent back: the reviewer hands the card to whoever did it.
    const again = task("again", "a", {
      title: "card #1: handle empty rows",
      status: "running",
      assignedBy: "b",
    });
    expect(stages([fix, { ...review, status: "completed" }, again])).toEqual([
      [1, "working", undefined],
    ]);
  });

  it("puts waiting work in To do and a stopped run in Needs you", () => {
    expect(
      stages([
        task("q", "lead", { queue: { groupId: "team", key: "next" } }),
        task("s", "a", { status: "stopped" }),
        task("r", "b", { status: "running" }),
      ]),
    ).toEqual([
      [1, "todo", undefined],
      [2, "needs-you", undefined],
      [3, "working", undefined],
    ]);
  });

  // Turns nobody handed out, as saved teams have them: each carries the number of a real card.
  const TAKE_OVER = "[@a stopped before finishing: it ended its turn without writing anything]";
  const REPLIES = "[New replies to you; nobody is working, and cards still wait in To do]";
  const fixLogin = task("fix", "a", { title: "Fix login", card: 2, assignedBy: "lead" });
  const turn = (title: string, status: WorkspaceTask["status"]) =>
    task("turn", "lead", { title, card: 2, status });
  const failed = { ...fixLogin, status: "failed" as const };
  const working = { ...fixLogin, status: "running" as const };

  it.each([
    ["failed card, take-over running", [failed, turn(TAKE_OVER, "running")], "needs-you"],
    ["failed card, take-over ended", [failed, turn(TAKE_OVER, "completed")], "needs-you"],
    ["running card, manager's turn before it", [turn(REPLIES, "completed"), working], "working"],
    ["running card, manager's turn after it", [working, turn(REPLIES, "completed")], "working"],
    [
      "finished card, manager's turn running",
      [{ ...fixLogin, status: "completed" as const }, turn(REPLIES, "running")],
      "done",
    ],
  ] as const)("leaves a card to the work handed out for it: %s", (_name, tasks, stage) => {
    const card = boardCards(board(tasks), "team").get(2);
    expect(card).toMatchObject({ stage, title: "Fix login", task: { id: "fix" } });
    expect(boardTasks(tasks).map((shown) => shown.id)).toEqual(["fix"]);
  });

  it.each([
    ["running", "working"],
    ["completed", "done"],
  ] as const)("moves a failed card for the member the user gave it to: %s", (status, stage) => {
    const asked = task("asked", "b", { title: "@b finish card #2", card: 2, status });
    const told = turn(TAKE_OVER, "completed");
    expect(boardCards(board([failed, told, asked]), "team").get(2)?.stage).toBe(stage);
  });

  it("keeps a card Done that was taken back once and then finished by someone else", () => {
    const finished = { ...fixLogin, id: "todo", agentId: "b", status: "completed" as const };
    const before = { ...fixLogin, status: "completed" as const, returned: true };
    expect(boardCards(board([finished, before]), "team").get(2)?.stage).toBe("done");
  });

  it("calls a card handed out from To do by its own words, not the hand-off's", () => {
    const title = "card #2: Fix login\n\nStart now, the release waits.";
    const handed = { ...working, title, cardText: "Fix login" };
    expect(boardCards(board([handed]), "team").get(2)?.title).toBe("Fix login");
  });

  it("moves a card for the manager when the card is handed to it", () => {
    const doing = task("doing", "lead", { card: 2, status: "running", assignedBy: "a" });
    expect(boardCards(board([failed, doing]), "team").get(2)?.stage).toBe("working");
    expect(
      boardCards(board([failed, { ...doing, status: "completed" }]), "team").get(2)?.stage,
    ).toBe("done");
  });

  it("puts a shared brief where its least finished child is", () => {
    const batch = { key: "req:0", title: "Five UI variants" };
    const cards = boardCards(
      withTaskCards(
        board([
          task("v1", "a", { cardBatch: batch, status: "completed" }),
          task("v2", "b", { cardBatch: batch, status: "running" }),
        ]),
      ),
      "team",
    );
    expect(cards.get(1)).toMatchObject({
      title: "Five UI variants",
      stage: "working",
      children: [2, 3],
    });
    expect(cards.get(2)).toMatchObject({ stage: "done", parent: 1 });
  });
});
