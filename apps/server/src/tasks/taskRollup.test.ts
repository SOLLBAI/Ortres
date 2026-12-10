import { assert, describe, it } from "@effect/vitest";

import { TaskId, type TaskStatus } from "@ortres/contracts";

import { buildTaskRollups } from "./taskRollup.ts";

const id = (value: string) => TaskId.make(value);

function task(
  value: string,
  status: TaskStatus,
  extra: {
    parentTaskId?: string;
    needsUser?: boolean;
    requiresConfirmation?: boolean;
    confirmedAt?: string;
  } = {},
) {
  return {
    id: id(value),
    ...(extra.parentTaskId === undefined ? {} : { parentTaskId: id(extra.parentTaskId) }),
    status,
    ...(extra.needsUser === undefined ? {} : { needsUser: extra.needsUser }),
    ...(extra.requiresConfirmation === undefined
      ? {}
      : { requiresConfirmation: extra.requiresConfirmation }),
    ...(extra.confirmedAt === undefined ? {} : { confirmedAt: extra.confirmedAt }),
  };
}

describe("buildTaskRollups", () => {
  it("counts done parts without listing the parts", () => {
    const rollups = buildTaskRollups([
      task("backlog", "in_progress", { requiresConfirmation: true }),
      task("api", "done", { parentTaskId: "backlog" }),
      task("tests", "in_progress", { parentTaskId: "backlog" }),
      task("review", "todo", { parentTaskId: "backlog" }),
    ]);

    assert.deepStrictEqual(rollups.get("backlog"), {
      partsTotal: 3,
      partsDone: 1,
      needsDecision: false,
      awaitingConfirmation: false,
    });
  });

  it("waits for the user when every part is done", () => {
    const rollups = buildTaskRollups([
      task("backlog", "in_review", { requiresConfirmation: true }),
      task("api", "done", { parentTaskId: "backlog" }),
      task("tests", "done", { parentTaskId: "backlog" }),
    ]);

    assert.deepStrictEqual(rollups.get("backlog"), {
      partsTotal: 2,
      partsDone: 2,
      needsDecision: false,
      awaitingConfirmation: true,
    });
  });

  it("does not wait once the parent is confirmed or needs no confirmation", () => {
    const confirmed = buildTaskRollups([
      task("backlog", "done", { requiresConfirmation: true, confirmedAt: "2026-01-01T00:00:00Z" }),
      task("api", "done", { parentTaskId: "backlog" }),
    ]);
    const unowned = buildTaskRollups([
      task("backlog", "in_review"),
      task("api", "done", { parentTaskId: "backlog" }),
    ]);

    assert.strictEqual(confirmed.get("backlog")?.awaitingConfirmation, false);
    assert.strictEqual(unowned.get("backlog")?.awaitingConfirmation, false);
  });

  it("flags the parent while a part needs the user", () => {
    const rollups = buildTaskRollups([
      task("backlog", "in_progress"),
      task("api", "blocked", { parentTaskId: "backlog", needsUser: true }),
      task("tests", "done", { parentTaskId: "backlog" }),
    ]);

    assert.deepStrictEqual(rollups.get("backlog"), {
      partsTotal: 2,
      partsDone: 1,
      needsDecision: true,
      awaitingConfirmation: false,
    });
  });

  it("clears the decision flag when the part finishes or is cancelled", () => {
    const finished = buildTaskRollups([
      task("backlog", "in_progress"),
      task("api", "done", { parentTaskId: "backlog", needsUser: true }),
      task("tests", "cancelled", { parentTaskId: "backlog", needsUser: true }),
    ]);

    assert.strictEqual(finished.get("backlog")?.needsDecision, false);
  });

  it("waits for confirmation when a task has no parts", () => {
    const rollups = buildTaskRollups([
      task("backlog", "in_review", { requiresConfirmation: true }),
    ]);

    assert.deepStrictEqual(rollups.get("backlog"), {
      partsTotal: 0,
      partsDone: 0,
      needsDecision: false,
      awaitingConfirmation: true,
    });
  });

  it("treats cancelled parts as not blocking confirmation", () => {
    const rollups = buildTaskRollups([
      task("backlog", "in_progress", { requiresConfirmation: true }),
      task("api", "done", { parentTaskId: "backlog" }),
      task("tests", "cancelled", { parentTaskId: "backlog" }),
    ]);

    assert.deepStrictEqual(rollups.get("backlog"), {
      partsTotal: 2,
      partsDone: 1,
      needsDecision: false,
      awaitingConfirmation: true,
    });
  });

  it("keeps failed parts blocking confirmation", () => {
    const rollups = buildTaskRollups([
      task("backlog", "in_progress", { requiresConfirmation: true }),
      task("api", "failed", { parentTaskId: "backlog" }),
    ]);

    assert.strictEqual(rollups.get("backlog")?.awaitingConfirmation, false);
  });

  it("does not roll up ad-hoc work", () => {
    const rollups = buildTaskRollups([task("standalone", "todo")]);

    assert.strictEqual(rollups.get("standalone"), undefined);
  });
});
