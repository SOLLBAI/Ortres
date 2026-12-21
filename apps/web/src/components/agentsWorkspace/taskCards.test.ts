import { describe, expect, it } from "vite-plus/test";

import { settleGroupRequest, startGroupRequest } from "./groupChat";
import { withTaskCards } from "./taskCards";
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
