import type { SessionTurnView } from "./groupChat";
import { teamToolPattern } from "./teamToolName";

/** Where a member said its task stands when its turn ended (team_task_status). */
export interface TeamTaskMark {
  readonly status: "done" | "blocked" | "working";
  readonly note?: string;
}

const STATUS_TOOL = teamToolPattern("team_task_status");

/** The last team_task_status the server accepted in the run, or null when it made none. */
export function runTaskMark(view: SessionTurnView, runId: string): TeamTaskMark | null {
  const call = (view.turnItems ?? []).findLast(
    (item) =>
      item.runId === runId &&
      item.type === "dynamic_tool" &&
      item.status !== "failed" &&
      STATUS_TOOL.test(item.toolName ?? ""),
  );
  const input = (call?.input ?? {}) as { readonly status?: unknown; readonly note?: unknown };
  const { status } = input;
  if (status !== "done" && status !== "blocked" && status !== "working") return null;
  const note = typeof input.note === "string" ? input.note.trim() : "";
  return { status, ...(note === "" ? {} : { note }) };
}
