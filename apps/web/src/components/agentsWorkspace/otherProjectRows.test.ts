import { describe, expect, it } from "vite-plus/test";

import { otherProjectRows, withProjectName } from "./otherProjectRows";
import { normalizeWorkspaceState } from "./workspaceData";

const choice = {
  key: "environment-1:two",
  title: "Two",
  project: { id: "two", environmentId: "environment-1" },
};

function stateWith(value: Record<string, unknown>) {
  const state = normalizeWorkspaceState({ agents: [], edges: [], ...value }, "two");
  if (state === null) throw new Error("bad state");
  return state;
}

describe("otherProjectRows", () => {
  it("lists another folder's teams and lone agents, each opening in that folder", () => {
    const state = stateWith({
      groups: [{ id: "ops", name: "Ops Team", color: "#123456" }],
      agents: [
        { id: "a1", name: "Ops One", groupId: "ops", status: "idle", color: "#111111" },
        { id: "a2", name: "Ops Two", groupId: "ops", status: "idle", color: "#222222" },
        { id: "solo", name: "Writer", groupId: null, status: "idle", color: "#333333" },
      ],
    });

    const rows = otherProjectRows({ choice, state }, (members, tasks) => `${members}m ${tasks}t`);

    expect(rows.map((row) => [row.key, row.kind, row.name, row.subtitle, row.projectKey])).toEqual([
      ["environment-1:two|group:ops", "group", "Ops Team", "2m 0t · Two", "environment-1:two"],
      ["environment-1:two|agent:solo", "agent", "Writer", "Two", "environment-1:two"],
    ]);
  });

  it("leaves out deleted teams and their members", () => {
    const state = stateWith({
      groups: [
        { id: "gone", name: "Gone", color: "#123456", deletedAt: "2026-12-01T00:00:00.000Z" },
      ],
      agents: [{ id: "a1", name: "Member", groupId: "gone", status: "idle", color: "#111111" }],
    });

    expect(otherProjectRows({ choice, state }, () => "")).toEqual([]);
  });
});

describe("withProjectName", () => {
  it("appends the folder to a subtitle, or stands alone without one", () => {
    expect(withProjectName("12 members", "Ortres")).toBe("12 members · Ortres");
    expect(withProjectName("", "Ortres")).toBe("Ortres");
  });
});
