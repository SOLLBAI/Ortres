import { describe, expect, it } from "vite-plus/test";

import { resolveWorkspaceConversation } from "./workspaceConversation";
import type { WorkspaceAgent, WorkspaceGroup } from "./types";

const group = (id: string, deletedAt?: string) =>
  ({ id, ...(deletedAt === undefined ? {} : { deletedAt }) }) as unknown as WorkspaceGroup;
const agent = (id: string, groupId: string | null) =>
  ({ id, groupId }) as unknown as WorkspaceAgent;

describe("resolveWorkspaceConversation", () => {
  const groups = [group("team"), group("deleted-team", "2026-01-01T00:00:00.000Z")];
  const agents = [agent("deputy", "team"), agent("solo", null), agent("ghost", "deleted-team")];

  it("shows no conversation when nothing is selected, even with items", () => {
    expect(resolveWorkspaceConversation({ requested: null, groups, agents })).toBeNull();
  });

  it("keeps an explicit, still-valid selection", () => {
    expect(
      resolveWorkspaceConversation({
        requested: { kind: "group", id: "team" },
        groups,
        agents,
      }),
    ).toEqual({ kind: "group", id: "team" });
    expect(
      resolveWorkspaceConversation({
        requested: { kind: "agent", id: "solo" },
        groups,
        agents,
      }),
    ).toEqual({ kind: "agent", id: "solo" });
  });

  it("does not jump to another item when the selection is gone", () => {
    expect(
      resolveWorkspaceConversation({
        requested: { kind: "group", id: "missing" },
        groups,
        agents,
      }),
    ).toBeNull();
    expect(
      resolveWorkspaceConversation({
        requested: { kind: "agent", id: "missing" },
        groups,
        agents,
      }),
    ).toBeNull();
  });

  it("treats a soft-deleted team, or an agent in one, as no selection", () => {
    expect(
      resolveWorkspaceConversation({
        requested: { kind: "group", id: "deleted-team" },
        groups,
        agents,
      }),
    ).toBeNull();
    expect(
      resolveWorkspaceConversation({
        requested: { kind: "agent", id: "ghost" },
        groups,
        agents,
      }),
    ).toBeNull();
  });
});
