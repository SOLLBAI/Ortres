import type { Task, TaskId, TaskRollup } from "@ortres/contracts";

export type RollupSource = Pick<
  Task,
  "id" | "parentTaskId" | "status" | "needsUser" | "requiresConfirmation" | "confirmedAt"
>;

const FINISHED_FOR_DECISION = new Set(["done", "cancelled", "failed"]);

/**
 * Parts roll up to the backlog item without the board listing agents. A part
 * that needs the user keeps the parent flagged until it finishes.
 */
export function buildTaskRollups(
  tasks: ReadonlyArray<RollupSource>,
): ReadonlyMap<string, TaskRollup> {
  const byId = new Map<TaskId, RollupSource>(tasks.map((task) => [task.id, task]));
  const childrenByParent = new Map<TaskId, Array<RollupSource>>();
  for (const task of tasks) {
    if (task.parentTaskId === undefined) continue;
    const children = childrenByParent.get(task.parentTaskId);
    if (children === undefined) childrenByParent.set(task.parentTaskId, [task]);
    else children.push(task);
  }

  const rollups = new Map<string, TaskRollup>();
  for (const parent of byId.values()) {
    const children = childrenByParent.get(parent.id) ?? [];
    if (children.length === 0 && parent.requiresConfirmation !== true) continue;
    const partsTotal = children.length;
    const partsDone = children.filter((child) => child.status === "done").length;
    const partsCancelled = children.filter((child) => child.status === "cancelled").length;
    const needsDecision = children.some(
      (child) => child.needsUser === true && !FINISHED_FOR_DECISION.has(child.status),
    );
    const awaitingConfirmation =
      parent.requiresConfirmation === true &&
      parent.confirmedAt === undefined &&
      parent.status !== "done" &&
      parent.status !== "cancelled" &&
      partsDone + partsCancelled === partsTotal;
    rollups.set(parent.id, { partsTotal, partsDone, needsDecision, awaitingConfirmation });
  }
  return rollups;
}

/**
 * Attach the derived rollup to every parent; leaves ad-hoc work untouched.
 *
 * @public
 */
export function withTaskRollups<T extends RollupSource>(tasks: ReadonlyArray<T>): ReadonlyArray<T> {
  const rollups = buildTaskRollups(tasks);
  return tasks.map((task) => {
    const rollup = rollups.get(task.id);
    return rollup === undefined ? task : { ...task, rollup };
  });
}
