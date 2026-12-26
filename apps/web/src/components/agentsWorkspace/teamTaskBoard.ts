import { msg } from "gt-react";

import type { StatusTone } from "../../lib/statusPalette";
import type { WorkspaceTask } from "./types";

type Status = WorkspaceTask["status"];

/** The team Tasks board's columns, left to right. */
export type BoardColumn = "todo" | "working" | "checking" | "needs-you" | "done";

export const BOARD_COLUMNS: ReadonlyArray<BoardColumn> = [
  "todo",
  "working",
  "checking",
  "needs-you",
  "done",
];

export const BOARD_COLUMN_LABEL: Readonly<Record<BoardColumn, string>> = {
  todo: msg("To do"),
  working: msg("Working"),
  checking: msg("Checking"),
  "needs-you": msg("Needs you"),
  done: msg("Done"),
};

/**
 * The column a task's shown status puts it in. Checking has no status yet: it stays empty until
 * tasks get a review step.
 */
export function boardColumn(status: Status): BoardColumn {
  switch (status) {
    case "queued":
      return "todo";
    case "running":
      return "working";
    case "stopped":
    case "failed":
      return "needs-you";
    case "completed":
      return "done";
  }
}

/** A card's status dot: grey until someone works on it, pulsing while they do. */
export function taskStatusTone(status: Status): StatusTone {
  switch (status) {
    case "queued":
      return "idle";
    case "running":
      return "running";
    case "stopped":
      return "needs-you";
    case "failed":
      return "failed";
    case "completed":
      return "done";
  }
}

/**
 * One card per piece of work: a task another task took over (a retry on another member, or a
 * manager's take-over and the task it handed on) shows only as its newest take-over.
 */
export function latestTakeovers<T extends Pick<WorkspaceTask, "id" | "supersedes">>(
  tasks: ReadonlyArray<T>,
): ReadonlyArray<T> {
  const ids = new Set(tasks.map((task) => task.id));
  const takenOver = new Set(
    tasks.flatMap((task) =>
      task.supersedes !== undefined && ids.has(task.supersedes) ? [task.supersedes] : [],
    ),
  );
  return tasks.filter((task) => !takenOver.has(task.id));
}

/** Keeps each card's newest task, so a card shows once however many tasks it went through. */
function onePerCard<T extends Pick<WorkspaceTask, "id" | "card">>(
  tasks: ReadonlyArray<T>,
): ReadonlyArray<T> {
  const newest = new Map<number, string>();
  for (const task of tasks) if (task.card !== undefined) newest.set(task.card, task.id);
  return tasks.filter((task) => task.card === undefined || newest.get(task.card) === task.id);
}

/** Work someone handed out. Any other turn (a wake, a take-over, an answer) only informs its agent. */
const isHandedOut = (task: Pick<WorkspaceTask, "assignedBy">): boolean =>
  task.assignedBy !== undefined;

/** The tasks a team's board shows, one per card. Every count of a team's tasks counts these. */
export function boardTasks<
  T extends Pick<WorkspaceTask, "id" | "supersedes" | "card" | "assignedBy">,
>(tasks: ReadonlyArray<T>): ReadonlyArray<T> {
  return onePerCard(latestTakeovers(tasks.filter(isHandedOut)));
}

/**
 * The tasks on a card that decide where it stands and what it is called: the work handed out for
 * it, as boardTasks counts it. Other turns carry its number too, and decide only when it has none.
 */
export function cardWork<T extends Pick<WorkspaceTask, "assignedBy">>(
  onCard: ReadonlyArray<T>,
): ReadonlyArray<T> {
  const handedOut = onCard.filter(isHandedOut);
  return handedOut.length > 0 ? handedOut : onCard;
}

/**
 * A title's issue number (`#123`) to show first on its card, and the title without it. A title
 * with no number comes back whole.
 */
export function splitIssueNumber(title: string): {
  readonly issue: string | null;
  readonly rest: string;
} {
  const match = /(^|\s|\()#(\d+)\b\)?/.exec(title);
  if (match === null) return { issue: null, rest: title };
  const gap = match[1] === "(" ? "" : (match[1] ?? "");
  const rest = (title.slice(0, match.index) + gap + title.slice(match.index + match[0].length))
    .replace(/\s{2,}/g, " ")
    .replace(/^[\s:–—-]+/, "")
    .trim();
  return { issue: `#${match[2]}`, rest: rest === "" ? title : rest };
}
