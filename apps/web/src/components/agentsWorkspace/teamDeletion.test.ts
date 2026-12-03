import { describe, expect, it } from "vite-plus/test";

import {
  TEAM_DELETION_UNDO_MS,
  deletionRemainingMs,
  formatDeletionCountdown,
  isAgentInDeletedGroup,
  isGroupDeleted,
  isGroupDeletionExpired,
  visibleWorkspaceState,
} from "./teamDeletion";
import { seedWorkspace } from "./workspaceData";
import { deleteGroupFromWorkspace } from "./workspaceState";

const deletedAt = "2026-01-01T00:00:00.000Z";
const deletedAtMs = Date.parse(deletedAt);

describe("team deletion helpers", () => {
  it("recognizes a deleted team and its one-hour window", () => {
    expect(isGroupDeleted({})).toBe(false);
    expect(isGroupDeleted({ deletedAt })).toBe(true);
    expect(isGroupDeletionExpired({ deletedAt }, deletedAtMs + 1_000)).toBe(false);
    expect(isGroupDeletionExpired({ deletedAt }, deletedAtMs + TEAM_DELETION_UNDO_MS)).toBe(true);
  });

  it("formats the remaining undo time", () => {
    expect(formatDeletionCountdown(TEAM_DELETION_UNDO_MS)).toBe("60:00");
    expect(formatDeletionCountdown((59 * 60 + 43) * 1_000)).toBe("59:43");
    expect(formatDeletionCountdown(0)).toBe("0:00");
    expect(deletionRemainingMs({ deletedAt }, deletedAtMs)).toBe(TEAM_DELETION_UNDO_MS);
  });

  it("hides a deleted team and everything attached to it from normal surfaces", () => {
    const state = seedWorkspace("project", "/workspace");
    const group = state.groups[0]!;
    const memberIds = new Set(
      state.agents.filter((agent) => agent.groupId === group.id).map((agent) => agent.id),
    );
    const deleted = deleteGroupFromWorkspace(state, group.id, deletedAt);
    const visible = visibleWorkspaceState(deleted);

    expect(visible).not.toBe(deleted);
    expect(visible.groups.some((candidate) => candidate.id === group.id)).toBe(false);
    expect(visible.agents.some((agent) => memberIds.has(agent.id))).toBe(false);
    expect(
      visible.edges.every((edge) => !memberIds.has(edge.source) && !memberIds.has(edge.target)),
    ).toBe(true);
    expect(visible.tasks.every((task) => !memberIds.has(task.agentId))).toBe(true);
    expect(
      visible.events.every((event) => event.agentId === null || !memberIds.has(event.agentId)),
    ).toBe(true);
    expect(deleted.groups).toHaveLength(state.groups.length);
    expect(deleted.agents).toHaveLength(state.agents.length);
  });

  it("reports whether an agent belongs to a deleted team", () => {
    const state = seedWorkspace("project", "/workspace");
    const group = state.groups[0]!;
    const member = state.agents.find((agent) => agent.groupId === group.id)!;
    const deleted = deleteGroupFromWorkspace(state, group.id, deletedAt);
    expect(isAgentInDeletedGroup(state, member)).toBe(false);
    expect(isAgentInDeletedGroup(deleted, member)).toBe(true);
  });

  it("returns the same state when nothing is deleted", () => {
    const state = seedWorkspace("project", "/workspace");
    expect(visibleWorkspaceState(state)).toBe(state);
  });
});
