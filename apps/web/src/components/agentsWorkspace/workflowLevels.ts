import type { WorkspaceAgent, WorkspaceEdge } from "./types";

/**
 * The members of a workflow in the order work reaches them, one row per step, for a small
 * top-down picture. A member shows once, at its first step, so review loops do not repeat it;
 * members without a hand-off link are left out.
 */
export function workflowLevels(
  members: ReadonlyArray<WorkspaceAgent>,
  edges: ReadonlyArray<WorkspaceEdge>,
): ReadonlyArray<ReadonlyArray<WorkspaceAgent>> {
  const byId = new Map(members.map((member) => [member.id, member]));
  const steps = edges.filter(
    (edge) =>
      (edge.kind === "delegation" || edge.kind === "dependency") &&
      edge.source !== edge.target &&
      byId.has(edge.source) &&
      byId.has(edge.target),
  );
  const linked = members.filter((member) =>
    steps.some((edge) => edge.source === member.id || edge.target === member.id),
  );
  const seen = new Set<string>();
  const levels: Array<ReadonlyArray<WorkspaceAgent>> = [];
  const walk = (start: ReadonlyArray<WorkspaceAgent>) => {
    let row = start;
    for (let depth = 0; row.length > 0; depth += 1) {
      for (const member of row) seen.add(member.id);
      levels[depth] = [...(levels[depth] ?? []), ...row];
      const next = new Set(
        steps.flatMap((edge) =>
          row.some((member) => member.id === edge.source) && !seen.has(edge.target)
            ? [edge.target]
            : [],
        ),
      );
      row = linked.filter((member) => next.has(member.id));
    }
  };
  walk(linked.filter((member) => !steps.some((edge) => edge.target === member.id)));
  // What is left hangs on a loop nobody outside it starts: begin at its first member.
  for (const member of linked) if (!seen.has(member.id)) walk([member]);
  return levels;
}
