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

function normalizeTeamWork(task: string): string {
  return task.trim().replace(/\s+/g, " ").toLowerCase();
}
