/**
 * Whether two team tasks are the same work, so a second member is not handed what one already
 * runs. Same text (ignoring case and spacing), or the same issue number named first in both: one
 * issue handed to five members in a row was one task.
 */
export function sameTeamWork(left: string, right: string): boolean {
  const a = normalizeTeamWork(left);
  const b = normalizeTeamWork(right);
  if (a === "" || b === "") return false;
  if (a === b) return true;
  const issue = primaryIssueReference(left);
  return issue !== null && issue === primaryIssueReference(right);
}

/** The first issue number a task names (`#565`), or null when it names none. */
export function primaryIssueReference(task: string): string | null {
  return /(?:^|[^\w&])#(\d{1,7})\b/.exec(task)?.[1] ?? null;
}

/**
 * Whether a member is busy for a hand-off: a request still running, or a task of its own queued or
 * running. The server's refusal and the browser's dispatch both use this, so the tool never
 * reports "sent" for a member the browser then refuses.
 */
export function memberHasWorkOut(
  doc: {
    readonly groupRequests?: ReadonlyArray<{
      readonly agentId?: unknown;
      readonly status?: unknown;
    }>;
    readonly tasks: ReadonlyArray<{ readonly agentId: string; readonly status: string }>;
  },
  agentId: string,
): boolean {
  return (
    (doc.groupRequests ?? []).some(
      (request) => request.status === "running" && request.agentId === agentId,
    ) ||
    doc.tasks.some(
      (task) => task.agentId === agentId && (task.status === "queued" || task.status === "running"),
    )
  );
}

function normalizeTeamWork(task: string): string {
  return task.trim().replace(/\s+/g, " ").toLowerCase();
}
