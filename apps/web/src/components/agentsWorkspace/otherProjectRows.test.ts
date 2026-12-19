import { describe, expect, it } from "vite-plus/test";

import type { ConversationRow } from "./AgentsConversationList";
import { orderRowsByProject, otherProjectRows, withProjectName } from "./otherProjectRows";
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

describe("orderRowsByProject", () => {
  const row = (key: string) => ({ key }) as unknown as ConversationRow;
  const entry = (key: string) =>
    ({ choice: { key, title: key, project: { id: key, environmentId: "e" } }, state: {} }) as never;
  const rowsOf = (other: { choice: { key: string } }) => [row(`${other.choice.key}|team`)];
  const choices = [{ key: "ortres" }, { key: "nexus" }, { key: "third" }];

  it("keeps every folder in its place whichever one the page is in", () => {
    // In Ortres: Ortres's own rows, then Nexus's.
    expect(
      orderRowsByProject(
        choices,
        "ortres",
        [row("team")],
        [entry("nexus"), entry("third")],
        rowsOf,
      ).map((r) => r.key),
    ).toEqual(["team", "nexus|team", "third|team"]);
    // Opening Nexus's agent switches the page to Nexus: it must not jump above Ortres.
    expect(
      orderRowsByProject(
        choices,
        "nexus",
        [row("agent")],
        [entry("third"), entry("ortres")],
        rowsOf,
      ).map((r) => r.key),
    ).toEqual(["ortres|team", "agent", "third|team"]);
  });

  it("lists the page's own rows even when the folder list does not know its folder", () => {
    expect(
      orderRowsByProject([{ key: "nexus" }], "new", [row("mine")], [entry("nexus")], rowsOf).map(
        (r) => r.key,
      ),
    ).toEqual(["mine", "nexus|team"]);
  });
});

describe("otherProjectRows sessions", () => {
  it("adds each row's sessions box when asked, so an open team stays open", () => {
    const state = stateWith({
      groups: [{ id: "ops", name: "Ops Team", color: "#123456" }],
      agents: [
        { id: "a1", name: "Lead", groupId: "ops", status: "idle", color: "#111111" },
        { id: "solo", name: "Writer", groupId: null, status: "idle", color: "#333333" },
      ],
    });
    const rows = otherProjectRows(
      { choice, state },
      () => "",
      (members, _state, group) =>
        members.map((member) => ({ agentId: `${group?.id ?? "solo"}:${member.id}` }) as never),
    );
    expect(rows.map((r) => r.sessions?.map((session) => session.agentId))).toEqual([
      ["ops:a1"],
      ["solo:solo"],
    ]);
  });
});

describe("withProjectName", () => {
  it("appends the folder to a subtitle, or stands alone without one", () => {
    expect(withProjectName("12 members", "Ortres")).toBe("12 members · Ortres");
    expect(withProjectName("", "Ortres")).toBe("Ortres");
  });
});
