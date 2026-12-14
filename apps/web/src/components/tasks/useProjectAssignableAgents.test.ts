import { expect, it } from "vite-plus/test";

import { assignableAgentsFromWorkspace } from "./useProjectAssignableAgents";

function agent(overrides: Record<string, unknown>) {
  return {
    id: "agent",
    name: "Agent",
    role: "Member",
    groupId: null,
    ...overrides,
  } as never;
}

function group(overrides: Record<string, unknown>) {
  return { id: "team", name: "Development Team", ...overrides } as never;
}

it("lists each live agent once with its team name", () => {
  const agents = assignableAgentsFromWorkspace({
    agents: [
      agent({ id: "one", name: "Kilo Code 1", role: "Manager", groupId: "team" }),
      agent({ id: "two", name: "OpenCode 1", role: "Member" }),
      agent({ id: "duplicate", name: "Kilo Code 1" }),
      agent({ id: "blank", name: "   " }),
    ],
    groups: [group({})],
  });

  expect(agents).toEqual([
    { id: "one", name: "Kilo Code 1", role: "Manager", teamName: "Development Team" },
    { id: "two", name: "OpenCode 1", role: "Member", teamName: null },
  ]);
});

it("leaves out agents whose team is being deleted", () => {
  const agents = assignableAgentsFromWorkspace({
    agents: [agent({ id: "gone", name: "Retired", groupId: "team" })],
    groups: [group({ deletedAt: "2026-01-01T00:00:00.000Z" })],
  });

  expect(agents).toEqual([]);
});
