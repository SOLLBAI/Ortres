import type { WorkspaceEvent } from "./types";

/**
 * A team's Activity shows its own events and its members' work, never another team's or the
 * workspace-level seed event.
 */
export function groupActivityEvents(
  events: ReadonlyArray<WorkspaceEvent>,
  groupId: string,
  memberIds: ReadonlySet<string>,
): ReadonlyArray<WorkspaceEvent> {
  return events.filter(
    (event) =>
      event.groupId === groupId || (event.agentId !== null && memberIds.has(event.agentId)),
  );
}
